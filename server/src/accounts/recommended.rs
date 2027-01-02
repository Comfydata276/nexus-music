//! The songs recommended under a playlist of a person's own: the same door as lyric search, for
//! apps only, and whoever asks is asked for at Aurral with their own login.
use std::{sync::Arc, time::Duration};

use axum::{Router, body::{Body, Bytes}, extract::State, http::{HeaderMap, Response}, routing::post};
use nexus_core::nexus::{
    account::{MusicSalt, NotSignedIn, Refusal}, kept::Fingerprint, music::{OwnRest, SealingKey, own_rest},
    recommended::{self, Request}, wire,
};

use crate::{events, head::Route, recommended::{Person, Recommended}};
use super::{lyrics::authorize, routes::bearer, rows, session::{Accounts, Answer}, setup::random};

pub(crate) const ROUTE: Route = Route::new(recommended::PATH, "POST", recommended::REQUEST_BYTES);
/// The answer itself has eight seconds ([`crate::recommended::ANSWER_WITHIN`]), and the listener
/// ends everything at ten.
const WITHIN: Duration = Duration::from_millis(9_500);

type Calls = (Arc<Accounts>, Recommended);

pub(crate) fn router(base: Router, accounts: Arc<Accounts>, service: Recommended) -> Router {
    base.merge(Router::new().route(recommended::PATH, post(songs)).with_state((accounts, service)))
}

/// The person's own sign-in at Aurral, for this one question. None: it cannot be used now.
pub(super) async fn sign_in(accounts: &Accounts, account: u64) -> Result<Option<OwnRest>, Refusal> {
    let salt = MusicSalt::from_random(*random().ok_or_else(events::busy)?);
    let internal = accounts.music.internal.clone();
    Ok(accounts.desk.ask(move |keeper| {
        let decided = keeper.load(account).ok()?;
        let install = rows::music_login(keeper.data().connection(), keeper.backend(), account).ok()?;
        own_rest(decided.state(), install.as_ref(), &SealingKey::new(keeper.seal_key()), &internal, salt)
    }).await?)
}

async fn songs(State((accounts, service)): State<Calls>, headers: HeaderMap, body: Bytes) -> Response<Body> {
    let result = tokio::time::timeout(WITHIN, async {
        if crate::admin::is_browser(&headers) { return Err(Refusal::Malformed); }
        let session = bearer(&headers).ok_or(Refusal::NotSignedIn(NotSignedIn::SessionEnded))?;
        let hash = Fingerprint::of(session.expose_bytes());
        let request = wire::read::<Request>(&body).map_err(|_| Refusal::Malformed)?;
        let owner = authorize(&accounts, &request.head, &hash).await?;
        let person = Person { account: owner.0, login: owner.1, rest: sign_in(&accounts, owner.0).await? };
        let answer = service.answer(&accounts, person, request.playlist, request.opening).await;
        if authorize(&accounts, &request.head, &hash).await? != owner { return Err(events::denied()); }
        Ok(Answer { status: 200, body: wire::encode(&answer).map_err(events::unavailable)? })
    }).await.unwrap_or_else(|_| Err(events::busy()));
    events::finish(result)
}
