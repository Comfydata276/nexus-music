//! Whose the playlists are that a person sees and that are not their own: the same door as lyric
//! search, for apps only. Aurral is asked for the list with the person's own login, so that they
//! are told of nobody whose playlist they do not see. Nothing is kept, and nothing is logged.
use std::{sync::Arc, time::Duration};

use axum::{Router, body::{Body, Bytes}, extract::State, http::{HeaderMap, Response}, routing::post};
use nexus_core::nexus::{
    account::{NotSignedIn, Refusal}, kept::Fingerprint, playlist_owners::{self, Answer as Names, Known, Request, Why, named}, wire,
};

use crate::{events, head::Route, recommended::{Person, Recommended}};
use super::{lyrics::authorize, recommended::sign_in, routes::bearer, rows, session::{Accounts, Answer}};

pub(crate) const ROUTE: Route = Route::new(playlist_owners::PATH, "POST", playlist_owners::REQUEST_BYTES);
const WITHIN: Duration = Duration::from_secs(5);

type Calls = (Arc<Accounts>, Recommended);

pub(crate) fn router(base: Router, accounts: Arc<Accounts>, service: Recommended) -> Router {
    base.merge(Router::new().route(playlist_owners::PATH, post(owners)).with_state((accounts, service)))
}

async fn owners(State((accounts, service)): State<Calls>, headers: HeaderMap, body: Bytes) -> Response<Body> {
    let result = tokio::time::timeout(WITHIN, async {
        if crate::admin::is_browser(&headers) { return Err(Refusal::Malformed); }
        let session = bearer(&headers).ok_or(Refusal::NotSignedIn(NotSignedIn::SessionEnded))?;
        let hash = Fingerprint::of(session.expose_bytes());
        let request = wire::read::<Request>(&body).map_err(|_| Refusal::Malformed)?;
        let who = authorize(&accounts, &request.head, &hash).await?;
        let person = Person { account: who.0, login: who.1, rest: sign_in(&accounts, who.0).await? };
        let answer = names(&accounts, &service, &person).await?;
        if authorize(&accounts, &request.head, &hash).await? != who { return Err(events::denied()); }
        Ok(Answer { status: 200, body: wire::encode(&answer).map_err(events::unavailable)? })
    }).await.unwrap_or_else(|_| Err(events::busy()));
    events::finish(result)
}

async fn names(accounts: &Accounts, service: &Recommended, person: &Person) -> Result<Names, Refusal> {
    let Some(rest) = &person.rest else { return Ok(Names::None(Why::Later)) };
    let Some(owners) = service.owners(accounts, person).await else { return Ok(Names::None(Why::Later)) };
    let known = accounts.desk.ask(|keeper| rows::music_names(keeper.data().connection())).await?.map_err(events::unavailable)?;
    let known: Vec<Known<'_>> = known.iter().map(|(login, internal, name)| Known { login, internal, name }).collect();
    Ok(Names::Owners(named(owners.iter().map(String::as_str), |login| rest.is(login), &accounts.music.internal, &known)))
}
