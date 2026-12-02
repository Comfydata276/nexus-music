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
    app_nexus_calls::attach(Driver { context, post });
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
    let (changed, checking) = {
        let mut prior = PUBLISHED.lock().unwrap_or_else(|poison| poison.into_inner());
        if *prior == (state, supported) {
            return;
        }
        let changed = match (prior.0, state) {
            (Some(before), Some(now)) => !before.scope.same_session(now.scope)
                || before.offline != now.offline || before.verified != now.verified,
            _ => true,
        };
        // Whether core's check is out or near changed: the screens' words follow it (C34).
        let checking = matches!((prior.0, state), (Some(before), Some(now)) if before.checking != now.checking);
        *prior = (state, supported);
        (changed, checking)
    };
    crate::listening::session_changed();
    crate::controller::post(move |ctl| {
        ctl.link_account();
        ctl.shared_session_changed();
        if changed {
            crate::requests::refresh();
        }
        // The sidebar's Requests entry (kept while unverified) and the page's words (C34).
        if changed || checking {
            ctl.requests_source_changed(false);
        }
    });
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
    let result = if result == AppResult::Checked && (!app_nexus_calls::active(owner) || !permitted(sharing.as_ref())) {
        AppResult::Stopped
    } else {
        result
    };
    let result = match (result, answer) {
        (AppResult::Checked, Some(answer)) => Ok(answer),
        (AppResult::Stopped, _) => Err(TransportError::Stopped),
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
    match result.recv_timeout(Duration::from_secs(57)) {
        Ok(answer) => answer.map(|CheckedAnswer { status, mut body, clock }| TimedReply {
            reply: TransportReply { status, body: std::mem::take(&mut *body) },
            clock,
        }),
        Err(_) => {
            pending().remove(&request);
            tell(Happened::AppCancelled { request });
            Err(if app_nexus_calls::active(context) { TransportError::Unreachable } else { TransportError::Stopped })
        }
    }
}
