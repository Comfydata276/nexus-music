//! The search that follows a marking. A request whose marking was found to be there after an
//! answer was lost, or after a restart, may have ended before Lidarr was told to search. So
//! Lidarr's own list of jobs is read, and the search is started if it isn't among them: no
//! second one, and no "done" without one. (Lidarr takes the same search twice as one while it
//! is in its line or under way, and forgets one about five minutes after it has ended.)

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use nexus_core::http::{self, Http as _};
use nexus_core::lidarr::{AlbumPlacement, Listed};
use serde_json::{Value, json};
use tokio::runtime::Handle;

use super::{Aside, Endpoint, Line, Refusal, UPSTREAM_TIMEOUT};

/// A search as Lidarr is told to make it, and as its list of jobs then has it.
#[derive(Debug, PartialEq)]
pub(super) enum SearchFor {
    /// Of these albums, by Lidarr's numbers for them.
    Albums(Vec<i64>),
    /// Of all that is wanted of an artist.
    Artist(i64),
}

impl SearchFor {
    /// What of it Lidarr's jobs don't have, if anything. One that has ended counts, however it
    /// ended: it was started, and that is all "done" says.
    fn missing(self, jobs: &[Value]) -> Option<Self> {
        let bodies = |name| jobs.iter().filter(move |job| job["name"] == name).map(|job| &job["body"]);
        match self {
            SearchFor::Albums(mut albums) => {
                albums.retain(|album| !bodies("AlbumSearch").any(|body| body["albumIds"].as_array().is_some_and(|ids| ids.contains(&json!(album)))));
                (!albums.is_empty()).then_some(SearchFor::Albums(albums))
            }
            SearchFor::Artist(artist) => (!bodies("ArtistSearch").any(|body| body["artistId"] == artist)).then_some(SearchFor::Artist(artist)),
        }
    }

    /// Word for word what core sends.
    fn body(&self) -> String {
        match self {
            SearchFor::Albums(albums) => json!({ "name": "AlbumSearch", "albumIds": albums }),
            SearchFor::Artist(artist) => json!({ "name": "ArtistSearch", "artistId": artist }),
        }.to_string()
    }
}

/// Whether an album the request is to have marked has to have a search, as Lidarr lists it
/// now. `before`: how Lidarr had it before the marking; none if the request never got to that.
pub(super) fn due(now: &Listed, before: Option<&AlbumPlacement>) -> Result<bool, Refusal> {
    // Not on Lidarr's list before: it was put there, to be searched for, in one call.
    if before.is_some_and(|before| before.album_number.is_none()) {
        return Ok(false);
    }
    let held_before = before.is_none_or(|before| before.previously_held);
    if now.wanted {
        // One that has arrived since was searched for.
        return Ok(!now.have || held_before);
    }
    // Nothing shows that it was marked: that Lidarr has it was so before.
    if held_before { Err(Refusal::NotDealtWith) } else { Ok(false) }
}

impl Endpoint {
    /// One call that core has none for: Lidarr's status and answer, or nothing. `again`: a
    /// read is read again after an error.
    pub(super) fn call(
        &self, runtime: Handle, key: &str, aside: Aside, outage: Option<Arc<AtomicBool>>, again: bool, method: http::Method<'_>, path: &str,
    ) -> Option<(u16, String)> {
        let line = Line {
            endpoint: self.clone(), runtime, deadline: None, within: UPSTREAM_TIMEOUT, before_write: None,
            batch_outage: outage, ran_out: None, refusing: again.then(Arc::default), aside: Aside { pairs: None, ..aside },
        };
        let url = format!("{}/api/v1/{path}", self.url.as_str().trim_end_matches('/'));
        let headers = [("X-Api-Key", key), ("Content-Type", "application/json")];
        let answer = line.send(&http::Request { method, url: &url, headers: &headers, patience: None }).ok()?;
        Some((answer.status, answer.body().ok()?))
    }

    /// Sees to it that Lidarr has this search. False if that can't be told: its jobs couldn't
    /// be read, in which case nothing was sent, or it didn't say that it took the search.
    pub(super) fn see_searched(&self, runtime: Handle, key: &str, aside: Aside, search: SearchFor) -> bool {
        let send = |method| {
            let (status, body) = self.call(runtime.clone(), key, aside.clone(), None, true, method, "command")?;
            (200..300).contains(&status).then_some(body)
        };
        let Some(jobs) = send(http::Method::Get).and_then(|body| serde_json::from_str::<Vec<Value>>(&body).ok()) else { return false };
        match search.missing(&jobs) {
            None => true,
            Some(missing) => send(http::Method::Post(&missing.body())).is_some(),
        }
    }
}
