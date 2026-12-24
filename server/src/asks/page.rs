//! The admin page's side of requests: who may ask, and (once core holds its wire) the list of
//! what everybody asked for. Each call needs the page's own session, live and an admin's, and a
//! browser's Origin that is ours.

use std::sync::Arc;

use axum::Extension;
use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{HeaderMap, Response};
use nexus_core::nexus::account::{self, AccountId, DeviceId, NotSignedIn, RequestHead};
use nexus_core::nexus::admin;
use nexus_core::nexus::kept::{Access, Account, Bearer, Denied, GrantUse, SessionKind};

use super::{Asks, Ingress};
use crate::accounts::{admit::Caller, rows};
use crate::events;
use crate::store::keeper::Keeper;

pub(super) fn admin_reply<T: admin::ResultBody>(answer: Result<T, admin::Refusal>) -> Response<Body> {
    let reply = match answer {
        Ok(result) => admin::Reply::Done(result),
        Err(why) => admin::Reply::Refused(why),
    };
    match admin::encode(&reply) {
        Ok(body) => events::respond(crate::accounts::session::Answer { status: reply.status(), body }),
        Err(_) => events::respond(crate::accounts::music::refused(admin::Refusal::NotDealtWith)),
    }
}

pub(super) fn admin_denied() -> admin::Refusal {
    admin::Refusal::NotAllowed(admin::Denial::Denied)
}

pub(super) fn admin_input<T, E>(
    service: &Asks, caller: Option<Extension<Caller>>, headers: &HeaderMap, body: Bytes,
    read: impl FnOnce(&[u8]) -> Result<T, E>, head: impl FnOnce(&T) -> &RequestHead,
) -> Result<(T, Ingress), admin::Refusal> {
    use zeroize::Zeroize;
    let request = crate::admin::browser_origin_allowed(headers, service.origin.as_deref())
        .then(|| read(&body));
    if let Ok(mut unique) = body.try_into_mut() {
        unique.as_mut().zeroize();
    }
    let request = request.ok_or_else(admin_denied)?.map_err(|_| admin::Refusal::Malformed)?;
    let ingress = service.admitted(headers, caller, head(&request)).map_err(admin_from_account)?;
    Ok((request, ingress))
}

pub(super) fn admin_target(keeper: &mut Keeper, actor: &Account, target: AccountId) -> Result<Option<Account>, admin::Refusal> {
    if actor.state().id == target {
        return Ok(None);
    }
    if !rows::account_exists(keeper.data().connection(), target.get()).map_err(|_| admin::Refusal::NotDealtWith)? {
        return Err(admin::Refusal::NotAllowed(admin::Denial::NoSuchAccount));
    }
    keeper.load(target.get()).map(Some).map_err(|_| admin::Refusal::NotDealtWith)
}

pub(super) async fn set_requests_enabled(
    State(service): State<Arc<Asks>>,
    caller: Option<Extension<Caller>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response<Body> {
    let (request, ingress) = match admin_input(&service, caller, &headers, body, admin::read::<admin::SetRequestsEnabled>, |ask| &ask.head) {
        Ok(input) => input,
        Err(why) => return admin_reply::<admin::Applied>(Err(why)),
    };
    let clock = service.accounts.clock.clone();
    let finished = service.accounts.desk.ask(move |keeper| {
        let now = clock();
        let (device, mut actor) = admin_actor(keeper, &request.head, &ingress, now)?;
        let account = request.change.account;
        let mut target = admin_target(keeper, &actor, account)?;
        let current = keeper.requests_switch(account.get()).map_err(|_| admin::Refusal::NotDealtWith)?;
        let grant = GrantUse { request_id: request.request_id, secret: &request.grant };
        let bearer = Bearer { device, hash: &ingress.hash, grant: Some(grant) };
        actor.request(request.head.restore, keeper.clock(now), |turn| {
            turn.set_requests_enabled(bearer, account, request.change.enabled, current.revision, target.as_mut())
        }).apply(|effects| keeper.persist(effects, &[], now))
            .map_err(|_| admin::Refusal::NotDealtWith)?
            .map_err(admin_said)?;
        Ok(admin::Applied {})
    }).await.unwrap_or(Err(admin::Refusal::Busy { retry_after_seconds: account::Wait::new(1) }));
    admin_reply(finished)
}

pub(super) fn admin_actor(keeper: &mut Keeper, head: &RequestHead, ingress: &Ingress, now: u64) -> Result<(DeviceId, Account), admin::Refusal> {
    admin_actor_as(keeper, head, ingress, now, false)
}

pub(super) fn admin_actor_as(
    keeper: &mut Keeper, head: &RequestHead, ingress: &Ingress, now: u64, passive: bool,
) -> Result<(DeviceId, Account), admin::Refusal> {
    let (_, device, mut actor, kind) = if passive {
        // Access::Read in authenticated would already renew the session.
        let (number, device, actor) = events::signed_in(keeper, head, &ingress.hash).map_err(admin_from_account)?;
        (number, device, actor, SessionKind::AdminPage)
    } else {
        events::authenticated(keeper, head, &ingress.hash, Access::Read, now).map_err(admin_from_account)?
    };
    ingress.check(&actor, device, kind).map_err(admin_from_account)?;
    actor.request(head.restore, keeper.clock(now), |turn| {
        let bearer = Bearer { device, hash: &ingress.hash, grant: None };
        if passive { turn.admin_peek(bearer) } else { turn.admin_read(bearer) }
    }).apply(|effects| keeper.persist(effects, &[], now))
        .map_err(|_| admin::Refusal::NotDealtWith)?
        .map_err(admin_said)?;
    Ok((device, actor))
}

pub(super) fn admin_from_account(why: account::Refusal) -> admin::Refusal {
    match why {
        account::Refusal::Malformed => admin::Refusal::Malformed,
        account::Refusal::NotSignedIn(reason) => admin::Refusal::NotSignedIn(reason),
        account::Refusal::NotAllowed(_) => admin_denied(),
        account::Refusal::Busy { retry_after_seconds } => admin::Refusal::Busy { retry_after_seconds },
        account::Refusal::TooManyTries(wait) => admin::Refusal::TooManyTries(wait),
        account::Refusal::NotDealtWith => admin::Refusal::NotDealtWith,
    }
}

pub(super) fn admin_said(why: Denied) -> admin::Refusal {
    match why {
        Denied::NotSignedIn => admin::Refusal::NotSignedIn(NotSignedIn::SessionEnded),
        Denied::StartAgain => admin::Refusal::NotSignedIn(NotSignedIn::DataPutBack),
        Denied::WrongPurpose => admin::Refusal::NotAllowed(admin::Denial::Conflict),
        Denied::LeaveRequired => admin::Refusal::NotAllowed(admin::Denial::GrantRequired),
        Denied::WrongPassword => admin::Refusal::NotAllowed(admin::Denial::WrongPassword),
        Denied::Time => admin::Refusal::Busy { retry_after_seconds: account::Wait::new(1) },
        Denied::Exhausted | Denied::ReusedSession | Denied::DeviceInUse => admin::Refusal::NotDealtWith,
        Denied::AdminRequired | Denied::AccountOff | Denied::HistoryHeld => admin_denied(),
    }
}

pub(super) fn admin_busy() -> admin::Refusal {
    admin::Refusal::Busy { retry_after_seconds: account::Wait::new(1) }
}
