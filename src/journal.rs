//! Takes listening observations on the window thread. The journal worker owns the disk.

use std::cell::{Cell, RefCell};
use std::collections::{VecDeque, hash_map::DefaultHasher};
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use nexus_core::nexus::{
    account::AccountId,
    client::{Happened, JournalAccount, JournalDo, RecapInput, RecapJournalDo, RecapStatus, RecordingScope, Saved}, events::{self, DeviceKind, EventId, Kind, LossCounts}, proto::BackendId,
};
use nexus_core::nexus::events::continuation::RestoredPlay;
use serde::{Deserialize, Serialize};

pub(crate) type SearchTicket = EventId;

pub(crate) use events::{Began, Fault, FaultPlace, PlayedFrom, Sound, Stopped};

mod reader;
mod writer;

const QUEUE_LENGTH: usize = 256;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
struct Account {
    backend: [u8; 16],
    number: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Scope {
    account: Account,
    life: u64,
}

struct Observation {
    id: EventId,
    at: u64,
    kind: Observed,
    recap: Option<RecapObservation>,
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
    Actions(Vec<serde_json::Value>),
}

struct RestorePlace {
    song_id: String,
    position_ms: u32,
    duration_ms: u32,
}

enum Message {
    Event(Scope, Observation),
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

struct Service {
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
    let reader_root = root.clone();
    if std::thread::Builder::new().name("listening-reader".into()).spawn(move || {
        while let Ok(read) = reads.recv() {
            read.run(&reader_root);
        }
    }).is_err() {
        return;
    }
    if std::thread::Builder::new().name("listening-journal".into()).spawn(move || {
        writer::run(root, receive, updates, writer_waiting, &COUNTERS);
        let _ = done.send(());
    }).is_ok() {
        let _ = SERVICE.set(Service { send, finished: Mutex::new(finished), read, update, waiting });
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
    if let Some(service) = SERVICE.get() {
        service.change(reader::ChangeRequest {
            update: reader::Update::ScopeChanged(scope), finished: None,
        });
    }
    if scope.is_some() && !OPENED.replace(true) {
        note(|| {
            let version = nexus_core::nexus::proto::Version {
                major: env!("CARGO_PKG_VERSION_MAJOR").parse().ok()?,
                minor: env!("CARGO_PKG_VERSION_MINOR").parse().ok()?,
                patch: env!("CARGO_PKG_VERSION_PATCH").parse().ok()?,
            };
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
    if let Some(service) = SERVICE.get() {
        service.change(ChangeRequest { update, finished: Some(finished) });
    }
    Ok(Some(receipt))
}

pub(crate) fn handle_recap(command: RecapJournalDo, happened: impl FnOnce(Happened) + Send + 'static) -> Option<Receiver<()>> {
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
    };
    let (finished, receipt) = mpsc::channel();
    if let Some(service) = SERVICE.get() {
        service.change(ChangeRequest { update, finished: Some(finished) });
    }
    Some(receipt)
}

/// The writer's summaries are immutable. A previous account cannot start a round.
pub(crate) fn take_waiting() -> Option<Happened> {
    let scope = SCOPE.get()?;
    let mut waiting = SERVICE.get()?.waiting.try_lock().ok()?;
    while let Some(waiting) = waiting.pop_front() {
        if waiting.scope != scope { continue; }
        let (account, life, pending, from_sequence) = (scope.owner()?, scope.life, waiting.pending, waiting.from);
        if waiting.recap {
            RECAP_SWITCHED.set(Some(scope));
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
    RECAP_CONFIRMED.get() == Some(scope) || RECAP_SWITCHED.get() == Some(scope)
}

pub(crate) fn finish() {
    if COUNTERS.closing.load(Ordering::Acquire) { return; }
    change_scope(None, Stopped::Unknown, false);
    if let Some(service) = SERVICE.get() {
        COUNTERS.closing.store(true, Ordering::Release);
        let _ = service.send.try_send(Message::Wake);
        if let Ok(finished) = service.finished.lock() {
            let _ = finished.recv_timeout(Duration::from_secs(5));
        }
    }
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
    let Some(service) = SERVICE.get() else {
        COUNTERS.drop_event();
        return false;
    };
    try_observe(&service.send, &COUNTERS, scope, observation)
}

fn try_observe(
    line: &SyncSender<Message>, counters: &Counters, scope: Scope, observation: Observation,
) -> bool {
    match line.try_send(Message::Event(scope, observation)) {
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
    let recap = recording_recap().then(|| RecapObservation {
        local: local_time(at), start: start.map(Box::new),
    });
    enqueue(scope, Observation { id, at, kind, recap })
}

#[cfg(windows)]
fn local_time(_: u64) -> events::recap::LocalTime {
    use windows_sys::Win32::System::Time::{DYNAMIC_TIME_ZONE_INFORMATION, GetDynamicTimeZoneInformation};
    let mut zone = DYNAMIC_TIME_ZONE_INFORMATION::default();
    let status = unsafe { GetDynamicTimeZoneInformation(&mut zone) };
    if status == u32::MAX { return events::recap::LocalTime::default(); }
    let bias = match status {
        1 => zone.StandardBias,
        2 => zone.DaylightBias,
        _ => 0,
    };
    let offset_min = zone.Bias.checked_add(bias).and_then(i32::checked_neg)
        .and_then(|offset| i16::try_from(offset).ok()).filter(|offset| (-840..=840).contains(offset));
    let name: &[u16] = if zone.TimeZoneKeyName[0] != 0 { &zone.TimeZoneKeyName } else { &zone.StandardName };
    let end = name.iter().position(|unit| *unit == 0).unwrap_or(name.len());
    let zone = String::from_utf16(&name[..end]).ok()
        .filter(|name| !name.is_empty()).map(|name| format!("Windows: {name}"));
    events::recap::LocalTime { offset_min, zone }
}

#[cfg(not(windows))]
fn local_time(at: u64) -> events::recap::LocalTime {
    use chrono::TimeZone;
    let offset_min = chrono::Local.timestamp_millis_opt(at as i64).single()
        .and_then(|time| i16::try_from(time.offset().local_minus_utc() / 60).ok());
    events::recap::LocalTime { offset_min, zone: None }
}

pub(crate) struct ActionTime {
    scope: Scope,
    at: u64,
    local: events::recap::LocalTime,
}

impl ActionTime {
    pub(crate) fn now() -> Option<Self> {
        let scope = SCOPE.get().filter(|_| recording_recap())?;
        let at = now_ms();
        Some(Self { scope, at, local: local_time(at) })
    }

    pub(crate) fn star(&self, kind: &str, id: &str, starred: bool) {
        let target_kind = match kind { "id" => "song", "albumId" => "album", _ => return };
        self.record(serde_json::json!({
            "kind": if starred { "like" } else { "unlike" }, "target_kind": target_kind, "target_id": id,
        }));
    }

    pub(crate) fn playlist(&self, kind: &str, id: &str, name: Option<&str>, previous: Option<&str>) {
        let mut action = serde_json::json!({ "kind": kind, "playlist_id": id });
        if let Some(name) = name.and_then(action_label) { action["playlist_name"] = name.into(); }
        if let Some(previous) = previous.and_then(action_label) { action["previous_name"] = previous.into(); }
        self.record(action);
    }

    pub(crate) fn playlist_songs<'a>(&self, kind: &str, id: &str, name: Option<&str>, songs: impl IntoIterator<Item = &'a str>) {
        let Some(action_id) = new_id() else { COUNTERS.drop_event(); return; };
        let mut chunks = Vec::new();
        let mut chunk = Vec::new();
        let mut bytes = 0;
        for song in songs {
            if song.is_empty() || song.len() > 200 || song.chars().any(char::is_control) { continue; }
            let size = song.len() + song.bytes().filter(|b| matches!(b, b'"' | b'\\')).count() + 3;
            if chunk.len() == 24 || bytes + size > 6400 {
                chunks.push(std::mem::take(&mut chunk));
                bytes = 0;
            }
            chunk.push(song);
            bytes += size;
        }
        if !chunk.is_empty() { chunks.push(chunk); }
        let part_count = chunks.len();
        let action_id = action_id.to_hex();
        let name = name.and_then(action_label);
        let actions = chunks.into_iter().enumerate().map(|(index, songs)| {
            let mut action = serde_json::json!({
                "kind": kind, "playlist_id": id, "song_ids": songs,
                "action_id": action_id, "part": index + 1, "part_count": part_count,
            });
            if let Some(name) = &name { action["playlist_name"] = name.as_str().into(); }
            action
        }).collect();
        self.record_actions(actions);
    }

    pub(crate) fn record(&self, action: serde_json::Value) {
        self.record_actions(vec![action]);
    }

    fn record_actions(&self, actions: Vec<serde_json::Value>) {
        if actions.is_empty() { return; }
        let Some(id) = new_id() else { COUNTERS.drop_event(); return; };
        enqueue(self.scope, Observation {
            id, at: self.at, kind: Observed::Actions(actions),
            recap: Some(RecapObservation {
                local: events::recap::LocalTime { offset_min: self.local.offset_min, zone: self.local.zone.clone() },
                start: None,
            }),
        });
    }
}


fn action_label(label: &str) -> Option<String> {
    let label = events::clean_display_text(label);
    let end = label.char_indices().take_while(|(at, _)| *at < 200)
        .last().map_or(0, |(at, ch)| if at + ch.len_utf8() <= 200 { at + ch.len_utf8() } else { at });
    (end != 0).then(|| label[..end].to_owned())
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
    let recap = recording_recap().then(|| RecapObservation { local: local_time(at), start: None });
    let search = Search { key, words, id, at, requests: requests_id, recap };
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
    enqueue(scope, Observation { id: search.id, at: search.at, kind: Observed::Event(Kind::Search {
        words: search.words,
        found, where_: events::SearchedIn::Library,
    }), recap: search.recap.clone() });
    if let Some((id, words)) = outside {
        enqueue(scope, Observation { id, at: search.at, kind: Observed::Event(Kind::Search {
            words, found: requests.unwrap_or(0).try_into().unwrap_or(u32::MAX),
            where_: events::SearchedIn::Requests,
        }), recap: search.recap });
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
    // Do not clone an arbitrarily large music ID into the hand-off. Core validates
    // exact IDs and prepares the display strings once it builds the record.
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
    let Some(id) = journal_id(id) else { return PlayedFrom::Queue };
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
    let (Some(scope), Some(service)) = (SCOPE.get(), SERVICE.get()) else { return; };
    let active = PLAY.with_borrow(|play| play.active.as_ref()
        .map(|active| (active.start, active.position_ms, active.heard_ms)));
    if recording_recap() {
        let _ = service.send.try_send(Message::RecapCheckpoint(scope, active));
    } else if let Some((id, position, _)) = active {
        let _ = service.send.try_send(Message::Checkpoint(scope, id, position));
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
mod tests {
    use super::*;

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
