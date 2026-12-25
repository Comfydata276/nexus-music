//! The usual app and admin doors, including the check before the body.
//! The account thread sees only authority checks, never the search text.
use std::{sync::Arc, time::Duration};

use axum::{Router, body::{Body, Bytes}, extract::State, http::{HeaderMap, Response}, routing::post};
use nexus_core::nexus::{
    account::{self, NotSignedIn, Refusal, RequestHead}, admin, kept::{Access, Fingerprint, SessionKind}, lyrics, wire,
};

use crate::{events, head::Route, lyrics::Lyrics, quality::Quality};
use super::{routes::bearer, session::{Accounts, Answer}};

const STATUS: &str = "/nexus/api/admin/lyrics";
const REBUILD: &str = "/nexus/api/admin/lyrics-rebuild";

pub(crate) const ROUTES: [Route; 3] = [
    Route::new(lyrics::PATH, "POST", lyrics::REQUEST_BYTES),
    Route::new(STATUS, "POST", account::SMALL_REQUEST_MAX_BYTES),
    Route::new(REBUILD, "POST", account::SMALL_REQUEST_MAX_BYTES),
];

#[derive(Clone)]
struct Calls {
    accounts: Arc<Accounts>,
    origin: Option<Arc<str>>,
    service: Lyrics,
    /// Its status is on the same page: both are read with the one login.
    quality: Quality,
}

pub(crate) fn router(base: Router, accounts: Arc<Accounts>, origin: Option<Arc<str>>, service: Lyrics, quality: Quality) -> Router {
    base.merge(Router::new()
        .route(lyrics::PATH, post(search))
        .route(STATUS, post(|State(calls), headers, body| manage(calls, headers, body, false)))
        .route(REBUILD, post(|State(calls), headers, body| manage(calls, headers, body, true)))
        .with_state(Calls { accounts, origin, service, quality }))
}

pub(super) async fn authorize(accounts: &Accounts, head: &RequestHead, hash: &Fingerprint) -> Result<(u64, u64), Refusal> {
    accounts.live(head, hash)?;
    let head = RequestHead { restore: head.restore, speaks: head.speaks };
    let hash = hash.clone();
    let clock = accounts.clock.clone();
    let internal = accounts.music.internal.clone();
    accounts.desk.ask(move |keeper| {
        let (number, device, mut account) = events::signed_in(keeper, &head, &hash)?;
        if events::inspect_access(keeper, &mut account, device, &hash, Access::Read, clock())? != SessionKind::App {
            return Err(events::denied());
        }
        let state = account.state();
        let data = keeper.data().connection();
        // Check the binding only. No decryption, hand-out, contact with
        // Aurral, or new record of the device using the music server.
        let login = super::rows::music_login(data, keeper.backend(), number).map_err(events::unavailable)?;
        if state.music_login == 0 || state.music_recovery.is_some()
            || super::rows::music_public(data).map_err(events::unavailable)?.is_none()
            || !login.is_some_and(|row| row.binding.count == state.music_login && row.binding.internal == internal)
        {
            return Err(events::denied());
        }
        Ok((number, state.music_login))
    }).await?
}

/// The apps wait [`lyrics::WITHIN_MS`] in all and ask once: this leaves 200 ms of it for the way there
/// and back. What it waits for is the thread that writes, which saves before it answers: on a slow or
/// busy disk that alone can take some hundred milliseconds.
const WITHIN: Duration = Duration::from_millis(lyrics::WITHIN_MS - 200);

async fn search(State(calls): State<Calls>, headers: HeaderMap, body: Bytes) -> Response<Body> {
    let result = tokio::time::timeout(WITHIN, async {
        if crate::admin::is_browser(&headers) { return Err(Refusal::Malformed); }
        let session = bearer(&headers).ok_or(Refusal::NotSignedIn(NotSignedIn::SessionEnded))?;
        let hash = Fingerprint::of(session.expose_bytes());
        let request = wire::read::<lyrics::Request>(&body).map_err(|_| Refusal::Malformed)?;
        let owner = authorize(&calls.accounts, &request.head, &hash).await?;
        let answer = calls.service.search(request.words).await;
        if authorize(&calls.accounts, &request.head, &hash).await? != owner { return Err(events::denied()); }
        Ok(Answer { status: 200, body: wire::encode(&answer).map_err(events::unavailable)? })
    }).await.unwrap_or_else(|_| Err(events::busy()));
    events::finish(result)
}

async fn manage(calls: Calls, headers: HeaderMap, body: Bytes, rebuild: bool) -> Response<Body> {
    use admin::Refusal as Problem;
    let result = async {
        let passive = crate::admin::is_passive(&headers);
        if !crate::admin::browser_origin_allowed(&headers, calls.origin.as_deref()) || (rebuild && passive) {
            return Err(Problem::Malformed);
        }
        let session = bearer(&headers).ok_or(Problem::NotSignedIn(NotSignedIn::SessionEnded))?;
        let hash = Fingerprint::of(session.expose_bytes());
        let head = admin::read::<admin::GetMusicAdmin>(&body).map_err(|_| Problem::Malformed)?.head;
        calls.accounts.admin_live(&head.speaks, head.restore, &hash)?;
        let clock = calls.accounts.clock.clone();
        let (service, quality) = (calls.service, calls.quality);
        calls.accounts.desk.ask(move |keeper| {
            super::listening::authorize(keeper, &head, &hash, clock(), passive)?;
            // Ephemeral worker notification only. This cannot change an
            // account, setting or credential or bypass the worker's pacing.
            if rebuild && !service.rebuild() { return Err(super::music::busy()); }
            Ok((service.status(), quality.status()))
        }).await.map_err(|_| super::music::busy())?
    }.await;
    match result {
        Ok((lyrics, quality)) => {
            #[derive(serde::Serialize)]
            struct Both<L, Q> { #[serde(flatten)] lyrics: L, quality: Q }
            let json = serde_json::json!({ "done": Both { lyrics, quality } });
            Response::builder().header("content-type", "application/json")
                .body(Body::from(json.to_string())).expect("fixed content type")
        }
        Err(reason) => events::respond(super::music::refused(reason)),
    }
}

#[cfg(test)]
mod tests;
