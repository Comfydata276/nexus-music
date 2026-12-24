//! The list of what sound each file holds: the same door as lyric search, for apps only.
use std::{sync::Arc, time::Duration};

use axum::{Router, body::{Body, Bytes}, extract::State, http::{HeaderMap, Response}, routing::post};
use nexus_core::nexus::{account::{NotSignedIn, Refusal}, kept::Fingerprint, quality::{self, Request}, wire};

use crate::{events, head::Route, quality::Quality};
use super::{lyrics::authorize, routes::bearer, session::{Accounts, Answer}};

pub(crate) const ROUTE: Route = Route::new(quality::PATH, "POST", quality::REQUEST_BYTES);
const WITHIN: Duration = Duration::from_secs(5);

type Calls = (Arc<Accounts>, Quality);

pub(crate) fn router(base: Router, accounts: Arc<Accounts>, service: Quality) -> Router {
    base.merge(Router::new().route(quality::PATH, post(after)).with_state((accounts, service)))
}

async fn after(State((accounts, service)): State<Calls>, headers: HeaderMap, body: Bytes) -> Response<Body> {
    let result = tokio::time::timeout(WITHIN, async {
        if crate::admin::is_browser(&headers) { return Err(Refusal::Malformed); }
        let session = bearer(&headers).ok_or(Refusal::NotSignedIn(NotSignedIn::SessionEnded))?;
        let hash = Fingerprint::of(session.expose_bytes());
        let request = wire::read::<Request>(&body).map_err(|_| Refusal::Malformed)?;
        let owner = authorize(&accounts, &request.head, &hash).await?;
        let answer = service.after(request.list, request.after).await.ok_or_else(events::busy)?;
        if authorize(&accounts, &request.head, &hash).await? != owner { return Err(events::denied()); }
        Ok(Answer { status: 200, body: wire::encode(&answer).map_err(events::unavailable)? })
    }).await.unwrap_or_else(|_| Err(events::busy()));
    events::finish(result)
}

#[cfg(test)]
mod tests;
