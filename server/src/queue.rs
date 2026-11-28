//! The app's bounded queue save and fetch. The keeper owns the durable turn.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, PoisonError};

use axum::{
    Extension, Router,
    body::{Body, Bytes},
    extract::State,
    http::{HeaderMap, Response},
    routing::post,
};
use nexus_core::nexus::{
    account::{self, NotSignedIn, Refusal, Reply, RequestHead, SessionId},
    kept::Fingerprint,
    line::{Kind, SharingPost},
    queue::{READ_BYTES, ReadRequest, SAVE_BYTES, SaveRequest},
};

use crate::{
    accounts::{routes::bearer, session::Accounts},
    events,
    head::Route,
    live::Registry,
    store::sharing::Sharing,
};

const READ_PATH: &str = SharingPost::Read(Kind::Queue).path();
pub(crate) const SAVE_PATH: &str = SharingPost::QueueSave.path();
pub(crate) const ROUTES: [Route; 2] = [
    Route::new(READ_PATH, "POST", READ_BYTES),
    Route::new(SAVE_PATH, "POST", SAVE_BYTES),
];

/// Sharing time at complete HTTP body ingress, before waiting on the writer.
#[derive(Clone, Copy)]
pub(crate) struct ReceivedAt(pub u64);

#[derive(Default)]
pub(crate) struct SaveSlots(Arc<Mutex<HashSet<SessionId>>>);

impl SaveSlots {
    pub(crate) fn take(&self, session: SessionId) -> Result<SaveSlot, Refusal> {
        if !self.0.lock().unwrap_or_else(PoisonError::into_inner).insert(session) {
            return Err(events::busy());
        }
        Ok(Arc::new(SaveLease { slots: self.0.clone(), session }))
    }
}

/// The listener holds one while reading. The writer keeps a copy until its turn ends.
pub(crate) type SaveSlot = Arc<SaveLease>;

pub(crate) struct SaveLease {
    slots: Arc<Mutex<HashSet<SessionId>>>,
    session: SessionId,
}

impl Drop for SaveLease {
    fn drop(&mut self) {
        self.slots.lock().unwrap_or_else(PoisonError::into_inner).remove(&self.session);
    }
}

#[derive(Clone)]
struct Calls {
    accounts: Arc<Accounts>,
    public_origin: Option<Arc<str>>,
    budget: u64,
}

pub(crate) fn router(base: Router, accounts: Arc<Accounts>, public_origin: Option<Arc<str>>, budget: u64) -> Router {
    base.merge(Router::new()
        .route(READ_PATH, post(read))
        .route(SAVE_PATH, post(save))
        .with_state(Calls { accounts, public_origin, budget }))
}

async fn read(State(calls): State<Calls>, headers: HeaderMap, body: Bytes) -> Response<Body> {
    let Ok(request) = account::read::<ReadRequest>(&body) else {
        return events::finish(Err(Refusal::Malformed));
    };
    let reply = calls.turn(&headers, request.head, |sharing, registry| {
        let account = sharing.scope().account;
        sharing.queue(|device| registry.and_then(|lines| lines.current_place(account, device)))
    }).await;
    events::finish(reply.and_then(|reply| events::result(reply, account::encode)))
}

async fn save(
    State(calls): State<Calls>,
    Extension(ReceivedAt(received_at)): Extension<ReceivedAt>,
    slot: Option<Extension<SaveSlot>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response<Body> {
    let Ok(request) = account::read::<SaveRequest>(&body) else {
        return events::finish(Err(Refusal::Malformed));
    };
    let head = RequestHead { speaks: request.head.speaks, restore: request.head.restore };
    let budget = calls.budget;
    let reply = calls.turn(&headers, head, move |sharing, registry| {
        let _slot = slot;
        let account = sharing.scope().account;
        let written = match sharing.save_queue(&request, received_at, budget, |device| {
            registry.and_then(|lines| lines.current_place(account, device))
        }) {
            Ok(written) => written,
            Err(refusal) => {
                // The keeper can report an error after SQLite committed. Publish
                // only a revision visible in a fresh committed snapshot.
                if refusal == Refusal::NotDealtWith
                    && let Some(registry) = registry
                    && let Ok(committed) = sharing.queue(|_| None)
                {
                    registry.notice(account, Kind::Queue, committed.current.revision);
                }
                return Err(refusal);
            }
        };
        if let (Some(registry), Some(notice)) = (registry, written.notice) {
            registry.notice(account, notice.kind, notice.revision);
        }
        Ok(written.answer)
    }).await;
    events::finish(reply.and_then(|reply| events::result(reply, account::encode)))
}

impl Calls {
    async fn turn<T: Send + 'static>(
        &self,
        headers: &HeaderMap,
        head: RequestHead,
        step: impl FnOnce(&mut Sharing<'_>, Option<&Registry>) -> Result<T, Refusal> + Send + 'static,
    ) -> Result<Reply<T>, Refusal> {
        if crate::admin::is_browser(headers) && !crate::admin::browser_origin_allowed(headers, self.public_origin.as_deref()) {
            return Err(Refusal::Malformed);
        }
        let hash = bearer(headers)
            .map(|bearer| Fingerprint::of(bearer.expose_bytes()))
            .ok_or(Refusal::NotSignedIn(NotSignedIn::SessionEnded))?;
        let clock = self.accounts.clock.clone();
        let registry = self.accounts.live_registry().cloned();
        events::answer(self.accounts.desk.ask(move |keeper| {
            let mut sharing = Sharing::open(keeper, &head, &hash, clock())?;
            let result = step(&mut sharing, registry.as_deref())?;
            Ok(Reply::Done { result, receipt: sharing.receipt()? })
        }).await)
    }
}
