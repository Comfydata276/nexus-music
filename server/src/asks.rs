//! Requests: a person asks for a song or an album, and this server asks Aurral for it as that
//! person's own Aurral user. What was asked for is a row of ours, written before Aurral is told,
//! so a restart loses nothing and asking twice does no harm.
//!
//! No call here can name an address, a person or a credential to use: the address is the
//! container's `NEXUS_MUSIC_SERVER`, and the login is the caller's own, kept sealed.

use std::sync::Arc;

use axum::http::HeaderMap;
use axum::http::header::AUTHORIZATION;
use axum::routing::{get, post};
use axum::{Extension, Router};
use nexus_core::nexus::account::{self, DeviceId, NotSignedIn, RequestHead, SessionId};
use nexus_core::nexus::{admin, asks};
use nexus_core::nexus::kept::{Account, Fingerprint, SessionKind};

use crate::accounts::{admit::Caller, session::Accounts};

mod aurral;
mod calls;
mod held;
mod page;
mod rows;
mod work;
#[cfg(test)]
mod tests;

pub(crate) use calls::ANSWER_WITHIN;

pub(crate) struct Asks {
    accounts: Arc<Accounts>,
    origin: Option<Arc<str>>,
    shared: Arc<work::Shared>,
}

impl Asks {
    pub(crate) fn new(accounts: Arc<Accounts>, origin: Option<Arc<str>>) -> Arc<Self> {
        Arc::new(Self { accounts, origin, shared: Default::default() })
    }

    pub(crate) fn router(self: &Arc<Self>, base: Router) -> Router {
        base.merge(Router::new()
            .route(asks::PATH, post(calls::call))
            .route(asks::SOUND_PATH, get(held::sound))
            .route(admin::asks::PATH, post(calls::everybodys))
            .route(admin::SET_REQUESTS_ENABLED, post(page::set_requests_enabled))
            .with_state(self.clone()))
    }

    fn admitted(
        &self, headers: &HeaderMap, caller: Option<Extension<Caller>>, head: &RequestHead,
    ) -> Result<Ingress, account::Refusal> {
        let hash = Fingerprint::of(bearer(headers)?.expose_bytes());
        // The shared listener can withhold Caller for an unproven bearer after a
        // put-back. Use the body's restore number to issue the expected refusal.
        self.accounts.live(head, &hash)?;
        let Extension(caller) = caller.ok_or_else(ended)?;
        Ok(Ingress { hash, caller })
    }
}

fn bearer(headers: &HeaderMap) -> Result<account::Session, account::Refusal> {
    let mut values = headers.get_all(AUTHORIZATION).iter();
    let value = values.next().and_then(|value| value.to_str().ok()).ok_or_else(ended)?;
    if values.next().is_some() {
        return Err(ended());
    }
    account::Session::from_authorization(value).ok_or_else(ended)
}

fn ended() -> account::Refusal {
    account::Refusal::NotSignedIn(NotSignedIn::SessionEnded)
}

fn session_id(account: &Account, device: DeviceId) -> Result<SessionId, account::Refusal> {
    account.rows().devices.get(&device).and_then(|row| row.session.as_ref()).map(|session| session.id).ok_or_else(ended)
}

/// Whom the listener let in, checked again on the thread that writes.
#[derive(Clone)]
struct Ingress {
    hash: Fingerprint,
    caller: Caller,
}

impl Ingress {
    fn check(&self, account: &Account, device: DeviceId, kind: SessionKind) -> Result<(), account::Refusal> {
        if account.state().id != self.caller.account || device != self.caller.device
            || session_id(account, device)? != self.caller.session || kind != self.caller.kind
        {
            return Err(ended());
        }
        Ok(())
    }
}
