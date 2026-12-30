//! Comparing the people here over one named period (`NEXUS_COMPARISONS`): who asks, who is
//! compared, what is read of them, and the answer. Which periods there are, who may be compared,
//! what counts and every card are the shared library's ([`rules`]).
//!
//! Nothing of it is kept, stored or written to the log: no name, no title, no count.

use std::sync::Arc;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{HeaderMap, Response};
use axum::routing::post;
use nexus_core::nexus::account::{self, NotSignedIn, Refusal, Reply};
use nexus_core::nexus::events::compared::{self as rules, Answer};
use nexus_core::nexus::kept::{Account, Fingerprint};

use super::{finish, lookback::owner, receipt, result};
use crate::accounts::{routes::bearer, session::{self, Accounts}};
use crate::head::Route;
use crate::store::keeper::Keeper;

pub(crate) const ROUTE: Route = Route::new(rules::PATH, "POST", account::SMALL_REQUEST_MAX_BYTES);

/// That the people here are compared: made only where the setting says so.
pub struct Comparisons {}

impl Comparisons {
    #[allow(clippy::new_without_default)] // It is switched on, never had by default.
    pub fn new() -> Arc<Self> {
        Arc::new(Comparisons {})
    }
}

type Calls = (Arc<Accounts>, Arc<Comparisons>);

pub(crate) fn router(base: Router, accounts: Arc<Accounts>, comparisons: Arc<Comparisons>) -> Router {
    base.merge(Router::new().route(rules::PATH, post(compared)).with_state((accounts, comparisons)))
}

async fn compared(State((accounts, here)): State<Calls>, headers: HeaderMap, body: Bytes) -> Response<Body> {
    finish(here.answer(&accounts, &headers, &body).await)
}

impl Comparisons {
    async fn answer(&self, accounts: &Accounts, headers: &HeaderMap, body: &[u8]) -> Result<session::Answer, Refusal> {
        if crate::admin::is_browser(headers) {
            return Err(Refusal::Malformed);
        }
        let session = bearer(headers).ok_or(Refusal::NotSignedIn(NotSignedIn::SessionEnded))?;
        let hash = Fingerprint::of(session.expose_bytes());
        let rules::Request { head, .. } = account::read(body).map_err(|_| Refusal::Malformed)?;
        let clock = accounts.clock.clone();
        accounts.desk.ask(move |keeper| {
            let (_, account) = owner(keeper, &head, &hash, clock())?;
            say(keeper, &account, Answer::None)
        }).await?
    }
}

#[cfg(test)]
mod tests;

fn say(keeper: &Keeper, account: &Account, answer: Answer) -> Result<session::Answer, Refusal> {
    result(Reply::Done { result: answer, receipt: receipt(keeper, account.state())? }, account::encode)
}
