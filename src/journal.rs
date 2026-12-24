//! Takes listening observations on the window thread. The journal worker owns the disk.

use std::cell::{Cell, RefCell};
use std::collections::{VecDeque, hash_map::DefaultHasher};
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use nexus_core::nexus::{
    account::AccountId,
    client::{Happened, JournalAccount, JournalDo, RecapInput, RecapJournalDo, RecapStatus, RecordingScope, Saved}, events::{self, DeviceKind, EventId, Kind, LossCounts}, proto::BackendId,
};
use nexus_core::nexus::events::continuation::RestoredPlay;
use nexus_core::nexus::events::recap::off_hold::{Becomes, Capture, OffHold};
use serde::{Deserialize, Serialize};

pub(crate) type SearchTicket = EventId;

pub(crate) use events::{Began, Fault, FaultPlace, PlayedFrom, Sound, Stopped, recap};

mod reader;
mod writer;

const QUEUE_LENGTH: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
struct Account {
    backend: [u8; 16],
    number: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Serialize)]
struct Scope {
    account: Account,
    life: u64,
}

struct Observation {
    id: EventId,
    at: u64,
    kind: Observed,
    recap: Option<RecapObservation>,
    /// A2-OFFHOLD: captured under core's off: written in the ordinary form, whatever the
    /// writer's switch says when it gets there (an on kept meanwhile included).
    ordinary: bool,
}

#[derive(Clone)]
struct RecapObservation {
    local: events::recap::LocalTime,
    start: Option<Box<events::recap::StartFacts>>,
}

enum Observed {
    Event(Kind),
    RestoredStart(Kind),
    EndRestored(RestorePlace),
}

struct ActionRows {
    at: u64,
    local: events::recap::LocalTime,
    parts: VecDeque<(EventId, serde_json::Value)>,
    claim_before_writing: bool,
}

struct RestorePlace {
    song_id: String,
    position_ms: u32,
    duration_ms: u32,
}

enum Message {
    Event(Scope, Observation),
    Action(Scope, ActionRows),
    Checkpoint(Scope, EventId, u32),
    RecapCheckpoint(Scope, Option<(EventId, u32, u32)>),
    Wake,
}

#[derive(Default)]
struct Counters {
    dropped: AtomicU64,
    line_full: AtomicU64,
    files_full: AtomicU64,
    refused: AtomicU64,
    closing: AtomicBool,
}

// Like all and pending replay can offer thousands of rows at once. Only the
// writer transfers them into its action work, behind playback observations.
type Likes = Arc<Mutex<VecDeque<(Scope, ActionRows)>>>;

fn queue_like(line: &SyncSender<Message>, likes: &Likes, scope: Scope, rows: ActionRows) {
    let mut likes = likes.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    likes.push_back((scope, rows));
    if likes.len() == 1 {
        let _ = line.try_send(Message::Wake);
    }
}

struct Service {
    likes: Likes,
    send: SyncSender<Message>,
    finished: Mutex<Receiver<()>>,
    read: SyncSender<reader::ReadJob>,
    update: mpsc::Sender<reader::ChangeRequest>,
    waiting: Arc<Mutex<VecDeque<reader::Waiting>>>,
}

impl Service {
    fn change(&self, request: reader::ChangeRequest) {
        if self.update.send(request).is_ok() {
            // A full event line already wakes the writer.
            let _ = self.send.try_send(Message::Wake);
        }
    }
}

static SERVICE: OnceLock<Service> = OnceLock::new();

/// A2-OFFHOLD: core's offs, by account and life, held from core's decision (under the machine's
/// lock, where its list is queued) until a newer on is kept by the writer; read by the window's
/// captures and by the writer, on their own threads (core's [`OffHold`] is the rule).
static OFF_HOLD: Mutex<OffHold<Scope>> = Mutex::new(OffHold::new());

fn off_hold() -> std::sync::MutexGuard<'static, OffHold<Scope>> {
    OFF_HOLD.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// A2-OFFHOLD: core's switches as it decided them, numbered in that order, given where the
/// machine takes them (under its lock, before their list is queued for the worker): an off holds
/// from here, whatever the worker is still doing. The number goes with the switch to the writer.
pub(crate) fn recap_decided(effects: Vec<RecapJournalDo>) -> Vec<(RecapJournalDo, u64)> {
    let mut hold = off_hold();
    effects.into_iter().map(|effect| {
        let decision = match effect {
            RecapJournalDo::SwitchOn { account, life } => hold.decided(Scope::new(account, life), true),
            RecapJournalDo::SwitchOff { account, life } => hold.decided(Scope::new(account, life), false),
            _ => 0,
        };
        (effect, decision)
    }).collect()
}

/// Whether a play's event captured now for `scope` must be kept in the ordinary form.
fn held_ordinary(scope: Scope) -> bool {
    off_hold().capture(scope, Capture::Play) == Becomes::Ordinary
}
static COUNTERS: Counters = Counters {
    dropped: AtomicU64::new(0), line_full: AtomicU64::new(0),
    files_full: AtomicU64::new(0), refused: AtomicU64::new(0),
    closing: AtomicBool::new(false),
};

impl Counters {
    fn drop_event(&self) {
        let _ = self.dropped.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| Some(n.saturating_add(1)));
    }

    fn losses(&self) -> LossCounts {
        LossCounts {
            line_full: self.line_full.load(Ordering::Relaxed)
                .saturating_add(self.dropped.load(Ordering::Relaxed)),
            files_full: self.files_full.load(Ordering::Relaxed),
            refused: self.refused.load(Ordering::Relaxed),
        }
    }
}

thread_local! {
    static OPENED: Cell<bool> = const { Cell::new(false) };
    static GENERATION: Cell<u64> = const { Cell::new(0) };
    static SCOPE: Cell<Option<Scope>> = const { Cell::new(None) };
    static RECAP_CONFIRMED: Cell<Option<Scope>> = const { Cell::new(None) };
    static RECAP_SWITCHED: Cell<Option<Scope>> = const { Cell::new(None) };
    /// A2: core's SwitchOff for this scope in this run, until its SwitchOn: nothing in the
    /// recap form, whatever a kept switch, a waiting report or a status taken meanwhile says.
    static RECAP_OFF: Cell<Option<Scope>> = const { Cell::new(None) };
    static PLAY: RefCell<Play> = const { RefCell::new(Play::new()) };
    static SEARCH: RefCell<Vec<Search>> = const { RefCell::new(Vec::new()) };
}

pub(crate) fn install(root: PathBuf) {
    let (send, receive) = mpsc::sync_channel(QUEUE_LENGTH);
    let (done, finished) = mpsc::channel();
    let (read, reads) = mpsc::sync_channel::<reader::ReadJob>(1);
    let (update, updates) = mpsc::channel();
    let waiting = Arc::new(Mutex::new(VecDeque::new()));
    let writer_waiting = waiting.clone();
    let likes = Likes::default();
    let writer_likes = likes.clone();
    let reader_root = root.clone();
    if std::thread::Builder::new().name("listening-reader".into()).spawn(move || {
        while let Ok(read) = reads.recv() {
            read.run(&reader_root);
        }
    }).is_err() {
        return;
    }
    if std::thread::Builder::new().name("listening-journal".into()).spawn(move || {
        writer::run(root, receive, writer_likes, updates, writer_waiting, &COUNTERS);
        let _ = done.send(());
    }).is_ok() {
        let _ = SERVICE.set(Service { send, likes, finished: Mutex::new(finished), read, update, waiting });
    }
}

thread_local! {
    static RECORD_GENRES: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Publish the current authenticated state after its recording notice has been seen.
pub(crate) fn kept_recap_switch(paths: &crate::config::Paths, saved: Option<&Saved>) -> bool {
    let Some(saved) = saved else { return false };
    let Some(backend_id) = BackendId::from_hex(&saved.backend_id) else { return false };
    let scope = Scope::new(JournalAccount { backend_id, account: saved.account }, saved.life);
    writer::recap_lane::has_switch(&paths.crash_log.with_file_name("listening-journal"), scope)
}

pub(crate) fn publish_account(saved: Option<&Saved>, kept_recap: bool) {
    let signed_in = saved.and_then(|saved| Some((saved, BackendId::from_hex(&saved.backend_id)?)));
    let scope = saved.map_or(RecordingScope::None, Saved::recording_scope);
    RECORD_GENRES.set(scope == RecordingScope::ListeningWithGenres);
    crate::diagnostics::publish_account(signed_in
        .filter(|(saved, _)| saved.recording_notice_acknowledged().is_some())
        .map(|(saved, backend)| (saved.nexus.as_str(), backend)));
    let scope = signed_in.filter(|_| scope != RecordingScope::None).map(|(saved, backend_id)| Scope::new(JournalAccount {
        backend_id, account: saved.account,
    }, saved.life));
    change_scope(scope, Stopped::Stopped, kept_recap);
}

#[cfg(any(test, debug_assertions))]
fn publish(scope: Option<Scope>) {
    change_scope(scope, Stopped::Stopped, false);
}

fn change_scope(scope: Option<Scope>, why: Stopped, kept_recap: bool) {
    if SCOPE.get() == scope {
        if kept_recap { RECAP_SWITCHED.set(scope); }
        return;
    }
    stop(why);
    for prior in SEARCH.with_borrow_mut(std::mem::take) {
        finish_search(prior, 0, None);
    }
    PLAY.with_borrow_mut(|play| *play = Play::new());
    GENERATION.set(GENERATION.get().wrapping_add(1));
    SCOPE.set(scope);
    RECAP_CONFIRMED.set(None);
    RECAP_SWITCHED.set(scope.filter(|_| kept_recap));
    RECAP_OFF.set(None);
    if let Some(service) = SERVICE.get() {
        service.change(reader::ChangeRequest {
            update: reader::Update::ScopeChanged(scope), finished: None, decision: None,
        });
    }
    if scope.is_some() && !OPENED.replace(true) {
        note(|| {
            let version = crate::version::proto();
            Some(Kind::Open { version, device: DeviceKind::Pc })
        });
    }
}

impl Scope {
    fn new(account: JournalAccount, life: u64) -> Self {
        Self {
            account: Account {
                backend: *account.backend_id.as_bytes(),
                number: account.account.get(),
            },
            life,
        }
    }

    fn owner(self) -> Option<JournalAccount> {
        Some(JournalAccount {
            backend_id: BackendId::from_bytes(self.account.backend),
            account: AccountId::new(self.account.number)?,
        })
    }
}

/// The C10 machine's journal effects, on its adapter's window-thread turn.
/// W6 answers the Diagnostics read. The transport remains with the adapter.
/// A disk mutation returns a receipt. Resume the remaining C10 effects only
/// after that receipt arrives, without waiting on the window thread.
#[allow(dead_code)] // The live caller belongs to W7 and the sending slice.
pub(crate) fn handle_client(
    command: JournalDo,
    happened: impl FnOnce(Happened) + Send + 'static,
) -> Result<Option<Receiver<()>>, JournalDo> {
    use reader::{ChangeRequest, Update};
    use writer::Settlement;
    let update = match command {
        JournalDo::ReadEvents { read, account, life, from_sequence, max_events, max_bytes } => {
            let scope = Scope::new(account, life);
            let answered = move |events| happened(Happened::EventsRead { read, account, life, events });
            if let Some(service) = SERVICE.get().filter(|_| SCOPE.get() == Some(scope)) {
                let request = reader::Read {
                    scope, from: from_sequence, max_events, max_bytes, answered: Box::new(answered),
                };
                if let Err(TrySendError::Full(request) | TrySendError::Disconnected(request)) =
                    service.read.try_send(reader::ReadJob::Legacy(request))
                {
                    if let reader::ReadJob::Legacy(request) = request { (request.answered)(Vec::new()); }
                }
            } else {
                answered(Vec::new());
            }
            return Ok(None);
        }
        JournalDo::ReadDiagnostics { .. } => return Err(command),
        JournalDo::Taken { account, life, ids, at_ms } =>
            Update::Settle(Scope::new(account, life), ids, Settlement::Taken(at_ms)),
        JournalDo::Refused { account, life, ids } =>
            Update::Settle(Scope::new(account, life), ids, Settlement::Refused(now_ms())),
        JournalDo::LifeMoved { account, life } => Update::LifeMoved(Scope::new(account, life)),
        JournalDo::ResendAll { backend_id } => Update::ResendAll(*backend_id.as_bytes()),
    };
    let (finished, receipt) = mpsc::channel();
    submit(ChangeRequest { update, finished: Some(finished), decision: None });
    Ok(Some(receipt))
}

#[cfg(test)]
pub(crate) fn handle_recap(command: RecapJournalDo, happened: impl FnOnce(Happened) + Send + 'static) -> Option<Receiver<()>> {
    handle_recap_decided(command, 0, happened)
}

/// Core's recap effect, `decision` its number if it is a switch (`recap_decided`).
pub(crate) fn handle_recap_decided(
    command: RecapJournalDo, decision: u64, happened: impl FnOnce(Happened) + Send + 'static,
) -> Option<Receiver<()>> {
    use reader::{ChangeRequest, Update};
    use writer::Settlement;
    let update = match command {
        RecapJournalDo::Read { read, account, life, from_sequence, max_events, max_bytes } => {
            let scope = Scope::new(account, life);
            let answered = move |rows| happened(Happened::Recap(RecapInput::Read { read, account, life, rows }));
            if let Some(service) = SERVICE.get().filter(|_| SCOPE.get() == Some(scope)) {
                let request = reader::RecapRead {
                    scope, from: from_sequence, max_events, max_bytes, answered: Box::new(answered),
                };
                if let Err(TrySendError::Full(request) | TrySendError::Disconnected(request)) =
                    service.read.try_send(reader::ReadJob::Recap(request))
                {
                    if let reader::ReadJob::Recap(request) = request { (request.answered)(Vec::new()); }
                }
            } else {
                answered(Vec::new());
            }
            return None;
        }
        RecapJournalDo::LifeMoved { account, life, .. } => Update::RecapLifeMoved(Scope::new(account, life)),
        RecapJournalDo::ResendAll { backend_id, .. } => Update::RecapResendAll(*backend_id.as_bytes()),
        RecapJournalDo::Taken { account, life, ids, at_ms } =>
            Update::RecapSettle(Scope::new(account, life), ids, Settlement::Taken(at_ms)),
        RecapJournalDo::Refused { account, life, ids } =>
            Update::RecapSettle(Scope::new(account, life), ids, Settlement::Refused(now_ms())),
        RecapJournalDo::SwitchOn { account, life } => {
            let scope = Scope::new(account, life);
            if RECAP_OFF.get() == Some(scope) { RECAP_OFF.set(None); }
            Update::RecapSwitch(scope, true)
        }
        RecapJournalDo::SwitchOff { account, life } => {
            RECAP_OFF.set(Some(Scope::new(account, life)));
            Update::RecapSwitch(Scope::new(account, life), false)
        }
    };
    let decision = matches!(update, Update::RecapSwitch(..)).then_some(decision).filter(|decision| *decision != 0);
    let (finished, receipt) = mpsc::channel();
    submit(ChangeRequest { update, finished: Some(finished), decision });
    Some(receipt)
}

/// A change for the writer (in the tests, to the probe of its scope when there is one).
fn submit(request: reader::ChangeRequest) {
    #[cfg(test)]
    let Some(request) = tests::route(request) else { return };
    if let Some(service) = SERVICE.get() {
        service.change(request);
    }
}

/// The writer's summaries are immutable. A previous account cannot start a round.
pub(crate) fn take_waiting() -> Option<Happened> {
    let scope = SCOPE.get()?;
    let mut waiting = SERVICE.get()?.waiting.try_lock().ok()?;
    while let Some(waiting) = waiting.pop_front() {
        if waiting.scope != scope { continue; }
        let (account, life, pending, from_sequence) = (scope.owner()?, scope.life, waiting.pending, waiting.from);
        if waiting.recap {
            if waiting.switched { RECAP_SWITCHED.set(Some(scope)); }
            return Some(Happened::Recap(RecapInput::Waiting { account, life, pending, from_sequence }));
        }
        return Some(Happened::EventsWaiting { account, life, pending, from_sequence });
    }
    None
}

pub(crate) fn recap_confirmed(status: Option<&RecapStatus>) {
    let scope = status.filter(|status| status.confirmed).map(|status| Scope::new(status.account, status.life));
    let prior = RECAP_CONFIRMED.replace(scope);
    if scope.is_some() && scope == SCOPE.get() && scope != prior {
        // Shares the playback queue with events already observed in the old form.
        checkpoint();
    }
}

pub(crate) fn recording_recap() -> bool {
    let Some(scope) = SCOPE.get() else { return false };
    RECAP_OFF.get() != Some(scope) && (RECAP_CONFIRMED.get() == Some(scope) || RECAP_SWITCHED.get() == Some(scope))
        && !off_hold().held(scope)
}

pub(crate) fn finish() {
    if COUNTERS.closing.load(Ordering::Acquire) { return; }
    closing_turn();
    if let Some(service) = SERVICE.get() {
        COUNTERS.closing.store(true, Ordering::Release);
        let _ = service.send.try_send(Message::Wake);
        if let Ok(finished) = service.finished.lock() {
            let _ = finished.recv_timeout(Duration::from_secs(5));
        }
    }
}

/// The window's last turn of the journal at quit, before its writer is told to close: what
/// is playing is stopped and the account let go.
pub(crate) fn closing_turn() {
    // A2-OFFHOLD: an off core decided that the worker never handed on is kept first, before
    // anything of this turn (the writer takes changes before what was captured).
    for (scope, decision) in off_hold().not_kept() {
        submit(reader::ChangeRequest {
            update: reader::Update::RecapSwitch(scope, false), finished: None, decision: Some(decision),
        });
    }
    change_scope(None, Stopped::Unknown, false);
}

pub(crate) fn losses() -> LossCounts {
    COUNTERS.losses()
}

fn now_ms() -> u64 {
    chrono::Utc::now().timestamp_millis().try_into().unwrap_or_default()
}

fn new_id() -> Option<EventId> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).ok()?;
    Some(EventId::from_bytes(bytes))
}

fn enqueue(scope: Scope, observation: Observation) -> bool {
    #[cfg(test)]
    if let Some(line) = tests::line(scope) {
        return try_observe(&line, &COUNTERS, scope, observation);
    }
    let Some(service) = SERVICE.get() else {
        COUNTERS.drop_event();
        return false;
    };
    try_observe(&service.send, &COUNTERS, scope, observation)
}

fn try_observe(
    line: &SyncSender<Message>, counters: &Counters, scope: Scope, observation: Observation,
) -> bool {
    try_record(line, counters, Message::Event(scope, observation))
}

fn try_record(line: &SyncSender<Message>, counters: &Counters, message: Message) -> bool {
    match line.try_send(message) {
        Ok(()) => true,
        Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => {
            counters.drop_event();
            false
        }
    }
}

fn note(kind: impl FnOnce() -> Option<Kind>) -> Option<EventId> {
    let scope = SCOPE.get()?;
    observe(scope, Observed::Event(kind()?))
}

fn observe(scope: Scope, kind: Observed) -> Option<EventId> {
    let Some(id) = new_id() else {
        COUNTERS.drop_event();
        return None;
    };
    observe_at(scope, id, kind, None).then_some(id)
}

fn observe_at(scope: Scope, id: EventId, kind: Observed, start: Option<events::recap::StartFacts>) -> bool {
    let at = now_ms();
    let ordinary = held_ordinary(scope);
    let recap = (!ordinary && recording_recap()).then(|| RecapObservation {
        local: observed_local_time(at), start: start.map(Box::new),
    });
    enqueue(scope, Observation { id, at, kind, recap, ordinary })
}

fn observed_local_time(at: u64) -> events::recap::LocalTime {
    #[cfg(test)]
    if let Some(time) = tests::LOCAL.with_borrow(Clone::clone) {
        return time;
    }
    crate::local_time::for_recap(at)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ActionTime {
    id: EventId,
    scope: Scope,
    at: u64,
    local: events::recap::LocalTime,
}

/// Kept with a pending like. Clones share the offer in this process. The
/// journal's durable claim survives a restart of the pending queue.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct StarAction {
    time: ActionTime,
    #[serde(skip)]
    state: Arc<AtomicU8>,
}

const STAR_PENDING: u8 = 0;
const STAR_OFFERED: u8 = 1;
const STAR_REFUSED: u8 = 2;

impl StarAction {
    pub(crate) fn now() -> Option<Self> {
        Some(Self { time: ActionTime::now()?, state: Arc::default() })
    }

    pub(crate) fn record(&self, kind: &str, id: &str, starred: bool, held: bool) {
        let Some(target) = recap::LikeTarget::from_subsonic(kind) else { return };
        if self.state.compare_exchange(STAR_PENDING, STAR_OFFERED, Ordering::AcqRel, Ordering::Acquire).is_err() {
            return;
        }
        let scope = self.time.scope;
        let rows = ActionRows {
            at: self.time.at, local: self.time.local.clone(), claim_before_writing: held,
            parts: VecDeque::from([parts(recap::like(self.time.id, target, id, starred))]),
        };
        #[cfg(test)]
        if let Some((line, likes)) = tests::mailbox(scope) {
            return queue_like(&line, &likes, scope, rows);
        }
        if let Some(service) = SERVICE.get() {
            queue_like(&service.send, &service.likes, scope, rows);
        } else {
            COUNTERS.drop_event();
            let _ = self.state.compare_exchange(STAR_OFFERED, STAR_PENDING, Ordering::AcqRel, Ordering::Acquire);
        }
    }

    pub(crate) fn skip_pending_copy(action: &Option<Self>) -> bool {
        action.as_ref().is_none_or(|action| action.state.load(Ordering::Acquire) == STAR_REFUSED)
    }

    /// A refusal leaves no observation of its own. A copy still in the
    /// in-flight queue must not be offered by a later pending-file save.
    pub(crate) fn refused(&self) {
        self.state.store(STAR_REFUSED, Ordering::Release);
    }
}

impl ActionTime {
    pub(crate) fn now() -> Option<Self> {
        let scope = SCOPE.get().filter(|_| recording_recap())?;
        let at = now_ms();
        let local = observed_local_time(at);
        let Some(id) = new_id() else { COUNTERS.drop_event(); return None; };
        Some(Self { id, scope, at, local })
    }

    pub(crate) fn playlist(&self, change: recap::PlaylistChange, id: &str, name: Option<&str>, previous: Option<&str>) {
        self.record_actions(vec![recap::playlist(self.id, change, id, name, previous)]);
    }

    pub(crate) fn playlist_songs<'a>(
        &self, change: recap::SongsChange, id: &str, name: Option<&str>, songs: impl IntoIterator<Item = &'a str>,
    ) {
        self.record_actions(recap::playlist_songs(self.id, change, id, name, songs));
    }

    pub(crate) fn download(&self, added: bool, song_id: &str) {
        self.record_actions(vec![recap::download(self.id, added, song_id)]);
    }

    pub(crate) fn offline_switched(&self, on: bool) {
        self.record_actions(vec![recap::offline_switched(self.id, on)]);
    }

    fn record_actions(&self, actions: Vec<recap::ActionRow>) {
        if actions.is_empty() { return; }
        self.offer(actions.into_iter().map(parts).collect());
    }

    fn offer(&self, parts: VecDeque<(EventId, serde_json::Value)>) -> bool {
        let message = Message::Action(self.scope, ActionRows {
            at: self.at, local: self.local.clone(), parts, claim_before_writing: false,
        });
        #[cfg(test)]
        if let Some(line) = tests::line(self.scope) {
            return try_record(&line, &COUNTERS, message);
        }
        let Some(service) = SERVICE.get() else { COUNTERS.drop_event(); return false; };
        try_record(&service.send, &COUNTERS, message)
    }
}


fn parts(row: recap::ActionRow) -> (EventId, serde_json::Value) {
    (row.id, row.event)
}

fn ms(seconds: f64) -> u32 {
    (seconds * 1_000.0).round().clamp(0.0, f64::from(events::PLAY_MAX_MS)) as u32
}

struct Search {
    key: u64,
    words: String,
    id: EventId,
    at: u64,
    requests: Option<EventId>,
    recap: Option<RecapObservation>,
    /// A2-OFFHOLD: begun without the recap form's yes (core's off held, the kept off, not told):
    /// done then, it stays ordinary whenever its results come in, an on kept meanwhile or not.
    ordinary: bool,
}

fn search_key(words: &str) -> u64 {
    let mut key = DefaultHasher::new();
    words.trim().hash(&mut key);
    key.finish()
}

pub(crate) fn begin_search(words: &str, requests: bool) {
    if SCOPE.get().is_none() {
        return;
    }
    let key = search_key(words);
    let words = events::clean_text(words);
    let Some(id) = new_id() else {
        COUNTERS.drop_event();
        if requests {
            COUNTERS.drop_event();
        }
        return;
    };
    let requests_id = requests.then(|| {
        let id = new_id();
        if id.is_none() {
            COUNTERS.drop_event();
        }
        id
    }).flatten();
    let at = now_ms();
    let recap = recording_recap().then(|| RecapObservation { local: observed_local_time(at), start: None });
    let ordinary = recap.is_none();
    let search = Search { key, words, id, at, requests: requests_id, recap, ordinary };
    SEARCH.with_borrow_mut(|pending| {
        if pending.len() == QUEUE_LENGTH {
            finish_search(pending.remove(0), 0, None);
        }
        pending.push(search);
    });
}

pub(crate) fn search_ticket(words: &str) -> Option<EventId> {
    SCOPE.get()?;
    let key = search_key(words);
    SEARCH.with_borrow(|pending| pending.iter().rev().find(|search| search.key == key).map(|search| search.id))
}

pub(crate) fn search_results(ticket: Option<EventId>, library: usize, requests: Option<usize>) {
    let Some(ticket) = ticket else { return };
    SEARCH.with_borrow_mut(|pending| {
        let Some(key) = pending.iter().find(|search| search.id == ticket).map(|search| search.key) else {
            return;
        };
        for search in pending.extract_if(.., |search| search.key == key) {
            finish_search(search, library, requests);
        }
    });
}

pub(crate) fn search_origin(words: &str) -> Option<PlayedFrom> {
    SCOPE.get()?;
    let words = events::clean_text(words);
    (!words.trim().is_empty()).then_some(PlayedFrom::Search { words })
}

pub(crate) fn radio_origin(id: &str) -> Option<PlayedFrom> {
    SCOPE.get()?;
    Some(PlayedFrom::Radio { id: journal_id(id)? })
}

fn finish_search(search: Search, library: usize, requests: Option<usize>) {
    let Some(scope) = SCOPE.get() else { return };
    let found = library.try_into().unwrap_or(u32::MAX);
    let outside = search.requests.map(|id| (id, search.words.clone()));
    let ordinary = search.ordinary || held_ordinary(scope);
    let recap = search.recap.filter(|_| !ordinary);
    enqueue(scope, Observation { id: search.id, at: search.at, kind: Observed::Event(Kind::Search {
        words: search.words,
        found, where_: events::SearchedIn::Library,
    }), recap: recap.clone(), ordinary });
    if let Some((id, words)) = outside {
        enqueue(scope, Observation { id, at: search.at, kind: Observed::Event(Kind::Search {
            words, found: requests.unwrap_or(0).try_into().unwrap_or(u32::MAX),
            where_: events::SearchedIn::Requests,
        }), recap, ordinary });
    }
}

pub(crate) fn fault(fault: Fault) {
    note(|| Some(Kind::Fault { fault, count: 1 }));
}

struct Active {
    start: EventId,
    position_ms: u32,
    duration_ms: u32,
    heard_ms: u32,
    heard_at_start: f64,
    recap_checkpoint_ms: u32,
    paused: bool,
}

struct Play {
    active: Option<Active>,
    restored: RestoredPlay<RestorePlace>,
    began: Began,
    sources: [(u64, Sound); 2],
}

impl Play {
    const fn new() -> Self {
        Self { active: None, restored: RestoredPlay::empty(), began: Began::PressedHere, sources: [(0, Sound::Streamed); 2] }
    }
}

pub(crate) fn generation() -> u64 {
    GENERATION.get()
}

pub(crate) fn recording() -> bool {
    SCOPE.get().is_some()
}

pub(crate) fn beginning(began: Began) {
    if SCOPE.get().is_some() {
        PLAY.with_borrow_mut(|play| play.began = began);
    }
}

pub(crate) fn source(token: u64, sound: Sound, current: bool) {
    if SCOPE.get().is_some() {
        PLAY.with_borrow_mut(|play| play.sources[usize::from(!current)] = (token, sound));
    }
}

pub(crate) fn restore_local(song: &crate::subsonic::Song, position: f64) {
    if recording() && let Some(song_id) = journal_id(&song.id) {
        PLAY.with_borrow_mut(|play| play.restored.restored(RestorePlace {
            song_id, position_ms: ms(position), duration_ms: ms(f64::from(song.duration)),
        }));
    }
}

pub(crate) fn started(
    token: u64, song: &crate::subsonic::Song, route: &str, origin: Option<&PlayedFrom>, position: f64,
    heard_at_start: f64, player: Option<StartPlayer<'_>>,
) {
    let Some(scope) = SCOPE.get() else { return };
    // A reload for a seek, retry or changed setting is still the current listen.
    let Some((began, sound, restored)) = PLAY.with_borrow_mut(|play| {
        if play.active.is_some() {
            return None;
        }
        let sound = play.sources.iter().find(|(saved, _)| *saved == token)
            .map_or(if recording_recap() { Sound::Unknown } else { Sound::Streamed }, |(_, sound)| *sound);
        Some((play.began, sound, play.restored.took_output()))
    }) else { return };
    let position_ms = ms(position);
    let Some(song_id) = journal_id(&song.id) else {
        COUNTERS.drop_event();
        return;
    };
    let from = origin.cloned().unwrap_or_else(|| played_from(route, song));
    let facts = player.map(|player| start_facts(song, player, &from));
    let start = Kind::Start {
        song_id,
        title: events::clean_text(&song.title),
        artist: events::clean_text(song.artist_label()),
        album: events::clean_text(&song.album),
        genres: if RECORD_GENRES.get() {
            events::recorded_genres(song.genres.iter().map(|tag| tag.name.as_str()), &song.genre)
        } else {
            Vec::new()
        },
        from,
        began,
        sound,
        position_ms,
    };
    let heard = if restored.is_some() { Observed::RestoredStart(start) } else { Observed::Event(start) };
    let Some(start) = new_id() else { COUNTERS.drop_event(); return; };
    if observe_at(scope, start, heard, facts) {
        PLAY.with_borrow_mut(|play| play.active = Some(Active {
            start, position_ms, duration_ms: ms(f64::from(song.duration)), heard_ms: 0, heard_at_start, recap_checkpoint_ms: 0, paused: false,
        }));
    }
}

pub(crate) struct StartPlayer<'a> {
    pub(crate) source_name: &'a str,
    pub(crate) source_route: &'a str,
    pub(crate) offline_mode: bool,
    pub(crate) shuffle: bool,
    pub(crate) repeat: u8,
}

fn start_facts(song: &crate::subsonic::Song, player: StartPlayer<'_>, from: &PlayedFrom) -> events::recap::StartFacts {
    fn present(text: &str) -> Option<String> { (!text.is_empty()).then(|| text.to_owned()) }
    let credit = |credit: &crate::subsonic::Credit| events::recap::Credit {
        id: present(&credit.id), name: credit.name.clone(), mbid: present(&credit.music_brainz_id),
    };
    let artists = if song.artists.is_empty() && !song.artist.is_empty() {
        vec![events::recap::Credit { id: present(&song.artist_id), name: song.artist.clone(), mbid: None }]
    } else {
        song.artists.iter().map(credit).collect()
    };
    let label_known = !matches!(from, PlayedFrom::Queue | PlayedFrom::Unknown)
        || player.source_route == "downloads";
    events::recap::StartFacts {
        artists,
        album_artists: song.album_artists.iter().map(credit).collect(),
        album_id: present(&song.album_id),
        release_year: u16::try_from(song.year).ok().filter(|year| *year != 0),
        track_length_ms: (song.duration != 0).then(|| song.duration.saturating_mul(1000)),
        track_number: u16::try_from(song.track).ok().filter(|track| *track != 0),
        disc_number: u16::try_from(song.disc_number).ok().filter(|disc| *disc != 0),
        recording_mbid: present(&song.music_brainz_id),
        album_mbid: present(&song.album_music_brainz_id),
        source_name: label_known.then(|| present(player.source_name)).flatten(),
        from_downloads: player.source_route == "downloads",
        offline_mode: Some(player.offline_mode),
        shuffle: Some(player.shuffle),
        repeat: match player.repeat { 0 => Some("off".into()), 1 => Some("all".into()), 2 => Some("one".into()), _ => None },
        ..Default::default()
    }
}

fn journal_id(id: &str) -> Option<String> {
    // An id that can't be carried (core's rule) is left out here, with nothing copied: a play
    // of such a song isn't recorded, and where one was played from is then not said.
    crate::ids::ok(id).then(|| id.to_owned())
}

/// A mix's id is the app's own, and holds a genre's name: any text that isn't too long.
fn mix_id(id: &str) -> Option<String> {
    (id.chars().take(events::TEXT_CHARS + 1).count() <= events::TEXT_CHARS).then(|| id.to_owned())
}

fn played_from(route: &str, song: &crate::subsonic::Song) -> events::PlayedFrom {
    use events::PlayedFrom;
    if !song.radio_url.is_empty() {
        return journal_id(&song.id).map_or(PlayedFrom::Queue, |id| PlayedFrom::Radio { id });
    }
    if route == "liked" {
        return PlayedFrom::LikedSongs;
    }
    let Some((kind, id)) = route.split_once(':').filter(|(_, id)| !id.is_empty()) else {
        return PlayedFrom::Queue;
    };
    if kind == "search" {
        return search_origin(id).unwrap_or(PlayedFrom::Queue);
    }
    let Some(id) = (if kind == "mix" { mix_id(id) } else { journal_id(id) }) else { return PlayedFrom::Queue };
    match kind {
        "album" => PlayedFrom::Album { id },
        "playlist" => PlayedFrom::Playlist { id },
        "artist" => PlayedFrom::Artist { id },
        "mix" => PlayedFrom::Mix { id },
        "radio" => PlayedFrom::Radio { id },
        _ => PlayedFrom::Queue,
    }
}

pub(crate) fn sample(position: f64, heard: f64) {
    if SCOPE.get().is_none() { return; }
    let due = PLAY.with_borrow_mut(|play| {
        let Some(active) = &mut play.active else { return false; };
        active.position_ms = ms(position);
        active.heard_ms = ms(heard - active.heard_at_start);
        if recording_recap() && active.heard_ms.saturating_sub(active.recap_checkpoint_ms) >= 2_000 {
            active.recap_checkpoint_ms = active.heard_ms;
            true
        } else {
            false
        }
    });
    if due { checkpoint(); }
}

pub(crate) fn checkpoint() {
    let Some(scope) = SCOPE.get() else { return; };
    #[cfg(test)]
    let test_line = tests::line(scope);
    #[cfg(test)]
    let line = test_line.as_ref().or_else(|| SERVICE.get().map(|service| &service.send));
    #[cfg(not(test))]
    let line = SERVICE.get().map(|service| &service.send);
    let Some(line) = line else { return; };
    let active = PLAY.with_borrow(|play| play.active.as_ref()
        .map(|active| (active.start, active.position_ms, active.heard_ms)));
    if recording_recap() {
        let _ = line.try_send(Message::RecapCheckpoint(scope, active));
    } else if let Some((id, position, _)) = active {
        let _ = line.try_send(Message::Checkpoint(scope, id, position));
    }
}

pub(crate) fn pause(paused: bool) {
    if SCOPE.get().is_none() {
        return;
    }
    let kind = PLAY.with_borrow_mut(|play| {
        let active = play.active.as_mut()?;
        if active.paused == paused {
            return None;
        }
        active.paused = paused;
        let (start, position_ms) = (active.start, active.position_ms);
        Some(if paused { Kind::Pause { start, position_ms } } else { Kind::Resume { start, position_ms } })
    });
    if note(|| kind).is_some() && paused {
        checkpoint();
    }
}

pub(crate) fn seek(from: f64, to: f64) {
    if SCOPE.get().is_none() {
        return;
    }
    let kind = PLAY.with_borrow_mut(|play| {
        let active = play.active.as_mut()?;
        active.position_ms = ms(to);
        Some(Kind::Seek { start: active.start, from_ms: ms(from), to_ms: active.position_ms })
    });
    if note(|| kind).is_some() {
        checkpoint();
    }
}

pub(crate) fn stop(why: Stopped) {
    let Some(scope) = SCOPE.get() else { return };
    let (active, end_restore) = PLAY.with_borrow_mut(|play| {
        // Unheard skips, selections and errors leave the restored play eligible.
        let end_restore = play.restored.stopped(&why);
        (play.active.take(), end_restore)
    });
    if let Some(place) = end_restore {
        observe(scope, Observed::EndRestored(place));
    }
    if let Some(active) = active {
        observe(scope, Observed::Event(Kind::Stop {
            start: active.start,
            position_ms: Some(active.position_ms),
            duration_ms: Some(active.duration_ms),
            heard_ms: Some(active.heard_ms),
            why,
        }));
    }
}

#[cfg(debug_assertions)]
pub(crate) fn test_account() {
    // Only the local walk's isolated debug profile can stand in for the W7 publication.
    if std::env::var_os("NEXUS_MUSIC_HOME").is_some()
        && std::env::var_os("NEXUS_TEST_LISTENING_JOURNAL").is_some()
    {
        publish(Some(Scope { account: Account { backend: [7; 16], number: 1 }, life: 1 }));
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::path::Path;

    type Mailbox = (SyncSender<Message>, Likes);
    static LINES: Mutex<Option<HashMap<Scope, Mailbox>>> = Mutex::new(None);
    thread_local! {
        pub(super) static LOCAL: RefCell<Option<events::recap::LocalTime>> = const { RefCell::new(None) };
    }

    pub(super) fn mailbox(scope: Scope) -> Option<Mailbox> {
        LINES.lock().unwrap().as_ref()?.get(&scope).cloned()
    }

    pub(super) fn line(scope: Scope) -> Option<SyncSender<Message>> {
        mailbox(scope).map(|(line, _)| line)
    }

    /// What was given for the writer of a probe's scope, kept for the probe (the test plays the
    /// writer's turn itself, after what it captured or before, as the case is).
    static UPDATES: Mutex<Option<HashMap<Scope, Vec<reader::ChangeRequest>>>> = Mutex::new(None);

    pub(super) fn route(request: reader::ChangeRequest) -> Option<reader::ChangeRequest> {
        use reader::Update;
        let scope = match &request.update {
            Update::Settle(scope, ..) | Update::LifeMoved(scope) | Update::RecapSettle(scope, ..)
            | Update::RecapLifeMoved(scope) | Update::RecapSwitch(scope, ..) => *scope,
            _ => return Some(request),
        };
        let mut updates = UPDATES.lock().unwrap();
        match updates.as_mut().and_then(|updates| updates.get_mut(&scope)) {
            Some(queue) => {
                queue.push(request);
                None
            }
            None => Some(request),
        }
    }

    pub(crate) struct JournalProbe {
        scope: Scope,
        receive: Receiver<Message>,
        likes: Likes,
    }

    impl JournalProbe {
        pub(crate) fn active() -> Self {
            let probe = Self::new(1);
            change_scope(Some(probe.scope), Stopped::Stopped, false);
            probe.confirm(true);
            probe
        }

        fn new(life: u64) -> Self {
            let mut backend = [0; 16];
            getrandom::fill(&mut backend).unwrap();
            let scope = Scope { account: Account { backend, number: 1 }, life };
            Self::for_scope(scope)
        }

        fn for_scope(scope: Scope) -> Self {
            let (send, receive) = mpsc::sync_channel(QUEUE_LENGTH);
            let likes = Likes::default();
            LINES.lock().unwrap().get_or_insert_default().insert(scope, (send, likes.clone()));
            UPDATES.lock().unwrap().get_or_insert_default().insert(scope, Vec::new());
            Self { scope, receive, likes }
        }

        /// The window's journal for this account and life, recording in the recap form (the
        /// server's yes taken), as a run that was On when the person did what the test does.
        pub(crate) fn window(account: JournalAccount, life: u64) -> Self {
            // A run of its own: no off held by an earlier case of the same account.
            *off_hold() = OffHold::new();
            let probe = Self::for_scope(Scope::new(account, life));
            change_scope(Some(probe.scope), Stopped::Stopped, false);
            probe.confirm(true);
            probe
        }

        /// The writer's turn: what was given for it first (as its loop takes them), then what
        /// the window captured, in order.
        pub(crate) fn drain(&self, root: &Path) {
            let updates = UPDATES.lock().unwrap().as_mut()
                .and_then(|updates| updates.get_mut(&self.scope)).map(std::mem::take).unwrap_or_default();
            writer::drain_probe(root, updates, self.messages());
        }

        /// Every file of the account's recap journal, by name, but the switch and the off marker:
        /// its bytes, as text where they are (to read in a failure), else as bytes.
        pub(crate) fn recap_files(&self, root: &Path) -> std::collections::BTreeMap<std::path::PathBuf, String> {
            fn walk(dir: &Path, into: &mut std::collections::BTreeMap<std::path::PathBuf, String>) {
                let Ok(entries) = std::fs::read_dir(dir) else { return };
                for entry in entries.map(Result::unwrap) {
                    let path = entry.path();
                    if path.is_dir() {
                        walk(&path, into);
                    } else if !path.ends_with(events::recap::SWITCH_FILE) && !path.ends_with(events::recap::OFF_FILE) {
                        let bytes = std::fs::read(&path).unwrap();
                        into.insert(path.clone(), String::from_utf8(bytes).unwrap_or_else(|bytes| format!("{:?}", bytes.into_bytes())));
                    }
                }
            }
            let mut files = std::collections::BTreeMap::new();
            walk(writer::recap_lane::directory(root, self.scope.account).path(), &mut files);
            files
        }

        /// The songs of the plays kept in the ordinary form, in order.
        pub(crate) fn ordinary_songs(&self, root: &Path) -> Vec<String> {
            let directory = writer::JournalDirectory::new(root, self.scope.account);
            directory.numbers().unwrap().into_iter()
                .flat_map(|number| directory.read(number).unwrap().1.unwrap().events)
                .filter_map(|row| match row.record().kind() {
                    Kind::Start { song_id, .. } => Some(song_id.clone()),
                    _ => None,
                }).collect()
        }

        /// The songs of the plays kept in the recap form, in order.
        pub(crate) fn recap_songs(&self, root: &Path) -> Vec<String> {
            let directory = writer::recap_lane::directory(root, self.scope.account);
            directory.numbers().unwrap().into_iter()
                .flat_map(|number| writer::recap_lane::read(&directory, number).unwrap().1.unwrap().rows)
                .filter_map(|row| row.ordinary().and_then(|placed| match placed.record().kind() {
                    Kind::Start { song_id, .. } => Some(song_id.clone()),
                    _ => None,
                })).collect()
        }

        /// Every row of the ordinary journal, read back as the reader reads it, and the lines it
        /// could not read.
        pub(crate) fn ordinary_rows(&self, root: &Path) -> (Vec<Kind>, usize) {
            let directory = writer::JournalDirectory::new(root, self.scope.account);
            let (mut rows, mut skipped) = (Vec::new(), 0);
            for number in directory.numbers().unwrap() {
                let file = directory.read(number).unwrap().1.unwrap();
                skipped += file.skipped_lines;
                rows.extend(file.events.into_iter().map(|row| row.record().kind().clone()));
            }
            (rows, skipped)
        }

        /// The searches kept, as "words in where": in the ordinary form, then in the recap form.
        pub(crate) fn searches(&self, root: &Path) -> (Vec<String>, Vec<String>) {
            fn search(kind: &Kind) -> Option<String> {
                match kind {
                    Kind::Search { words, where_, .. } => Some(format!("{words} in {where_:?}")),
                    _ => None,
                }
            }
            let ordinary = self.ordinary_rows(root).0.iter().filter_map(search).collect();
            let directory = writer::recap_lane::directory(root, self.scope.account);
            let recap = directory.numbers().unwrap().into_iter()
                .flat_map(|number| writer::recap_lane::read(&directory, number).unwrap().1.unwrap().rows)
                .filter_map(|row| row.ordinary().and_then(|placed| search(placed.record().kind())))
                .collect();
            (ordinary, recap)
        }

        /// A new run of the app, offline: no off held in memory, the account published by what
        /// is kept (as `publish_account` with `kept_recap_switch`), no server answer to confirm.
        pub(crate) fn restart_offline(&self, root: &Path) {
            *off_hold() = OffHold::new();
            change_scope(None, Stopped::Unknown, false);
            change_scope(Some(self.scope), Stopped::Stopped, writer::recap_lane::has_switch(root, self.scope));
        }

        /// Whether the next start would record in the recap form by what is kept, and whether
        /// the off marker is kept.
        pub(crate) fn kept(&self, root: &Path) -> (bool, bool) {
            let off = writer::recap_lane::directory(root, self.scope.account).path().join(events::recap::OFF_FILE);
            (writer::recap_lane::has_switch(root, self.scope), off.exists())
        }

        fn confirm(&self, confirmed: bool) {
            let status = RecapStatus {
                account: self.scope.owner().unwrap(), life: self.scope.life, confirmed,
                notice: None, accepting: !confirmed, account_full: false, unreachable: false, words: None,
                row: Some(if confirmed { nexus_core::nexus::client::RecapRow::Accepted } else { nexus_core::nexus::client::RecapRow::Checking }),
                row_words: "",
            };
            recap_confirmed(Some(&status));
        }

        pub(crate) fn write(&self, root: &Path) {
            writer::write_probe(root, self.messages());
        }

        pub(crate) fn actions(&self) -> Vec<serde_json::Value> {
            self.messages().filter_map(|message| match message {
                Message::Action(_, rows) => Some(rows.parts.into_iter().map(|(_, row)| row)),
                _ => None,
            }).flatten().collect()
        }

        pub(crate) fn claims(&self, root: &Path) -> std::path::PathBuf {
            writer::recap_lane::claims(root, self.scope)
        }

        fn write_backlog(&mut self, root: &Path) -> LossCounts {
            let (_, empty) = mpsc::sync_channel(0);
            let receive = std::mem::replace(&mut self.receive, empty);
            let (_, updates) = mpsc::channel();
            let counters = Counters::default();
            counters.closing.store(true, Ordering::Release);
            writer::run(root.to_path_buf(), receive, self.likes.clone(), updates, Default::default(), &counters);
            counters.losses()
        }

        fn messages(&self) -> impl Iterator<Item = Message> + '_ {
            let likes = std::mem::take(&mut *self.likes.lock().unwrap());
            self.receive.try_iter().chain(likes.into_iter().map(|(scope, rows)| Message::Action(scope, rows)))
        }

        pub(crate) fn stored_actions(&self, root: &Path) -> Vec<serde_json::Value> {
            let directory = writer::recap_lane::directory(root, self.scope.account);
            directory.numbers().unwrap().into_iter()
                .flat_map(|number| writer::recap_lane::read(&directory, number).unwrap().1.unwrap().rows)
                .filter(|row| row.ordinary().is_none())
                .map(|row| serde_json::from_str(row.original()).unwrap())
                .collect()
        }
    }

    impl Drop for JournalProbe {
        fn drop(&mut self) {
            LINES.lock().unwrap().as_mut().unwrap().remove(&self.scope);
            UPDATES.lock().unwrap().as_mut().unwrap().remove(&self.scope);
        }
    }

    fn a_large_like_offer_leaves_room_for_playback(held: bool) {
        let folder = std::env::temp_dir().join(crate::config::temp_for(Path::new("nexus-many-likes")));
        std::fs::create_dir_all(&folder).unwrap();
        let root = folder.join("listening-journal");
        let mut probe = JournalProbe::active();
        let items = (0..2_000).map(|i| crate::offline::Pending::star("id", format!("song-{i}"), true));
        let items = if held {
            let path = folder.join("pending.json");
            std::fs::write(&path, serde_json::to_vec(&items.collect::<Vec<_>>()).unwrap()).unwrap();
            crate::offline::load_pending(&path)
        } else {
            items.collect()
        };
        let song = crate::subsonic::Song { id: "interleaved".into(), title: "Interleaved".into(), duration: 120, ..Default::default() };
        // Hold the writer until the entire burst has been offered. This is the
        // same offer used by a successful request or by loading pending likes.
        for (i, item) in items.iter().enumerate() {
            if i == 1_000 { started(17, &song, "", None, 0., 0., None); }
            if i == 1_500 {
                sample(2.5, 2.5);
                stop(Stopped::Stopped);
            }
            item.record(held);
        }
        let losses = probe.write_backlog(&root);
        let directory = writer::recap_lane::directory(&root, probe.scope.account);
        let rows: Vec<_> = directory.numbers().unwrap().into_iter()
            .flat_map(|number| writer::recap_lane::read(&directory, number).unwrap().1.unwrap().rows)
            .collect();
        let play: Vec<_> = rows.iter().filter_map(|row| row.ordinary())
            .map(|row| row.record()).collect();
        let [start, stop] = play.as_slice() else { panic!("expected Start and Stop during like backlog"); };
        assert!(matches!(start.kind(), Kind::Start { song_id, .. } if song_id == "interleaved"));
        assert!(matches!(stop.kind(), Kind::Stop { start: id, heard_ms: Some(2500), .. } if *id == start.id()));
        assert_eq!(rows.len(), 2_002);
        assert_eq!(losses.line_full, 0);
        let claims = std::fs::read_dir(probe.claims(&root)).map_or(0, Iterator::count);
        assert_eq!(claims, if held { 2_000 } else { 0 });
        std::fs::remove_dir_all(folder).unwrap();
    }

    /// A mix's id is the app's own: a genre's name in it never costs the play its origin. An id
    /// of the server's that can't be carried is left out.
    #[test]
    fn where_a_play_is_from_with_aurrals_ids_and_the_apps_own() {
        use events::PlayedFrom;
        let song = crate::subsonic::Song::default();
        let from = |route: &str| played_from(route, &song);
        assert!(from("mix:genre:Post Rock") == PlayedFrom::Mix { id: "genre:Post Rock".into() });
        assert!(from("mix:genre:Cançó") == PlayedFrom::Mix { id: "genre:Cançó".into() });
        assert!(from("album:album:release-group:7a") == PlayedFrom::Album { id: "album:release-group:7a".into() });
        assert!(from("playlist:shared:6f") == PlayedFrom::Playlist { id: "shared:6f".into() });
        assert!(from("album:not an id") == PlayedFrom::Queue);
        let long = format!("song:name:track:{}", "%E6%BD%AE".repeat(60));
        assert_eq!(journal_id(&long).as_deref(), Some(long.as_str()), "longer than any title is allowed");
        assert_eq!(journal_id(&"a".repeat(1025)), None);
    }

    #[test]
    fn a_start_and_stop_survive_two_thousand_online_like_successes() {
        a_large_like_offer_leaves_room_for_playback(false);
    }

    #[test]
    fn a_start_and_stop_survive_loading_two_thousand_held_likes() {
        a_large_like_offer_leaves_room_for_playback(true);
    }

    #[test]
    fn confirmation_scope_switch_sound_and_local_time_are_observed_on_the_window() {
        let folder = std::env::temp_dir().join(crate::config::temp_for(Path::new("nexus-recap-wiring")));
        let paths = crate::config::Paths::in_dir(&folder);
        let root = paths.crash_log.with_file_name("listening-journal");
        let first = JournalProbe::new(1);
        let other = JournalProbe::new(1);
        let next_life = JournalProbe::for_scope(Scope { life: 2, ..first.scope });
        let song = |id: &str| crate::subsonic::Song { id: id.into(), title: id.into(), duration: 120, ..Default::default() };
        let start = |id| started(42, &song(id), "", None, 0., 0., None);

        change_scope(Some(first.scope), Stopped::Stopped, false);
        first.confirm(false);
        assert!(ActionTime::now().is_none());
        start("before-confirmed");
        stop(Stopped::Stopped);
        first.confirm(true);
        LOCAL.set(Some(events::recap::LocalTime { offset_min: Some(600), zone: Some("zone at observation".into()) }));
        start("after-confirmed");
        LOCAL.set(Some(events::recap::LocalTime { offset_min: Some(0), zone: Some("later zone".into()) }));
        stop(Stopped::Stopped);
        first.write(&root);

        let directory = writer::JournalDirectory::new(&root, first.scope.account);
        let legacy: Vec<_> = directory.numbers().unwrap().into_iter()
            .flat_map(|number| directory.read(number).unwrap().1.unwrap().events)
            .filter(|row| matches!(row.record().kind(), Kind::Start { .. })).collect();
        assert_eq!(legacy.len(), 1);
        assert!(matches!(legacy[0].record().kind(), Kind::Start { song_id, sound: Sound::Streamed, .. } if song_id == "before-confirmed"));

        let directory = writer::recap_lane::directory(&root, first.scope.account);
        let recap: Vec<serde_json::Value> = directory.numbers().unwrap().into_iter()
            .flat_map(|number| writer::recap_lane::read(&directory, number).unwrap().1.unwrap().rows)
            .map(|row| serde_json::from_str(row.original()).unwrap()).collect();
        assert_eq!(recap.len(), 2);
        assert_eq!(recap[0]["event"]["song_id"], "after-confirmed");
        assert!(recap[0]["event"].get("sound").is_none());
        assert_eq!(recap[0]["local"]["offset_min"], 600);
        assert_eq!(recap[0]["local"]["zone"], "zone at observation");
        assert_eq!(recap[1]["local"]["offset_min"], 0);

        let saved = |scope: Scope| Saved {
            nexus: "https://example.invalid".into(), backend_id: BackendId::from_bytes(scope.account.backend).to_hex(),
            account: scope.owner().unwrap().account, email: "fixture@example.invalid".into(), name: "Fixture".into(),
            device: 1, restore: 1, life: scope.life, change: 1, notice: None, notice_version: 3,
            prior_notice_version: 3, session: None, sign_out: None, music: None,
        };
        change_scope(Some(other.scope), Stopped::Stopped, false);
        assert!(!recording_recap());
        assert_eq!((RECAP_CONFIRMED.get(), RECAP_SWITCHED.get()), (None, None));
        let kept = kept_recap_switch(&paths, Some(&saved(first.scope)));
        assert!(kept);
        change_scope(Some(first.scope), Stopped::Stopped, kept);
        assert!(ActionTime::now().is_some(), "the kept switch must be visible on the first turn back");
        assert_eq!((RECAP_CONFIRMED.get(), RECAP_SWITCHED.get()), (None, Some(first.scope)));
        first.confirm(true);
        change_scope(Some(next_life.scope), Stopped::Stopped, kept_recap_switch(&paths, Some(&saved(next_life.scope))));
        assert!(!recording_recap());
        assert_eq!((RECAP_CONFIRMED.get(), RECAP_SWITCHED.get()), (None, None));
        std::fs::remove_dir_all(folder).unwrap();
    }

    /// A2 (round 2, must fix 1): core's SwitchOff ends this run's recap form in the window at
    /// once, the kept switch the run started with included, and a status taken meanwhile does
    /// not undo it; only core's SwitchOn (the server's yes) does.
    #[test]
    fn a_switch_off_ends_the_recap_form_in_this_run_at_once() {
        let probe = JournalProbe::new(1);
        let (account, life) = (probe.scope.owner().unwrap(), probe.scope.life);
        change_scope(Some(probe.scope), Stopped::Stopped, true);
        assert!(recording_recap(), "the kept switch: the last known state");
        let _ = handle_recap(RecapJournalDo::SwitchOff { account, life }, |_| {});
        assert!(!recording_recap(), "off at the answer");
        assert!(ActionTime::now().is_none(), "nothing more in the recap form, likes included");
        probe.confirm(true);
        assert!(!recording_recap(), "a status taken meanwhile does not undo the off");
        let _ = handle_recap(RecapJournalDo::SwitchOn { account, life }, |_| {});
        assert!(recording_recap(), "the server's yes");
        let _ = handle_recap(RecapJournalDo::SwitchOff { account, life }, |_| {});
        assert!(!recording_recap());
        change_scope(None, Stopped::Stopped, false);
    }

    #[test]
    fn overlapping_searches_keep_their_own_result_counts_and_owner() {
        let root = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-search-w8")));
        install(root.clone());
        let scope = Scope { account: Account { backend: [4; 16], number: 3 }, life: 7 };
        publish(Some(scope));
        begin_search("fictional first", false);
        let first = search_ticket("fictional first");
        begin_search("fictional second", true);
        let second = search_ticket("fictional second");
        search_results(second, 9, Some(2));
        search_results(first, 3, None);
        finish();

        let directory = writer::JournalDirectory::new(&root, scope.account);
        let mut found = Vec::new();
        for number in directory.numbers().unwrap() {
            let file = directory.read(number).unwrap().1.unwrap();
            assert_eq!(file.life, scope.life);
            for row in file.events {
                if let Kind::Search { words, found: count, where_ } = row.record().kind() {
                    found.push((words.clone(), *count, *where_));
                }
            }
        }
        let _ = std::fs::remove_dir_all(root);
        assert_eq!(found, [
            ("fictional second".into(), 9, events::SearchedIn::Library),
            ("fictional second".into(), 2, events::SearchedIn::Requests),
            ("fictional first".into(), 3, events::SearchedIn::Library),
        ]);
    }

    #[test]
    fn a_press_keeps_its_row_ids_when_the_same_facts_are_offered_again() {
        let probe = JournalProbe::active();
        let observed = ActionTime::now().unwrap();
        let songs: Vec<String> = (0..26).map(|number| format!("song-{number}")).collect();
        let add = || observed.playlist_songs(recap::SongsChange::Added, "fictional-playlist", None, songs.iter().map(String::as_str));
        add();
        add();
        let actions: Vec<_> = probe.receive.try_iter().filter_map(|message| match message {
            Message::Action(_, action) => Some(action.parts),
            _ => None,
        }).collect();
        assert_eq!(actions.len(), 2);
        assert_eq!(actions[0], actions[1]);
        assert_eq!(actions[0].len(), 2);
        assert_ne!(actions[0][0].0, actions[0][1].0);
        assert_eq!(actions[0][0].1["action_id"], actions[0][1].1["action_id"]);
    }

    /// The same press and inputs as the core's fixed vectors in
    /// `core/src/nexus/events/recap/action.rs`; the phone asserts them too.
    #[test]
    fn action_rows_match_the_shared_fixed_vectors() {
        let probe = JournalProbe::active();
        let press = EventId::from_hex("00112233445566778899aabbccddeeff").unwrap();
        let time = ActionTime { id: press, scope: probe.scope, at: 1_700_000_000_000, local: Default::default() };
        time.playlist(recap::PlaylistChange::Created, "pl-1", Some("Road  Trip\u{7}"), None);
        time.playlist(recap::PlaylistChange::Renamed, "pl-1", Some("New"), Some("Old"));
        time.playlist(recap::PlaylistChange::Deleted, "pl-1", None, None);
        time.download(true, "song-1");
        time.download(false, "song-1");
        time.offline_switched(true);
        time.offline_switched(false);
        let songs: Vec<String> = (0..30).map(|n| format!("song-{n}")).collect();
        time.playlist_songs(recap::SongsChange::Added, "pl-1", Some("Mix"), songs.iter().map(String::as_str));
        let long = "x".repeat(nexus_core::ids::LONGEST + 1);
        time.playlist_songs(recap::SongsChange::Removed, "pl-1", None, ["a", "", "b\nc", &long, "a"]);
        StarAction { time: time.clone(), state: Arc::default() }.record("id", "song-1", true, false);
        StarAction { time: time.clone(), state: Arc::default() }.record("albumId", "al-1", false, true);
        StarAction { time: time.clone(), state: Arc::default() }.record("artistId", "ar-1", true, false);
        let rows: Vec<(String, String)> = probe.receive.try_iter().filter_map(|message| match message {
            Message::Action(_, action) => Some(action.parts),
            _ => None,
        }).chain(probe.likes.lock().unwrap().drain(..).map(|(_, action)| action.parts))
            .flatten().map(|(id, event)| (id.to_hex(), event.to_string())).collect();
        let expected = [
            ("f00b1647157616849ec529d3c752cb49", r#"{"kind":"playlist_created","playlist_id":"pl-1","playlist_name":"Road Trip"}"#),
            ("ecc1aa8b564b74f50a0eff0748a4764e", r#"{"kind":"playlist_renamed","playlist_id":"pl-1","playlist_name":"New","previous_name":"Old"}"#),
            ("e9f0d91c352bbb47c076d8ae7571f965", r#"{"kind":"playlist_deleted","playlist_id":"pl-1"}"#),
            ("1d1e7701e50bae1e441353cc26c77713", r#"{"kind":"download_added","song_id":"song-1"}"#),
            ("27fa8dde9d0e33fadce007b06463bce5", r#"{"kind":"download_removed","song_id":"song-1"}"#),
            ("243f835459d64fe65a33515b0a5c6177", r#"{"kind":"offline_switched","offline_mode":true}"#),
            ("4eb276b53ec3a776ec0d870eec0e5663", r#"{"kind":"offline_switched","offline_mode":false}"#),
            ("624973c9098646528ee2bc9dba76616b", r#"{"action_id":"5d2868045d32cd3cf73d4f35642ccdb9","kind":"playlist_songs_added","part":1,"part_count":2,"playlist_id":"pl-1","playlist_name":"Mix","song_ids":["song-0","song-1","song-2","song-3","song-4","song-5","song-6","song-7","song-8","song-9","song-10","song-11","song-12","song-13","song-14","song-15","song-16","song-17","song-18","song-19","song-20","song-21","song-22","song-23"]}"#),
            ("2d2cd393d93b19d626904ecba2aadc40", r#"{"action_id":"5d2868045d32cd3cf73d4f35642ccdb9","kind":"playlist_songs_added","part":2,"part_count":2,"playlist_id":"pl-1","playlist_name":"Mix","song_ids":["song-24","song-25","song-26","song-27","song-28","song-29"]}"#),
            ("75d678dc5214e73a6a06c216b2369b03", r#"{"action_id":"d24a5b6ccc6e0213ff3bf997c90c4af6","kind":"playlist_songs_removed","part":1,"part_count":1,"playlist_id":"pl-1","song_ids":["a","a"]}"#),
            ("00112233445566778899aabbccddeeff", r#"{"kind":"like","target_id":"song-1","target_kind":"song"}"#),
            ("00112233445566778899aabbccddeeff", r#"{"kind":"unlike","target_id":"al-1","target_kind":"album"}"#),
        ];
        let expected: Vec<(String, String)> = expected.iter().map(|(id, event)| ((*id).to_owned(), (*event).to_owned())).collect();
        assert_eq!(rows, expected);
    }

    #[test]
    fn a_read_for_an_inactive_account_is_answered_empty() {
        let (send, receive) = mpsc::channel();
        let account = JournalAccount {
            backend_id: BackendId::from_bytes([5; 16]),
            account: AccountId::new(7).unwrap(),
        };
        assert!(handle_client(JournalDo::ReadEvents {
            read: 17, account, life: 2, from_sequence: 1, max_events: 5, max_bytes: 4096,
        }, move |event| send.send(event).unwrap()).is_ok());
        let Happened::EventsRead { read, account: owner, life, events } = receive.try_recv().unwrap() else {
            panic!("expected EventsRead");
        };
        assert_eq!((read, owner, life), (17, account, 2));
        assert!(events.is_empty());
    }
}
