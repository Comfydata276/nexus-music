//! Streaming search uses the same classification and service policy as search().
//! Only the coordinator calls the app. A history read can finish before, between
//! or after any of the data replies without blocking a card on its way to the UI.

use super::*;
use crate::http::{Failure, Http, Request, Response};
use std::sync::{Arc, mpsc};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SearchUpdate {
    pub outside: Outside,
    /// Until this is true neither a request action nor a request mark may be shown.
    /// A failed history read leaves both unavailable, with a retry on the final page.
    pub marks_ready: bool,
}

type Wanted = Arc<dyn Fn() -> bool + Send + Sync>;

enum Event {
    History(Option<Vec<Asked>>),
    Cards(Outside),
    // All identities and the final instruction are known. Only pictures remain.
    Listed(Outside),
    Done(Result<Outside, Stopped>),
}

pub(super) struct Progress {
    wanted: Wanted,
    send: mpsc::Sender<Event>,
}

impl Progress {
    pub(super) fn check(&self) -> Result<(), Stopped> {
        (self.wanted)().then_some(()).ok_or(Stopped)
    }

    pub(super) fn cards(&self, found: Outside) {
        let _ = self.send.send(Event::Cards(found));
    }

    pub(super) fn listed(&self, found: Outside) {
        let _ = self.send.send(Event::Listed(found));
    }
}

// Also check inside a paged lookup, on retries and after waiting for the MusicBrainz gap.
struct Guarded(Arc<dyn Http>, Wanted);

impl Http for Guarded {
    fn send(&self, request: &Request) -> Result<Response, Failure> {
        if !(self.1)() {
            return Err(Failure::Stopped);
        }
        // ListenBrainz already gives its calls five seconds. A recording
        // search otherwise limits only connection and headers, leaving its
        // body unbounded. Give it the app's usual 45 s for a whole API read.
        if request.patience.is_some() {
            self.0.send(request)
        } else {
            self.0.send(&Request { patience: Some(std::time::Duration::from_secs(45)), ..request.clone() })
        }
    }

    fn pause(&self, wait: std::time::Duration) -> Result<(), Failure> {
        if !(self.1)() {
            return Err(Failure::Stopped);
        }
        self.0.pause(wait)
    }
}

impl SearchUpdate {
    fn include(&mut self, found: Outside) {
        let page = &mut self.outside;
        // A later ranking can suggest a different first artist or a different
        // order of albums. Only add identities the reader hasn't seen yet.
        for artist in found.artists {
            if let Some(old) = page.artists.iter_mut().find(|old| old.id == artist.id) {
                if !artist.cover.is_empty() || !artist.about.is_empty() {
                    *old = artist;
                }
            } else {
                page.artists.push(artist);
            }
        }
        for album in found.albums {
            if !page.albums.iter().any(|old| old.album == album.album) {
                page.albums.push(album);
            }
        }
        // Only a prefix whose ranking is settled is published by the worker.
        if !found.songs.is_empty() {
            page.songs = found.songs;
        }
        page.note = found.note;
        page.failed = found.failed;
    }

    fn marked(&self, history: Option<&HashSet<String>>) -> Self {
        let mut update = self.clone();
        update.marks_ready = history.is_some();
        for album in &mut update.outside.albums {
            album.requested = history.is_some_and(|ids| ids.contains(&album.album));
        }
        for (song, requested) in &mut update.outside.songs {
            *requested = history.is_some_and(|ids| ids.contains(&song.album));
        }
        update
    }
}

/// Search, handing the caller cumulative, position-stable snapshots on this
/// thread. The return value is the last snapshot. The caller supplies one
/// independent history read (None on failure) and a live generation check.
/// A caller should also check its generation on delivery to the UI thread.
pub fn search_progressive(
    services: Services,
    library: &(dyn Fn() -> Arc<dyn Library> + Sync),
    offers: &Offers,
    singles: &(dyn Fn() -> bool + Sync),
    history: &(dyn Fn() -> Option<Vec<Asked>> + Sync),
    wanted: Wanted,
    query: &str,
    publish: &mut dyn FnMut(SearchUpdate),
) -> Result<SearchUpdate, Stopped> {
    if !wanted() {
        return Err(Stopped);
    }
    if crate::nexus::requests::search_words_refused(query) {
        let outside = Outside { note: crate::nexus::requests::SEARCH_WORDS_REFUSED.into(), ..Default::default() };
        return Ok(SearchUpdate { outside, marks_ready: false });
    }
    let listenbrainz = ListenBrainz::new(Arc::new(Guarded(services.listenbrainz.http.clone(), wanted.clone())));
    let musicbrainz = services.musicbrainz.over(Arc::new(Guarded(services.musicbrainz.http.clone(), wanted.clone())), listenbrainz.clone());
    let services = Services { musicbrainz: &musicbrainz, listenbrainz: &listenbrainz, ..services };
    std::thread::scope(|scope| {
        let (send, events) = mpsc::channel();
        let marks = send.clone();
        let live = &wanted;
        scope.spawn(move || {
            if live() {
                let _ = marks.send(Event::History(history()));
            }
        });
        let progress = Progress { wanted: wanted.clone(), send };
        scope.spawn(move || {
            let found = search_inner(services, library, offers, singles, &Vec::new, query, &mut |stage| progress.cards(stage), Some(&progress));
            let _ = progress.send.send(Event::Done(found));
        });

        let mut history = None;
        let mut listed = false;
        let mut finished = false;
        let mut accumulated = SearchUpdate::default();
        let mut previous = SearchUpdate::default();
        for event in events {
            if !wanted() {
                return Err(Stopped);
            }
            match event {
                Event::History(rows) => {
                    history = Some(rows.map(|rows| rows.into_iter().filter(|row| row.arrived == 0 && !row.album.is_empty()).map(|row| row.album).collect()));
                }
                Event::Cards(found) => accumulated.include(found),
                Event::Listed(found) => {
                    accumulated.include(found);
                    listed = true;
                }
                Event::Done(found) => {
                    accumulated.include(found?);
                    listed = true;
                    finished = true;
                }
            }
            let mut next = accumulated.marked(history.as_ref().and_then(Option::as_ref));
            let page = &mut next.outside;
            let empty = page.artists.is_empty() && page.albums.is_empty() && page.songs.is_empty();
            if listed && history.is_some() {
                if !empty && !next.marks_ready {
                    page.failed = true;
                    page.note = "Couldn't check your previous requests. Try again to enable requesting.".into();
                }
                if finished {
                    return Ok(next);
                }
            } else {
                page.note = if listed { "Checking previous requests…" } else { "Looking for more matches…" }.into();
            }
            if empty {
                continue;
            }
            if next != previous {
                previous = next.clone();
                publish(next);
            }
        }
        Err(Stopped)
    })
}

#[test]
fn progressive_recording_reads_are_bounded_without_extending_the_listen_limit() {
    use std::time::Duration;
    struct Limits;
    impl Http for Limits {
        fn send(&self, request: &Request) -> Result<Response, Failure> {
            let expected = if request.url.ends_with("recording") { 45 } else { 5 };
            assert_eq!(request.patience, Some(Duration::from_secs(expected)));
            Ok(Response::new(200, vec![], || Ok(String::new())))
        }
    }
    let http = Guarded(Arc::new(Limits), Arc::new(|| true));
    http.send(&Request::get("https://example.invalid/recording")).unwrap();
    http.send(&Request { patience: Some(Duration::from_secs(5)), ..Request::get("https://example.invalid/plays") }).unwrap();
}
