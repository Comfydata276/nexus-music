//! Signing in to the Nexus server, and everything this app keeps of it (design 8, 9.4, 6.3,
//! 11; slices W7 and W7b): **this app's side of the shared library's client**
//! (`nexus_core::nexus::client`), which decides all of it. This file drives it by the same
//! four calls, in the same order, as the phone does (design 5.5): `start` with what was kept;
//! `happened` whenever something does; then **do** each thing it gives back, in the order
//! given; and `stop` at the app's end. Nothing here decides.
//!
//! **How it is driven** (the review of W7, MUST 2 to 4):
//!
//! - **The machine is one value behind one lock** ([`MACHINE`]), never held across anything
//!   that waits. Anything may tell it something ([`tell`]): the window, an ask's thread, the
//!   journal's reader.
//! - **What it gives back is done by one worker, in order** ([`worker`]): each list exactly
//!   as given, one list after another. What is kept and forgotten (Credential Manager, the
//!   folder decision) is done there, off the window's thread. What needs the window (the
//!   player, the screens, the journal and Diagnostics, which live on the window's thread)
//!   is run there and **waited for** before the next thing in the list. Schedule writes are
//!   queued directly on the Diagnostics worker.
//! - **A keep or a forget that is not durable stops what follows it, and this run is not
//!   signed in** (W7c item 2, the lead's simple rule). Nothing later in that list is done;
//!   the machine is stopped, and stays stopped until the app ends: nothing authenticated is
//!   sent, the journal and Diagnostics stop publishing for the account at once, the player
//!   sends nothing more with its music login (what is downloaded still plays), and the person
//!   is told plainly ([`NOT_KEPT_WORDS`]). Nothing tries again by itself; the next start reads
//!   what the store really holds.
//! - **`start` comes first, and the player is fed only by `Hand`.** Nothing reads a music
//!   login for the player anywhere else; a cold start is the machine's start, done the moment
//!   the window exists. Until its first screen the window shows neither the sign-in form nor
//!   the player (`App.nexus-starting`).
//! - **`waits_for` at the send itself.** An ask's own process is granted its send by the
//!   machine **immediately before its request's first byte goes**, after it has connected
//!   (`call::send`); refused, it sends nothing. Offline reaches the machine at the switch,
//!   before anything else is done (W6's `diagnostics::offline_changed`, attached here).
//!   Quitting stops the machine before anything else.
//!
//! What is this app's own: the transport (`call`), where secrets are kept (`vault`), the
//! person's folder (`config::person_folder`) and the window.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Condvar, LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use nexus_core::nexus::client::words;
use nexus_core::nexus::account::{self, AccountId, DeviceKind, DeviceSecret, MusicLogin, Session, SessionId, SignOutNote, SignOutSecret};
use nexus_core::nexus::client::{
    self as core, AnswerBody, App, Ask, Client, DeviceKey, Do, Failure, Forget, Given, Hand, Happened, HeldInput, HeldStatus, JournalAccount, JournalDo, Keep, Kept, LineEffect,
    LineEvent, LineId, LinePermit, LineSend, LineUpdate, ListState, Look, Method, Note, NoticeSeen, PasswordState, Press, Random, RecapChoiceView, RecapInput, RecapJournalDo, RecapPress, RecapRow, RecapStatus, Saved, Screen, Shown, SignInState, Typed,
};
use nexus_core::nexus::proto;
use nexus_core::origin::{Address, HandoverSource};
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use zeroize::Zeroizing;

use super::{call, live, note, vault};
use crate::config::{self, SignedIn};
use crate::ui;

mod app_calls;
pub(crate) use app_calls::{asks_more, lyrics_enabled, lookup_lyrics, recommended_offered, revoke_stats, sound_address, sounds_offered};
use nexus_core::nexus::events::{december::RecordingState, read_queue::Access};
use crate::listening::reads::Live;
#[cfg(test)]
pub(crate) use app_calls::post_stats;
pub(super) mod held;
mod boundaries;

/// Where this device's own secret is kept.
const DEVICE: &str = "nexus-device";
/// What signing in left.
const SIGNED_IN: &str = "nexus-sign-in";
/// Where the sign-outs not yet taken are kept: one slot each, a stable name for each, one
/// more than the core keeps (it keeps the new one before it drops the oldest).
const NOTE_SLOTS: usize = core::NOTES_MAX + 1;
/// What the person is told when a keep or a forget did not hold (W7c item 2).
pub const NOT_KEPT_WORDS: &str = "Couldn't save your sign-in on this PC. Sign in again.";
/// The first asks of a start go this long after it, so that nothing asked is on the way to
/// the first page (as the component's look was).
const START_AFTER: Duration = Duration::from_secs(5);
/// How long the worker waits for the window to do one thing before it looks again whether
/// the app is ending.
const WINDOW_WAIT: Duration = Duration::from_millis(500);

fn note_slot(slot: usize) -> String {
    format!("nexus-note-{slot}")
}

// ---- the machine -------------------------------------------------------------------------------

struct Machine {
    client: Client,
    /// Moved by every start and stop of the machine: a list of things to do from before is
    /// not done.
    epoch: u64,
    started: bool,
    /// Who this app is, as last told by the window.
    app: Option<App>,
    /// Each ask in flight, by number: where it was sent (what an answer handed over was
    /// handed by).
    asks: HashMap<u64, String>,
    /// When this machine's start was: its first asks wait [`START_AFTER`] from it.
    started_at: Option<Instant>,
    /// How many steps have given a list: each list's number ([`Batch::made`]).
    made: u64,
    line: Option<live::Driver>,
    hold_wake_until: Option<u64>,
    boundaries: boundaries::Sample,
    /// The app session as the last list carried it: a step that changes only it (core's
    /// "checking", turning by time on a line tick) still gives a list, so it is published (C34).
    session: Option<core::AppSession>,
    recap: Option<RecapStatus>,
    /// A2: core's view at a server that takes choices, as the last list carried it.
    recap_choice: Option<RecapChoiceView>,
    // Even if recording is back on by the next grant, the old visit ended at Off.
    december_epoch: u64,
    held: Option<HeldStatus>,
}

static MACHINE: LazyLock<Mutex<Machine>> =
    LazyLock::new(|| Mutex::new(Machine { client: Client::default(), epoch: 0, started: false, app: None, asks: HashMap::new(), started_at: None, made: 0, line: None, hold_wake_until: None, boundaries: boundaries::Sample::default(), session: None, recap: None, recap_choice: None, december_epoch: 0, held: None }));

static LINE_WAKE: Condvar = Condvar::new();

impl Machine {
    fn drive_line(&mut self, update: LineUpdate, at_ms: u64, given: &Given) -> LineUpdate {
        let Some(line) = &mut self.line else { return update };
        let before = line.wake();
        let update = line.reduce(&mut self.client, update, at_ms, given);
        if line.wake() != before {
            LINE_WAKE.notify_one();
        }
        update
    }
}

/// How many times the line's clock found its wake still due after a step and held back (a
/// fault in core's next time, C37): shown in Diagnostics' linking part when not zero.
pub(super) static LINE_CLOCK_HELD_BACK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn line_clock() {
    let mut machine = machine();
    while !NOT_KEPT.load(Ordering::SeqCst) && !QUITTING.load(Ordering::SeqCst) {
        let now = live::now_ms();
        if let Some(at) = drive_due(&mut machine, now) {
            let wait = Duration::from_millis(at.saturating_sub(now).min(1_000));
            machine = LINE_WAKE.wait_timeout(machine, wait).unwrap_or_else(|poisoned| poisoned.into_inner()).0;
        } else {
            machine = LINE_WAKE.wait(machine).unwrap_or_else(|poisoned| poisoned.into_inner());
        }
    }
}

/// Both deadline consumers share the same absolute retry time.
fn drive_due(machine: &mut Machine, now: u64) -> Option<u64> {
    sample_boundaries(machine, now);
    let next = machine.client.next_line_ms();
    if next.is_none_or(|at| at > now) {
        machine.hold_wake_until = None;
        return next;
    }
    if let Some(retry) = machine.hold_wake_until.filter(|retry| now < *retry) {
        return Some(retry);
    }
    account_step(machine, Happened::Wake, now, Cause::Other);
    let next = machine.client.next_line_ms();
    if next.is_some_and(|at| at <= now) {
        if machine.hold_wake_until.is_none() {
            LINE_CLOCK_HELD_BACK.fetch_add(1, Ordering::Relaxed);
            super::trace(format_args!("linking: core left the wake due; retrying no sooner than 250 ms"));
        }
        let retry = now.saturating_add(250);
        machine.hold_wake_until = Some(retry);
        Some(retry)
    } else {
        machine.hold_wake_until = None;
        next
    }
}

pub(super) fn line_deadline() -> Option<u64> {
    let mut machine = machine();
    drive_due(&mut machine, live::now_ms())
}

fn account_step(machine: &mut Machine, event: Happened, at: u64, cause: Cause) {
    let given = given();
    let update = machine.client.happened_with_line(event, at, &given);
    let update = machine.drive_line(update, at, &given);
    queue_batch(machine, update, cause);
}

fn sample_boundaries(machine: &mut Machine, at: u64) {
    let simulated = super::test_var("NEXUS_TEST_TRANSPORT_CHANGED")
        .is_some_and(|path| std::fs::remove_file(path).is_ok());
    if machine.started && (machine.boundaries.changed() || simulated) {
        account_step(machine, Happened::TransportChanged, at, Cause::Other);
    }
}

pub(super) fn line_event(event: LineEvent) {
    let mut machine = machine();
    if machine.started && machine.line.is_some() && line_io_allowed() {
        line_step(&mut machine, event, live::now_ms());
    }
}

pub(super) fn line_upgraded(line: LineId, clock: Option<super::clock::Observation>, backend: Option<proto::BackendId>) {
    let mut machine = machine();
    if machine.started && line_io_allowed() && machine.line.as_mut().is_some_and(|driver| driver.upgraded(line, clock)) {
        let now = live::now_ms();
        let event = backend.map_or(LineEvent::Upgraded { line }, |backend| LineEvent::IdentifiedUpgrade { line, backend });
        line_step(&mut machine, event, now);
    }
}

#[allow(dead_code)] // The shared queue can use the checked live sample as well as HTTP.
pub(super) fn line_clock_sample(scope: core::AppScope) -> Option<super::clock::Observation> {
    let machine = machine();
    let driver = machine.line.as_ref()?;
    let (line, observation) = driver.clock_sample(scope)?;
    machine.client.line_is_live(line, live::now_ms()).then_some(observation)
}

pub(super) fn sharing_line_place(scope: core::AppScope) -> Option<nexus_core::nexus::line::PlaceId> {
    machine().client.line_place(scope, live::now_ms())
}

// At grant the live machine can be ahead of the published window context.
// Never re-enter MACHINE through calls::current while holding it.
fn read_access(machine: &Machine) -> Option<Live> {
    let client = &machine.client;
    if QUITTING.load(Ordering::SeqCst) || NOT_KEPT.load(Ordering::SeqCst) { return None; }
    let mut session = client.app_session()?;
    if !app_calls::published(session) { return None; }
    session.offline |= OFFLINE.load(Ordering::SeqCst);
    let access = Access {
        session, held: client.held_status().is_some(),
        overview: client.stats_overview_supported(), lookback: client.stats_lookback_supported(),
    };
    Some(Live { access, recording: client.december_recording(), december_epoch: machine.december_epoch,
        december: crate::listening::reads::december_policy() })
}

pub(crate) fn with_stats_access<T>(check: impl FnOnce(Option<Live>) -> T) -> T {
    let machine = machine();
    check(read_access(&machine))
}

pub(super) fn sharing_supported(scope: core::AppScope) -> bool {
    let machine = machine();
    machine.client.app_session().is_some_and(|now| now.scope == scope)
        && machine.client.line_supported()
}

// A preference change while Offline still belongs to core. Its result cannot send.
pub(super) fn line_configuration(event: LineEvent) {
    let mut machine = machine();
    if machine.started && machine.line.is_some() && !QUITTING.load(Ordering::SeqCst) {
        line_step(&mut machine, event, live::now_ms());
    }
}

pub(super) fn set_sharing(scope: core::AppScope, sharing: bool) {
    let mut machine = machine();
    if machine.started && !QUITTING.load(Ordering::SeqCst)
        && let Some(event) = machine.line.as_mut().and_then(|driver| driver.sharing(scope, sharing))
    {
        line_step(&mut machine, event, live::now_ms());
    }
}

fn line_step(machine: &mut Machine, event: LineEvent, at_ms: u64) {
    sample_boundaries(machine, at_ms);
    let given = given();
    let update = machine.client.line_happened(event, at_ms, &given);
    let update = machine.drive_line(update, at_ms, &given);
    queue_batch(machine, update, Cause::Other);
}

pub(super) fn line_io_allowed() -> bool {
    !OFFLINE.load(Ordering::SeqCst) && !QUITTING.load(Ordering::SeqCst) && !NOT_KEPT.load(Ordering::SeqCst)
}

/// The same for the Jam this person joins, which has nothing to do with the account: whether its
/// session could be kept does not matter there.
#[cfg_attr(test, allow(dead_code))]
pub(super) fn jam_io_allowed() -> bool {
    !OFFLINE.load(Ordering::SeqCst) && !QUITTING.load(Ordering::SeqCst)
}

pub(super) fn link_line_is_live(line: LineId) -> bool {
    line_io_allowed() && machine().client.line_is_live(line, live::now_ms())
}

pub(super) fn link_account() -> Option<(core::AppScope, Option<bool>)> {
    let machine = machine();
    let session = machine.client.app_session()?;
    Some((session.scope, session.verified.then(|| machine.client.line_supported())))
}

/// The account's name, never its email address.
pub(super) fn account_name() -> Option<String> {
    machine().client.account_name().map(str::to_owned)
}

/// The server of the account signed in here offers Jams, and this app can host them.
pub(super) fn jams_offered() -> bool {
    machine().client.offers_jams()
}

/// What Connect shows, as core says (W28).
/// C37 R5: the line's last refusal that will not change by itself, for the record.
pub(super) fn line_refusal() -> Option<core::LineRefusal> {
    machine().client.line_refusal()
}

pub(super) fn connect_shows(offline_here: bool) -> core::ConnectShows {
    machine().client.connect_shows(offline_here)
}

/// Core keeps the panel visible during a short loss and sends Show again when that ends.
pub(crate) fn hold_connect_rows(generation: u64) -> bool {
    let machine = machine();
    machine.line.as_ref().is_some_and(|line| line.connecting)
        && machine.client.app_session().is_some_and(|session| session.scope.generation == generation)
        && machine.client.connect_shows(false) == core::ConnectShows::Linking
}

pub(super) fn link_has_peer(peer: nexus_core::link::device::LivePeer, now_ms: u64) -> bool {
    if !line_io_allowed() {
        return false;
    }
    machine().client.line_has_peer(peer.line, peer.place, peer.device, now_ms)
}

/// One-host mode: the link's state now, for core to report (C21 paces the writes).
pub(super) fn host_report(report: nexus_core::nexus::client::LineReport) {
    let mut machine = machine();
    // Kept by the driver even before a start, for the next configuration.
    let event = machine.line.as_mut().and_then(|driver| driver.report(report));
    if machine.started && !QUITTING.load(Ordering::SeqCst) && let Some(event) = event {
        line_step(&mut machine, event, live::now_ms());
    }
}

/// Whether this run's live line is open or opening (for the bounded wait after `leaving`).
pub(super) fn line_open() -> bool {
    let machine = machine();
    machine.started && line_io_allowed() && machine.line.as_ref().is_some_and(live::Driver::has_line)
}

/// Whether this run's live line has had Ready and is live now: `leaving` can be said on it.
pub(super) fn line_live() -> bool {
    let machine = machine();
    machine.started && line_io_allowed() && machine.line.as_ref().and_then(live::Driver::worker_line)
        .is_some_and(|line| machine.client.line_is_live(line, live::now_ms()))
}

/// The stopping rule's record, read under the account lock at the player's turn.
pub(super) fn link_claim_for_stop(
    line: LineId,
    act: nexus_core::nexus::line::Act,
    hold: nexus_core::link::host::ClaimHold,
) -> Option<u64> {
    machine().client.line_claim_for_stop(line, act, hold)
}

pub(super) fn line_grant(permit: LinePermit) -> Option<LineSend> {
    with_line_grant(permit, |grant| grant).flatten()
}

pub(super) fn with_line_grant<T>(permit: LinePermit, use_grant: impl FnOnce(Option<LineSend>) -> T) -> Option<T> {
    let mut machine = machine();
    if !machine.started || !line_io_allowed() {
        return None;
    }
    let now = live::now_ms();
    sample_boundaries(&mut machine, now);
    let grant = machine.client.waits_for_line(permit, now);
    for effect in machine.client.take_line_deliveries() {
        if crate::link::enabled() {
            crate::link::ingress(effect);
        }
    }
    Some(use_grant(grant))
}

fn machine() -> MutexGuard<'static, Machine> {
    MACHINE.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn epoch_now() -> u64 {
    machine().epoch
}

/// Offline mode as the person last set it: read at each start of the machine.
static OFFLINE: AtomicBool = AtomicBool::new(false);
/// The app is ending: nothing more is done, sent, or waited for.
static QUITTING: AtomicBool = AtomicBool::new(false);
/// A keep or a forget did not hold this run: the machine is stopped until the app ends.
static NOT_KEPT: AtomicBool = AtomicBool::new(false);
/// Whether core's music notice was on at the last thing shown (C80).
static MUSIC_NOTICE_ON: AtomicBool = AtomicBool::new(false);

/// C80: core's music notice is told when it comes on, or when its words change while on. Core
/// may show "no newer one" in Settings at once and raise the notice only after its own check.
fn music_notice_due(was_on: bool, on: bool, words_changed: bool) -> bool {
    on && (!was_on || words_changed)
}
/// C89: the check the chip's Try again began, by the login it was begun for (its number and
/// generation), until its answer is said. Offline mode and a sign-out let go of it.
struct ChipCheck { pressing: bool, asked: Option<(u64, u64)> }
static CHIP_CHECK: Mutex<ChipCheck> = Mutex::new(ChipCheck { pressing: false, asked: None });

impl ChipCheck {
    /// Core's step (`left`: Offline mode or a sign-out). A press that began no check changes nothing.
    fn step(&mut self, pressed: bool, left: bool, things: &[Do]) {
        if left { self.asked = None; }
        for thing in things {
            if let Do::CheckMusic { count, generation } = thing && pressed && self.pressing { self.asked = Some((*count, *generation)); }
        }
    }

    /// What is said of the answer to `login`'s check, `held` while the player holds that login:
    /// nothing of one that was not asked for here, nor once accepted (the app is back online).
    fn answered(&mut self, login: (u64, u64), outcome: core::MusicCheckOutcome, held: bool) -> Option<&'static str> {
        self.asked.take_if(|asked| *asked == login)?;
        (held && outcome != core::MusicCheckOutcome::Accepted).then(|| crate::offline::chip(false, false, outcome == core::MusicCheckOutcome::Refused).still)
    }
}

fn chip_check() -> MutexGuard<'static, ChipCheck> {
    CHIP_CHECK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The chip's Try again: whether its check is out (begun now, or by a press before).
pub(crate) fn check_music_now() -> bool {
    chip_check().pressing = true;
    if !NOT_KEPT.load(Ordering::SeqCst) {
        tell(Happened::Pressed(Press::CheckMusicNow));
    }
    let mut chip = chip_check();
    chip.pressing = false;
    chip.asked.is_some_and(music_hand_is_current)
}
/// C80b: the notice was told while the window was not shown, and is still on: the window's
/// tick tells it once when the window is shown again (from the tray, or no longer minimised).
pub(crate) static MUSIC_NOTICE_OWED: AtomicBool = AtomicBool::new(false);
fn music_notice_owed(owed: bool, told_unseen: bool, on: bool) -> bool {
    on && (owed || told_unseen)
}
/// The music login the player holds: its number and the generation it was handed under.
/// A refusal carries back the pair of the login refused (`music_refused`), not this.
static HANDED: Mutex<Option<(u64, u64)>> = Mutex::new(None);
/// For the tests: each check's outcome as core was told it (C78).
#[cfg(test)]
static CHECKED: Mutex<Vec<(u64, u64, core::MusicCheckOutcome)>> = Mutex::new(Vec::new());
/// Counted for the tests: how many asks were refused at the send.
static REFUSED_AT_SEND: AtomicU64 = AtomicU64::new(0);

/// What a list of things to do came from.
#[derive(Clone)]
enum Cause {
    /// A start: what is handed over was kept, and was handed by `handed_at` then.
    Start,
    /// The answer to the ask sent there.
    Answer(String),
    Other,
}

struct Batch {
    epoch: u64,
    dos: Vec<Do>,
    line: Vec<LineEffect>,
    /// Core's recap effects, each switch with its number (A2-OFFHOLD, `journal::recap_decided`).
    recap: Vec<(RecapJournalDo, u64)>,
    recap_status: Option<RecapStatus>,
    /// A2: what to show at a server that takes choices (`None`: what was shown before A2).
    recap_choice: Option<RecapChoiceView>,
    /// H1: the question about a held history, and how it just ended.
    held: (Option<HeldStatus>, Option<&'static str>),
    /// QUIT-HOLD: whether what the recap row or the held question show changed in this step
    /// (`queue_batch`), or is shown for a start: only then does the list wait on the window.
    recap_changed: bool,
    held_changed: bool,
    cause: Cause,
    /// The step's number: the worker is given the lists in this order (read by its test).
    #[cfg_attr(not(test), allow(dead_code))]
    made: u64,
}

#[cfg(test)]
impl Batch {
    fn of(epoch: u64, dos: Vec<Do>, cause: Cause) -> Batch {
        Batch { epoch, dos, line: Vec::new(), recap: Vec::new(), recap_status: None, recap_choice: None, held: (None, None),
            recap_changed: false, held_changed: false, cause, made: 0 }
    }
}

enum Job {
    /// The app has started.
    Start,
    Batch(Batch),
}

static WORKER: Mutex<Option<Sender<Job>>> = Mutex::new(None);

fn send_job(job: Job) {
    if let Some(sender) = WORKER.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).as_ref() {
        let _ = sender.send(job);
    }
}

/// Tells the machine, from any thread, and has what it says done in order.
pub fn tell(event: Happened) {
    told(event);
}

/// Tells the machine, and says whether a started machine took it (L1: an app call no machine
/// took was never core's, and its own caller ends it).
fn tell_taken(event: Happened) -> bool {
    told(event).is_some()
}

/// The machine's step for `event`; `None` if no started machine took it, else whether the
/// machine still waited for the ask it answers. **Nothing here completes an app call** (L1):
/// an answer to an ask core has retired is dropped here, its call already settled by core.
fn told(event: Happened) -> Option<bool> {
    if QUITTING.load(Ordering::SeqCst) {
        return None;
    }
    let mut current = None;
    if let Happened::Offline(on) = event {
        OFFLINE.store(on, Ordering::SeqCst);
    }
    step_with_line(|machine| {
        if !machine.started {
            return None;
        }
        // Where an answer's ask was sent, taken under the same lock as the step it causes.
        let cause = match &event {
            Happened::Answered { ask, .. } => machine.asks.remove(ask).map_or(Cause::Other, Cause::Answer),
            Happened::Failed { ask, .. } | Happened::AskCancelled { ask } => {
                machine.asks.remove(ask);
                Cause::Other
            }
            _ => Cause::Other,
        };
        let given = given();
        let now = live::now_ms();
        sample_boundaries(machine, now);
        current = Some(match &event {
            Happened::Answered { ask, .. } | Happened::Failed { ask, .. } => machine.client.waits_for(*ask),
            _ => true,
        });
        let pressed = matches!(event, Happened::Pressed(Press::CheckMusicNow));
        let left = matches!(event, Happened::Offline(true) | Happened::Pressed(Press::SignOut));
        let update = machine.client.happened_with_line(event, now, &given);
        let update = machine.drive_line(update, now, &given);
        chip_check().step(pressed, left, &update.things);
        Some((update, cause))
    });
    current
}

/// One step of the machine, and **its list given to the worker under the same lock** (the
/// review's MUST 2, W7c item 1): the lists reach the worker in the order of the steps that
/// made them, so a `Forget` never overtakes an older `Keep` or `Hand`.
#[cfg(test)]
fn step(reduce: impl FnOnce(&mut Machine) -> Option<(Vec<Do>, Cause)>) {
    step_with_line(|machine| reduce(machine).map(|(things, cause)| (LineUpdate { things, ..Default::default() }, cause)));
}

fn step_with_line(reduce: impl FnOnce(&mut Machine) -> Option<(LineUpdate, Cause)>) {
    let mut machine = machine();
    if let Some((update, cause)) = reduce(&mut machine) {
        queue_batch(&mut machine, update, cause);
    }
}

/// Whether a step gives the worker a list: something to do, a hello answered (it can change
/// what is published), or the app session changed alone (C34: core's "checking" turning by
/// time on a line tick; the list's end publishes it).
fn gives_a_list(nothing_to_do: bool, answered_hello: bool, session_changed: bool) -> bool {
    !nothing_to_do || answered_hello || session_changed
}

fn queue_batch(machine: &mut Machine, update: LineUpdate, cause: Cause) {
    if update.next_ms.is_none_or(|at| at > live::now_ms()) {
        machine.hold_wake_until = None;
    }
    LINE_WAKE.notify_one();
    // Hello can change the published capability without producing an effect when Link is off.
    let answered_hello = matches!(&cause, Cause::Answer(url) if url.ends_with(proto::HELLO));
    let session = machine.client.app_session();
    let session_changed = session != machine.session;
    machine.session = session;
    // A2-OFFHOLD: core's off holds from here, under the lock of the step that decided it.
    let recap = crate::journal::recap_decided(machine.client.take_recap_journal());
    let recap_status = machine.client.recap_status();
    let recap_choice = machine.client.recap_choice();
    let recap_changed = recap_status != machine.recap || recap_choice != machine.recap_choice;
    machine.recap = recap_status.clone();
    machine.recap_choice = recap_choice.clone();
    let held = (machine.client.held_status(), machine.client.take_held_said());
    let held_changed = held.0 != machine.held || held.1.is_some();
    machine.held = held.0.clone();
    if (recap_changed || session_changed || held_changed || answered_hello)
        && (machine.client.december_recording() != RecordingState::On || machine.held.is_some()
            || session.is_none_or(|s| !s.verified || s.offline)
            || !machine.client.stats_overview_supported() || !machine.client.stats_lookback_supported()) {
        machine.december_epoch += 1;
    }
    if !gives_a_list(update.things.is_empty() && update.effects.is_empty() && recap.is_empty(),
        answered_hello, session_changed || recap_changed || held_changed)
    {
        return;
    }
    machine.made += 1;
    send_job(Job::Batch(Batch {
        epoch: machine.epoch, dos: update.things, line: update.effects, recap, recap_status, recap_choice, held, recap_changed, held_changed, cause,
        made: machine.made,
    }));
}

/// Offline mode switched by the person (before anything else is done for it when it goes on,
/// after when it goes off): kept for the machine's next start. The machine itself is told by
/// Diagnostics' own call at the switch (`diagnostics::offline_changed`), attached here.
pub fn offline_is(on: bool) {
    OFFLINE.store(on, Ordering::SeqCst);
}

fn given() -> Given {
    let now = crate::local_time::now();
    let now_ms = now.timestamp_millis().try_into().unwrap_or_default();
    let local_offset_minutes = now.offset().local_minus_utc() / 60;
    let mut bytes = Zeroizing::new([0u8; 32]);
    let random = getrandom::fill(&mut *bytes).ok().map(|()| Random::new(*bytes));
    Given { now_ms, local_offset_minutes, random }
}

/// Who this app is (on the window's thread: the device's name is a setting).
fn app() -> App {
    let device_name = crate::controller::with(|ctl| crate::config::device_name(&ctl.settings.borrow().device_name))
        .unwrap_or_else(|| crate::config::device_name(""));
    App { version: crate::version::proto(), kind: DeviceKind::Pc, device_name }
}

// ---- what is kept, read back --------------------------------------------------------------------

/// What this app keeps beside the machine's own, as last read or written: the record of the
/// sign-in (its folder, where its music login was handed), and which note is in which slot.
#[derive(Default)]
struct View {
    record: SignedIn,
    /// The note in each slot, by its backend and session; `None` for a free slot.
    slots: Vec<Option<(String, u64)>>,
    /// Slots that hold something that does not read: not free until it is forgotten.
    unreadable: Vec<usize>,
    /// A sign-in forgotten a moment ago, until a second look finds it still gone.
    signed_out: Option<SignedOut>,
}

/// SIGN-OUT-HOLDS: Windows' store can bring back, within a second, a record it said was deleted
/// (`vault::forget_again`). So every sign-in forgotten, by the button or because the server ended
/// it, is looked at again by the same worker, between two lists, [`LOOK_AGAIN`] later, and once
/// more after each look that did not find it gone, [`LOOKS`] in all.
///
/// The app may close before that; nothing waits for it. So the note of a sign-out that the
/// server has taken by then is not forgotten until the look: while it is kept, a start finishes
/// the sign-out and does not open as that person (core's `start`).
struct SignedOut {
    who: Whose,
    /// When the next look is; `None` after the last.
    due: Option<Instant>,
    looks: usize,
    /// Core said to forget this sign-in's note: done after the look.
    note_too: bool,
}

const LOOK_AGAIN: Duration = Duration::from_secs(1);
const LOOKS: usize = 5;

/// Which sign-in a record is: its backend, its account, and its session's number there (`None`
/// where it holds no session).
#[derive(Clone, PartialEq, Eq)]
struct Whose {
    backend_id: String,
    account: u64,
    session: Option<u64>,
}

fn whose(record: &SignedIn) -> Option<Whose> {
    let saved = read_saved(record.saved.as_ref()?)?;
    Some(Whose { account: saved.account.get(), session: saved.sign_out.as_ref().map(|note| note.session.get()), backend_id: saved.backend_id })
}

static VIEW: LazyLock<Mutex<View>> = LazyLock::new(|| Mutex::new(View { slots: vec![None; NOTE_SLOTS], ..View::default() }));

fn view() -> MutexGuard<'static, View> {
    VIEW.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub(super) fn kept_music(music: &MusicLogin) -> config::MusicLogin {
    config::MusicLogin {
        server: music.address.as_str().to_string(),
        username: music.name.as_str().to_string(),
        salt: music.salt.expose().to_string(),
        token: music.token.expose_hex().to_string(),
        count: music.count,
    }
}

// C10: reading back what `Keep` gave, as the phone's binding reads it (`client::json`'s
// `kept`), is to be the core's own (asked of C10 in the bulletin); until then it is read
// here, field for field, as that reader reads it.
fn revoke(value: &serde_json::Value) -> Option<SignOutNote> {
    Some(SignOutNote { session: SessionId::new(value.get("session")?.as_u64()?)?, secret: SignOutSecret::from_hex(value.get("secret")?.as_str()?)? })
}

fn read_saved(value: &serde_json::Value) -> Option<Saved> {
    let text = |key: &str| value.get(key).and_then(|field| field.as_str()).map(str::to_string);
    let number = |key: &str| value.get(key).and_then(|field| field.as_u64());
    let music = match value.get("music") {
        None | Some(serde_json::Value::Null) => None,
        Some(music) => Some(account::read::<MusicLogin>(music.to_string().as_bytes()).ok()?),
    };
    Some(Saved {
        nexus: text("nexus")?,
        backend_id: text("backend_id")?,
        account: AccountId::new(number("account")?)?,
        email: text("email")?,
        name: text("name")?,
        device: number("device")?,
        restore: number("restore")?,
        life: number("life")?,
        change: number("change")?,
        notice: text("notice"),
        notice_version: number("notice_version").and_then(|n| n.try_into().ok()).unwrap_or_else(core::initial_notice_version),
        prior_notice_version: number("prior_notice_version").and_then(|n| n.try_into().ok()).unwrap_or(0),
        session: text("session").and_then(|hex| Session::from_hex(&hex)),
        sign_out: value.get("sign_out").and_then(revoke),
        music,
    })
}

fn read_note(value: &serde_json::Value) -> Option<Note> {
    Some(Note {
        request: value.get("request")?.as_u64()?,
        revoke: revoke(value.get("revoke")?)?,
        nexus: value.get("nexus")?.as_str()?.to_string(),
        backend_id: value.get("backend_id")?.as_str()?.to_string(),
        restore: value.get("restore")?.as_u64()?,
        made_ms: value.get("made_ms")?.as_u64()?,
    })
}

fn read_device(text: &str) -> Option<DeviceKey> {
    let value: serde_json::Value = serde_json::from_str(text).ok()?;
    let backend_id = match value.get("backend_id")? {
        serde_json::Value::Null => None,
        id => Some(id.as_str()?.to_string()),
    };
    Some(DeviceKey { secret: DeviceSecret::from_hex(value.get("secret")?.as_str()?)?, backend_id })
}

/// What the machine is started with: everything kept, read back, on the worker. A part that
/// is there and does not read is told to the machine as such (`Kept::unreadable`), and the
/// machine says to forget it. **A store that could not be asked is not taken for an empty
/// one**: then nothing is started, and it is tried again (`Err`); the same for one that says
/// "not there" of what it lists, for so many tries ([`read_in_time`] says by which `read`).
fn read_kept_by(paths: &config::Paths, read: fn(&config::Paths, &str) -> vault::Read) -> Result<(Kept, View), vault::Trouble> {
    use vault::Trouble;
    vault::sweep(paths, &[DEVICE, SIGNED_IN, &note_slot(0), &note_slot(1), &note_slot(2), &note_slot(3), &note_slot(4)]);
    let mut unreadable = Vec::new();
    let device_secret = match read(paths, DEVICE) {
        Ok(Some(text)) => read_device(&text).or_else(|| {
            unreadable.push(Forget::DeviceSecret);
            None
        }),
        Ok(None) => None,
        Err(Trouble::Garbled) => {
            unreadable.push(Forget::DeviceSecret);
            None
        }
        Err(trouble) => return Err(trouble),
    };
    let mut view = View { slots: vec![None; NOTE_SLOTS], ..View::default() };
    let saved = match read(paths, SIGNED_IN) {
        Ok(Some(text)) => match serde_json::from_str::<SignedIn>(&text).ok().and_then(|record| Some((read_saved(record.saved.as_ref()?)?, record))) {
            Some((saved, record)) => {
                view.record = record;
                Some(saved)
            }
            None => {
                unreadable.push(Forget::Saved);
                None
            }
        },
        Ok(None) => None,
        Err(Trouble::Garbled) => {
            unreadable.push(Forget::Saved);
            None
        }
        Err(trouble) => return Err(trouble),
    };
    let mut notes = Vec::new();
    for slot in 0..NOTE_SLOTS {
        match read(paths, &note_slot(slot)) {
            Ok(Some(text)) => match serde_json::from_str::<serde_json::Value>(&text).ok().as_ref().and_then(read_note) {
                Some(kept) => {
                    view.slots[slot] = Some((kept.backend_id.clone(), kept.session()));
                    notes.push(kept);
                }
                None => {
                    view.unreadable.push(slot);
                    unreadable.push(Forget::UnreadableNote { index: slot });
                }
            },
            Ok(None) => {}
            Err(Trouble::Garbled) => {
                view.unreadable.push(slot);
                unreadable.push(Forget::UnreadableNote { index: slot });
            }
            Err(trouble) => return Err(trouble),
        }
    }
    let mut notice_seen = read_notices(paths);
    if let Some(account) = saved.as_ref().and_then(Saved::highest_recording_acknowledgement)
        && !notice_seen.contains(&account)
    {
        // The previous build kept this acknowledgement in the active session only.
        notice_seen.push(account);
        let _ = keep_notices(paths, &notice_seen);
    }
    let mut kept = Kept { device_secret, saved, notice_seen, notes, offline: OFFLINE.load(Ordering::SeqCst), unreadable, ..Kept::default() };
    crate::diagnostics::load_kept(paths, &mut kept);
    Ok((kept, view))
}

/// The Nexus origin that the account published now was signed in through: where the
/// component's look asks `hello`. `None` when the sign-in kept is not for that account.
pub fn backend_for(server: &str, name: &str) -> Option<String> {
    let view = view();
    let saved = view.record.saved.as_ref()?;
    let music = saved.get("music")?;
    let address = music.get("address")?.as_str()?;
    let user = music.get("name")?.as_str()?;
    let nexus = saved.get("nexus")?.as_str()?.to_string();
    (crate::subsonic::normalize_server_url(address) == server && user == name).then_some(nexus)
}

// ---- installed with the component ---------------------------------------------------------------

fn paths() -> Option<config::Paths> {
    crate::controller::with(|ctl| ctl.paths.clone())
}

/// Takes over the window's sign-in, sign-out, devices and password callbacks, and starts the
/// machine at once (from what is kept, on the worker: nothing is asked before its first
/// screen, and its first asks wait [`START_AFTER`]).
pub fn install(ui: &ui::MainWindow) {
    let Some(paths) = paths() else { return };
    let (sender, jobs) = mpsc::channel();
    {
        let mut worker = WORKER.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if worker.is_some() {
            return;
        }
        *worker = Some(sender);
    }
    let started = std::thread::Builder::new().name("nexus-effects".into()).spawn(move || worker(paths, jobs));
    if started.is_err() {
        return;
    }
    app_calls::attach();
    let app_global = ui.global::<ui::App>();
    app_global.set_nexus_starting(true);
    app_global.set_show_password_words(words::password_visibility(false).into());
    app_global.set_hide_password_words(words::password_visibility(true).into());
    app_global.set_show_key_words(words::api_key_visibility(false).into());
    app_global.set_hide_key_words(words::api_key_visibility(true).into());
    app_global.set_login_slow_words(words::SIGN_IN_SLOW.into());
    app_global.set_login_slow_ms(words::SIGN_IN_SLOW_MS as i32);
    app_global.on_sign_in_button(|working, wait| words::sign_in_button(working, wait.max(0) as u64).into());
    app_global.on_password_prefix(|text, offset| {
        text.get(..offset.max(0) as usize).unwrap_or(&text).into()
    });
    app_global.on_confirm_password(|first, again| {
        let confirmation = words::PasswordConfirmation::compare(&first, &again);
        ui::PasswordMatch { matches: confirmation.can_submit(), words: confirmation.words().into() }
    });
    let weak = ui.as_weak();
    app_global.on_sign_in(move |address, email, password| {
        let press = Press::SignIn { address: address.to_string(), email: email.to_string(), password: Typed::new(&password), look: Look::default() };
        submit_sign_in(&weak, press);
    });
    let weak = ui.as_weak();
    app_global.on_sign_in_code(move |address, code, password, again| {
        let press = Press::SignInWithCode {
            address: address.to_string(),
            code: Typed::new(&code),
            password: Typed::new(&password),
            again: Typed::new(&again),
            look: Look::default(),
        };
        submit_sign_in(&weak, press);
    });
    let weak = ui.as_weak();
    app_global.on_form_closed(move || press_on(&weak, Press::FormClosed));
    // C80: "Try again" on a page that could not load: core checks the music login it set aside
    // now, if its own limit allows; otherwise the press does nothing.
    app_global.on_check_music_now(|| {
        if !NOT_KEPT.load(Ordering::SeqCst) {
            tell(Happened::Pressed(Press::CheckMusicNow));
        }
    });
    // The notice of what the server records is seen when, and only when, the person presses
    // OK on it (W7c item 10).
    let weak = ui.as_weak();
    app_global.on_notice_seen(move || {
        if let Some(ui) = weak.upgrade() {
            ui.global::<ui::App>().set_nexus_notice("".into());
        }
        press_on(&weak, Press::NoticeSeen);
    });
    // Accept needs the server: the person is waiting for it (C32), told first so that core asks
    // at once if the session's confirmation was lost; core holds the press until it can be
    // sent, and the dialog shows core's words meanwhile (C53).
    app_global.on_recap_accept(|| {
        person_waiting();
        tell(Happened::Recap(RecapInput::Accept));
    });
    let weak = ui.as_weak();
    app_global.on_recap_later(move || {
        if let Some(ui) = weak.upgrade() { ui.global::<ui::App>().set_recap_open(false); }
        tell(Happened::Recap(RecapInput::Later));
    });
    app_global.on_recap_hidden(|| tell(Happened::Recap(RecapInput::Hidden)));
    app_global.on_recap_shown(|| tell(Happened::Recap(RecapInput::Shown)));
    // A2: a press on the one-time notice or a switch, by the name core's bridge gives it:
    // told to core, which decides whether anything is sent (and when the notice goes).
    ui.global::<ui::RecapChoice>().on_press(|press| {
        if let Some(press) = recap_press_of(&press) {
            tell(Happened::Recap(RecapInput::Choose(press)));
        }
    });
    // "Read what is recorded" opens the text (`show_recap` keeps it while core gives a view);
    // the notice stays wanted and comes back after Done.
    let weak = ui.as_weak();
    ui.global::<ui::RecapChoice>().on_read_recorded(move || {
        if let Some(ui) = weak.upgrade() { ui.global::<ui::Listening>().set_page("recap".into()); }
    });
    held::install(ui);
    crate::keyboard::install(ui);
    // C54: the one row opens the form of the notice core's state says (the row's own words say
    // the same): with Later and Accept while not accepted, the accepted text with Done once it is.
    let weak = ui.as_weak();
    ui.global::<ui::Settings>().on_read_recap_notice(move || {
        if let Some(ui) = weak.upgrade() {
            match read_opens(RECAP_ROW.get()) {
                RecapOpens::Offered => ui.global::<ui::App>().set_recap_open(true),
                RecapOpens::Accepted => ui.global::<ui::Listening>().set_page("recap".into()),
                RecapOpens::Nothing => {}
            }
        }
        tell(Happened::Recap(RecapInput::Refresh));
    });
    // C54: the row came into view, or the window came back to the front with it showing.
    // Only says "wanted"; core paces the asks. C64: and "out of view" when it leaves the
    // screen or the window goes to the background (minimised, to the tray, behind another);
    // while it is in view core asks again on its own pacing. No timer here.
    ui.global::<ui::Settings>().on_recap_row_wanted(|| demand(&ABOUT_VISIBLE, true));
    ui.global::<ui::Settings>().on_recap_row_unwanted(|| demand(&ABOUT_VISIBLE, false));
    {
        use slint::winit_030::{EventResult, WinitWindowAccessor, winit::event::{ElementState, TouchPhase, WindowEvent}};
        let weak = ui.as_weak();
        // Where the pointer is: a press says only that there is one.
        let pointer = std::cell::Cell::new((0.0_f32, 0.0_f32));
        ui.window().on_winit_window_event(move |window, event| {
            let place = |x: f64, y: f64| (x as f32 / window.scale_factor(), y as f32 / window.scale_factor());
            use crate::controller::lyric_search;
            match event {
                WindowEvent::CursorMoved { position, .. } => lyric_search::moved(Some(place(position.x, position.y))),
                WindowEvent::CursorLeft { .. } => lyric_search::moved(None),
                WindowEvent::Focused(false) => {
                    lyric_search::moved(None);
                    lyric_search::pressed(false);
                    if let Some(ui) = weak.upgrade() { ui.global::<ui::Search>().invoke_left_box(); }
                }
                WindowEvent::MouseInput { state, .. } => lyric_search::pressed(*state == ElementState::Pressed),
                WindowEvent::Touch(touch) => lyric_search::pressed(matches!(touch.phase, TouchPhase::Started | TouchPhase::Moved)),
                WindowEvent::MouseWheel { .. } => lyric_search::scrolled(),
                _ => {}
            }
            match event {
                WindowEvent::Focused(true) => {
                    RECAP_FOCUSED.set(true);
                    if DECEMBER_VISIBLE.get() || (ABOUT_VISIBLE.get() && weak.upgrade().is_some_and(|ui|
                        recap_row_in_view(&ui.global::<ui::App>().get_route(), ui.global::<ui::Settings>().get_tab()))) {
                        tell(Happened::Recap(RecapInput::Wanted));
                    }
                }
                WindowEvent::Focused(false) => {
                    RECAP_FOCUSED.set(false);
                    tell(Happened::Recap(RecapInput::Unwanted));
                }
                WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                    if let Some(ui) = weak.upgrade() { crate::keyboard::key_comes(&ui); }
                }
                WindowEvent::CursorMoved { position, .. } => pointer.set(place(position.x, position.y)),
                WindowEvent::MouseInput { state: ElementState::Pressed, .. } => {
                    let (x, y) = pointer.get();
                    if let Some(ui) = weak.upgrade() { crate::keyboard::press_comes(&ui, x, y); }
                }
                WindowEvent::Touch(touch) if touch.phase == TouchPhase::Started => {
                    let (x, y) = place(touch.location.x, touch.location.y);
                    if let Some(ui) = weak.upgrade() { crate::keyboard::press_comes(&ui, x, y); }
                }
                _ => {}
            }
            EventResult::Propagate
        });
    }
    let weak = ui.as_weak();
    app_global.on_sign_out(move || {
        let window = weak.clone();
        let session = crate::app_nexus_calls::current();
        crate::controller::with(|ctl| {
            let pending = ctl.downloads.borrow().pending_count();
            ctl.confirm_action(
                "Sign out of this PC?",
                &crate::confirmation::Message::SignOut { pending, jam: crate::jam::is_on() }.text(),
                "Sign out",
                move |ctl| {
                    if !same_confirmation_session(session) { return; }
                    // Tell linked followers the host is leaving before ending its session.
                    // The window stays available to display the sign-in form after the leave.
                    ctl.link_host_leave_then(false, move |ctl| {
                        if !same_confirmation_session(session) { return; }
                        let left_offline = ctl.leave_offline_for_sign_out();
                        if left_offline {
                            offline_is(false);
                        }
                        press_on(&window, Press::SignOut);
                        if left_offline {
                            crate::diagnostics::offline_changed(false);
                        }
                    });
                },
            );
        });
    });
    let settings = ui.global::<ui::Settings>();
    let weak = ui.as_weak();
    // Each of these is the person waiting for the server (C32): said first, so that an
    // unverified session is checked at once.
    settings.on_load_devices(move || {
        person_waiting();
        press_on(&weak, Press::OpenDevices);
    });
    let weak = ui.as_weak();
    settings.on_force_out(move |id| {
        let Ok(device) = id.parse() else { return };
        let session = crate::app_nexus_calls::current();
        let window = weak.clone();
        crate::controller::with(|ctl| {
            let rows = ctl.ui.global::<ui::Settings>().get_devices();
            let Some(row) = rows.iter().find(|row| row.id == id && row.can_force_out) else { return };
            ctl.confirm_action(
                &format!("Sign out “{}”?", row.name),
                &crate::confirmation::Message::ForceOut.text(),
                "Sign out",
                move |ctl| {
                    let rows = ctl.ui.global::<ui::Settings>().get_devices();
                    if same_confirmation_session(session) && rows.iter().any(|row| row.id == id && row.can_force_out) {
                        person_waiting();
                        press_on(&window, Press::ForceOut { device });
                    }
                },
            );
        });
    });
    let weak = ui.as_weak();
    settings.on_change_password(move |current, new, again| {
        person_waiting();
        press_on(&weak, Press::ChangePassword { current: Typed::new(&current), new: Typed::new(&new), again: Typed::new(&again) });
    });
    // What the last sign-in left, on the sign-in screen at once (nothing is asked for it).
    let (address, email, offline) = crate::controller::with(|ctl| {
        let settings = ctl.settings.borrow();
        (settings.sign_in_address.clone(), settings.sign_in_email.clone(), settings.offline)
    })
    .unwrap_or_default();
    app_global.set_nexus_address(address.as_str().into());
    app_global.set_nexus_email(email.as_str().into());
    OFFLINE.store(offline, Ordering::SeqCst);
    machine().app = Some(app());
    if crate::link::one_host() {
        machine().client.host_jams();
    }
    machine().line = Some(live::Driver::new(crate::link::enabled(), crate::link::one_host()));
    boundaries::register();
    let _ = std::thread::Builder::new().name("nexus-live-clock".into()).spawn(line_clock);
    send_job(Job::Start);
    // A tick: the machine keeps its own times. And what the journal has waiting.
    let tick = slint::Timer::default();
    tick.start(slint::TimerMode::Repeated, Duration::from_millis(core::TICK_MS), move || {
        tell(Happened::Tick);
    });
    let drain = slint::Timer::default();
    drain.start(slint::TimerMode::Repeated, Duration::from_millis(1000), move || {
        while let Some(waiting) = crate::journal::take_waiting() {
            tell(waiting);
        }
    });
    std::mem::forget(tick);
    std::mem::forget(drain);
}

/// The app is ending (from the first moment of quitting): the machine is stopped, so that no
/// ask is granted its send, and nothing more is done.
pub fn stop() {
    QUITTING.store(true, Ordering::SeqCst);
    boundaries::unregister();
    LINE_WAKE.notify_one();
    let results = {
        let mut machine = machine();
        stop_machine(&mut machine);
        machine.started = false;
        machine.epoch += 1;
        machine.client.app_results()
    };
    deliver_stopped(results);
}

/// L1: the machine stopped for good: every call core settled at its stop is handed on, outside
/// the machine's lock (nothing else will hand it on).
fn deliver_stopped(results: Vec<(u64, core::AppResult)>) {
    for (request, result) in results {
        app_calls::finish(request, result);
    }
}

fn same_confirmation_session(before: Option<crate::app_nexus_calls::Context>) -> bool {
    match (before, crate::app_nexus_calls::current()) {
        (Some(before), Some(now)) => now.same_session(before),
        (None, None) => true,
        _ => false,
    }
}

fn stop_machine(machine: &mut Machine) {
    machine.recap = None;
    machine.recap_choice = None;
    machine.held = None;
    if machine.line.is_some() {
        machine.client.stop_with_line();
        machine.line = None;
        LINE_WAKE.notify_one();
    } else {
        machine.client.stop();
    }
}

fn submit_sign_in(weak: &slint::Weak<ui::MainWindow>, press: Press) {
    let Some(window) = weak.upgrade() else { return };
    let app = window.global::<ui::App>();
    if app.get_login_busy() || app.get_login_wait() > 0 {
        return;
    }
    press_on(weak, press);
    // The machine's Show is delivered by the effects worker. Lock the form now
    // if this press is working so a second input cannot replace its hello.
    if machine().client.is_signing_in() {
        app.set_login_error("".into());
        app.set_login_note("".into());
        app.set_login_busy(true);
    }
}

/// The person is waiting for the server now (C32): told to core, which decides whether to ask.
pub(super) fn person_waiting() {
    if NOT_KEPT.load(Ordering::SeqCst) {
        return;
    }
    tell(Happened::Pressed(Press::WaitingForServer));
}

fn press_on(_weak: &slint::Weak<ui::MainWindow>, press: Press) {
    if NOT_KEPT.load(Ordering::SeqCst) {
        // Not signed in for the rest of this run: the press is answered with the same words.
        return not_kept_shown();
    }
    let app = app();
    machine().app = Some(app);
    tell(Happened::Pressed(press));
}

/// The music server refused the login of this number, handed under this generation (the
/// pair the client was made with, not whatever was handed since): told to the machine.
pub fn music_refused(count: u64, generation: u64) {
    tell(Happened::MusicRefused { count, generation });
}

// ---- the worker: doing what the machine says, in order -----------------------------------------

fn worker(paths: config::Paths, jobs: Receiver<Job>) {
    loop {
        let due = view().signed_out.as_ref().and_then(|out| out.due);
        let job = match due {
            None => jobs.recv().map_err(|_| RecvTimeoutError::Disconnected),
            // (Not put off by a list that is there already.)
            Some(due) if due <= Instant::now() => Err(RecvTimeoutError::Timeout),
            Some(due) => jobs.recv_timeout(due.saturating_duration_since(Instant::now())),
        };
        if QUITTING.load(Ordering::SeqCst) {
            return;
        }
        let job = match job {
            Ok(job) => job,
            Err(RecvTimeoutError::Timeout) => {
                look_again(&paths);
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => return,
        };
        match job {
            Job::Start => {
                // The start's own list, before any list given after it.
                if let Some(batch) = start_machine(&paths) {
                    run(&paths, batch);
                }
            }
            Job::Batch(batch) => run(&paths, batch),
        }
    }
}

/// Does one list. A keep or a forget in it that did not hold: this run is not signed in.
fn run(paths: &config::Paths, batch: Batch) {
    let results = batch.dos.iter().filter_map(|effect| match effect {
        Do::AppResult { request, result } => Some((*request, *result)),
        _ => None,
    }).collect::<Vec<_>>();
    let asks: Vec<_> = batch.dos.iter().filter_map(|effect| match effect {
        Do::Ask(ask) => Some(ask.id),
        _ => None,
    }).collect();
    let checks: Vec<_> = batch.dos.iter().filter_map(|effect| match effect {
        Do::CheckMusic { count, generation } => Some(CheckMusic { count: *count, generation: *generation, outcome: std::cell::Cell::new(core::MusicCheckOutcome::NoAnswer) }),
        _ => None,
    }).collect();
    let epoch = batch.epoch;
    let done = if batch.epoch == epoch_now() { run_current(paths, batch) } else { Done::Stopped };
    if done == Done::Stopped {
        let mut machine = machine();
        if machine.epoch == epoch {
            let now = live::now_ms();
            for ask in asks {
                if !machine.asks.contains_key(&ask) && machine.client.knows_ask(ask) {
                    account_step(&mut machine, Happened::AskCancelled { ask }, now, Cause::Other);
                }
            }
        }
    }
    // L1, L2: core's results are handed on as core gave them, whatever became of the rest of
    // the list: a result is about the server, for the account it was decided for.
    for (request, result) in results {
        app_calls::finish(request, result);
    }
    // C78 (F4): each check core asked for is begun, and answered, whatever became of the list.
    checks.into_iter().for_each(check_music);
}

/// C78: core's one check of the music login it set aside (`Do::CheckMusic`). Core is told its
/// outcome however it ends: dropped unsent (no window, no login handed so, no thread) it is
/// "no answer".
struct CheckMusic {
    count: u64,
    generation: u64,
    outcome: std::cell::Cell<core::MusicCheckOutcome>,
}

impl Drop for CheckMusic {
    fn drop(&mut self) {
        let (count, generation, outcome) = (self.count, self.generation, self.outcome.get());
        #[cfg(test)]
        CHECKED.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).push((count, generation, outcome));
        tell(Happened::MusicChecked { count, generation, outcome });
        crate::controller::post(move |ctl| {
            let said = chip_check().answered((count, generation), outcome, music_hand_is_current((count, generation)));
            if let Some(words) = said { ctl.toast(words); }
        });
    }
}

/// The check's one ping, off the window's thread, with the login handed under its number and
/// generation (the one set aside); no other login is ever sent for it.
fn check_music(check: CheckMusic) {
    window_now(move || {
        let client = crate::controller::with(|ctl| ctl.client()).flatten().filter(|client| client.handed() == (check.count, check.generation));
        let _ = std::thread::Builder::new().name("music check".into()).spawn(move || {
            if let Some(client) = client {
                check.outcome.set(match client.check_login() {
                    Some(true) => core::MusicCheckOutcome::Accepted,
                    Some(false) => core::MusicCheckOutcome::Refused,
                    None => core::MusicCheckOutcome::NoAnswer,
                });
            }
        });
    });
}

fn run_current(paths: &config::Paths, mut batch: Batch) -> Done {
    let start = matches!(batch.cause, Cause::Start);
    let epoch = batch.epoch;
    let line = std::mem::take(&mut batch.line);
    let recap_status = batch.recap_status.clone();
    let recap_choice = batch.recap_choice.take();
    let held = std::mem::take(&mut batch.held);
    let shows = batch.recap_changed || batch.held_changed || publishes_account(&batch.dos);
    match perform(paths, batch) {
        Done::All => {}
        Done::NotKept => {
            not_kept();
            return Done::NotKept;
        }
        // The journal or Diagnostics can ask again. Retire a pending opening immediately
        // through core, without running effects after the unfinished write.
        Done::Stopped => {
            close_unperformed_openings(epoch, line);
            return Done::Stopped;
        }
    }
    if start {
        // Who is signed in, for the journal and Diagnostics: what was kept, as the start left
        // it (a sign-in it forgot publishes nothing).
        let saved = view().record.saved.clone().as_ref().and_then(read_saved);
        let recap = crate::journal::kept_recap_switch(paths, saved.as_ref());
        on_window(epoch, move || crate::journal::publish_account(saved.as_ref(), recap));
        tell(Happened::Recap(RecapInput::Enable));
        tell(Happened::Held(HeldInput::Enable));
    }
    // The recap row and the held question, waited for only when they changed, when the list
    // published the account (which the row also reads), or at a start: a list with nothing new
    // to show (an ask, a result, the line's status) never waits on the window's thread, which
    // may be held up (QUIT-HOLD: frozen for 2 s at a quit's hide under Wine), so the asks after
    // it go out meanwhile. Nothing below reads what the window shows:
    // what is posted to it afterwards still comes after what was posted before.
    if shows {
        on_window(epoch, move || {
            show_recap(recap_status, recap_choice);
            held::show(held.0, held.1);
        });
    }
    app_calls::publish();
    for effect in line {
        perform_line(epoch, effect);
    }
    Done::All
}

/// R-LEFT round 2: whether a list publishes the account to the journal, which the recap row
/// also reads (`journal::recording()`, the recap's confirmation), so the row is drawn again
/// after it: a sign-in kept (the notice's OK; an answer that renews the session), a sign-in
/// forgotten (a sign-out; with the first, how a session ends, `ends_session`), and a music
/// login handed over (`hand_over` publishes the account before the player has the login).
/// These lists wait on the window already, for the publish itself. A list that is not kept
/// publishes "nobody" in `not_kept_shown` and stops this run before any redraw, as it did
/// before QUIT-HOLD.
fn publishes_account(dos: &[Do]) -> bool {
    dos.iter().any(|thing| matches!(thing, Do::Keep(Keep::Saved(_)) | Do::Forget(Forget::Saved) | Do::Hand(Hand::Login { .. })))
}

fn close_unperformed_openings(epoch: u64, effects: Vec<LineEffect>) {
    for effect in effects {
        let LineEffect::Open { permit, .. } = effect else { continue };
        let mut machine = machine();
        if machine.epoch != epoch || QUITTING.load(Ordering::SeqCst) {
            return;
        }
        if machine.line.as_mut().is_some_and(|line| line.take_opening(permit.line)) {
            line_step(&mut machine, LineEvent::Closed { line: permit.line }, live::now_ms());
        }
    }
}

fn perform_line(epoch: u64, effect: LineEffect) {
    match effect {
        LineEffect::Open { permit, deadline_ms } => {
            let nexus = view().record.saved.as_ref()
                .and_then(|saved| saved.get("nexus")?.as_str().map(str::to_owned));
            let mut machine = machine();
            if machine.epoch != epoch || QUITTING.load(Ordering::SeqCst) {
                return;
            }
            let Some(line) = &mut machine.line else { return };
            if !line.open(permit, deadline_ms, nexus.as_deref()) {
                line_step(&mut machine, LineEvent::Closed { line: permit.line }, live::now_ms());
            }
        }
        LineEffect::Fetch { scope, fetch, kind, cursor } => {
            crate::controller::post(move |ctl| ctl.fetch_shared(scope, fetch, kind, cursor));
        }
        LineEffect::Show { status, words } if crate::link::enabled() => show_line(epoch, status, words),
        _ => {}
    }
}

/// The line's status, as Settings and one-host linking show it: put on the window's thread
/// without waiting there (QUIT-HOLD), as `Cancel` and `Fetch` are, and only if this list's time
/// has not passed when the window comes to it.
fn show_line(epoch: u64, status: core::LineStatus, words: &'static str) {
    let notice = if status.needs_attention() { words } else { "" };
    window_now(move || {
        if !(epoch == epoch_now() && !QUITTING.load(Ordering::SeqCst)) {
            return;
        }
        #[cfg(test)]
        LINE_SHOWN.fetch_add(1, Ordering::SeqCst);
        crate::controller::with(|ctl| {
            ctl.ui.global::<ui::Settings>().set_nexus_live(notice.into());
            ctl.link_account();
            ctl.link_host_line_status(status);
        });
    });
}

/// How many times a line's status was put on the window (for the tests of QUIT-HOLD).
#[cfg(test)]
static LINE_SHOWN: AtomicU64 = AtomicU64::new(0);

/// How many times the recap row and held question were drawn (R-LEFT round 2's test).
#[cfg(test)]
static RECAP_SHOWN: AtomicU64 = AtomicU64::new(0);

/// A keep or a forget did not hold (W7c item 2): the machine stops for the rest of this run,
/// so that nothing it would ask or keep follows from a state that is not kept, and nothing
/// starts it again by itself. Nothing authenticated is sent from now on.
fn not_kept() {
    NOT_KEPT.store(true, Ordering::SeqCst);
    let results = {
        let mut machine = machine();
        stop_machine(&mut machine);
        machine.started = false;
        machine.epoch += 1;
        machine.client.app_results()
    };
    deliver_stopped(results);
    app_calls::publish();
    note(format_args!("a keep or forget did not hold: not signed in for the rest of this run"));
    window_now(not_kept_shown);
}

/// What the window shows of it (on the window's thread): the journal and Diagnostics stop
/// publishing for the account at once; the player sends nothing more with its music login,
/// and what is on this PC plays on; the sign-in form says so.
fn not_kept_shown() {
    *HANDED.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
    crate::journal::publish_account(None, false);
    crate::diagnostics::detach();
    let Some(ui) = crate::controller::with(|ctl| ctl.ui.as_weak()).and_then(|weak| weak.upgrade()) else { return };
    let plays = crate::controller::with(|ctl| {
        let client = ctl.client();
        if let Some(client) = &client {
            client.set_aside();
        }
        client.is_some()
    })
    .unwrap_or(false);
    let app = ui.global::<ui::App>();
    app.set_nexus_starting(false);
    app.set_nexus_signed_in(false);
    app.set_nexus_plays(plays);
    app.set_nexus_sign_in_wanted(plays);
    app.set_login_busy(false);
    app.set_login_error(NOT_KEPT_WORDS.into());
    app.set_nexus_notice("".into());
    ui.global::<ui::Settings>().set_nexus_row(NOT_KEPT_WORDS.into());
    ui.global::<ui::Settings>().set_nexus_live("".into());
    crate::controller::with(|ctl| ctl.toast(NOT_KEPT_WORDS));
}

/// Sleeps, unless the app ends first (then says so).
fn wait_or_quit(pause: Duration) -> bool {
    let until = Instant::now() + pause;
    while Instant::now() < until {
        if QUITTING.load(Ordering::SeqCst) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100).min(until - Instant::now()));
    }
    QUITTING.load(Ordering::SeqCst)
}

/// For the tests: what is kept, as a start's first try reads it.
#[cfg(test)]
fn read_kept(paths: &config::Paths) -> Result<(Kept, View), vault::Trouble> {
    read_kept_by(paths, vault::read)
}

/// Between two tries of a store that could not be asked. (The person is told each time.)
const ASK_AGAIN: Duration = Duration::from_secs(10);
/// The waits of a start that is told that something is not there which the store lists, before
/// it goes by that: 25 s in all. The store was seen behind by milliseconds, and the window is
/// bare meanwhile: so a second at first, unsaid. One wrong answer costs nothing kept; a store
/// that never agrees with itself does not keep the person out.
const UNSURE_WAITS: [Duration; 7] = {
    let short = Duration::from_secs(1);
    [short, short, short, short, short, ASK_AGAIN, ASK_AGAIN]
};

/// What is kept, once it could be read. Before each further try `wait` waits so long, and tells
/// the person if it is to; `true` from it ends this (`None`). A store that cannot be asked at
/// all is asked for as long as that lasts.
fn read_in_time(paths: &config::Paths, mut wait: impl FnMut(Duration, bool) -> bool) -> Option<(Kept, View)> {
    let mut unsure = 0;
    loop {
        let pause = match read_kept_by(paths, if unsure < UNSURE_WAITS.len() { vault::read } else { vault::read_as_it_stands }) {
            Ok(read) => return Some(read),
            Err(vault::Trouble::Unsure) => {
                unsure += 1;
                UNSURE_WAITS.get(unsure - 1).copied().unwrap_or(ASK_AGAIN)
            }
            Err(_) => ASK_AGAIN,
        };
        if wait(pause, pause >= ASK_AGAIN) {
            return None;
        }
    }
}

/// The machine's start: what is kept, read on this thread; then `start`. What it says is
/// done as any list is.
fn start_machine(paths: &config::Paths) -> Option<Batch> {
    crate::sync::shared::retry_queue_scrubs(&paths.settings);
    let (mut kept, view) = read_in_time(paths, |pause, say| {
        note(format_args!("kept unreadable for now: start later"));
        if say {
            window_now(|| {
                crate::controller::with(|ctl| ctl.toast("Windows Credential Manager couldn't be read. Nexus Music will try again shortly."));
            });
        }
        wait_or_quit(pause)
    })?;
    *VIEW.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = view;
    let (batch, boot_offline) = {
        let mut machine = machine();
        let app = machine.app.clone()?;
        machine.client.stop();
        machine.epoch += 1;
        machine.started = true;
        machine.started_at = Some(Instant::now());
        machine.asks.clear();
        let given = given();
        let boot_offline = machine.line.is_some().then(|| {
            kept.offline = OFFLINE.load(Ordering::SeqCst);
            kept.offline
        });
        let now = live::now_ms();
        let _ = machine.boundaries.changed();
        let update = machine.client.start_with_line_at(app, kept, now, &given);
        let update = machine.drive_line(update, now, &given);
        LINE_WAKE.notify_one();
        machine.made += 1;
        let recap = crate::journal::recap_decided(machine.client.take_recap_journal());
        let recap_status = machine.client.recap_status();
        let recap_choice = machine.client.recap_choice();
        let batch = Batch {
            epoch: machine.epoch, dos: update.things, line: update.effects, recap, recap_status, recap_choice,
            held: (machine.client.held_status(), machine.client.take_held_said()),
            // A start shows both, as it always has.
            recap_changed: true, held_changed: true,
            cause: Cause::Start, made: machine.made,
        };
        (batch, boot_offline)
    };
    note(format_args!("client started"));
    // Once attached, future switches arrive through Diagnostics. Reconcile any switch
    // the person made after the live machine started but before this window turn.
    on_window(batch.epoch, move || {
        crate::diagnostics::attach(tell);
        let offline = OFFLINE.load(Ordering::SeqCst);
        if boot_offline.is_some_and(|before| before != offline) {
            tell(Happened::Offline(offline));
        }
    });
    Some(batch)
}

/// How a list went.
#[derive(Debug, PartialEq, Eq)]
enum Done {
    /// Every thing in it was done.
    All,
    /// A keep or a forget in Credential Manager or the folder's decision did not hold:
    /// nothing after it was done (W7c item 2).
    NotKept,
    /// The list was left part-way, told to nobody: the list's time had passed, or a write of
    /// the journal's or Diagnostics' did not finish in time (W7c item 11).
    Stopped,
}

/// How long a write of the journal's or Diagnostics' is waited for, off the window's thread.
const SETTLE_WAIT: Duration = Duration::from_secs(10);

/// Whether a write that says when it is done (`receipt`) was done, and held, within `within`:
/// **one that has not finished then, or whose writer went, is not done** (W7c item 11).
fn settled<T>(receipt: &Receiver<T>, within: Duration, held: impl Fn(T) -> bool) -> bool {
    let until = Instant::now() + within;
    loop {
        if QUITTING.load(Ordering::SeqCst) {
            return false;
        }
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return false;
        }
        match receipt.recv_timeout(left.min(WINDOW_WAIT)) {
            Ok(said) => return held(said),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return false,
        }
    }
}

/// Whether this list ends the session the journal and Diagnostics publish for (W7c item 11):
/// it forgets the sign-in, or keeps one for another account or with no session. They stop
/// publishing for it before anything in the list is done (a credential's slow write too).
fn ends_session(dos: &[Do], record: &SignedIn) -> bool {
    let now = record.saved.as_ref().and_then(read_saved).filter(|saved| saved.session.is_some());
    let Some(now) = now else { return false };
    dos.iter().any(|thing| match thing {
        Do::Forget(Forget::Saved) => true,
        Do::Keep(Keep::Saved(saved)) => saved.session.is_none() || saved.backend_id != now.backend_id || saved.account != now.account || saved.life != now.life,
        _ => false,
    })
}

/// Runs `job` on the window's thread, which hands back how to know when what it began is
/// done; then waits for that here (W7c item 11).
fn on_window_settled(epoch: u64, job: impl FnOnce() -> Option<Receiver<bool>> + Send + 'static) -> Done {
    let (handed, receipt) = mpsc::channel();
    if !on_window(epoch, move || {
        let _ = handed.send(job());
    }) {
        return Done::Stopped;
    }
    match receipt.recv() {
        Ok(Some(done)) if settled(&done, SETTLE_WAIT, |held| held) => Done::All,
        _ => Done::Stopped,
    }
}

/// Life changes belong to a position in this core turn. Reads and outcomes
/// come after the ordinary effects of this turn.
fn recording_effects<T: RecapEffect>(dos: Vec<Do>, recap: Vec<T>) -> impl Iterator<Item = TurnEffect<T>> {
    let (lifecycle, recap): (Vec<_>, _) = recap.into_iter().partition(|effect|
        matches!(effect.effect(), RecapJournalDo::LifeMoved { .. } | RecapJournalDo::ResendAll { .. }));
    let mut lifecycle = lifecycle.into_iter().peekable();
    let mut ordered = Vec::with_capacity(dos.len() + lifecycle.len() + recap.len());
    for (index, ordinary) in dos.into_iter().enumerate() {
        ordered.push(TurnEffect::Ordinary(ordinary));
        while lifecycle.peek().is_some_and(|effect| match effect.effect() {
            RecapJournalDo::LifeMoved { after, .. } | RecapJournalDo::ResendAll { after, .. } => *after == index + 1,
            _ => false,
        }) {
            ordered.push(TurnEffect::Recap(lifecycle.next().unwrap()));
        }
    }
    debug_assert!(lifecycle.next().is_none());
    ordered.extend(recap.into_iter().map(TurnEffect::Recap));
    ordered.into_iter()
}

/// A recap effect as a list carries it: with its switch's number (A2-OFFHOLD), or alone.
trait RecapEffect {
    fn effect(&self) -> &RecapJournalDo;
}

impl RecapEffect for RecapJournalDo {
    fn effect(&self) -> &RecapJournalDo {
        self
    }
}

impl RecapEffect for (RecapJournalDo, u64) {
    fn effect(&self) -> &RecapJournalDo {
        &self.0
    }
}

enum TurnEffect<T = (RecapJournalDo, u64)> {
    Ordinary(Do),
    Recap(T),
}

/// Does each thing, in the order given. Says how it went: if a keep or forget did not hold,
/// or a write it waits for did not finish, nothing after it was done.
fn perform(paths: &config::Paths, batch: Batch) -> Done {
    let Batch { epoch, dos, cause, recap, .. } = batch;
    if ends_session(&dos, &view().record) {
        // Before any credential is touched: nothing more is recorded or sent for it.
        on_window(epoch, || crate::journal::publish_account(None, false));
    }
    for effect in recording_effects(dos, recap) {
        if epoch != epoch_now() || QUITTING.load(Ordering::SeqCst) {
            return Done::Stopped;
        }
        let thing = match effect {
            TurnEffect::Ordinary(thing) => thing,
            TurnEffect::Recap((effect, decision)) => {
                if do_recap_journal(epoch, effect, decision) != Done::All { return Done::Stopped; }
                continue;
            }
        };
        let held = match thing {
            Do::Keep(Keep::DeviceSecret(key)) => {
                let text = Zeroizing::new(serde_json::json!({"secret": key.secret.expose_hex().as_str(), "backend_id": key.backend_id}).to_string());
                vault::write(paths, DEVICE, &text)
            }
            Do::Forget(Forget::DeviceSecret) => vault::forget(paths, DEVICE),
            Do::Keep(Keep::Saved(saved)) => keep_saved(paths, epoch, saved, &cause),
            Do::Forget(Forget::Saved) => {
                let owner = {
                    let view = view();
                    view.record.saved.as_ref().and_then(read_saved).and_then(|saved| {
                        Some(JournalAccount { backend_id: proto::BackendId::from_hex(&saved.backend_id)?, account: saved.account })
                    })
                };
                if let Some(owner) = owner {
                    // Keep the retry before touching the credential. A cut before
                    // this point is recovered by the already durable sign-out note.
                    if crate::sync::shared::mark_queue_scrub(&paths.settings, owner).is_err() {
                        note(format_args!("couldn't save the signed-out queue retry"));
                    }
                    if on_window_settled(epoch, move || crate::controller::with(|ctl| ctl.forget_shared_queue(owner))) != Done::All {
                        note(format_args!("signed-out queue removal is owed"));
                    }
                }
                let forgotten = vault::forget(paths, SIGNED_IN);
                if forgotten {
                    {
                        let mut view = view();
                        if let Some(who) = whose(&view.record) {
                            view.signed_out = Some(SignedOut { who, due: Some(Instant::now() + LOOK_AGAIN), looks: LOOKS, note_too: false });
                        }
                        view.record = SignedIn::default();
                    }
                    on_window(epoch, move || {
                        *HANDED.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
                        crate::journal::publish_account(None, false);
                        note(format_args!("sign-in forgotten"));
                        crate::controller::with(|ctl| ctl.sign_out("", owner));
                    });
                }
                forgotten
            }
            Do::Keep(Keep::Note(kept_note)) => keep_note(paths, &kept_note),
            Do::Forget(Forget::Note { backend_id, session }) => note_waits(&backend_id, session) || forget_note(paths, &backend_id, session),
            Do::Forget(Forget::UnreadableNote { index }) => {
                // The view is locked to look and to note, never across Credential Manager's
                // own work (W7c item 13): this worker alone changes it.
                let unreadable = view().unreadable.contains(&index);
                if !unreadable {
                    true
                } else if vault::forget(paths, &note_slot(index)) {
                    view().unreadable.retain(|slot| *slot != index);
                    true
                } else {
                    false
                }
            }
            Do::Keep(Keep::DiagSchedule(schedule)) => {
                crate::diagnostics::keep_schedule(paths, Some(schedule));
                true
            }
            Do::Forget(Forget::DiagSchedule) => {
                crate::diagnostics::keep_schedule(paths, None);
                true
            }
            Do::Forget(Forget::Diagnostics) => match on_window_settled(epoch, crate::diagnostics::forget_choice) {
                Done::All => true,
                stopped => return stopped,
            },
            Do::Journal(journal) => match do_journal(epoch, journal) {
                Done::All => true,
                stopped => return stopped,
            },
            Do::Ask(ask) => {
                dispatch(ask);
                true
            }
            // A check is begun after the list (`run`).
            Do::AppResult { .. } | Do::CheckMusic { .. } => true,
            Do::Hand(hand) => {
                let cause = cause.clone();
                let sharing = matches!(&hand, Hand::Login { .. }).then(|| shared_entry(paths)).flatten();
                let saved = view().record.saved.clone().as_ref().and_then(read_saved);
                let recap = crate::journal::kept_recap_switch(paths, saved.as_ref());
                on_window(epoch, move || hand_over(hand, &cause, sharing, recap));
                true
            }
            Do::Show(shown) => {
                on_window(epoch, move || show(shown));
                true
            }
        };
        if !held {
            note(format_args!("a keep or forget did not hold: nothing after it is done"));
            return Done::NotKept;
        }
    }
    Done::All
}

/// Runs `job` on the window's thread and waits for it there to be done (or not, if this
/// list's epoch has passed by the time it is reached). Says whether it ran.
fn on_window(epoch: u64, job: impl FnOnce() + Send + 'static) -> bool {
    let (done, finished) = mpsc::channel();
    let posted = slint::invoke_from_event_loop(move || {
        let ran = epoch == epoch_now() && !QUITTING.load(Ordering::SeqCst);
        if ran {
            job();
        }
        let _ = done.send(ran);
    });
    if posted.is_err() {
        return false;
    }
    loop {
        match finished.recv_timeout(WINDOW_WAIT) {
            Ok(ran) => return ran,
            Err(RecvTimeoutError::Timeout) if !QUITTING.load(Ordering::SeqCst) => {}
            Err(_) => return false,
        }
    }
}

/// The same, for what is not part of any list.
fn window_now(job: impl FnOnce() + Send + 'static) {
    let _ = slint::invoke_from_event_loop(job);
}

/// The journal's part: done by the journal on the window's thread (it lives there); what it
/// changes on its disk is waited for here before the next thing, **for its real result**: a
/// change not made within the wait, or whose writer went, is not done, and nothing after it
/// is (W7c item 11). A read is answered by the journal's reader itself.
fn do_journal(epoch: u64, journal: JournalDo) -> Done {
    let taken = match &journal {
        JournalDo::Taken { account, life, .. } => Some((*account, *life)),
        _ => None,
    };
    let (handed, receipt) = mpsc::channel();
    let ran = on_window(epoch, move || {
        let answered = crate::journal::handle_client(journal, tell);
        let receipt = match answered {
            Ok(receipt) => receipt.map(Some),
            Err(JournalDo::ReadDiagnostics { read }) => {
                crate::diagnostics::read(read, tell);
                None
            }
            Err(_) => Some(None),
        };
        let _ = handed.send(receipt);
    });
    if !ran {
        return Done::Stopped;
    }
    match receipt.recv() {
        // A read: nothing to wait for here.
        Ok(None) => Done::All,
        // The writer says `()` only once the change is on its disk.
        Ok(Some(Some(change))) if settled(&change, SETTLE_WAIT, |()| true) => {
            if let Some((account, life)) = taken {
                crate::controller::post(move |ctl| {
                    if epoch == epoch_now() && !QUITTING.load(Ordering::SeqCst) {
                        ctl.shared_journal_taken(account, life);
                        crate::listening::journal_taken(ctl, account, life);
                    }
                });
            }
            Done::All
        }
        _ => Done::Stopped,
    }
}

fn do_recap_journal(epoch: u64, journal: RecapJournalDo, decision: u64) -> Done {
    let taken = match &journal {
        RecapJournalDo::Taken { account, life, .. } => Some((*account, *life)),
        _ => None,
    };
    let (handed, receipt) = mpsc::channel();
    if !on_window(epoch, move || { let _ = handed.send(crate::journal::handle_recap_decided(journal, decision, tell)); }) {
        return Done::Stopped;
    }
    match receipt.recv() {
        Ok(None) => Done::All,
        Ok(Some(change)) if settled(&change, SETTLE_WAIT, |()| true) => {
            if let Some((account, life)) = taken {
                crate::controller::post(move |ctl| {
                    if epoch == epoch_now() && !QUITTING.load(Ordering::SeqCst) {
                        ctl.shared_journal_taken(account, life);
                        crate::listening::journal_taken(ctl, account, life);
                    }
                });
            }
            Done::All
        }
        _ => Done::Stopped,
    }
}

thread_local! {
    static RECAP_OFFERED: std::cell::Cell<Option<(JournalAccount, u64)>> = const { std::cell::Cell::new(None) };
    static RECAP_ROW: std::cell::Cell<Option<RecapRow>> = const { std::cell::Cell::new(None) };
}

/// C54: what the one Settings row for the recap notice shows, from core's status alone.
#[derive(Debug, PartialEq, Eq)]
struct RecapRowShown {
    /// Empty while this server offers no recap notice: the row is not drawn.
    words: &'static str,
    readable: bool,
    /// The notice's text as accepted, read with Done; empty unless core says accepted.
    accepted: &'static str,
}

fn recap_row_shown(row: Option<RecapRow>) -> RecapRowShown {
    let accepted = account::Notice::RECAP_TEXT.split_once("\n\n").map_or("", |(_, body)| body);
    RecapRowShown {
        words: row.map_or("", RecapRow::words),
        readable: row.is_some_and(RecapRow::readable),
        accepted: if row == Some(RecapRow::Accepted) { accepted } else { "" },
    }
}

thread_local! {
    static ABOUT_VISIBLE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static DECEMBER_VISIBLE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static RECAP_FOCUSED: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
}

fn demand(source: &'static std::thread::LocalKey<std::cell::Cell<bool>>, visible: bool) {
    let wanted = || crate::listening::recap_wanted(ABOUT_VISIBLE.get(), DECEMBER_VISIBLE.get(), RECAP_FOCUSED.get());
    let before = wanted();
    source.set(visible);
    if before != wanted() {
        tell(Happened::Recap(if before { RecapInput::Unwanted } else { RecapInput::Wanted }));
    }
}

pub(crate) fn december_wanted(visible: bool) { demand(&DECEMBER_VISIBLE, visible); }

/// Whether the window shows the About section, where the recap row is (C54).
fn recap_row_in_view(route: &str, tab: i32) -> bool {
    route == "settings" && tab == ABOUT_TAB
}

/// Settings' About section, as `ui/pages.slint` numbers it.
const ABOUT_TAB: i32 = 5;

#[derive(Debug, PartialEq, Eq)]
enum RecapOpens { Offered, Accepted, Nothing }

fn read_opens(row: Option<RecapRow>) -> RecapOpens {
    match row {
        Some(RecapRow::Offered) => RecapOpens::Offered,
        Some(RecapRow::Accepted) => RecapOpens::Accepted,
        _ => RecapOpens::Nothing,
    }
}

/// A2: the press of that name (as the bridge names them), from the window.
pub(crate) fn recap_press_of(name: &str) -> Option<RecapPress> {
    serde_json::from_value(serde_json::Value::String(name.to_owned())).ok()
}

/// A2: what the window shows of core's view at a server that takes choices, each field as core
/// gives it; nothing decided here. `None`: nothing of it (the window as before A2).
#[derive(Debug, Default, PartialEq, Eq)]
struct RecapChoiceShown {
    shown: bool,
    notice: bool,
    working: bool,
    title: &'static str,
    body: &'static str,
    ok: &'static str,
    switch_off: &'static str,
    read: &'static str,
    /// On the notice: Saving… while a press is out, else the line after one not saved.
    notice_status: &'static str,
    known: bool,
    on: bool,
    on_word: &'static str,
    off_word: &'static str,
    recording_row: &'static str,
    /// Under the recording switch: its sentence, then Saving…, the line (when the notice is
    /// not there to carry it) and why the state is not known, each on its own line.
    recording_detail: String,
    comparisons_shown: bool,
    comparisons_in: bool,
    comparisons_row: &'static str,
    /// The text "Read what is recorded" opens, under the page's own title.
    recorded: &'static str,
    /// The name of the Settings row that opens it: the text's own heading, as on the phone.
    recorded_title: &'static str,
}

fn recap_choice_shown(view: Option<&RecapChoiceView>) -> RecapChoiceShown {
    let Some(view) = view else { return RecapChoiceShown::default(); };
    let words = view.words;
    let saving = view.working.then_some(words.saving);
    let recording_detail = [Some(words.recording_line), saving, view.line.filter(|_| !view.notice_wanted), view.unknown_line]
        .into_iter().flatten().collect::<Vec<_>>().join("\n");
    RecapChoiceShown {
        shown: true,
        notice: view.notice_wanted,
        working: view.working,
        title: words.title,
        body: words.body,
        ok: words.ok,
        switch_off: words.switch_off,
        read: words.read,
        notice_status: saving.or(view.line).unwrap_or(""),
        known: view.switch_on.is_some(),
        on: view.switch_on == Some(true),
        on_word: words.on,
        off_word: words.off,
        recording_row: words.recording_row,
        recording_detail,
        comparisons_shown: view.comparisons.is_some(),
        comparisons_in: view.comparisons == Some(true),
        comparisons_row: words.comparisons_row,
        recorded: words.recorded.split_once("\n\n").map_or(words.recorded, |(_, body)| body),
        recorded_title: words.recorded.split_once("\n\n").map_or("", |(heading, _)| heading),
    }
}

/// A2: the text "Read what is recorded" opens, for a test.
#[cfg(test)]
pub(crate) fn recap_choice_shown_recorded(view: &RecapChoiceView) -> &'static str {
    recap_choice_shown(Some(view)).recorded
}

/// A2: core's view put on the window. The notice comes up only while the journal records for
/// the account, as the old one did (`recording`).
pub(crate) fn put_recap_choice(ui: &ui::MainWindow, view: Option<&RecapChoiceView>, recording: bool) {
    let shown = recap_choice_shown(view);
    let choice = ui.global::<ui::RecapChoice>();
    choice.set_shown(shown.shown);
    choice.set_notice(shown.notice && recording);
    choice.set_working(shown.working);
    choice.set_title(shown.title.into());
    choice.set_body(shown.body.into());
    choice.set_ok(shown.ok.into());
    choice.set_switch_off(shown.switch_off.into());
    choice.set_read(shown.read.into());
    choice.set_recorded_title(shown.recorded_title.into());
    choice.set_notice_status(shown.notice_status.into());
    choice.set_known(shown.known);
    choice.set_on(shown.on);
    choice.set_on_word(shown.on_word.into());
    choice.set_off_word(shown.off_word.into());
    choice.set_recording_row(shown.recording_row.into());
    choice.set_recording_detail(shown.recording_detail.into());
    choice.set_comparisons_shown(shown.comparisons_shown);
    choice.set_comparisons_in(shown.comparisons_in);
    choice.set_comparisons_row(shown.comparisons_row.into());
    crate::controller::with(crate::listening::recap_changed);
}

fn show_recap(status: Option<RecapStatus>, choice: Option<RecapChoiceView>) {
    #[cfg(test)]
    RECAP_SHOWN.fetch_add(1, Ordering::SeqCst);
    crate::journal::recap_confirmed(status.as_ref());
    crate::controller::with(|ctl| {
        let app = ctl.ui.global::<ui::App>();
        let settings = ctl.ui.global::<ui::Settings>();
        settings.set_listening_history_full(status.as_ref().is_some_and(|status| status.account_full));
        put_recap_choice(&ctl.ui, choice.as_ref(), crate::journal::recording());
        let row = status.as_ref().and_then(RecapStatus::row);
        RECAP_ROW.set(row);
        let mut shown = recap_row_shown(row);
        // A2: at a server that takes choices, "Read what is recorded" opens the same page.
        if choice.is_some() { shown.accepted = recap_choice_shown(choice.as_ref()).recorded; }
        settings.set_recap_row(shown.words.into());
        settings.set_recap_row_readable(shown.readable);
        let listening = ctl.ui.global::<ui::Listening>();
        listening.set_recap_accepted(shown.accepted.into());
        if shown.accepted.is_empty() && listening.get_page() == "recap" {
            crate::listening::dismiss(&ctl.ui);
        }
        let pending = status.as_ref().and_then(|status| Some((status, status.notice?)));
        if let Some((status, text)) = pending {
            let (heading, body) = text.split_once("\n\n").unwrap_or(("", text));
            app.set_recap_title(heading.into());
            app.set_recap_text(body.into());
            app.set_recap_accepting(status.accepting);
            app.set_recap_words(status.words.unwrap_or_default().into());
            let account = (status.account, status.life);
            if crate::journal::recording() && RECAP_OFFERED.get() != Some(account) {
                RECAP_OFFERED.set(Some(account));
                app.set_recap_open(true);
            }
        } else {
            if status.as_ref().is_some_and(|status| status.confirmed) { RECAP_OFFERED.set(None); }
            app.set_recap_open(false);
            app.set_recap_text("".into());
        }
    });
}

// ---- keeping ---------------------------------------------------------------------------------------

fn notice_path(paths: &config::Paths) -> std::path::PathBuf {
    paths.settings.with_file_name("nexus-notices-seen.json")
}

fn read_notices(paths: &config::Paths) -> Vec<NoticeSeen> {
    std::fs::read(notice_path(paths)).ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
}

fn keep_notices(paths: &config::Paths, seen: &[NoticeSeen]) -> bool {
    serde_json::to_vec(seen).ok().is_some_and(|bytes| config::write_surely(&notice_path(paths), &bytes).is_ok())
}

/// What signing in left, put in place whole, in one step, with the folder it is for and where
/// its music login was handed. Then the journal and Diagnostics are told who is signed in.
fn keep_saved(paths: &config::Paths, epoch: u64, saved: Saved, cause: &Cause) -> bool {
    let Ok(value) = serde_json::to_value(&saved) else { return false };
    let before = view().record.clone();
    let music = saved.music.as_ref();
    let same_music = before.saved.as_ref().and_then(|was| was.get("music")) == value.get("music");
    let handed_at = match cause {
        Cause::Answer(url) if music.is_some() && !same_music => url.clone(),
        _ if music.is_some() => before.handed_at.clone(),
        _ => String::new(),
    };
    // With no music login there is nothing of theirs to keep here yet.
    let folder = if music.is_some() { config::person_folder(&saved.backend_id, saved.account.get()) } else { String::new() };
    let record = SignedIn { saved: Some(value), folder, handed_at };
    let Ok(text) = serde_json::to_string(&record).map(Zeroizing::new) else { return false };
    if let Some(account) = saved.highest_recording_acknowledgement() {
        let mut seen = read_notices(paths);
        if !seen.contains(&account) {
            seen.push(account);
            let _ = keep_notices(paths, &seen);
        }
    }
    if !vault::write(paths, SIGNED_IN, &text) {
        return false;
    }
    note(format_args!("kept session={} music={}", saved.session.is_some(), saved.music.is_some()));
    // Signed in anew: what was signed out before it is replaced, and not looked at again.
    let before = {
        let mut view = view();
        view.record = record;
        view.signed_out.take()
    };
    before.into_iter().for_each(|before| forget_waiting_note(paths, before));
    let recap = crate::journal::kept_recap_switch(paths, Some(&saved));
    on_window(epoch, move || crate::journal::publish_account(Some(&saved), recap));
    true
}

/// A sign-out the backend has not taken: in its own slot (the one it had, else a free one).
fn keep_note(paths: &config::Paths, kept_note: &Note) -> bool {
    let (backend_id, session) = kept_note.key();
    let key = (backend_id.to_string(), session);
    // Locked to choose the slot and to note it, never across the write (W7c item 13).
    let slot = {
        let view = view();
        view.slots.iter().position(|slot| slot.as_ref() == Some(&key)).or_else(|| (0..NOTE_SLOTS).find(|slot| view.slots[*slot].is_none() && !view.unreadable.contains(slot)))
    };
    let Some(slot) = slot else { return false };
    let Ok(text) = serde_json::to_string(kept_note) else { return false };
    if !vault::write(paths, &note_slot(slot), &text) {
        return false;
    }
    view().slots[slot] = Some(key);
    note(format_args!("sign-out note kept"));
    true
}

fn forget_note(paths: &config::Paths, backend_id: &str, session: u64) -> bool {
    let slot = view().slots.iter().position(|slot| slot.as_ref().is_some_and(|(backend, kept)| backend == backend_id && *kept == session));
    let Some(slot) = slot else { return true };
    if !vault::forget(paths, &note_slot(slot)) {
        return false;
    }
    view().slots[slot] = None;
    note(format_args!("sign-out note forgotten"));
    true
}

/// Whether the note of this session is to stay until the second look at its sign-in.
fn note_waits(backend_id: &str, session: u64) -> bool {
    let mut view = view();
    let Some(out) = view.signed_out.as_mut().filter(|out| out.who.backend_id == backend_id && out.who.session == Some(session)) else { return false };
    out.note_too = true;
    true
}

/// The note of a sign-out that now holds, if core has said to forget it. (One that cannot be
/// forgotten is told once more by the next start, and undoes no later sign-in.)
fn forget_waiting_note(paths: &config::Paths, out: SignedOut) {
    if let (true, Some(session)) = (out.note_too, out.who.session)
        && !forget_note(paths, &out.who.backend_id, session)
    {
        note(format_args!("sign-out note could not be forgotten: the next start does"));
    }
}

/// The look at a sign-in forgotten a moment ago, on the worker. (The view is locked to look and
/// to note, never across Credential Manager's own work.)
fn look_again(paths: &config::Paths) {
    let Some(who) = view().signed_out.as_ref().map(|out| out.who.clone()) else { return };
    // What does not read as anyone's is what is left of the one forgotten.
    let ours = |text: &str| serde_json::from_str::<SignedIn>(text).ok().as_ref().and_then(whose).is_none_or(|there| there == who);
    if vault::forget_again(paths, SIGNED_IN, ours) {
        let out = view().signed_out.take();
        out.into_iter().for_each(|out| forget_waiting_note(paths, out));
        return;
    }
    note(format_args!("a sign-in forgotten was not found gone: forgotten again, and looked at again"));
    if let Some(out) = view().signed_out.as_mut() {
        out.looks -= 1;
        out.due = (out.looks > 0).then(|| Instant::now() + LOOK_AGAIN);
    }
}

// ---- asking ------------------------------------------------------------------------------------

/// The local two-backend walk pauses one Devices request after TLS, before asking core.
fn wait_for_devices_grant_for_tests() {
    let Some(path) = super::test_var("NEXUS_TEST_DEVICES_GRANT") else { return };
    if std::fs::remove_file(&path).is_err() {
        return;
    }
    let _ = std::fs::write(format!("{path}.queued"), "");
    let until = Instant::now() + Duration::from_secs(5);
    while Instant::now() < until && !QUITTING.load(Ordering::SeqCst)
        && std::fs::remove_file(format!("{path}.release")).is_err()
    {
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Sends one ask, on a thread of its own. **Its send is granted by the machine immediately
/// before the request's first byte goes** (`call::send`'s `grant`): not waited for any more
/// (Offline, a sign-out, a newer press, the app ending), it goes unsent and nothing is told.
/// Its answer or failure is told if the machine still waits for it.
fn dispatch(ask: Ask) {
    let (id, url, app_request) = (ask.id, ask.url.clone(), ask.app_request);
    let delay = {
        let mut machine = machine();
        machine.asks.insert(id, url.clone());
        machine.started_at.map(|at| (at + START_AFTER).saturating_duration_since(Instant::now())).unwrap_or_default()
    };
    let deadline = super::test_ms("NEXUS_TEST_DEADLINE_MS").unwrap_or(Duration::from_millis(ask.within_ms));
    let started = std::thread::Builder::new().name("nexus-ask".into()).spawn(move || {
        if !delay.is_zero() && wait_or_quit(delay) {
            return;
        }
        if !registered(id, app_request) {
            note(format_args!("ask {id} dropped unsent"));
            cancel_ask(id, app_request);
            return;
        }
        if url.ends_with(proto::HELLO) {
            super::hold_for_tests();
        }
        let request = call::Request {
            get: ask.method == Method::Get,
            url: &ask.url,
            authorization: ask.authorization.as_ref().map(|hidden| hidden.expose()),
            body: ask.body.as_ref().map(|hidden| hidden.expose()),
            max_body: ask.max_body,
        };
        note(format_args!("dispatch ask{id}"));
        let sent = super::clock::Point::now();
        let grant = |write: &mut dyn FnMut()| grant_then(id, app_request, &url, write);
        let active = || ask_active(id, app_request, &url);
        let identified = |backend| {
            if !url.ends_with(nexus_core::nexus::lyrics::PATH) || active() {
                tell(Happened::ResponseHead { ask: id, backend });
            }
        };
        // The session may retire Pending before the child process ends.
        // Only this ask's own grant can give its cleanup terminal authority.
        let stats = app_request.and_then(app_calls::stats_attempt);
        let answer = call::send(&request, deadline, &grant, &active, &identified);
        let received = super::clock::Point::now();
        if let Some(stats) = stats { stats.ended(id); }
        drop(ask);
        ask_ended(id, app_request, url, answer, sent, received);
    });
    if started.is_err() {
        tell(Happened::Failed { ask: id, failure: Failure { how: core::How::Connect, inside: None, permission: None } });
    }
}

/// The ask may still go: the app not ending; for an app call, Offline off and its caller still
/// waiting in the session it was made for; and core still holding the ask.
fn registered(id: u64, app_request: Option<u64>) -> bool {
    let machine = machine();
    !QUITTING.load(Ordering::SeqCst)
        && app_request.is_none_or(|request| !OFFLINE.load(Ordering::SeqCst)
            && app_calls::waiting(request, &machine))
        && machine.client.knows_ask(id)
}

fn ask_active(id: u64, app_request: Option<u64>, url: &str) -> bool {
    // A header or refusal can also arrive between the caller revoking its
    // lyric read and the machine receiving AppCancelled. Discard it too.
    if url.ends_with(nexus_core::nexus::lyrics::PATH) {
        return registered(id, app_request);
    }
    !QUITTING.load(Ordering::SeqCst) && machine().client.knows_ask(id)
}

/// The write permit, sampled immediately before the request's first byte: granted by core, and
/// the write begun, **under the machine's lock** (so nothing core does can come between them).
fn grant_then(id: u64, app_request: Option<u64>, url: &str, write: &mut dyn FnMut()) -> bool {
    if url.ends_with(nexus_core::nexus::account::LIST_DEVICES) {
        wait_for_devices_grant_for_tests();
    }
    let mut machine = machine();
    let now = live::now_ms();
    sample_boundaries(&mut machine, now);
    let allowed = !OFFLINE.load(Ordering::SeqCst) && !QUITTING.load(Ordering::SeqCst)
        && match app_request {
            Some(request) => app_calls::grant(request, &mut machine, id, now),
            None => machine.client.grant_ask(id, now),
        };
    if allowed {
        write();
    }
    allowed
}

// A local stats withdrawal must retire the app request first. A bare
// AskCancelled would make core count the local decision as a network failure.
// A regular epoch denial stays with core, which can re-hold the same request.
fn cancel_ask(id: u64, request: Option<u64>) {
    if let Some(request) = request
        && app_calls::stats_attempt(request).is_some_and(|attempt| attempt.withdrawn()) {
        tell(Happened::AppCancelled { request });
    }
    tell(Happened::AskCancelled { ask: id });
}

/// What the ask thread does with how its ask ended: tells core, and nothing more (L1). **It
/// never completes, demotes or replaces an app call's result**: an ask not sent, refused at the
/// write, or whose answer is not wanted any more is settled by core in the step it is told of
/// (or already was, in the step that retired it); the effect worker hands on what core gave.
fn ask_ended(id: u64, app_request: Option<u64>, url: String, answer: call::Answer, sent: super::clock::Point, received: super::clock::Point) {
    match answer {
        Ok(call::Reply { status, body, server_ms, backend }) => {
            if !ask_active(id, app_request, &url) {
                note(format_args!("ask {id} answer dropped"));
                cancel_ask(id, app_request);
                return;
            }
            if let Some(request) = app_request {
                let clock = server_ms.and_then(|ms| super::clock::Observation::measure(ms, sent, received));
                app_calls::stage(request, status, &body, clock);
            }
            let hello = request_hello(&url, status, &body);
            let current = told(Happened::Answered { ask: id, status, body: AnswerBody::new(body.to_vec()).with_backend(backend) }).unwrap_or(false);
            if current && url.ends_with(proto::HELLO) {
                super::hold_result_for_tests(hello.is_some());
                window_now(move || {
                    super::observed_check(&url, Some(hello.is_some()));
                    if let Some(hello) = hello
                        && let Some(origin) = url.strip_suffix(proto::HELLO)
                    {
                        crate::diagnostics::publish_hello(origin, &hello);
                    }
                });
            }
        }
        Err(call::Unsent::Refused) => {
            REFUSED_AT_SEND.fetch_add(1, Ordering::SeqCst);
            note(format_args!("ask {id} refused at the send"));
            // C61, L1: core held the call again for its check, or settles it in this step
            // (its re-holds spent, or refused for good): never ended here.
            cancel_ask(id, app_request);
        }
        Err(call::Unsent::Failed(how)) => {
            if registered(id, app_request) {
                let current = told(Happened::Failed { ask: id, failure: Failure { how, inside: None, permission: None } }).unwrap_or(false);
                if current && url.ends_with(proto::HELLO) {
                    window_now(move || super::observed_check(&url, None));
                }
            } else {
                cancel_ask(id, app_request);
            }
        }
    }
}

/// `hello`'s answer, read as the machine reads it, for Diagnostics' default.
fn request_hello(url: &str, status: u16, body: &[u8]) -> Option<proto::Hello> {
    if !url.ends_with(proto::HELLO) {
        return None;
    }
    match proto::classify(status, body) {
        proto::Found::Backend(hello) => Some(hello),
        _ => None,
    }
}

// ---- the player ------------------------------------------------------------------------------------

/// Hands the player what the machine says: a music login to use, or one to send nothing more
/// with. **The music server's address is checked as one the backend handed over** (design
/// 7.1), by the request that actually handed it (at a start, the one recorded with it): one
/// under the Nexus server's own paths is never used, here or at any later start.
fn shared_entry(paths: &config::Paths) -> Option<crate::sync::shared::Entry> {
    use nexus_core::nexus::{proto::BackendId, write::Scope};
    let saved = read_saved(view().record.saved.as_ref()?)?;
    let scope = Scope {
        backend: BackendId::from_hex(&saved.backend_id)?,
        account: saved.account,
        device: account::DeviceId::new(saved.device)?,
        restore: saved.restore,
    };
    Some(crate::sync::shared::Entry::inspect(&paths.settings, scope, saved.life))
}

pub(super) fn music_hand_is_current(handed: (u64, u64)) -> bool {
    *HANDED.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) == Some(handed)
}

fn hand_over(hand: Hand, cause: &Cause, sharing: Option<crate::sync::shared::Entry>, recap: bool) {
    match hand {
        Hand::Login { login, generation } => {
            let record = view().record.clone();
            let text = |key: &str| record.saved.as_ref().and_then(|saved| saved.get(key)).and_then(|value| value.as_str()).unwrap_or_default().to_string();
            let (nexus, email) = (text("nexus"), text("email"));
            let handed_at = match cause {
                Cause::Answer(url) => url.clone(),
                _ => record.handed_at.clone(),
            };
            let checked = account::NexusOrigin::typed(&nexus).map_err(|_| None).and_then(|origin| {
                let sent = Address::parse(&handed_at).map_err(|_| None)?;
                login.address.handed_over(&origin, HandoverSource::DeviceTokenAnswer(&sent)).map_err(Some)
            });
            if let Err(why) = checked {
                note(format_args!("music address not used: {}", why.as_ref().map_or("no request recorded", |why| why.reason())));
                *HANDED.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
                crate::controller::with(|ctl| {
                    ctl.leave_player("");
                    ctl.toast(why.map_or_else(|| "The music server's address this account was given can't be used.".to_string(), |why| why.handover_words().to_string()));
                });
                return;
            }
            *HANDED.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some((login.count, generation));
            let music = kept_music(&login);
            let handed = (music.count, generation);
            let folder = record.folder.clone();
            note(format_args!("music login handed, number {}", music.count));
            // The player can restore a local queue as soon as it receives this login.
            // Publish the kept account first so the queue can retain its interrupted play.
            let saved = record.saved.as_ref().and_then(read_saved);
            crate::journal::publish_account(saved.as_ref(), recap);
            crate::controller::with(|ctl| {
                if ctl.client().is_some() && ctl.account() == folder {
                    ctl.music_login_renewed(&music, (music.count, generation));
                } else {
                    let fresh_sign_in = matches!(cause, Cause::Answer(url) if url.ends_with(account::SIGN_IN));
                    ctl.hand_profile(sharing, music, handed, folder, nexus, email, fresh_sign_in);
                }
            });
        }
        Hand::NoLogin { generation } => {
            // No music login now: the old one leaves the player. What is on this PC is not
            // touched.
            note(format_args!("no music login, generation {generation}"));
            *HANDED.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
            // (The player's alone: who is signed in is published from what is kept.)
            crate::controller::with(|ctl| ctl.leave_player(""));
        }
        Hand::Refused { count, generation } => {
            note(format_args!("music login set aside, number {count}"));
            crate::controller::with(|ctl| ctl.music_set_aside(count, generation));
        }
    }
}

// ---- the screens ---------------------------------------------------------------------------------

/// The window's thread ends (C55): the form's countdown goes now.
pub(super) fn end_window_thread() {
    drop(WAIT.with(|slot| slot.borrow_mut().take()));
}

thread_local! {
    /// The countdown the form shows for the core's "come back in N seconds".
    static WAIT: std::cell::RefCell<Option<slint::Timer>> = const { std::cell::RefCell::new(None) };
    static PASSWORD_RESULT: std::cell::Cell<(u64, PasswordState)> = const { std::cell::Cell::new((0, PasswordState::Idle)) };
}

fn login_lines(form: &core::SignInShown) -> (&str, &str) {
    if form.state.is_error() {
        (&form.words, "")
    } else {
        ("", &form.words)
    }
}

/// Shows what the machine says is to be shown (on the window's thread).
fn show(shown: Shown) {
    let Some(ui) = crate::controller::with(|ctl| ctl.ui.as_weak()).and_then(|weak| weak.upgrade()) else { return };
    let app = ui.global::<ui::App>();
    let settings = ui.global::<ui::Settings>();
    app.set_nexus_starting(false);
    let form = &shown.sign_in;
    let failed = app.get_login_busy() && form.state.is_error();
    app.set_login_busy(form.state == SignInState::Working);
    // It may be this version that can't sign in: is there a newer one by now?
    if failed {
        crate::controller::with(|ctl| ctl.look_for_an_update_again());
    }
    let (error, note) = login_lines(form);
    let expired = form.wait_s.is_some() && app.get_login_wait() == 0 && WAIT.with(|slot| slot.borrow().is_some());
    app.set_login_error(if expired { "" } else { error }.into());
    app.set_login_note(note.into());
    if !form.address.is_empty() {
        app.set_nexus_address(form.address.as_str().into());
    }
    if !form.email.is_empty() {
        app.set_nexus_email(form.email.as_str().into());
    }
    // "Come back in N seconds": the form disables its button and counts down; the person
    // presses again. Nothing tries again by itself. When it reaches nought the words go too.
    match form.wait_s {
        Some(seconds) if WAIT.with(|slot| slot.borrow().is_none()) => {
            app.set_login_wait(seconds as i32);
            let weak = ui.as_weak();
            let timer = slint::Timer::default();
            timer.start(slint::TimerMode::Repeated, Duration::from_secs(1), move || {
                let Some(ui) = weak.upgrade() else { return };
                let app = ui.global::<ui::App>();
                let left = app.get_login_wait() - 1;
                app.set_login_wait(left.max(0));
                if left <= 0 {
                    app.set_login_error("".into());
                    WAIT.with(|slot| {
                        if let Some(timer) = slot.borrow().as_ref() {
                            timer.stop();
                        }
                    });
                }
            });
            WAIT.with(|slot| *slot.borrow_mut() = Some(timer));
        }
        None => {
            WAIT.with(|slot| slot.borrow_mut().take());
            app.set_login_wait(0);
        }
        _ => {}
    }
    // Signed in, whatever the player holds (MUST 12): the screen for an account with no music
    // login yet is the machine's state, not the player's.
    app.set_nexus_signed_in(shown.screen == Screen::SignedIn);
    app.set_nexus_plays(shown.plays);
    // Signed out with music still held ("the server's data was put back"): the player goes
    // on, and the Account row offers the sign-in screen.
    app.set_nexus_sign_in_wanted(shown.screen == Screen::SignIn && shown.plays);
    if shown.screen != Screen::SignIn {
        app.set_show_sign_in(false);
    }
    settings.set_nexus_row(shown.row.as_str().into());
    settings.set_nexus_who(shown.who.clone().unwrap_or_default().into());
    settings.set_nexus_signed_in_as(shown.signed_in_as.clone().unwrap_or_default().into());
    let music_message = shown.music.as_deref().unwrap_or_default();
    let was_on = MUSIC_NOTICE_ON.swap(shown.music_needs_attention, Ordering::SeqCst);
    let told = music_notice_due(was_on, shown.music_needs_attention, settings.get_nexus_music() != music_message) && app.get_signed_in();
    let unseen = told && crate::controller::with(|ctl| { ctl.toast_note(music_message); !ctl.window_shown() }).unwrap_or(false);
    MUSIC_NOTICE_OWED.store(music_notice_owed(MUSIC_NOTICE_OWED.load(Ordering::SeqCst), unseen, shown.music_needs_attention), Ordering::SeqCst);
    let refused = shown.car.is_some();
    if crate::offline::MUSIC_REFUSED.swap(refused, Ordering::SeqCst) != refused {
        crate::controller::with(|ctl| ctl.sync_offline());
    }
    settings.set_nexus_music(music_message.into());
    let rows: Vec<ui::DeviceRow> = shown
        .devices
        .rows
        .iter()
        .map(|row| ui::DeviceRow {
            id: row.id.to_string().into(),
            name: row.name.as_str().into(),
            detail: format!("{}. {}", if row.kind == DeviceKind::Pc { "PC" } else { "Phone" }, row.seen).into(),
            here: row.this_one,
            can_force_out: row.can_force_out && !row.working,
        })
        .collect();
    settings.set_devices(ModelRc::new(VecModel::from(rows)));
    settings.set_devices_busy(shown.devices.state == ListState::Working || shown.devices.rows.iter().any(|row| row.working));
    settings.set_devices_note(shown.devices.words.as_str().into());
    if crate::link::enabled() {
        crate::controller::with(|ctl| ctl.link_devices(&shown.devices.rows));
    }
    settings.set_password_busy(shown.password.state == PasswordState::Working);
    settings.set_password_changed(shown.password.state == PasswordState::Changed);
    let result = (shown.password.attempt, shown.password.state);
    if PASSWORD_RESULT.with(|last| last.replace(result)) != result && !shown.password.words.is_empty() {
        crate::controller::with(|ctl| ctl.toast(shown.password.words.as_str()));
    }
    let recording = shown.recording_notice_version.map(account::Notice::recording_at);
    let recording_body = recording.as_ref()
        .and_then(|notice| notice.as_str().split_once("\n\n").map(|(_, body)| body))
        .unwrap_or_default();
    let recording_body = if shown.recording_notice_last_known && !recording_body.is_empty() {
        format!("Last known version\n\n{recording_body}")
    } else {
        recording_body.to_owned()
    };
    ui.global::<ui::Listening>().set_recording_notice(recording_body.into());
    // What this server records (13.6): shown whole, in a surface of its own that scrolls,
    // for as long as the machine holds it as not seen; seen only by the person's press (W7c
    // item 10). Whatever sign-in it comes with, the same words included.
    let notice = shown.notice.unwrap_or_default();
    if app.get_nexus_notice() != notice.as_str() {
        app.set_nexus_notice(notice.into());
    }
}

#[cfg(test)]
mod offhold_tests;

#[cfg(test)]
mod failed_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use nexus_core::nexus::proto::Version;

    // C54: one obvious place for the yearly-recap notice. Its row says core's state in the
    // phone's words and opens the form that state names; the notice OK'd at sign-in keeps its
    // own name; no second row on the Account page can disagree with it.
    #[test]
    fn the_recap_row_says_and_opens_what_core_says() {
        let none = recap_row_shown(None);
        assert_eq!(none, RecapRowShown { words: "", readable: false, accepted: "" }, "no row on a server without the notice");
        let checking = recap_row_shown(Some(RecapRow::Checking));
        assert_eq!((checking.words, checking.readable, checking.accepted), ("Checking for a recording notice…", false, ""));
        let offered = recap_row_shown(Some(RecapRow::Offered));
        assert_eq!((offered.words, offered.readable, offered.accepted), ("New recording notice. Read it when you are ready.", true, ""));
        let accepted = recap_row_shown(Some(RecapRow::Accepted));
        assert_eq!((accepted.words, accepted.readable), ("Yearly recap recording accepted.", true));
        assert!(accepted.accepted.starts_with("This server records what you play"), "the accepted text, without its title");
        assert_eq!(read_opens(Some(RecapRow::Offered)), RecapOpens::Offered);
        assert_eq!(read_opens(Some(RecapRow::Accepted)), RecapOpens::Accepted);
        assert_eq!(read_opens(Some(RecapRow::Checking)), RecapOpens::Nothing);
        assert_eq!(read_opens(None), RecapOpens::Nothing);
        // C54 closing round: the endings of "checking" are core's words, with nothing to read.
        for row in [RecapRow::Offline, RecapRow::Unreached, RecapRow::Stranger, RecapRow::TooOld] {
            let shown = recap_row_shown(Some(row));
            assert_eq!((shown.words, shown.readable, shown.accepted), (row.words(), false, ""), "{row:?}");
            assert_eq!(read_opens(Some(row)), RecapOpens::Nothing, "{row:?}");
        }
    }

    /// C54 closing round: the About section coming into view, or the window coming to the
    /// front with it showing, only says "wanted"; core paces the asks. No timer here.
    #[test]
    fn the_about_section_in_view_only_says_wanted() {
        assert!(recap_row_in_view("settings", ABOUT_TAB));
        assert!(!recap_row_in_view("settings", 0) && !recap_row_in_view("home", ABOUT_TAB));
        let pages = include_str!("../../ui/pages.slint");
        let about = &pages[pages.find("if Settings.tab == 5 && !root.show-report: VerticalLayout {").expect("About is tab 5")..];
        assert!(about.lines().nth(1).unwrap().contains("init => { Settings.recap-row-wanted(); }"));
        let glue = include_str!("signin.rs");
        let wanted = glue.matches("RecapInput::Wanted").count();
        assert_eq!(wanted, 2 + 1, "forwarded from the section and the window's focus, and named in this test");
        // C64: "out of view" from the section leaving (another section, the report over it,
        // Settings closed) and from the window going to the background; nothing else.
        let unwanted = glue.matches("RecapInput::Unwanted").count();
        assert_eq!(unwanted, 2 + 1, "forwarded from the section and the window's focus, and named in this test");
        assert!(pages.contains("property <bool> recap-row-showing: Settings.tab == 5 && !self.show-report;"));
        assert!(pages.contains("changed recap-row-showing => { if !self.recap-row-showing { Settings.recap-row-unwanted(); } }"));
        let app = include_str!("../../ui/app.slint");
        assert!(app.contains("changed settings-page => { if !self.settings-page { Settings.recap-row-unwanted(); } }"));
    }

    fn setting_row<'a>(page: &'a str, title: &str) -> &'a str {
        let at = page.find(&format!("title: \"{title}\";")).unwrap_or_else(|| panic!("a row titled {title}"));
        let row = &page[..at];
        let start = row.rfind("SettingRow {").unwrap();
        let end = at + page[at..].find("\n                        }\n").unwrap();
        &page[start..end]
    }

    #[test]
    fn a_row_titled_as_a_notice_opens_that_notice_and_there_is_one_place_for_the_recap_notice() {
        let pages = include_str!("../../ui/pages.slint");
        let recap_heading = account::Notice::RECAP_TEXT.split_once("\n\n").unwrap().0;
        assert_eq!(recap_heading, "What this server records");
        // The row with the recap dialog's title opens the recap notice, in core's words.
        let recap = setting_row(pages, recap_heading);
        assert!(recap.contains("detail: Settings.recap-row;"), "{recap}");
        assert!(recap.contains("enabled: Settings.recap-row-readable;"), "{recap}");
        assert!(recap.contains("clicked => { Settings.read-recap-notice(); }"), "{recap}");
        assert!(!recap.contains("show-recording"), "{recap}");
        // The notice OK'd at sign-in, under the name it had there.
        let app = include_str!("../../ui/app.slint");
        assert!(app.contains("? \"What your Nexus server records\" :"));
        let older = setting_row(pages, "What your Nexus server records");
        assert!(older.contains("clicked => { Listening.show-recording(); }"), "{older}");
        // One row leads to each; no second recap row on the Account page.
        assert_eq!(pages.matches("Settings.read-recap-notice()").count(), 1);
        assert_eq!(pages.matches("Listening.show-recording()").count(), 1);
        assert!(!pages.contains("Listening history recording notice"));
        assert_eq!(pages.matches(&format!("title: \"{recap_heading}\";")).count(), 1);
        // Each Done page carries its own notice's title.
        let listening = include_str!("../../ui/listening.slint");
        assert!(listening.contains("Listening.page == \"recap\" ? \"What this server records\""));
        assert!(listening.contains("Listening.page == \"recording\" ? \"What your Nexus server records\""));
        assert!(listening.contains("text: Listening.page == \"recap\" ? Listening.recap-accepted : Listening.recording-notice;"));
    }

    // C54: the accepted text is set only from core's Accepted, and a "recap" page left open
    // when that ends (another account, signed out) is closed; the older notice's text is never
    // overwritten by the recap's.
    #[test]
    fn the_accepted_recap_text_comes_only_from_cores_accepted() {
        let source = include_str!("signin.rs");
        let show = &source[source.find("fn show_recap(").unwrap()..];
        let show = &show[..show.find("\n}\n").unwrap()];
        assert!(show.contains("let row = status.as_ref().and_then(RecapStatus::row);"));
        assert!(show.contains("listening.set_recap_accepted(shown.accepted.into());"));
        assert!(show.contains("if shown.accepted.is_empty() && listening.get_page() == \"recap\" {"));
        assert!(!show.contains("set_recording_notice"), "the older notice keeps its own text");
    }

    #[test]
    fn recap_lifecycle_counts_are_relative_to_the_turn_that_made_them() {
        let backend = proto::BackendId::from_bytes([42; 16]);
        let owner = JournalAccount { backend_id: backend, account: nexus_core::nexus::account::AccountId::new(3).unwrap() };
        let before = || Do::Journal(JournalDo::ResendAll { backend_id: backend });
        let after = || Do::Forget(Forget::Saved);
        let turn_one = recording_effects(vec![before(), after()], vec![
            RecapJournalDo::Refused { account: owner, life: 1, ids: Vec::new() },
            RecapJournalDo::ResendAll { backend_id: backend, after: 1 },
        ]);
        let turn_two = recording_effects(vec![before(), after()], vec![
            RecapJournalDo::LifeMoved { account: owner, life: 2, after: 1 },
        ]);
        let observed: Vec<_> = turn_one.chain(turn_two).map(|effect| match effect {
            TurnEffect::Ordinary(Do::Journal(..)) => "legacy",
            TurnEffect::Ordinary(Do::Forget(..)) => "forget",
            TurnEffect::Recap(RecapJournalDo::ResendAll { .. }) => "resend",
            TurnEffect::Recap(RecapJournalDo::LifeMoved { .. }) => "life",
            TurnEffect::Recap(RecapJournalDo::Refused { .. }) => "refused",
            _ => panic!("unexpected effect"),
        }).collect();
        assert_eq!(observed, ["legacy", "resend", "forget", "refused", "legacy", "life", "forget"]);
    }


    /// C34, the walk's second fault: a line tick that changed only the app session (core's
    /// "checking" turning by time) gave no list, so nothing was published and Stats kept
    /// "Couldn't reach" into the 15 s before a check. `queue_batch` itself, with a real client
    /// signed in: a step that changes the app session alone gives a list (counted by
    /// `made`; with no worker in a test nothing is sent), and the session is noted, so the same
    /// session again with nothing to do gives none.
    #[test]
    fn a_step_that_changes_only_the_app_session_gives_a_list() {
        assert!(gives_a_list(true, false, true) && !gives_a_list(true, false, false));
        let mut machine = Machine { client: Client::default(), epoch: 0, started: true, app: None, asks: HashMap::new(),
            started_at: None, made: 0, line: None, hold_wake_until: None, boundaries: boundaries::Sample::default(), session: None, recap: None, recap_choice: None, december_epoch: 0, held: None };
        let app = App { version: Version::parse("0.41.1").unwrap(), kind: DeviceKind::Pc, device_name: crate::config::device_name("") };
        let mut signed = saved();
        signed.notice = None;
        machine.client.start(app, Kept { saved: Some(signed), ..Kept::default() }, &given());
        let session = machine.client.app_session().expect("signed in");
        machine.session = Some(core::AppSession { checking: !session.checking, ..session });
        queue_batch(&mut machine, LineUpdate::default(), Cause::Other);
        assert_eq!(machine.made, 1, "only the session changed: a list, so it is published");
        assert_eq!(machine.session, Some(session), "noted");
        queue_batch(&mut machine, LineUpdate::default(), Cause::Other);
        assert_eq!(machine.made, 1, "nothing to do and the same session: no list");
    }

    /// A profile of its own, and nothing kept under the names a test reads (on Windows the
    /// store is the user's own, and these are the app's own names: the tests that use them are
    /// run one at a time, by the lock taken here, and the vault's own tests take turns with them).
    pub(super) fn profile(name: &str) -> (std::sync::MutexGuard<'static, ()>, std::path::PathBuf, config::Paths) {
        // One at a time: they share the driver's view of what is kept. Apart from the tests
        // that hold the window's loop, too: what the machine posts must not reach theirs.
        vault::take_turn();
        let one = crate::controller::test_loop::apart();
        let (dir, paths) = reset_profile(name);
        (one, dir, paths)
    }

    // The caller holds the shared window loop or its exclusive guard, and took its turn with the
    // store before that.
    pub(super) fn reset_profile(name: &str) -> (std::path::PathBuf, config::Paths) {
        assert!(vault::has_turn(), "vault::take_turn() before the window's loop");
        *view() = View { slots: vec![None; NOTE_SLOTS], ..View::default() };
        NOT_KEPT.store(false, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("nexus-signin-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let paths = config::Paths::in_dir(&dir);
        for kept in [DEVICE, SIGNED_IN].into_iter().map(str::to_string).chain((0..NOTE_SLOTS).map(note_slot)) {
            assert!(vault::forget(&paths, &kept));
            assert!(vault::shown(|| vault::gone(&paths, &kept)), "{kept}");
        }
        (dir, paths)
    }

    /// The machine left as a start finds it, nothing signed in: a later test's list must not
    /// publish a rig's session (`app_calls::publish` compares with the machine's).
    pub(super) fn leave_machine() {
        *WORKER.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        let mut machine = machine();
        machine.client = Client::default();
        machine.epoch += 1;
        machine.started = false;
        machine.started_at = None;
        machine.asks.clear();
        machine.app = None;
        machine.session = None;
        machine.recap = None;
        machine.recap_choice = None;
        machine.held = None;
    }

    pub(super) fn saved() -> Saved {
        let music = account::read::<MusicLogin>(
            br#"{"address":"https://music.example.org","name":"ada","salt":"0101010101010101010101010101010101010101010101010101010101010101","token":"0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f","count":3}"#,
        )
        .unwrap();
        Saved {
            nexus: "https://nexus.example.org".into(),
            backend_id: "5c".repeat(16),
            account: AccountId::new(7).unwrap(),
            email: "ada@example.org".into(),
            name: "Ada".into(),
            device: 2,
            restore: 1,
            life: 1,
            change: 1,
            notice: Some("n".repeat(2048)),
            notice_version: core::initial_notice_version(),
            prior_notice_version: 0,
            session: Session::from_hex(&"ab".repeat(32)),
            sign_out: Some(SignOutNote { session: SessionId::new(4).unwrap(), secret: SignOutSecret::from_hex(&"cd".repeat(32)).unwrap() }),
            music: Some(music),
        }
    }

    #[test]
    fn an_unwritable_notice_acknowledgement_does_not_lose_the_sign_in() {
        let (_one, dir, paths) = profile("notice-write");
        std::fs::create_dir_all(notice_path(&paths)).unwrap();
        let mut signed_in = saved();
        signed_in.notice = None;
        assert!(signed_in.recording_notice_acknowledged().is_some());
        assert!(keep_saved(&paths, epoch_now(), signed_in, &Cause::Other));
        let text = serde_json::to_string(&view().record).unwrap();
        assert!(vault::shown(|| vault::alone(&paths, SIGNED_IN, &text)));
        let (kept, _) = read_kept(&paths).unwrap();
        assert!(kept.saved.unwrap().session.is_some());
        assert!(read_notices(&paths).is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// What the core gave to keep reads back as it was, through the bytes the store keeps,
    /// at its largest valid size; and its debug form shows none of the secret parts.
    #[test]
    fn what_is_kept_reads_back_as_the_core_gave_it_through_the_store() {
        let (_one, dir, paths) = profile("kept");
        let saved = saved();
        let value = serde_json::to_value(&saved).unwrap();
        let record = SignedIn { saved: Some(value.clone()), folder: "nexus-7-ab".into(), handed_at: "https://nexus.example.org/nexus/api/signin".into() };
        let text = serde_json::to_string(&record).unwrap();
        assert!(text.len() > vault::BLOB_MAX, "the record is larger than one credential");
        assert!(vault::write(&paths, SIGNED_IN, &text));
        assert!(vault::shown(|| vault::alone(&paths, SIGNED_IN, &text)));
        for slot in 0..NOTE_SLOTS {
            let kept = Note {
                request: 1 + slot as u64,
                revoke: SignOutNote { session: SessionId::new(10 + slot as u64).unwrap(), secret: SignOutSecret::from_hex(&"ef".repeat(32)).unwrap() },
                nexus: format!("https://{}.example.org", "n".repeat(900)),
                backend_id: "5c".repeat(16),
                restore: 1,
                made_ms: 5,
            };
            assert!(keep_note(&paths, &kept), "slot {slot}");
            let text = serde_json::to_string(&kept).unwrap();
            assert!(vault::shown(|| vault::alone(&paths, &note_slot(slot), &text)), "slot {slot}");
        }
        let (kept, view) = read_kept(&paths).unwrap();
        assert_eq!(serde_json::to_value(kept.saved.as_ref().unwrap()).unwrap(), value);
        assert_eq!(view.record.folder, "nexus-7-ab");
        assert_eq!(kept.notes.len(), NOTE_SLOTS);
        assert!(kept.unreadable.is_empty());
        let shown = format!("{record:?}");
        assert!(!shown.contains("abab") && !shown.contains("0f0f") && !shown.contains("cdcd"), "{shown}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// What a start finds kept: a device secret, and a sign-in in parts.
    fn keep_both(paths: &config::Paths) {
        let device = serde_json::json!({"secret": "2a".repeat(32), "backend_id": null}).to_string();
        let record = SignedIn { saved: Some(serde_json::to_value(saved()).unwrap()), folder: "nexus-7-ab".into(), handed_at: "https://nexus.example.org/nexus/api/signin".into() };
        let record = serde_json::to_string(&record).unwrap();
        assert!(record.len() > vault::BLOB_MAX, "in parts");
        assert!(vault::write(paths, DEVICE, &device) && vault::write(paths, SIGNED_IN, &record));
        assert!(vault::shown(|| vault::alone(paths, DEVICE, &device) && vault::alone(paths, SIGNED_IN, &record)));
    }

    /// VAULT-START: a start told once that the device secret or the sign-in is not there,
    /// though the store lists it, is not begun with that: it is asked again, and finds both.
    #[test]
    fn a_start_told_once_that_a_kept_secret_is_not_there_asks_again() {
        let (_one, dir, paths) = profile("told-once");
        keep_both(&paths);
        for name in [DEVICE, SIGNED_IN] {
            // The start's sweep asks for it first, then the start reads it.
            vault::miss_once(Some((name, 2)));
            let told = read_kept(&paths);
            vault::miss_once(None);
            assert!(told.is_err(), "{name}");
            let (kept, _) = read_kept(&paths).unwrap();
            assert!(kept.device_secret.is_some() && kept.saved.is_some() && kept.unreadable.is_empty(), "{name}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The start itself: one wrong "not there" costs one wait of a second, unsaid, and all is
    /// found. Told so every time, it goes by it after five such waits and two of 10 s that are
    /// said, and starts.
    #[test]
    fn a_start_asks_again_and_not_for_ever() {
        let (_one, dir, paths) = profile("unsure");
        keep_both(&paths);
        let mut waits = Vec::new();
        vault::miss_once(Some((DEVICE, 2)));
        let (kept, _) = read_in_time(&paths, |pause, say| { waits.push((pause.as_secs(), say)); false }).unwrap();
        vault::miss_once(None);
        assert_eq!(waits, [(1, false)]);
        assert!(kept.device_secret.is_some() && kept.saved.is_some() && kept.unreadable.is_empty());
        let mut waits = Vec::new();
        vault::miss_always(DEVICE);
        let (kept, _) = read_in_time(&paths, |pause, say| { waits.push((pause.as_secs(), say)); false }).unwrap();
        assert_eq!(waits, [(1, false), (1, false), (1, false), (1, false), (1, false), (10, true), (10, true)]);
        assert!(kept.device_secret.is_none() && kept.saved.is_some());
        // The app ending ends it.
        assert!(read_in_time(&paths, |_, _| true).is_none());
        vault::miss_once(None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// On a PC where the store's listing fails and its reads work, what is not there (most of
    /// the slots for notes, always) is not there: the start does not wait.
    #[test]
    fn a_start_whose_listing_fails_does_not_wait() {
        let (_one, dir, paths) = profile("no-listing");
        keep_both(&paths);
        let mut waits = 0;
        vault::no_listing(true);
        let (kept, _) = read_in_time(&paths, |_, _| { waits += 1; false }).unwrap();
        vault::no_listing(false);
        assert_eq!(waits, 0);
        assert!(kept.device_secret.is_some() && kept.saved.is_some() && kept.notes.is_empty() && kept.unreadable.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A note that does not read is forgotten by its own slot: the others are untouched,
    /// whichever order they are forgotten in.
    #[test]
    fn an_unreadable_note_is_forgotten_by_its_slot_and_the_others_stay() {
        let (_one, dir, paths) = profile("slots");
        let unreadable = ["not a note", "{\"also\":\"not\"}"];
        assert!(vault::write(&paths, &note_slot(0), unreadable[0]));
        assert!(vault::write(&paths, &note_slot(1), unreadable[1]));
        let good = Note {
            request: 9,
            revoke: SignOutNote { session: SessionId::new(3).unwrap(), secret: SignOutSecret::from_hex(&"ef".repeat(32)).unwrap() },
            nexus: "https://nexus.example.org".into(),
            backend_id: "5c".repeat(16),
            restore: 1,
            made_ms: 5,
        };
        let good = serde_json::to_string(&good).unwrap();
        assert!(vault::write(&paths, &note_slot(2), &good));
        assert!(vault::shown(|| [unreadable[0], unreadable[1], good.as_str()].iter().enumerate().all(|(slot, text)| vault::alone(&paths, &note_slot(slot), text))));
        let (kept, read) = read_kept(&paths).unwrap();
        assert_eq!(kept.unreadable, vec![Forget::UnreadableNote { index: 0 }, Forget::UnreadableNote { index: 1 }]);
        *view() = read;
        let epoch = epoch_now();
        assert_eq!(perform(&paths, Batch::of(epoch, vec![Do::Forget(Forget::UnreadableNote { index: 1 }), Do::Forget(Forget::UnreadableNote { index: 0 })], Cause::Other)), Done::All);
        assert!(vault::shown(|| vault::gone(&paths, &note_slot(0)) && vault::gone(&paths, &note_slot(1))));
        let (kept, _) = read_kept(&paths).unwrap();
        assert_eq!(kept.notes.len(), 1);
        assert!(kept.unreadable.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// W7c item 9: both sign-in forms and the no-music screen say exactly the words both apps
    /// use (the lead's ruling of 17:35, "one set of words for signing in"), at every window
    /// size: every literal in those screens is one of them or one of the few controls the
    /// review kept (Offline, Back, Check now), and every one of them is there; the hint is
    /// directly under "Choose a password".
    #[test]
    fn working_uses_the_spinner_and_slow_helper_without_an_error_line() {
        let mut form = core::SignInShown {
            state: SignInState::Working, words: String::new(), address: String::new(),
            email: String::new(), ask_permission: false, wait_s: None,
        };
        assert_eq!(login_lines(&form), ("", ""));
        let source = include_str!("../../ui/pages.slint");
        let login = source.split_once("export component LoginPage").unwrap().1.split_once("export component NoMusicPage").unwrap().0;
        assert!(login.contains("busy: App.login-busy"));
        assert!(login.contains("text: root.slow ? App.login-slow-words : App.login-note"));
        form.state = SignInState::WrongLogin;
        form.words = "Wrong email or password.".into();
        assert_eq!(login_lines(&form), ("Wrong email or password.", ""));
    }

    #[test]
    fn the_sign_in_screens_say_the_words_both_apps_use() {
        let source = include_str!("../../ui/pages.slint");
        let part = |from: &str, to: Option<&str>| {
            let start = source.find(from).expect(from);
            let end = to.map_or(source.len(), |to| start + source[start..].find(to).expect(to));
            &source[start..end]
        };
        let literals = |text: &str| -> Vec<String> {
            let mut found = Vec::new();
            let mut rest = text;
            while let Some(at) = rest.find('"') {
                let after = &rest[at + 1..];
                let end = after.find('"').expect("a closed literal");
                found.push(after[..end].to_string());
                rest = &after[end + 1..];
            }
            found
        };
        let login = part("export component LoginPage", Some("export component NoMusicPage"));
        let bulletin = [
            "Sign in to Nexus Music",
            "Type your Nexus server's address, and the email and password of your account there.",
            "Nexus server",
            "nexus.example.org",
            "Email",
            "Password",
            "I have a one-time code",
            "Your first sign-in",
            "Type your Nexus server's address, the one-time code its admin gave you, and the password you'll sign in with from now on.",
            "One-time code",
            "ABCD EFGH JKMN",
            "Choose a password",
            "At least 8 characters, and not your email.",
            "The same again",
            "Sign in with my password instead",
            "Your password goes only to your Nexus server, and is never kept on this PC.",
            "This version starts fresh. Songs downloaded with the old version aren't used: download them again after you sign in.",
        ];
        let kept = ["", "Offline mode is on.", "Turn off Offline mode", "Back"];
        let found = literals(login);
        for literal in &found {
            assert!(bulletin.contains(&literal.as_str()) || kept.contains(&literal.as_str()), "not one of the words: {literal:?}");
        }
        for words in bulletin {
            assert!(found.iter().any(|literal| literal == words), "missing: {words:?}");
        }
        // The hint, directly under the field "Choose a password" (and before "The same again").
        let field = login.find("label: root.code ? \"Choose a password\"").unwrap();
        let hint = login.find("At least 8 characters").unwrap();
        let again = login.find("text: \"The same again\"").unwrap();
        assert!(field < hint && hint < again);
        assert!(!login[field..hint].contains("Field {"), "nothing between the field and its hint");
        // The no-music screen.
        let no_music = part("export component NoMusicPage", None);
        let found = literals(no_music);
        let (heading, body) = ("You're signed in", "Your admin hasn't set your music sign-in yet. Ask them to set it on the Nexus server's admin page.");
        assert_eq!(format!("{heading}. {body}"), "You're signed in. Your admin hasn't set your music sign-in yet. Ask them to set it on the Nexus server's admin page.");
        let allowed = [heading, body, "", "Checking…", "Check now", "Offline mode is on.", "Turn off Offline mode"];
        for literal in &found {
            assert!(allowed.contains(&literal.as_str()), "not one of the words: {literal:?}");
        }
        assert!(found.iter().any(|literal| literal == heading) && found.iter().any(|literal| literal == body));
        assert!(source.contains("\"The PCs and phones signed in to your account. Signing one out ends its sign-in at once.\""));
    }

    /// A person's folder is named by who they are to the Nexus server, whatever their music
    /// login: another person with the same music login has another, and a renewed login keeps it.
    #[test]
    fn a_persons_folder_follows_the_person_and_not_the_music_login() {
        let (_one, dir, paths) = profile("folder");
        let of = |account: u64, name: &str| {
            let mut saved = saved();
            saved.account = AccountId::new(account).unwrap();
            let login = saved.music.take().unwrap();
            let mut login = serde_json::to_value(login).unwrap();
            login["name"] = name.into();
            saved.music = Some(account::read::<MusicLogin>(login.to_string().as_bytes()).unwrap());
            saved
        };
        let folder = |saved: Saved| {
            assert!(keep_saved(&paths, epoch_now(), saved, &Cause::Other));
            view().record.folder.clone()
        };
        let ada = folder(of(7, "ada"));
        assert_eq!(ada, config::person_folder(&saved().backend_id, 7));
        assert_ne!(folder(of(8, "ada")), ada);
        assert_eq!(folder(of(7, "ada-lister")), ada);
        // Signed in with no music login: nothing of theirs is kept here yet.
        assert_eq!(folder(Saved { music: None, ..saved() }), "");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// W7c item 1: the lists reach the worker in the order of the steps that made them, from
    /// however many threads at once (each is given to the worker under the machine's lock).
    #[test]
    fn the_lists_reach_the_worker_in_the_order_of_their_steps() {
        let (_one, dir, _paths) = profile("order");
        let (sender, jobs) = mpsc::channel();
        *WORKER.lock().unwrap() = Some(sender);
        let threads: Vec<_> = (0..8)
            .map(|thread| {
                std::thread::spawn(move || {
                    for each in 0..200u64 {
                        step(|_| {
                            // The step itself takes a moment, as a real one can.
                            std::thread::yield_now();
                            Some((vec![Do::Hand(Hand::NoLogin { generation: thread * 1000 + each })], Cause::Other))
                        });
                        std::thread::yield_now();
                    }
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }
        let made: Vec<u64> = jobs.try_iter().map(|job| if let Job::Batch(batch) = job { batch.made } else { 0 }).collect();
        assert_eq!(made.len(), 1600);
        assert!(made.windows(2).all(|pair| pair[0] < pair[1]), "a later step's list overtook an earlier one's");

        step(|_| Some((Vec::new(), Cause::Answer(format!("https://nexus.example.org{}", proto::HELLO)))));
        let Job::Batch(hello) = jobs.try_recv().expect("hello still reaches the publication step with Link off") else {
            panic!("expected a queued hello answer");
        };
        assert!(hello.dos.is_empty() && hello.line.is_empty() && hello.made > *made.last().unwrap());
        *WORKER.lock().unwrap() = None;
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `nexus-effects` itself, on this thread: each list is given to it at its time (in ms), and
    /// it ends at `end`, as with the app. How long after that it returned.
    fn worked(paths: &config::Paths, lists: Vec<(u64, Vec<Do>)>, end: u64) -> Duration {
        let (sender, jobs) = mpsc::channel();
        let epoch = epoch_now();
        let until = Instant::now() + Duration::from_millis(end);
        let giver = std::thread::spawn(move || {
            let began = Instant::now();
            for (at, dos) in lists {
                std::thread::sleep(Duration::from_millis(at).saturating_sub(began.elapsed()));
                let _ = sender.send(Job::Batch(Batch::of(epoch, dos, Cause::Other)));
            }
            std::thread::sleep(until.saturating_duration_since(Instant::now()));
        });
        worker(paths.clone(), jobs);
        let late = Instant::now().saturating_duration_since(until);
        giver.join().unwrap();
        late
    }

    /// Signed in, as kept; and what a sign-out of it does: its note kept and what signing in left
    /// forgotten; then, once the server has taken it, its note forgotten.
    fn signed_in_and_out(paths: &config::Paths) -> [Vec<Do>; 2] {
        assert!(keep_saved(paths, epoch_now(), saved(), &Cause::Other));
        let text = serde_json::to_string(&view().record).unwrap();
        assert!(text.len() > vault::BLOB_MAX, "in parts");
        assert!(vault::shown(|| vault::alone(paths, SIGNED_IN, &text)));
        let signed_out = saved();
        let kept = Note {
            request: 9,
            revoke: signed_out.sign_out.unwrap(),
            nexus: signed_out.nexus,
            backend_id: signed_out.backend_id.clone(),
            restore: 1,
            made_ms: given().now_ms,
        };
        let told = Forget::Note { backend_id: signed_out.backend_id, session: kept.session() };
        [vec![Do::Keep(Keep::Note(kept)), Do::Forget(Forget::Saved)], vec![Do::Forget(told)]]
    }

    /// SIGN-OUT-HOLDS: on real Windows the store brought back, within a second, what it had said
    /// was deleted and shown gone (28 Dec 2026, with another program writing to it at that
    /// moment). A sign-out is for good all the same, though that happens twice.
    #[test]
    fn a_sign_out_holds_though_the_store_brings_the_sign_in_back() {
        let (_one, dir, paths) = profile("sign-out-holds");
        let [out, told] = signed_in_and_out(&paths);
        vault::comes_back(SIGNED_IN, Duration::from_millis(400), 2);
        worked(&paths, vec![(0, out), (100, told)], 3_800);
        assert!(vault::shown(|| vault::gone(&paths, SIGNED_IN)), "the sign-in is there again");
        assert!(vault::shown(|| vault::gone(&paths, &note_slot(0))), "the server knows: nothing is left to tell");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// SIGN-OUT-HOLDS: the same when this PC was signed out from elsewhere: nothing was asked for
    /// here, so there is no note of it, and only the second look keeps the sign-in away.
    #[test]
    fn a_sign_out_from_elsewhere_holds_though_the_store_brings_the_sign_in_back() {
        let (_one, dir, paths) = profile("signed-out-elsewhere");
        let _ = signed_in_and_out(&paths);
        vault::comes_back(SIGNED_IN, Duration::from_millis(400), 1);
        worked(&paths, vec![(0, vec![Do::Forget(Forget::Saved)])], 2_800);
        assert!(vault::shown(|| vault::gone(&paths, SIGNED_IN)), "the sign-in is there again");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// SIGN-OUT-HOLDS: who signs in within that second, the same person or another, stays signed
    /// in: the second look is for the sign-in that was signed out, and for no other.
    #[test]
    fn a_new_sign_in_right_after_a_sign_out_stays() {
        let (_one, dir, paths) = profile("sign-out-and-in");
        for account in [7, 8] {
            let [out, told] = signed_in_and_out(&paths);
            let new = Saved {
                account: AccountId::new(account).unwrap(),
                session: Session::from_hex(&"ba".repeat(32)),
                sign_out: Some(SignOutNote { session: SessionId::new(5).unwrap(), secret: SignOutSecret::from_hex(&"dc".repeat(32)).unwrap() }),
                ..saved()
            };
            worked(&paths, vec![(0, out), (100, told), (300, vec![Do::Keep(Keep::Saved(new))])], 2_800);
            let text = serde_json::to_string(&view().record).unwrap();
            assert!(text.contains(&"ba".repeat(32)), "account {account}: the new one is what the app goes by");
            assert!(vault::shown(|| vault::alone(&paths, SIGNED_IN, &text)), "account {account}: the new sign-in is gone");
            assert!(vault::shown(|| vault::gone(&paths, &note_slot(0))), "account {account}: a note is left");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// SIGN-OUT-HOLDS: the app closed inside that second is not held up by it, and the next start
    /// does not open as the person who signed out, though the server had taken the sign-out.
    #[test]
    fn a_start_after_a_sign_out_cut_short_by_closing_does_not_open_as_that_person() {
        let (_one, dir, paths) = profile("sign-out-closed");
        let [out, told] = signed_in_and_out(&paths);
        vault::comes_back(SIGNED_IN, Duration::from_millis(400), 1);
        let late = worked(&paths, vec![(0, out), (100, told)], 200);
        assert!(late < Duration::from_millis(500), "closing waited {late:?}");
        std::thread::sleep(Duration::from_millis(500));
        let (kept, _) = read_in_time(&paths, |_, _| false).unwrap();
        assert!(kept.saved.is_some(), "the store brought it back");
        let dos = Client::default().start(app(), kept, &given());
        assert!(!dos.iter().any(|thing| matches!(thing, Do::Hand(Hand::Login { .. }))), "opened as the person who signed out");
        assert!(dos.iter().any(|thing| matches!(thing, Do::Forget(Forget::Saved))), "and it is forgotten now");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A keep that does not hold stops what follows it in the same list.
    #[test]
    fn a_keep_that_does_not_hold_stops_what_follows() {
        let (_one, dir, paths) = profile("stop");
        let kept = Note {
            request: 9,
            revoke: SignOutNote { session: SessionId::new(3).unwrap(), secret: SignOutSecret::from_hex(&"ef".repeat(32)).unwrap() },
            nexus: "https://nexus.example.org".into(),
            backend_id: "5c".repeat(16),
            restore: 1,
            made_ms: 5,
        };
        assert!(vault::write(&paths, DEVICE, "{}"));
        vault::fail_writes(Some("nexus-note"));
        let epoch = epoch_now();
        let held = perform(&paths, Batch::of(epoch, vec![Do::Keep(Keep::Note(kept)), Do::Forget(Forget::DeviceSecret)], Cause::Other));
        vault::fail_writes(None);
        assert_eq!(held, Done::NotKept);
        // What followed the keep was not done.
        assert!(vault::shown(|| vault::alone(&paths, DEVICE, "{}")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_blocked_diagnostics_schedule_does_not_hold_up_the_sign_in_list() {
        let (_one, dir, paths) = profile("schedule-blocked");
        let _worker = crate::diagnostics::WORKER_FIXTURE.lock().unwrap();
        std::fs::create_dir_all(paths.settings.with_file_name("diagnostics-schedule.json")).unwrap();
        let (release, hold) = mpsc::channel::<()>();
        crate::diagnostics::on_worker(move || {
            let _ = hold.recv();
        });
        let schedule = core::DiagSchedule { started_ms: 1, fault_ms: None, attempts: Vec::new() };
        let device = DeviceKey { secret: DeviceSecret::from_bytes([42; 32]), backend_id: None };
        let batch = Batch::of(epoch_now(), vec![
            Do::Keep(Keep::DiagSchedule(schedule)),
            Do::Forget(Forget::DiagSchedule),
            Do::Keep(Keep::DeviceSecret(device)),
        ], Cause::Other);
        let (done, result) = mpsc::channel();
        let outcome = std::thread::scope(|scope| {
            scope.spawn(|| {
                let _ = done.send(perform(&paths, batch));
            });
            let outcome = result.recv_timeout(Duration::from_secs(5));
            drop(release);
            outcome
        });
        assert_eq!(outcome, Ok(Done::All));
        let text = serde_json::json!({"secret": "2a".repeat(32), "backend_id": null}).to_string();
        assert!(vault::shown(|| vault::alone(&paths, DEVICE, &text)));
        // Let the queued writes fail before releasing the shared worker or removing the fixture.
        let (done, drained) = mpsc::channel();
        crate::diagnostics::on_worker(move || {
            let _ = done.send(());
        });
        drained.recv_timeout(SETTLE_WAIT).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// W7c item 11: what the journal and Diagnostics acknowledge waits for the real result of
    /// their own writes: one that has not finished within the wait, or whose writer went
    /// without saying, is not done. And a list that ends the session (forgets the sign-in, or
    /// keeps one with no session or for another account) is known before anything in it.
    #[test]
    fn a_write_not_finished_is_never_taken_for_done_and_a_session_end_is_seen_first() {
        let (_one, dir, _paths) = profile("settled");
        let (done, receipt) = mpsc::channel::<()>();
        assert!(!settled(&receipt, Duration::from_millis(200), |()| true), "not finished in time");
        drop(done);
        assert!(!settled(&receipt, Duration::from_millis(200), |()| true), "its writer went");
        let (done, receipt) = mpsc::channel::<bool>();
        done.send(false).unwrap();
        assert!(!settled(&receipt, Duration::from_millis(200), |held| held), "done, and failed");
        done.send(true).unwrap();
        assert!(settled(&receipt, Duration::from_millis(200), |held| held));
        let held = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            done.send(true).unwrap();
        });
        assert!(settled(&receipt, Duration::from_secs(5), |held| held), "a slow one waited for");
        held.join().unwrap();
        let record = SignedIn { saved: Some(serde_json::to_value(saved()).unwrap()), ..SignedIn::default() };
        assert!(ends_session(&[Do::Hand(Hand::NoLogin { generation: 1 }), Do::Forget(Forget::Saved)], &record));
        let mut gone = saved();
        gone.session = None;
        assert!(ends_session(&[Do::Keep(Keep::Saved(gone))], &record));
        let mut other = saved();
        other.account = AccountId::new(8).unwrap();
        assert!(ends_session(&[Do::Keep(Keep::Saved(other))], &record));
        let mut seen = saved();
        seen.notice = None;
        assert!(!ends_session(&[Do::Keep(Keep::Saved(seen))], &record), "the same session kept again");
        assert!(!ends_session(&[Do::Hand(Hand::NoLogin { generation: 1 })], &record), "the player's alone");
        assert!(!ends_session(&[Do::Forget(Forget::Saved)], &SignedIn::default()), "nothing published");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// C61 (L1, L2): the window's own interleavings, run with the real machine, the real
    /// ask-thread steps (`grant_then`, `ask_ended`, `told`), the real caller (`app_calls::post`)
    /// and the effect worker's hand-on (`app_calls::finish`, as `run` does it), held back where a
    /// slow window or journal step would hold it. Nothing goes to the network.
    use nexus_core::nexus::transport::TransportError;
    use crate::app_nexus_calls;

    mod stats_reads;

    struct CallsRig {
        jobs: Receiver<Job>,
    }

    impl Drop for CallsRig {
        fn drop(&mut self) {
            leave_machine();
        }
    }

    const ORIGIN: &str = "https://nexus.example.org";

    impl CallsRig {
        fn start() -> CallsRig {
            Self::offering(&["accounts"])
        }

        fn offering(features: &[&str]) -> CallsRig {
            let (sender, jobs) = mpsc::channel();
            *WORKER.lock().unwrap() = Some(sender);
            let app = App { version: Version::parse("0.41.0").unwrap(), kind: DeviceKind::Pc, device_name: crate::config::device_name("") };
            let mut saved = saved();
            saved.notice = None;
            let kept = Kept {
                device_secret: Some(DeviceKey { secret: DeviceSecret::from_bytes([42; 32]), backend_id: Some("5c".repeat(16)) }),
                saved: Some(saved),
                ..Kept::default()
            };
            let out = {
                let mut machine = machine();
                // A machine of its own: nothing an earlier test confirmed or kept carries over.
                machine.client = Client::default();
                machine.epoch += 1;
                machine.started = true;
                machine.started_at = None;
                machine.asks.clear();
                machine.app = Some(app.clone());
                machine.client.start_with_line_at(app, kept, live::now_ms(), &given()).things
            };
            let rig = CallsRig { jobs };
            let hello = out.iter().find_map(|thing| match thing {
                Do::Ask(ask) if ask.url.ends_with(proto::HELLO) => Some(ask.id),
                _ => None,
            }).unwrap_or_else(|| panic!("the start's check: {out:?}"));
            rig.hello_with(hello, features);
            assert!(machine().client.app_session().is_some_and(|session| session.verified), "signed in and checked");
            rig.take();
            rig
        }

        /// What the steps since gave the worker: the asks, and the results core gave.
        fn take(&self) -> (Vec<Ask>, Vec<(u64, core::AppResult)>) {
            let (mut asks, mut results) = (Vec::new(), Vec::new());
            while let Ok(job) = self.jobs.recv_timeout(Duration::from_millis(200)) {
                if let Job::Batch(batch) = job {
                    for thing in batch.dos {
                        match thing {
                            Do::Ask(ask) => asks.push(ask),
                            Do::AppResult { request, result } => results.push((request, result)),
                            _ => {}
                        }
                    }
                }
            }
            (asks, results)
        }

        /// The same, waiting until something is given (a caller asks again in its own time).
        fn take_next(&self) -> (Vec<Ask>, Vec<(u64, core::AppResult)>) {
            let started = Instant::now();
            loop {
                let taken = self.take();
                if !taken.0.is_empty() || !taken.1.is_empty() || started.elapsed() > Duration::from_secs(5) {
                    return taken;
                }
            }
        }

        fn answer_hello(&self, ask: u64) {
            self.hello_with(ask, &["accounts"]);
        }

        fn hello_with(&self, ask: u64, features: &[&str]) {
            let hello = proto::Hello::new(Version::parse("0.2.0").unwrap(), proto::BackendId::from_hex(&"5c".repeat(16)).unwrap(), proto::SPEAKS, features).unwrap();
            let reply = call::Reply { status: 200, body: Zeroizing::new(hello.to_json().into_bytes()), server_ms: None, backend: None };
            let now = super::super::clock::Point::now();
            ask_ended(ask, None, format!("{ORIGIN}{}", proto::HELLO), Ok(reply), now, now);
        }

        /// The caller's own thread, as a screen's call: its result, when it comes.
        fn call(&self) -> (Receiver<Result<u16, TransportError>>, Ask) {
            let result = Self::caller();
            let ask = self.take().0.into_iter().find(|ask| ask.app_request.is_some()).expect("the call's ask");
            (result, ask)
        }

        /// The same with every place taken: nothing asked, and core's word for it, to hand on.
        fn call_with_no_room(&self) -> (Receiver<Result<u16, TransportError>>, Vec<(u64, core::AppResult)>) {
            self.no_room(Self::caller())
        }

        fn no_room(&self, result: Receiver<Result<u16, TransportError>>) -> (Receiver<Result<u16, TransportError>>, Vec<(u64, core::AppResult)>) {
            let (asks, given) = self.take();
            assert!(asks.is_empty() && matches!(given[..], [(_, core::AppResult::NoRoom)]), "{given:?}");
            (result, given)
        }

        /// Ends the calls a test leaves out, and waits for each caller to be gone: one left to
        /// its own 57 s would cancel its call in the middle of a later test.
        fn end(calls: Vec<(Receiver<Result<u16, TransportError>>, Ask)>) {
            for (result, ask) in calls {
                app_calls::finish(ask.app_request.unwrap(), core::AppResult::Stopped);
                assert_eq!(result.recv_timeout(Duration::from_secs(5)).unwrap(), Err(TransportError::Stopped));
            }
        }

        fn caller() -> Receiver<Result<u16, TransportError>> {
            Self::caller_waiting(|| true)
        }

        fn caller_waiting(waits: impl Fn() -> bool + Send + 'static) -> Receiver<Result<u16, TransportError>> {
            let context = app_nexus_calls::Context::from(machine().client.app_session().unwrap());
            let body = account::encode(&nexus_core::nexus::events::StatsRequest::summary(context.head())).unwrap();
            let (done, result) = mpsc::channel();
            std::thread::spawn(move || {
                app_nexus_calls::WAITS.set(Some(Box::new(waits)));
                let answer = app_calls::post(context, nexus_core::nexus::events::STATS_PATH, body.bytes(), None);
                let _ = done.send(answer.map(|timed| timed.reply.status));
            });
            result
        }

        /// The worker hands on what core gave, as `run` does.
        fn deliver(results: &[(u64, core::AppResult)]) {
            for &(request, result) in results {
                app_calls::finish(request, result);
            }
        }
    }

    /// What `told` does, on a thread of its own: it must come back (L1: nothing under the
    /// machine's lock waits on it).
    fn told_within(event: Happened) {
        let (done, back) = mpsc::channel();
        std::thread::spawn(move || {
            told(event);
            let _ = done.send(());
        });
        assert!(back.recv_timeout(Duration::from_secs(5)).is_ok(), "told never came back: the machine's lock is held by a wait on itself");
    }

    /// Red before this round: MUST 6, a late answer reaching `told` after a sign-out retired its
    /// ask, with the worker yet to hand on core's result, ended the call under the machine's lock
    /// and that took the lock again (a deadlock). MUST 9: a result core had decided (the server's
    /// answer, checked) was turned into "stopped" when the account was signed out of before the
    /// worker handed it on. Now: no deadlock, and each caller gets exactly what core gave.
    #[test]
    fn a_late_answer_never_deadlocks_and_a_decided_result_reaches_its_caller_as_decided() {
        let (_one, dir, _paths) = profile("calls-late");
        // MUST 6.
        let rig = CallsRig::start();
        let (result, ask) = rig.call();
        let request = ask.app_request.unwrap();
        assert!(grant_then(ask.id, Some(request), &ask.url, &mut || {}), "written");
        tell(Happened::Pressed(Press::SignOut));
        let (_, given) = rig.take();
        let decided = given.iter().find(|(asked, _)| *asked == request).map(|(_, result)| *result).expect("core settles the call it retired");
        // The transport passed its last check before the sign-out; its answer reaches `told` now.
        app_calls::stage(request, 200, b"{}", None);
        told_within(Happened::Answered { ask: ask.id, status: 200, body: AnswerBody::new(b"{}".to_vec()) });
        CallsRig::deliver(&given);
        let answer = result.recv_timeout(Duration::from_secs(5)).expect("the caller is answered");
        assert_eq!(answer.unwrap_err(), if decided == core::AppResult::Stopped { TransportError::Stopped } else { TransportError::Unreachable });
        assert_eq!(machine().client.app_call_result(request), None, "taken: core forgot it");

        // MUST 9: decided, then signed out of before the worker hands it on.
        let rig = CallsRig::start();
        let (result, ask) = rig.call();
        let request = ask.app_request.unwrap();
        assert!(grant_then(ask.id, Some(request), &ask.url, &mut || {}));
        let refused = account::Reply::<serde_json::Value>::Refused(account::Refusal::NotAllowed(account::NotAllowed::Denied));
        let (status, body) = (refused.status(), serde_json::to_vec(&refused).unwrap());
        let now = super::super::clock::Point::now();
        ask_ended(ask.id, Some(request), ask.url.clone(), Ok(call::Reply { status, body: Zeroizing::new(body), server_ms: None, backend: None }), now, now);
        let (_, mut given) = rig.take();
        assert_eq!(given, vec![(request, core::AppResult::Checked)], "core took the server's answer");
        tell(Happened::Pressed(Press::SignOut));
        given.extend(rig.take().1);
        CallsRig::deliver(&given);
        assert_eq!(result.recv_timeout(Duration::from_secs(5)).unwrap(), Ok(status), "delivered as decided, for the account it was decided for");
        *WORKER.lock().unwrap() = None;
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// C86: with every place taken a caller waits and is not told "can't reach": its call is
    /// asked again, goes out once when a place comes free, and its answer is its own.
    #[test]
    fn a_call_with_no_room_waits_and_goes_out_once_when_a_place_comes_free() {
        let (_one, dir, _paths) = profile("calls-room");
        let rig = CallsRig::start();
        let calls: Vec<_> = (0..4).map(|_| rig.call()).collect();
        let (result, given) = rig.call_with_no_room();
        CallsRig::deliver(&given);
        let (asks, given) = rig.take_next();
        assert!(asks.is_empty() && matches!(given[..], [(_, core::AppResult::NoRoom)]), "asked again, still no room: {given:?}");
        assert!(result.try_recv().is_err(), "the caller is told nothing yet");
        // A place comes free before the next try.
        tell(Happened::AppCancelled { request: calls[0].1.app_request.unwrap() });
        rig.take();
        CallsRig::deliver(&given);
        let asks: Vec<_> = rig.take_next().0.into_iter().filter(|ask| ask.app_request.is_some()).collect();
        let [ask] = &asks[..] else { panic!("sent once: {}", asks.len()) };
        let request = ask.app_request.unwrap();
        assert!(grant_then(ask.id, Some(request), &ask.url, &mut || {}));
        let refused = account::Reply::<serde_json::Value>::Refused(account::Refusal::NotAllowed(account::NotAllowed::Denied));
        let (status, body) = (refused.status(), serde_json::to_vec(&refused).unwrap());
        let now = super::super::clock::Point::now();
        ask_ended(ask.id, Some(request), ask.url.clone(), Ok(call::Reply { status, body: Zeroizing::new(body), server_ms: None, backend: None }), now, now);
        let (asks, given) = rig.take();
        assert!(!asks.iter().any(|ask| ask.app_request.is_some()), "and not again");
        CallsRig::deliver(&given);
        assert_eq!(result.recv_timeout(Duration::from_secs(5)).unwrap(), Ok(status));
        CallsRig::end(calls);
        *WORKER.lock().unwrap() = None;
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// C87: a call that doesn't wait for room (a search's pictures) ends at once with no room, as
    /// "not reached", and one no longer wanted ends in its wait: neither is sent when a place comes.
    #[test]
    fn a_call_that_does_not_wait_or_is_no_longer_wanted_ends_with_no_room_and_is_never_sent() {
        let (_one, dir, _paths) = profile("calls-no-wait");
        let rig = CallsRig::start();
        let mut calls: Vec<_> = (0..4).map(|_| rig.call()).collect();
        let ended = |result: &Receiver<Result<u16, TransportError>>, within| result.recv_timeout(Duration::from_millis(within));

        let (result, given) = rig.no_room(CallsRig::caller_waiting(|| false));
        CallsRig::deliver(&given);
        assert_eq!(ended(&result, 90), Ok(Err(TransportError::Unreachable)), "at once: before the first wait is over");

        let wanted = std::sync::Arc::new(AtomicBool::new(true));
        let still = wanted.clone();
        let (result, given) = rig.no_room(CallsRig::caller_waiting(move || still.load(Ordering::SeqCst)));
        CallsRig::deliver(&given);
        let (_, given) = rig.take_next();
        assert!(matches!(given[..], [(_, core::AppResult::NoRoom)]), "wanted: asked again, still no room: {given:?}");
        wanted.store(false, Ordering::SeqCst);
        let (freed, ask) = calls.pop().unwrap();
        tell(Happened::AppCancelled { request: ask.app_request.unwrap() });
        CallsRig::deliver(&given);
        assert_eq!(ended(&result, 2000), Ok(Err(TransportError::Unreachable)));
        let (asks, given) = rig.take();
        assert!(!asks.iter().any(|ask| ask.app_request.is_some()), "a place was free: not sent");
        CallsRig::deliver(&given);
        let _ = ended(&freed, 2000);
        CallsRig::end(calls);
        *WORKER.lock().unwrap() = None;
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// C90: the caller's thread is told a call never left the PC when it ends for want of room, and
    /// only then: not when the server goes out of reach, though both read "not reached".
    #[test]
    fn a_call_that_never_had_room_is_known_as_never_sent() {
        let (_one, dir, _paths) = profile("calls-unsent");
        for no_room in [true, false] {
            let rig = CallsRig::start();
            let calls: Vec<_> = (0..4).map(|_| rig.call()).collect();
            let context = app_nexus_calls::Context::from(machine().client.app_session().unwrap());
            let (done, result) = mpsc::channel();
            std::thread::spawn(move || {
                app_nexus_calls::WAITS.set(Some(Box::new(move || !no_room))); // (its wait is over at once, or goes on)
                let body = account::encode(&nexus_core::nexus::events::StatsRequest::summary(context.head())).unwrap();
                let answer = app_calls::post(context, nexus_core::nexus::events::STATS_PATH, body.bytes(), None);
                let _ = done.send((answer.map(|timed| timed.reply.status), app_nexus_calls::UNSENT.get()));
            });
            let (_, given) = rig.take();
            assert!(matches!(given[..], [(_, core::AppResult::NoRoom)]), "{given:?}");
            if !no_room { tell(Happened::Network { up: false }); rig.take(); }
            CallsRig::deliver(&given);
            if !no_room { CallsRig::deliver(&rig.take_next().1); }
            assert_eq!(result.recv_timeout(Duration::from_secs(5)).unwrap(), (Err(TransportError::Unreachable), no_room));
            CallsRig::end(calls);
        }
        *WORKER.lock().unwrap() = None;
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// C86: the wait for room ends at once, as today, when the network goes or Offline comes on.
    #[test]
    fn a_wait_for_room_ends_when_the_server_goes_out_of_reach() {
        let (_one, dir, _paths) = profile("calls-room-ends");
        for (event, said) in [(Happened::Network { up: false }, TransportError::Unreachable), (Happened::Offline(true), TransportError::Stopped)] {
            let rig = CallsRig::start();
            let calls: Vec<_> = (0..4).map(|_| rig.call()).collect();
            let (result, given) = rig.call_with_no_room();
            tell(event);
            rig.take();
            CallsRig::deliver(&given);
            let (_, given) = rig.take_next();
            CallsRig::deliver(&given);
            assert_eq!(result.recv_timeout(Duration::from_secs(2)).expect("no more waiting"), Err(said));
            CallsRig::end(calls);
        }
        OFFLINE.store(false, Ordering::SeqCst);
        *WORKER.lock().unwrap() = None;
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Red before this round: MUST 5, a write refused after its re-holds were spent: core said
    /// "not reached" (`cancel_ask`), and the ask thread then ended the call "stopped" itself,
    /// winning the caller's slot before the worker handed on core's word. Now the ask thread
    /// only tells core: the caller gets core's own result.
    #[test]
    fn a_write_refused_with_no_re_holds_left_ends_with_cores_own_result() {
        let (_one, dir, _paths) = profile("calls-refused");
        let rig = CallsRig::start();
        let (result, mut ask) = rig.call();
        let request = ask.app_request.unwrap();
        for round in 0..=core::REHOLD_MAX {
            tell(Happened::TransportChanged);
            assert!(!grant_then(ask.id, Some(request), &ask.url, &mut || {}), "round {round}: refused: the epoch moved");
            let now = super::super::clock::Point::now();
            ask_ended(ask.id, Some(request), ask.url.clone(), Err(call::Unsent::Refused), now, now);
            if round == core::REHOLD_MAX {
                break;
            }
            // Held again for its check: the check, answered as ours, sends it again.
            let started = Instant::now();
            let (mut asks, mut given) = rig.take();
            while !asks.iter().any(|ask| ask.url.ends_with(proto::HELLO)) {
                assert!(started.elapsed() < Duration::from_secs(10), "round {round}: the check is asked");
                tell(Happened::Wake);
                let (more, results) = rig.take();
                asks.extend(more);
                given.extend(results);
            }
            assert!(given.is_empty(), "round {round}: nothing said while held: {given:?}");
            let hello = asks.iter().find(|ask| ask.url.ends_with(proto::HELLO)).unwrap().id;
            rig.answer_hello(hello);
            ask = rig.take().0.into_iter().find(|asked| asked.app_request == Some(request)).expect("sent again under a new number");
        }
        let (_, given) = rig.take();
        assert_eq!(given, vec![(request, core::AppResult::Unreachable)], "core's own word for a call never written");
        CallsRig::deliver(&given);
        assert_eq!(result.recv_timeout(Duration::from_secs(5)).unwrap(), Err(TransportError::Unreachable));
        *WORKER.lock().unwrap() = None;
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// W7c item 2: a keep that does not hold leaves this run not signed in. The machine is
    /// stopped and is not started again by itself; nothing it is told does anything; the next
    /// start reads what the store holds.
    #[test]
    fn a_keep_that_does_not_hold_leaves_this_run_signed_out_and_nothing_tries_again() {
        let (_one, dir, paths) = profile("not-kept");
        let epoch = {
            let mut machine = machine();
            machine.started = true;
            machine.epoch += 1;
            machine.epoch
        };
        let mut record = saved();
        record.notice = None;
        vault::fail_writes(Some(SIGNED_IN));
        run(&paths, Batch::of(epoch, vec![Do::Keep(Keep::Saved(record)), Do::Forget(Forget::DeviceSecret)], Cause::Other));
        vault::fail_writes(None);
        assert!(NOT_KEPT.load(Ordering::SeqCst));
        assert!(!machine().started, "the machine is stopped for the rest of the run");
        assert_ne!(epoch_now(), epoch, "nothing given before is done");
        // Told something now, it says nothing: there is no step, and no list.
        let made = machine().made;
        tell(Happened::Tick);
        tell(Happened::Pressed(Press::SignOut));
        assert_eq!(machine().made, made);
        // What the store holds is what the next start reads: nothing was kept.
        let (kept, _) = read_kept(&paths).unwrap();
        assert!(kept.saved.is_none());
        NOT_KEPT.store(false, Ordering::SeqCst);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// C80: the notice is told once when core raises it, even when its words were shown
    /// already (no newer one: Settings says so at once, the notice comes after core's check).
    #[test]
    fn the_music_notice_is_told_when_core_raises_it() {
        assert!(music_notice_due(false, true, false), "raised over words already shown");
        assert!(music_notice_due(false, true, true), "raised with new words");
        assert!(!music_notice_due(true, true, false), "not again while it stays on");
        assert!(music_notice_due(true, true, true), "new words while on");
        assert!(!music_notice_due(false, false, true) && !music_notice_due(true, false, true), "never while off");
    }

    /// C80b: a notice told while the window was hidden (music playing from the tray) is owed
    /// at the window's next show while it stays on; not once it has gone off; told once only.
    #[test]
    fn a_notice_told_in_a_hidden_window_is_owed_at_the_next_show() {
        assert!(music_notice_owed(false, true, true), "told unseen: owed");
        assert!(!music_notice_owed(false, false, true), "told where it was seen, or not told: not owed");
        assert!(music_notice_owed(true, false, true), "still on, no show yet: still owed");
        assert!(!music_notice_owed(true, false, false), "gone off before the show: not owed");
        assert!(!music_notice_owed(false, true, false), "never while off");
        // At the show it is taken (`swap(false)`): told once, then nothing at the shows after.
        let mut owed = music_notice_owed(false, true, true);
        let told_at_shows: Vec<bool> = (0..3).map(|_| std::mem::replace(&mut owed, false)).collect();
        assert_eq!(told_at_shows, [true, false, false]);
        assert!(!music_notice_owed(owed, false, true), "and it stays taken while on");
    }

    /// C89: what a Try again on the chip says of its check: the press's own answer, once, and
    /// nothing of it after Offline mode, a sign-out, or under another sign-in.
    #[test]
    fn a_try_again_is_answered_for_its_own_check_alone() {
        use super::core::MusicCheckOutcome::{Accepted, NoAnswer, Refused};
        let began = [Do::CheckMusic { count: 4, generation: 9 }];
        let pressed = |things: &[Do]| {
            let mut chip = ChipCheck { pressing: true, asked: None };
            chip.step(true, false, things);
            chip.pressing = false;
            chip
        };
        let refused = Some("Still not accepted. Checking again by itself.");
        let mut wrong = Vec::new();
        let mut is = |what: &'static str, said: Option<&'static str>, wanted: Option<&'static str>| if said != wanted { wrong.push((what, said)) };
        is("refused again", pressed(&began).answered((4, 9), Refused, true), refused);
        is("accepted", pressed(&began).answered((4, 9), Accepted, true), None);
        is("no answer came", pressed(&began).answered((4, 9), NoAnswer, true), Some("Still can't reach your server"));
        let mut offline = pressed(&began);
        offline.step(false, true, &[]);
        is("Offline mode, or a sign-out, first", offline.answered((4, 9), NoAnswer, true), None);
        is("the player holds another login", pressed(&began).answered((4, 9), Refused, false), None);
        let mut other = pressed(&began);
        is("another login's check", other.answered((4, 8), Refused, true), None);
        is("its own after that", other.answered((4, 9), Refused, true), refused);
        is("said once", other.answered((4, 9), Refused, true), None);
        let mut again = pressed(&began);
        again.pressing = true;
        again.step(true, false, &[]);
        again.pressing = false;
        is("a second press loses nothing", again.answered((4, 9), Refused, true), refused);
        is("and is said once", again.answered((4, 9), Refused, true), None);
        // Core's own check, and the page's Try again, are not the chip's.
        let mut by_itself = ChipCheck { pressing: false, asked: None };
        by_itself.step(false, false, &began);
        by_itself.step(true, false, &began);
        is("a check by itself, or the page's", by_itself.answered((4, 9), Refused, true), None);
        assert!(wrong.is_empty(), "{wrong:?}");
    }

    /// C89: with the machine itself: Offline mode switched on, and Sign out, let go of the check
    /// the chip is owed; its answer then says nothing, though Offline is off again.
    #[test]
    fn offline_mode_and_a_sign_out_let_go_of_the_chips_check() {
        let (_one, dir, _paths) = profile("chip-check");
        for leaves in [Happened::Offline(true), Happened::Pressed(Press::SignOut)] {
            let _rig = CallsRig::start();
            chip_check().asked = Some((3, 1));
            tell(Happened::Wake);
            assert_eq!(chip_check().asked, Some((3, 1)), "nothing else lets go of it");
            let what = format!("{leaves:?}");
            tell(leaves);
            assert_eq!(chip_check().asked.take(), None, "{what}");
            tell(Happened::Offline(false));
        }
        OFFLINE.store(false, Ordering::SeqCst);
        *WORKER.lock().unwrap() = None;
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// C78 (F4): every check core asks for is answered, whatever becomes of the rest of its
    /// list: here the list stops at a keep that does not hold, and there is no window to find
    /// the login on. Core is told "no answer" for it all the same, once.
    #[test]
    fn every_check_core_asks_for_is_answered() {
        let (_one, dir, paths) = profile("check-music");
        let kept = Note {
            request: 9,
            revoke: SignOutNote { session: SessionId::new(3).unwrap(), secret: SignOutSecret::from_hex(&"ef".repeat(32)).unwrap() },
            nexus: "https://nexus.example.org".into(),
            backend_id: "5c".repeat(16),
            restore: 1,
            made_ms: 5,
        };
        vault::fail_writes(Some("nexus-note"));
        run(&paths, Batch::of(epoch_now(), vec![Do::Keep(Keep::Note(kept)), Do::CheckMusic { count: 4, generation: 9 }], Cause::Other));
        vault::fail_writes(None);
        let until = Instant::now() + Duration::from_secs(5);
        while CHECKED.lock().unwrap().is_empty() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(*CHECKED.lock().unwrap(), vec![(4, 9, core::MusicCheckOutcome::NoAnswer)]);
        // A check that went is answered with what it found, once.
        let found = CheckMusic { count: 5, generation: 9, outcome: std::cell::Cell::new(core::MusicCheckOutcome::NoAnswer) };
        found.outcome.set(core::MusicCheckOutcome::Accepted);
        drop(found);
        assert_eq!(CHECKED.lock().unwrap()[1..], [(5, 9, core::MusicCheckOutcome::Accepted)]);
        NOT_KEPT.store(false, Ordering::SeqCst);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// QUIT-HOLD (the lead's ruling of 20 Dec 11:24): `nexus-effects` is one worker, taking the
/// lists in order. On the Wine rig the window's thread froze for 2 s at a quit's hide, and the
/// worker sat in a wait on the window for the list that showed the line `Away`, so the next
/// list, the last save's ask, went out only after `quitting` had stopped everything. A list
/// waits on the window only for what must be done there before anything after it (W7c MUST 2,
/// item 11): keeps and forgets that touch it, the journal's writes, a hand-over, the sign-in
/// screen, and a recap row or held question that changed. A line's status and an unchanged row
/// are put on the window without waiting.
#[cfg(test)]
mod quit_hold_tests {
    use super::*;
    use crate::controller::test_loop::{self, Loop};

    /// The window, parked: what the worker posts to it waits in `window.jobs` until the test
    /// runs it, as a window thread frozen at a hide holds it.
    fn parked(name: &str) -> (Loop, std::path::PathBuf, config::Paths) {
        vault::take_turn();
        let window = test_loop::take();
        let (dir, paths) = super::tests::reset_profile(name);
        (window, dir, paths)
    }

    /// `batches` run in order on a worker of their own, as `nexus-effects` runs them: whether all
    /// were done within `within`, the window parked meanwhile. What the worker posts to the
    /// window comes to the receiver given (a window of its own: a machine worker an earlier test
    /// left running posts to the shared loop, never here).
    fn worker_runs(paths: &config::Paths, batches: Vec<Batch>, within: Duration) -> (bool, std::thread::JoinHandle<()>, Receiver<test_loop::Job>) {
        let (done, finished) = mpsc::channel();
        let paths = paths.clone();
        let (work, jobs) = test_loop::own_window(move || {
            for batch in batches {
                run(&paths, batch);
            }
            let _ = done.send(());
        });
        let worker = std::thread::spawn(work);
        (finished.recv_timeout(within).is_ok(), worker, jobs)
    }

    fn ask(id: u64) -> Ask {
        Ask { id, generation: 0, method: Method::Post, url: "https://nexus.example.org/nexus/api/queue-save".into(),
            authorization: None, body: None, within_ms: 1_000, max_body: 1_024, app_request: None }
    }

    /// (i) A window frozen at a quit's hide holds up nothing the worker does off it: after the
    /// list that shows the line `Away` (with the recap row and held question unchanged), the
    /// next list's ask is dispatched and a result is handed on to its caller, all with the
    /// window parked.
    #[test]
    fn a_parked_window_does_not_hold_up_an_ask_or_a_result_behind_the_lines_away() {
        let (window, dir, paths) = parked("parked-away");
        let epoch = epoch_now();
        let mut away = Batch::of(epoch, Vec::new(), Cause::Other);
        away.line = vec![LineEffect::Show { status: core::LineStatus::Away, words: "" }];
        let (id, request) = (9_017, 9_018);
        let delivered = app_calls::wait_for(request);
        // As right after a start, the ask waits a moment on its own thread. Without that it can
        // have failed, and be off the list looked at below, before this thread looks.
        let started = machine().started_at.replace(Instant::now());
        let next = Batch::of(epoch, vec![Do::Ask(ask(id)), Do::AppResult { request, result: core::AppResult::Stopped }], Cause::Other);
        let (done, worker, jobs) = worker_runs(&paths, vec![away, next], Duration::from_secs(2));
        let dispatched = machine().asks.remove(&id).is_some();
        machine().started_at = started;
        drop(jobs); // the window goes: anything still waiting on it gives up
        drop(window);
        worker.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(done, "both lists were done with the window parked");
        assert!(dispatched, "the ask was dispatched");
        assert!(delivered(Duration::ZERO), "the result was handed on");
    }

    /// (ii) What must be done on the window before anything after it still waits for it, in
    /// order (W7c MUST 2, item 11): a recap row or held question that changed (and a start's,
    /// which shows both) holds the list until the window has run it.
    #[test]
    fn a_changed_recap_or_held_question_still_waits_on_the_window() {
        // (The window's loop is taken once a test: Slint takes one platform a thread.)
        let (window, dir, paths) = parked("parked-changed");
        for (recap_changed, held_changed) in [(true, false), (false, true), (true, true)] {
            let mut changed = Batch::of(epoch_now(), Vec::new(), Cause::Other);
            (changed.recap_changed, changed.held_changed) = (recap_changed, held_changed);
            let (done, worker, jobs) = worker_runs(&paths, vec![changed], Duration::from_millis(1_200));
            assert!(!done, "the list waits on the window ({recap_changed}, {held_changed})");
            let shown = jobs.recv_timeout(Duration::from_secs(1)).expect("the row and the question, posted");
            shown();
            drop(jobs);
            worker.join().unwrap();
        }
        drop(window);
        let _ = std::fs::remove_dir_all(&dir);
        // The rest of what waits on the window, as before: the journal's writes and the forgets
        // that are settled there, a hand-over, the sign-in screen, the end of a session.
        let source = include_str!("signin.rs");
        let perform = &source[source.find("fn perform(paths").unwrap()..source.find("/// Runs `job` on the window's thread and waits").unwrap()];
        for waits in ["on_window(epoch, || crate::journal::publish_account(None, false));", "on_window_settled(epoch, move || crate::controller::with(|ctl| ctl.forget_shared_queue(owner)))",
            "on_window_settled(epoch, crate::diagnostics::forget_choice)", "do_journal(epoch, journal)", "on_window(epoch, move || hand_over(hand, &cause, sharing, recap));",
            "on_window(epoch, move || show(shown));"] {
            assert!(perform.contains(waits), "{waits}");
        }
        let journal = &source[source.find("fn do_journal(").unwrap()..];
        assert!(journal[..journal.find("\n}\n").unwrap()].contains("let ran = on_window(epoch, move || {"));
    }

    /// (iii) The line's status is put on the window without the worker waiting for it, and only
    /// if, when the window comes to it, the list's time has not passed: not after a new epoch
    /// (signed out, a new start), and not once the app is quitting.
    #[test]
    fn the_lines_status_is_put_on_the_window_without_waiting_and_dropped_once_stale() {
        let (window, dir, _paths) = parked("parked-show");
        let shown = LINE_SHOWN.load(Ordering::SeqCst);
        let epoch = epoch_now();
        let (done, finished) = mpsc::channel();
        let (work, jobs) = test_loop::own_window(move || {
            show_line(epoch, core::LineStatus::Away, "");
            show_line(epoch, core::LineStatus::Ready, "");
            let _ = done.send(());
        });
        let worker = std::thread::spawn(work);
        let returned = finished.recv_timeout(Duration::from_secs(2)).is_ok();
        if let Ok(current) = jobs.recv_timeout(Duration::from_secs(1)) {
            current();
        }
        machine().epoch += 1; // signed out, or started again, before the window came to the second
        if let Ok(stale) = jobs.recv_timeout(Duration::from_secs(1)) {
            stale();
        }
        drop(jobs);
        drop(window);
        worker.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(returned, "the worker did not wait for the window");
        assert_eq!(LINE_SHOWN.load(Ordering::SeqCst), shown + 1, "the current one shown, the stale one dropped");
        let source = include_str!("signin.rs");
        let show = &source[source.find("fn show_line(").unwrap()..];
        assert!(show[..show.find("\n}\n").unwrap()].contains("epoch == epoch_now() && !QUITTING.load(Ordering::SeqCst)"), "dropped once quitting");
    }

    /// R-LEFT round 2: what the recap row shows also reads the journal (whether it records,
    /// the recap's confirmation), and a list changes that when it publishes the account. So a
    /// list that publishes it redraws the row and the held question after that publish, though
    /// the recap status, its choice and the held question are as they were: the notice's OK
    /// (it keeps the sign-in, and "What this server records" must follow it), and a sign-out
    /// that ends the session (it forgets the sign-in).
    #[test]
    fn a_list_that_publishes_the_account_redraws_the_recap_row_after_it() {
        let (window, dir, paths) = parked("parked-publish");
        let mut record = super::tests::saved();
        (record.notice, record.music) = (None, None);
        let kept = Batch::of(epoch_now(), vec![Do::Keep(Keep::Saved(record))], Cause::Other);
        let forgot = Batch::of(epoch_now(), vec![Do::Forget(Forget::Saved)], Cause::Other);
        for (what, batch) in [("the notice's OK keeps the sign-in", kept), ("a sign-out ends the session", forgot)] {
            assert!(!batch.recap_changed && !batch.held_changed, "{what}: nothing the row shows changed");
            let shown = RECAP_SHOWN.load(Ordering::SeqCst);
            let (done, finished) = mpsc::channel();
            let run_paths = paths.clone();
            let (work, jobs) = test_loop::own_window(move || {
                run(&run_paths, batch);
                let _ = done.send(());
            });
            let worker = std::thread::spawn(work);
            // Each job the list puts on the window, run in order; the redraws before each.
            let mut before = Vec::new();
            let until = std::time::Instant::now() + Duration::from_secs(5);
            while finished.try_recv().is_err() && std::time::Instant::now() < until {
                if let Ok(job) = jobs.recv_timeout(Duration::from_millis(50)) {
                    before.push(RECAP_SHOWN.load(Ordering::SeqCst) - shown);
                    job();
                }
            }
            drop(jobs);
            worker.join().unwrap();
            assert_eq!(RECAP_SHOWN.load(Ordering::SeqCst) - shown, 1, "{what}: the recap row and held question were redrawn");
            assert!(before.len() >= 2 && before.iter().all(|redrawn| *redrawn == 0),
                "{what}: the redraw is the list's last job, after the account's publish ({before:?})");
        }
        assert!(view().record.saved.is_none(), "the sign-out forgot what the OK kept");
        drop(window);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
