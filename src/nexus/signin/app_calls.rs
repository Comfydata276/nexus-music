use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::Duration;

use nexus_core::nexus::client::{AppResult, AppScope, AppSession, Happened, Typed};
use nexus_core::nexus::requests::{TransportError, TransportReply};
use zeroize::Zeroizing;

use super::{NOT_KEPT, OFFLINE, QUITTING, machine, tell, view};
use crate::nexus::clock::Observation;

use crate::app_nexus_calls::{self, Context, Driver, TimedReply};

static PUBLISHED: Mutex<(Option<AppSession>, bool)> = Mutex::new((None, false));
static PENDING: LazyLock<Mutex<HashMap<u64, Pending>>> = LazyLock::new(|| Mutex::new(HashMap::new()));
static NEXT_REQUEST: AtomicU64 = AtomicU64::new(0);
/// C61 (K2): how much longer a call whose deed was written is waited for, past the 57 s: core's
/// own limits end it well inside this (a parked answer's check, 18 s; a reconciliation, 10 s
/// from its first read, which may wait 17 s for a check).
const WRITTEN_GRACE_S: u64 = 60;

struct Pending {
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
    app_nexus_calls::attach(Driver { context, post, owns });
}

/// C61 (K7): core still has the session that made `call` signed in (its life may have moved,
/// and Offline or the session's check may be under way). Read from core, not from what is
/// published: right after a life moves the published session lags until the move is kept,
/// and a delete's result must not read as "signed out" in that moment.
fn owns(call: Context) -> bool {
    !QUITTING.load(Ordering::SeqCst) && !NOT_KEPT.load(Ordering::SeqCst)
        && machine().client.app_session().is_some_and(|live| live.scope.same_session(call.scope()))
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
    drop(machine);
    let republish = {
        let mut prior = PUBLISHED.lock().unwrap_or_else(|poison| poison.into_inner());
        let republish = republish(*prior, (state, supported));
        *prior = (state, supported);
        republish
    };
    let draws = republish.draws();
    if draws == Draws::default() {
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

pub(super) fn waiting(request: u64, sharing_allowed: impl FnOnce(AppScope) -> bool) -> bool {
    pending().get(&request).is_some_and(|task| {
        task.sharing.is_none()
            || (permitted(task.sharing.as_ref()) && sharing_allowed(task.context.scope()))
    })
}

fn permitted(sharing: Option<&Arc<AtomicBool>>) -> bool {
    sharing.is_none_or(|permit| permit.load(Ordering::Acquire))
}

pub(super) fn stage(request: u64, status: u16, body: &[u8], clock: Option<Observation>) {
    if let Some(pending) = pending().get_mut(&request) {
        pending.answer = Some(CheckedAnswer { status, body: Zeroizing::new(body.to_vec()), clock });
    }
}

pub(super) fn finish(request: u64, result: AppResult) {
    let Some(Pending { done, answer, context: owner, sharing }) = pending().remove(&request) else { return };
    // C61 (K7): permission to send is not permission to hear: an answer core checked for the
    // session that made the call is delivered to it even if Offline was switched on since (or
    // the session's check is under way again). Sharing's answers follow sharing's own permit.
    let deliverable = match &sharing {
        Some(_) => app_nexus_calls::active(owner) && permitted(sharing.as_ref()),
        None => app_nexus_calls::owns(owner),
    };
    let result = if result == AppResult::Checked && !deliverable { AppResult::Stopped } else { result };
    let result = match (result, answer) {
        (AppResult::Checked, Some(answer)) => Ok(answer),
        (AppResult::Stopped, _) => Err(TransportError::Stopped),
        // C61: written, and nothing core could read established whether it was done.
        (AppResult::Unsure, _) => Err(TransportError::Unconfirmed),
        // C61 (K6): core's reconciliation of a written delete whose answer was lost.
        (AppResult::NotYet, _) => Err(TransportError::NotYet),
        (AppResult::Done { life }, _) => Err(TransportError::Done { life }),
        _ => Err(TransportError::Unreachable),
    };
    let _ = done.send(result);
}

fn post(context: Context, path: &str, body: &[u8], sharing: Option<Arc<AtomicBool>>) -> Result<TimedReply, TransportError> {
    if !permitted(sharing.as_ref()) {
        return Err(TransportError::Stopped);
    }
    let request = NEXT_REQUEST.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
    let text = std::str::from_utf8(body).map_err(|_| TransportError::Unreachable)?;
    let (done, result) = mpsc::channel();
    pending().insert(request, Pending { context, done, answer: None, sharing });
    tell(Happened::AppPost { request, scope: context.scope(), path: path.into(), body: Typed::new(text) });
    // Includes the effect queue, W7's initial delay, the child process deadline and the
    // writer's confirmation of a life move. This worker never retries an expired ask.
    // Since C37 a call made after a failure first waits for core's check of the server: at
    // most `HELLO_WITHIN_MS` (10 s) for that hello, then the call's own limit (Requests' 35 s),
    // 45 s of the 57; the margin left for the rest is 12 s, less than before. A held call that
    // is dropped (another server found, the session ended) is answered at once by core.
    let mut answer = result.recv_timeout(Duration::from_secs(57));
    // C61 (K2): a deed written is core's to end, within its own limits (a late answer's check,
    // a delete's reconciliation): this worker's limit never ends it as "not reached".
    if answer.is_err() && machine().client.app_call_written(request) {
        answer = result.recv_timeout(Duration::from_secs(WRITTEN_GRACE_S));
    }
    match answer {
        Ok(answer) => answer.map(|CheckedAnswer { status, mut body, clock }| TimedReply {
            reply: TransportReply { status, body: std::mem::take(&mut *body) },
            clock,
        }),
        Err(_) => {
            pending().remove(&request);
            // C61: given up on after its write: whether it was done is not known.
            let written = machine().client.app_call_written(request);
            tell(Happened::AppCancelled { request });
            Err(if written {
                TransportError::Unconfirmed
            } else if app_nexus_calls::active(context) {
                TransportError::Unreachable
            } else {
                TransportError::Stopped
            })
        }
    }
}

#[cfg(test)]
mod republish_tests {
    use super::*;
    use nexus_core::nexus::{account::{AccountId, SessionId}, proto::BackendId};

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
