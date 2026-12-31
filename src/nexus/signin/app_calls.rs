use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use nexus_core::nexus::client::{AppResult, AppSession, Happened, Typed, app_room_wait_ms};
use nexus_core::nexus::transport::{TransportError, TransportReply};
use zeroize::Zeroizing;

use super::{NOT_KEPT, OFFLINE, QUITTING, machine, tell, view};
use crate::nexus::clock::Observation;

use crate::app_nexus_calls::{self, Context, Driver, StatsResult, TimedReply};
use crate::listening::reads::Attempt;

static PUBLISHED: Mutex<(Option<AppSession>, bool)> = Mutex::new((None, false));
static PENDING: LazyLock<Mutex<HashMap<u64, Pending>>> = LazyLock::new(|| Mutex::new(HashMap::new()));
// A cheap negative check on the typing path. The machine still checks the
// origin, session and advertised capability when accepting and sending the call.
static LYRICS: AtomicBool = AtomicBool::new(false);

pub(crate) fn lyrics_enabled() -> bool {
    #[cfg(test)]
    if let Some((_, offered)) = app_nexus_calls::TEST_LYRICS.get() { return offered; }
    LYRICS.load(Ordering::Acquire)
}

// Whether the server has suggestions and something to hear beside its requests.
static ASKS_MORE: AtomicBool = AtomicBool::new(false);

pub(crate) fn asks_more() -> bool {
    #[cfg(test)]
    if let Some(offered) = crate::asks::scene::more() { return offered; }
    ASKS_MORE.load(Ordering::Acquire)
}

/// Where the server that is signed in to gives out the sound of a file it holds.
pub(crate) fn sound_address() -> Option<String> {
    #[cfg(test)]
    if let Some(address) = crate::asks::scene::sound_address() { return Some(address); }
    context()?;
    let view = view();
    let origin = view.record.saved.as_ref()?.get("nexus")?.as_str()?;
    Some(format!("{origin}{}", nexus_core::nexus::asks::SOUND_PATH))
}

/// The same for the list of what sound the files hold: looked at while it is due.
static SOUNDS: AtomicBool = AtomicBool::new(false);

pub(crate) fn sounds_offered() -> bool {
    SOUNDS.load(Ordering::Acquire)
}

/// Whether the server keeps Recommended sets for playlists (`hello` has `recommended`).
static RECOMMENDED: AtomicBool = AtomicBool::new(false);
/// Whether Recommended is ready to ask right now (signed in, verified, online, and offered).
static RECOMMENDED_READY: AtomicBool = AtomicBool::new(false);

pub(crate) fn recommended_offered() -> bool {
    #[cfg(test)]
    if let Some(offered) = crate::controller::own_lists::test_recommended_offered() { return offered; }
    RECOMMENDED.load(Ordering::Acquire)
}

static NEXT_REQUEST: AtomicU64 = AtomicU64::new(0);
/// C61 (K2): how much longer a call whose deed was written is waited for, past the 57 s: core's
/// own limits end it well inside this (a parked answer's check, 18 s; a reconciliation, 10 s
/// from its first read, which may wait 17 s for a check).
const WRITTEN_GRACE_S: u64 = 60;

// C61 (L1): **core's reducer is the only owner of a call's completion.** The window's threads
// never complete, demote or replace a call's result: the effect worker hands on what core gave
// (`finish`, which takes no lock but this file's own), and a caller at its own time limit reads
// what core decided (`post`). Lock order: the machine's, then `PENDING`; nothing holding
// `PENDING` takes the machine's, so nothing called under the machine's lock can wait on it.

// An edit or the end of the lookup budget can revoke dispatch even between
// queuing the call and the driver's last check before the write.
#[derive(Clone)]
struct Lookup {
    cancelled: Arc<AtomicBool>,
    until: Instant,
}

fn revoked(cancelled: &AtomicBool, until: Instant) -> bool {
    cancelled.load(Ordering::Acquire) || Instant::now() >= until
}

impl Lookup {
    fn stopped(&self) -> bool {
        revoked(&self.cancelled, self.until) || !lyrics_enabled()
    }
}

struct Pending {
    stats: Option<Attempt>,
    lookup: Option<Lookup>,
    context: Context,
    sharing: Option<Arc<AtomicBool>>,
    done: Sender<Result<CheckedAnswer, TransportError>>,
    answer: Option<CheckedAnswer>,
}

struct CheckedAnswer {
    status: u16,
    body: Zeroizing<Vec<u8>>,
    clock: Option<Observation>,
}

pub(super) fn attach() {
    app_nexus_calls::attach(Driver { context, post, post_stats, session });
}

/// C61 (K7, L2): the session core has signed in now (its life may have moved, and Offline or
/// the session's check may be under way). Read from core, not from what is published: right
/// after a life moves the published session lags until the move is kept, and a screen must
/// not read that moment as "signed out". Never called with the machine's lock held.
fn session() -> Option<Context> {
    if QUITTING.load(Ordering::SeqCst) || NOT_KEPT.load(Ordering::SeqCst) {
        return None;
    }
    machine().client.app_session().map(Context::from)
}

fn context() -> Option<Context> {
    if QUITTING.load(Ordering::SeqCst) || NOT_KEPT.load(Ordering::SeqCst) {
        return None;
    }
    let live = machine().client.app_session()?;
    let kept = PUBLISHED.lock().ok()?.0?;
    if live.scope != kept.scope {
        return None;
    }
    Some(Context::from(AppSession { offline: live.offline || OFFLINE.load(Ordering::SeqCst), ..live }))
}

// A fresh live scope can outrun its keep. As on the ordinary app path,
// do not start reads for an identity until the worker has published it.
pub(super) fn published(session: AppSession) -> bool {
    PUBLISHED.lock().is_ok_and(|kept| kept.0.is_some_and(|app| app.scope == session.scope))
}

#[cfg(test)]
pub(super) fn publish_for_stats_test(session: Option<AppSession>) {
    PUBLISHED.lock().unwrap().0 = session;
}

// Publish after the worker has applied the session's keep and journal effects. Compare
// with the persisted view because the reducer may already have taken another step.
pub(super) fn publish() {
    let machine = machine();
    let state = machine.client.app_session().filter(|app| {
        let view = view();
        let Some(saved) = view.record.saved.as_ref() else { return false };
        let scope = app.scope;
        saved.get("backend_id").and_then(|id| id.as_str()) == Some(scope.backend.to_hex().as_str())
            && saved.get("account").and_then(|id| id.as_u64()) == Some(scope.account.get())
            && saved.pointer("/sign_out/session").and_then(|id| id.as_u64()) == Some(scope.session.get())
            && saved.get("life").and_then(|life| life.as_u64()) == Some(scope.life)
            && saved.get("restore").and_then(|restore| restore.as_u64()) == Some(scope.restore)
    });
    let supported = state.is_some() && machine.client.line_supported();
    // A new hello can change the feature set without moving AppSession.
    static STATS: AtomicU64 = AtomicU64::new(0);
    let capabilities = u64::from(machine.client.stats_overview_supported())
        | (u64::from(machine.client.stats_lookback_supported()) << 1);
    let stats_changed = STATS.swap(capabilities, Ordering::AcqRel) != capabilities;
    let lyrics = state.is_some() && machine.client.lyrics_search_supported();
    SOUNDS.store(state.is_some() && machine.client.song_quality_supported(), Ordering::Release);
    let recommended = state.is_some() && machine.client.recommended_supported();
    RECOMMENDED.store(recommended, Ordering::Release);
    let recommended_ready = recommended && state.is_some_and(|app| app.verified && !app.offline);
    let previously = LYRICS.swap(lyrics, Ordering::AcqRel);
    let more = state.is_some() && machine.client.asks_more_supported();
    drop(machine);
    if ASKS_MORE.swap(more, Ordering::AcqRel) != more {
        crate::controller::post(|ctl| ctl.asks_more_changed());
    }
    let republish = {
        let mut prior = PUBLISHED.lock().unwrap_or_else(|poison| poison.into_inner());
        let republish = republish(*prior, (state, supported));
        *prior = (state, supported);
        republish
    };
    if !RECOMMENDED_READY.swap(recommended_ready, Ordering::AcqRel) && recommended_ready {
        crate::controller::post(|ctl| ctl.recommended_became_offered());
    }
    if previously && (!lyrics || matches!(republish, Republish::All { changed: true, .. })) {
        crate::controller::post(|ctl| ctl.discard_stale_lyrics());
    }
    let draws = republish.draws();
    if draws == Draws::default() {
        if stats_changed { crate::listening::session_changed(); }
        return;
    }
    crate::listening::session_changed();
    crate::controller::post(move |ctl| {
        if draws.link_account {
            ctl.link_account();
        } else if draws.connect_reason {
            // Only Connect's words (W28): nothing let go, no notice dropped.
            ctl.link_connect_reason();
        }
        if draws.sharing {
            ctl.shared_session_changed();
        }
        if draws.requests_refresh {
            crate::requests::refresh();
        }
        // The sidebar's Requests entry (kept while unverified) and the page's words.
        if draws.requests_entry {
            ctl.requests_source_changed(false);
        }
    });
}

/// What a change of the published session draws again (C34, M5; W28 for Connect's reason).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Draws {
    /// Stats' words.
    stats: bool,
    /// Connect in full (`link_account`): its account, and what it lets go of.
    link_account: bool,
    /// Connect's reason alone: "Connecting…" or "can't reach" follows `checking` (W28).
    connect_reason: bool,
    sharing: bool,
    requests_refresh: bool,
    requests_entry: bool,
}

impl Republish {
    fn draws(&self) -> Draws {
        match *self {
            Republish::Nothing => Draws::default(),
            // Only core's "checking" changed (C34, M5): only what shows it is drawn again,
            // Stats' words, Requests' entry and words, and Connect's reason (W28). Connect in
            // full (`link_account`) and sharing are not re-run on it: while unverified,
            // `link_account` lets Connect's notice and steering go each time it runs.
            Republish::Checking => Draws { stats: true, connect_reason: true, requests_entry: true, ..Draws::default() },
            Republish::All { changed, checking } => Draws {
                stats: true,
                link_account: true,
                connect_reason: true,
                sharing: true,
                requests_refresh: changed,
                requests_entry: changed || checking,
            },
        }
    }
}

/// What a change of the published session draws again (C34, M5).
#[derive(Debug, PartialEq, Eq)]
enum Republish {
    Nothing,
    /// Only `checking` changed: the screens that show it.
    Checking,
    /// Anything else: everything that follows the session; `changed`: another session, or
    /// Offline or verification turned, so Requests asks its status again; `checking`: it
    /// turned too.
    All { changed: bool, checking: bool },
}

fn republish(prior: (Option<AppSession>, bool), now: (Option<AppSession>, bool)) -> Republish {
    if prior == now {
        return Republish::Nothing;
    }
    match (prior.0, now.0) {
        (Some(before), Some(after)) if prior.1 == now.1 && AppSession { checking: after.checking, ..before } == after => Republish::Checking,
        (Some(before), Some(after)) => Republish::All {
            changed: !before.scope.same_session(after.scope) || before.offline != after.offline || before.verified != after.verified,
            checking: before.checking != after.checking,
        },
        _ => Republish::All { changed: true, checking: false },
    }
}

fn pending() -> MutexGuard<'static, HashMap<u64, Pending>> {
    PENDING.lock().unwrap_or_else(|poison| poison.into_inner())
}

/// A caller waiting for `request`'s result, for the worker's tests: whether it was handed on
/// within the time given.
#[cfg(test)]
pub(super) fn wait_for(request: u64) -> impl Fn(Duration) -> bool {
    use nexus_core::nexus::{account::{AccountId, SessionId}, client::AppScope, proto::BackendId};
    let scope = AppScope { generation: 1, backend: BackendId::from_bytes([1; 16]), account: AccountId::new(7).unwrap(),
        session: SessionId::new(3).unwrap(), restore: 0, life: 1 };
    let context = Context::from(AppSession { scope, offline: false, verified: true, checking: false });
    let (done, result) = mpsc::channel();
    pending().insert(request, Pending { context, done, answer: None, sharing: None, lookup: None, stats: None });
    move |within| result.recv_timeout(within).is_ok()
}

pub(super) fn stats_attempt(request: u64) -> Option<Attempt> {
    pending().get(&request)?.stats.clone()
}

pub(crate) fn revoke_stats(matches: impl Fn(&Attempt) -> bool) {
    let request = pending().iter().find_map(|(request, task)| {
        let stats = task.stats.as_ref().filter(|stats| matches(stats))?;
        stats.withdraw();
        Some(*request)
    });
    // Never tell the machine while holding PENDING.
    if let Some(request) = request { tell(Happened::AppCancelled { request }); }
}

impl Pending {
    fn waiting(&self, machine: &super::Machine) -> bool {
        self.lookup.as_ref().is_none_or(|lookup| !lookup.stopped())
            && (self.sharing.is_none() || (permitted(self.sharing.as_ref())
                && machine.client.app_session().is_some_and(|session| session.scope == self.context.scope())
                && machine.client.line_supported()))
            && self.stats.as_ref().is_none_or(|attempt| attempt.permit(super::read_access(machine), None))
    }
}

pub(super) fn waiting(request: u64, machine: &super::Machine) -> bool {
    pending().get(&request).is_some_and(|task| task.waiting(machine))
}

// MACHINE → PENDING → stats owner. Pending cannot disappear between the
// final registration check and the claim. Drop both inner locks before write.
pub(super) fn grant(request: u64, machine: &mut super::Machine, ask: u64, now: u64) -> bool {
    let pending = pending();
    let Some(task) = pending.get(&request) else { return false };
    task.waiting(machine) && machine.client.grant_ask(ask, now)
        && task.stats.as_ref().is_none_or(|attempt| attempt.permit(super::read_access(machine), Some(ask)))
}

fn permitted(sharing: Option<&Arc<AtomicBool>>) -> bool {
    sharing.is_none_or(|permit| permit.load(Ordering::Acquire))
}

pub(super) fn stage(request: u64, status: u16, body: &[u8], clock: Option<Observation>) {
    if let Some(pending) = pending().get_mut(&request) {
        pending.answer = Some(CheckedAnswer { status, body: Zeroizing::new(body.to_vec()), clock });
    }
}

/// Hands core's result for `request` to its caller, as core gave it (L1, L2): for the account it
/// was decided for, however late, whoever is signed in by then. Takes no lock but `PENDING`, so
/// it may be called from anywhere but must not be called holding the machine's lock (L1).
/// Sharing's caller checks its own permit on what it is handed (`sync::network`).
pub(super) fn finish(request: u64, result: AppResult) {
    let Some(Pending { done, answer, .. }) = pending().remove(&request) else { return };
    let _ = done.send(delivered(result, answer));
}

fn delivered(result: AppResult, answer: Option<CheckedAnswer>) -> Result<CheckedAnswer, TransportError> {
    match (result, answer) {
        (AppResult::Checked, Some(answer)) => Ok(answer),
        (AppResult::Stopped, _) => Err(TransportError::Stopped),
        // C61: written, and nothing core could read established whether it was done.
        (AppResult::Unsure, _) => Err(TransportError::Unconfirmed),
        // C61 (K6): core's reconciliation of a written delete whose answer was lost.
        (AppResult::NotYet, _) => Err(TransportError::NotYet),
        (AppResult::Done { life }, _) => Err(TransportError::Done { life }),
        _ => Err(TransportError::Unreachable),
    }
}

/// C86: a call core never sent, every place being taken, is not "can't reach": its caller goes
/// on waiting here, and it is asked again as core says (`app_room_wait_ms`), each try a new
/// request that checks the permit, the session and the server afresh.
pub(super) fn post(context: Context, path: &str, body: &[u8], sharing: Option<Arc<AtomicBool>>) -> Result<TimedReply, TransportError> {
    let began = Instant::now();
    let waits = || app_nexus_calls::WAITS.with_borrow(|waits| waits.as_ref().is_none_or(|waits| waits()));
    loop {
        let mut no_room = false;
        let answer = post_once(context, path, body, sharing.clone(), &mut no_room, None, None);
        let wait = (no_room && waits()).then(|| app_room_wait_ms(began.elapsed().as_millis() as u64)).flatten();
        let Some(wait) = wait else { app_nexus_calls::UNSENT.set(no_room); return answer };
        std::thread::sleep(Duration::from_millis(wait));
        if !waits() { return answer; }
    }
}

/// A disposable read. No wait for a free place, and no retry. Use the same
/// session driver, cancellation and result ownership as other account calls.
pub(crate) fn lookup_lyrics(
    who: Context, words: String, cancelled: Arc<AtomicBool>, until: Instant,
) -> Option<nexus_core::nexus::lyrics::Answer> {
    use nexus_core::nexus::{account, lyrics};
    let lookup = Lookup { cancelled, until };
    if !app_nexus_calls::active(who) || lookup.stopped() {
        return None;
    }
    let body = account::encode(&lyrics::Request { head: who.head(), words }).ok()?;
    let answer = post_once(who, lyrics::PATH, body.bytes(), None, &mut false, Some(lookup.clone()), None).ok()?.reply;
    (answer.status == 200 && !lookup.stopped()).then(|| account::read(&answer.body).ok()).flatten()
}

pub(crate) fn post_stats(context: Context, path: &str, body: &[u8], attempt: Attempt) -> StatsResult {
    let mut no_room = false;
    let reply = post_once(context, path, body, None, &mut no_room, None, Some(attempt));
    if no_room { StatsResult::NoRoom } else { StatsResult::Reply(reply.map(|answer| answer.reply)) }
}

fn post_once(
    context: Context, path: &str, body: &[u8], sharing: Option<Arc<AtomicBool>>,
    no_room: &mut bool, lookup: Option<Lookup>, stats: Option<Attempt>,
) -> Result<TimedReply, TransportError> {
    if !permitted(sharing.as_ref()) {
        return Err(TransportError::Stopped);
    }
    let request = NEXT_REQUEST.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
    let text = std::str::from_utf8(body).map_err(|_| TransportError::Unreachable)?;
    let (done, result) = mpsc::channel();
    pending().insert(request, Pending { context, done, answer: None, sharing, lookup: lookup.clone(), stats: stats.clone() });
    if let Some(attempt) = &stats
        && !super::with_stats_access(|access| attempt.permit(access, None)) {
        pending().remove(&request);
        return Err(TransportError::Stopped);
    }
    if !super::tell_taken(Happened::AppPost { request, scope: context.scope(), path: path.into(), body: Typed::new(text) }) {
        // No machine took the call (stopped, or the app ending): core never had it.
        pending().remove(&request);
        return Err(TransportError::Stopped);
    }
    // A revoke can race admission before core even knows this request.
    if stats.as_ref().is_some_and(Attempt::withdrawn) {
        tell(Happened::AppCancelled { request });
    }
    // Includes the effect queue, W7's initial delay, the child process deadline and the
    // writer's confirmation of a life move. This worker never retries an expired ask.
    // Since C37 a call made after a failure first waits for core's check of the server: at
    // most `HELLO_WITHIN_MS` (10 s) for that hello, then the call's own limit (Requests' 35 s),
    // 45 s of the 57; the margin left for the rest is 12 s, less than before. A held call that
    // is dropped (another server found, the session ended) is answered at once by core.
    let mut answer = if let Some(lookup) = lookup {
        // At most one short wait after a more recent edit or the page deadline.
        loop {
            if lookup.stopped() { break Err(mpsc::RecvTimeoutError::Timeout); }
            match result.recv_timeout(Duration::from_millis(20)) {
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                received => break received,
            }
        }
    } else {
        result.recv_timeout(Duration::from_secs(57))
    };
    // C61 (K2, L2): a deed written, or a result core has decided and the worker has yet to hand
    // on, is core's to end: a result decided is read now; a deed written waits for core's own
    // limits (a late answer's check, a delete's reconciliation), never "not reached".
    if answer.is_err() {
        let (written, decided) = {
            let machine = machine();
            (machine.client.app_call_written(request), machine.client.app_call_result(request))
        };
        if decided.is_none() && written {
            answer = result.recv_timeout(Duration::from_secs(WRITTEN_GRACE_S));
        }
    }
    let answer = answer.unwrap_or_else(|_| given_up(request, &result));
    *no_room = answer.is_err() && machine().client.app_call_result(request) == Some(AppResult::NoRoom);
    // L2: delivered; core may forget the call.
    tell(Happened::AppTaken { request });
    answer.map(|CheckedAnswer { status, mut body, clock }| TimedReply {
        reply: TransportReply { status, body: std::mem::take(&mut *body) },
        clock,
    })
}

/// The caller's own time limit (L2): it decides nothing. If the worker is handing the result on
/// at this moment, that is waited for. Otherwise the call is core's to settle now
/// (`AppCancelled`: a deed written, not known; a result already decided, that one), and what
/// core decided is what the caller gets; with no machine left, stopped.
fn given_up(request: u64, result: &mpsc::Receiver<Result<CheckedAnswer, TransportError>>) -> Result<CheckedAnswer, TransportError> {
    let Some(Pending { answer, .. }) = pending().remove(&request) else {
        // `finish` took it and is sending: the send follows its removal with nothing between.
        return result.recv().unwrap_or(Err(TransportError::Stopped));
    };
    tell(Happened::AppCancelled { request });
    let decided = machine().client.app_call_result(request);
    delivered(decided.unwrap_or(AppResult::Stopped), answer)
}

#[cfg(test)]
mod republish_tests {
    use super::*;
    use nexus_core::nexus::{account::{AccountId, SessionId}, client::AppScope, proto::BackendId};

    fn session(verified: bool, checking: bool) -> AppSession {
        AppSession {
            scope: AppScope { generation: 1, backend: BackendId::from_bytes([1; 16]), account: AccountId::new(7).unwrap(),
                session: SessionId::new(3).unwrap(), restore: 0, life: 1 },
            offline: false, verified, checking,
        }
    }

    /// C34 (the lead's M5): a flip of `checking` alone draws again only what shows it (Stats and
    /// Requests); Connect and sharing are re-run only on the changes they follow.
    #[test]
    fn a_flip_of_checking_alone_draws_only_what_shows_it() {
        let quiet = (Some(session(false, false)), false);
        let near = (Some(session(false, true)), false);
        assert_eq!(republish(quiet, near), Republish::Checking);
        assert_eq!(republish(near, quiet), Republish::Checking);
        assert_eq!(republish(near, near), Republish::Nothing);
        // What the flip draws: Stats, Requests and Connect's reason, and nothing that lets go
        // (W28).
        assert_eq!(Republish::Checking.draws(),
            Draws { stats: true, connect_reason: true, requests_entry: true, link_account: false, sharing: false, requests_refresh: false });
        assert_eq!(Republish::Nothing.draws(), Draws::default());
        assert_eq!(republish(near, (Some(session(true, false)), false)), Republish::All { changed: true, checking: true }, "verified");
        assert_eq!(republish(near, (Some(session(false, true)), true)), Republish::All { changed: false, checking: false }, "line support turned");
        assert_eq!(republish((None, false), quiet), Republish::All { changed: true, checking: false }, "signed in");
        let other = AppSession { scope: AppScope { session: SessionId::new(4).unwrap(), ..session(false, true).scope }, ..session(false, false) };
        assert_eq!(republish(near, (Some(other), false)), Republish::All { changed: true, checking: true }, "another session");
    }
}

#[test]
fn lyric_search_revokes_a_queued_write_on_edit_or_deadline() {
    let cancelled = AtomicBool::new(false);
    let later = Instant::now() + Duration::from_secs(30);
    assert!(!revoked(&cancelled, later));
    assert!(revoked(&cancelled, Instant::now()));
    cancelled.store(true, Ordering::Release);
    assert!(revoked(&cancelled, later));
}
