//! Recently played is a whole projection of starts in one listening life.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, atomic::Ordering};

use nexus_core::nexus::{client::JournalAccount, record::Start};

use crate::config::Played;
use crate::search::Index;
use crate::subsonic::{ApiError, ApiResult, Song};

use super::*;
use super::player::Sought;

#[derive(Default)]
pub(super) struct Recent {
    scope: Cell<Option<(Scope, u64)>>,
    serial: Cell<u64>,
    remote: RefCell<Option<(u64, Arc<Vec<Played>>)>>,
    local: RefCell<Vec<Played>>,
    loading: Cell<bool>,
    pending: Cell<Option<Fetch>>,
    retry: slint::Timer,
    sought: RefCell<Arc<Sought>>,
}

impl Recent {
    pub(super) fn clear(&self) {
        self.scope.set(None);
        self.serial.set(self.serial.get().wrapping_add(1));
        self.remote.borrow_mut().take();
        self.local.borrow_mut().clear();
        self.loading.set(false);
        self.retry.stop();
        self.sought.take().newest.store(u64::MAX, Ordering::Release);
        if let Some(fetch) = self.pending.take() {
            fetch.done(None);
        }
    }

    fn accepts(&self, scope: AppScope) -> bool {
        self.scope.get().is_some_and(|(held, life)| {
            (held.backend, held.account, held.restore, life) == (scope.backend, scope.account, scope.restore, scope.life)
        })
    }
}

impl Controller {
    pub(crate) fn shared_journal_taken(self: &Rc<Self>, account: JournalAccount, life: u64) {
        let scope = self.sharing.network.borrow().as_ref().map(Session::scope);
        if scope.is_some_and(|scope| scope.backend == account.backend_id && scope.account == account.account && scope.life == life) {
            self.refresh_shared();
        }
    }

    pub(crate) fn with_recent<T>(&self, use_plays: impl FnOnce(&[Played]) -> T) -> T {
        if self.shared_enabled().is_none() {
            return use_plays(&self.history.borrow());
        }
        let recent = &self.sharing.recent;
        if let Some((_, remote)) = recent.remote.borrow().as_ref() {
            return use_plays(remote);
        }
        use_plays(&recent.local.borrow())
    }

    pub(crate) fn note_shared_recent(&self, song: &Song, at: i64) {
        if self.shared_enabled().is_none() || !crate::journal::recording() {
            return;
        }
        let mut local = self.sharing.recent.local.borrow_mut();
        if local.first().is_none_or(|last| last.song.id != song.id) {
            local.insert(0, Played { song: song.clone(), at });
            local.truncate(crate::sync::HISTORY_LENGTH);
        }
    }

    pub(super) fn shared_recent_life(self: &Rc<Self>, entry: &Entry, life: u64) {
        let recent = &self.sharing.recent;
        if self.shared_enabled().is_none() || recent.scope.get() == Some((entry.scope, life)) {
            return;
        }
        recent.clear();
        recent.scope.set(Some((entry.scope, life)));
        self.sync_history();
    }

    pub(super) fn start_shared_recent(self: &Rc<Self>, scope: AppScope) {
        let recent = &self.sharing.recent;
        if recent.accepts(scope) && recent.remote.borrow().is_none() && !recent.loading.get()
            && !recent.retry.running() && let Some(network) = Session::new(scope)
        {
            self.read_recent(network);
        }
    }

    pub(super) fn fetch_recent(self: &Rc<Self>, network: Session, fetch: Fetch) {
        let recent = &self.sharing.recent;
        if !recent.accepts(network.scope()) {
            return fetch.done(None);
        }
        if let Some(previous) = recent.pending.replace(Some(fetch)) {
            previous.done(None);
        }
        if !recent.loading.get() {
            recent.retry.stop();
            self.read_recent(network);
        }
    }

    fn read_recent(self: &Rc<Self>, network: Session) {
        let recent = &self.sharing.recent;
        let Some(music) = self.client() else {
            if let Some(fetch) = recent.pending.take() {
                fetch.done(None);
            }
            return;
        };
        let serial = recent.serial.get();
        recent.loading.set(true);
        let previous = recent.remote.borrow().clone();
        let revision = previous.as_ref().map(|(revision, _)| *revision);
        // Account entry must not wait for an outgoing account's reads, the shared profile's
        // cutover, or the current account's long queue/record catch-up.
        HTTP.recent.spawn(move || {
            let Some(page) = network.recent(revision) else {
                return post(move |ctl| ctl.finish_recent(network, serial, None));
            };
            if revision == Some(page.revision) {
                return post(move |ctl| ctl.finish_recent(network, serial, previous));
            }
            let previous = previous.map(|(_, played)| played).unwrap_or_default();
            let wanted = needed(&page.starts, &previous);
            post(move |ctl| {
                if ctl.sharing.recent.serial.get() != serial || !network.active() {
                    return ctl.finish_recent(network, serial, None);
                }
                let (local, copy) = (ctl.recent_local_songs(wanted), crate::search::numbered());
                let sought = ctl.sharing.recent.sought.borrow().clone();
                sought.newest.store(page.revision, Ordering::Release);
                ctl.api_pool.spawn(move || {
                    let ask = |id: &str| if network.active() { music.song(id) } else { Err(ApiError::Network(String::new())) };
                    let result = resolve_recent(&sought, page.revision, page.starts, &previous, local, copy, ask)
                        .map(|played| (page.revision, Arc::new(played)));
                    post(move |ctl| ctl.finish_recent(network, serial, result));
                });
            });
        });
    }

    fn finish_recent(self: &Rc<Self>, network: Session, serial: u64, result: Option<(u64, Arc<Vec<Played>>)>) {
        let recent = &self.sharing.recent;
        if recent.serial.get() != serial {
            return;
        }
        recent.loading.set(false);
        let scope = network.scope();
        let active = network.active() && self.shared_enabled() == Some(true);
        let result = result.filter(|_| active && recent.accepts(scope));
        let revision = result.as_ref().map(|(revision, _)| *revision);
        if let Some(result) = result {
            self.took_recent(result);
        } else if active && recent.remote.borrow().is_none() {
            // A failed first read used to wait for a later activity notice or reconciliation.
            recent.retry.start(slint::TimerMode::SingleShot, Duration::from_secs(3), move || {
                with(|ctl| ctl.start_shared_recent(scope));
            });
        }
        if let Some(fetch) = recent.pending.take() {
            fetch.done(revision);
        }
    }

    /// Recently played has come from the server. The first after a start comes when Home is on
    /// screen already, and what was heard on another device meanwhile is no longer "a while" ago.
    /// Not at the later ones: a shelf mustn't move under the pointer because a song began.
    pub(crate) fn took_recent(self: &Rc<Self>, now: (u64, Arc<Vec<Played>>)) {
        let first = self.sharing.recent.remote.replace(Some(now)).is_none();
        self.sync_history();
        if first {
            self.redraw_suggested();
        }
    }

    pub(crate) fn discard_shared_recent(&self) {
        self.sharing.recent.clear();
    }

    fn recent_local_songs(&self, mut wanted: HashSet<String>) -> Vec<Song> {
        let mut found = Vec::new();
        let playback = self.playback.borrow();
        let history = self.history.borrow();
        let downloads = self.downloads.borrow();
        for song in playback.queue.iter().chain(history.iter().map(|played| &played.song)).chain(downloads.song_refs()) {
            if wanted.is_empty() {
                break;
            }
            if wanted.remove(&song.id) {
                found.push(song.clone());
            }
        }
        found
    }
}

fn needed(starts: &[Start], previous: &[Played]) -> HashSet<String> {
    let mut ids = starts.iter().map(|start| start.song.clone()).collect::<HashSet<_>>();
    for played in previous {
        ids.remove(&played.song.id);
    }
    ids
}

/// The songs of `starts` that there are, looked for as those of another device's list are. None
/// if the server didn't answer for one of them.
fn resolve_recent(
    sought: &Sought, revision: u64, starts: Vec<Start>, previous: &[Played], local: Vec<Song>, copy: Option<(u64, Arc<Index>)>,
    ask: impl Fn(&str) -> ApiResult<Song>,
) -> Option<Vec<Played>> {
    let _ = (sought, revision, copy);
    let reached = Cell::new(true);
    let mut known: HashMap<_, _> = previous.iter().map(|played| played.song.clone()).chain(local)
        .map(|song| (song.id.clone(), Some(song))).collect();
    let lookup = |id: &str| {
        if !reached.get() {
            return None;
        }
        ask(id).inspect_err(|error| reached.set(matches!(error, ApiError::Server { .. }) && !error.sign_in_refused())).ok()
    };
    let songs: Vec<_> = starts.iter().map(|start| known.entry(start.song.clone()).or_insert_with(|| lookup(&start.song)).clone()).collect();
    reached.get().then(|| timed_songs(starts, songs))
}

fn timed_songs(starts: Vec<Start>, songs: Vec<Option<Song>>) -> Vec<Played> {
    starts.into_iter().zip(songs).filter_map(|(start, song)| Some(Played { song: song?, at: (start.at_ms / 1000) as i64 })).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn another_start_does_not_resolve_the_previous_projection_again() {
        let song = |id: &str| Song { id: id.into(), ..Default::default() };
        let start = |id: &str, at_ms| Start { song: id.into(), at_ms };
        let sought = Sought::default();
        let looked_up = RefCell::new(vec![]);
        let read = |revision, starts, previous: &[Played]| {
            sought.newest.store(revision, Ordering::Release);
            resolve_recent(&sought, revision, starts, previous, vec![], None, |id| {
                looked_up.borrow_mut().push(id.to_owned());
                Ok(song(id))
            }).unwrap()
        };
        let first = read(1, vec![start("remote-first", 1000)], &[]);
        looked_up.take();
        let next = read(2, vec![start("new", 3000), start("remote-first", 1000)], &first);
        assert_eq!(looked_up.take(), ["new"]);
        assert_eq!(next.iter().map(|played| played.song.id.as_str()).collect::<Vec<_>>(), ["new", "remote-first"]);
    }

    /// AUR-CALLS S2: the songs of a flow that has filled itself again are gone, and stay in
    /// Recently played's list of starts. Each is asked for once, not at every song begun on any
    /// device; what the library has isn't asked for at all; and what was found before the server
    /// stopped answering isn't asked for again.
    #[test]
    fn a_song_that_is_gone_is_asked_for_once_not_at_every_start() {
        let song = |id: String| Song { id, ..Default::default() };
        let had = crate::search::Library { songs: (0..40).map(|n| song(format!("song:recording:{n}"))).collect(), ..Default::default() };
        let copy = Some((1, Arc::new(Index::new(had))));
        let ids: Vec<_> = (0..30).map(|n| format!("flow-song:6f0d2f2e:{n}")).chain((0..40).map(|n| format!("song:recording:{n}"))).collect();
        let (sought, calls, mut previous) = (Sought::default(), Cell::new(0), Vec::new());
        for revision in 1..=5 {
            sought.newest.store(revision, Ordering::Release);
            let begun = (0..revision).rev().map(|n| format!("song:recording:{n}"));
            let starts = begun.chain(ids.iter().cloned()).map(|song| Start { song, at_ms: 1000 }).collect();
            previous = resolve_recent(&sought, revision, starts, &previous, vec![], copy.clone(), |_| {
                calls.set(calls.get() + 1);
                Err(ApiError::Server { code: 70, message: "not found".into() })
            }).expect("answered");
            assert_eq!(previous.len(), 40 + revision as usize);
        }
        assert_eq!(calls.get(), 30);

        let (sought, asked) = (Sought::default(), RefCell::new(Vec::new()));
        let starts = || ["one", "two", "three"].map(|song| Start { song: song.into(), at_ms: 1000 }).to_vec();
        for (revision, away) in [(1, true), (2, false)] {
            sought.newest.store(revision, Ordering::Release);
            let read = resolve_recent(&sought, revision, starts(), &[], vec![], None, |id| {
                asked.borrow_mut().push(id.to_owned());
                if away && id == "two" { Err(ApiError::Busy(60)) } else { Ok(song(id.into())) }
            });
            assert_eq!(read.map(|played| played.len()), (!away).then_some(3));
        }
        assert_eq!(asked.take(), ["one", "two", "two", "three"]);
    }
}
