//! Recently played is a whole projection of starts in one listening life.

use std::collections::{HashMap, HashSet};

use nexus_core::nexus::{client::JournalAccount, record::Start};

use crate::config::Played;
use crate::subsonic::Song;

use super::*;

#[derive(Default)]
pub(super) struct Recent {
    life: Cell<Option<u64>>,
    remote: RefCell<Option<(u64, Arc<Vec<Played>>)>>,
    resolved: RefCell<Arc<Vec<Played>>>,
    journal: RefCell<Vec<Played>>,
}

impl Recent {
    pub(super) fn clear(&self) {
        self.life.set(None);
        self.remote.borrow_mut().take();
        self.resolved.take();
        self.journal.borrow_mut().clear();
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
            use_plays(remote)
        } else {
            use_plays(&recent.journal.borrow())
        }
    }

    pub(crate) fn note_shared_recent(&self, song: &Song, at: i64) {
        if self.shared_enabled().is_none() || !crate::journal::recording() {
            return;
        }
        let mut journal = self.sharing.recent.journal.borrow_mut();
        if journal.first().is_none_or(|last| last.song.id != song.id) {
            journal.insert(0, Played { song: song.clone(), at });
            journal.truncate(crate::sync::HISTORY_LENGTH);
        }
    }

    pub(super) fn clear_shared_recent_network(&self) {
        if self.sharing.recent.remote.borrow_mut().take().is_some() {
            with(|ctl| {
                ctl.sync_history();
                let scope = ctl.sharing.entry.borrow().as_ref().map(|entry| entry.scope);
                if let (Some(scope), Some(life)) = (scope, ctl.sharing.recent.life.get()) {
                    // The startup read can race the journal writer. Read the
                    // kept starts again when they become the visible source.
                    ctl.read_shared_journal(scope, life);
                }
            });
        }
    }

    pub(super) fn shared_recent_life(self: &Rc<Self>, entry: &Entry, life: u64) {
        if self.shared_enabled().is_none() || self.sharing.recent.life.get() == Some(life) {
            return;
        }
        self.sharing.recent.clear();
        self.sharing.recent.life.set(Some(life));
        self.sync_history();
        self.read_shared_journal(entry.scope, life);
    }

    fn read_shared_journal(self: &Rc<Self>, scope: Scope, life: u64) {
        let root = self.paths.crash_log.with_file_name("listening-journal");
        let serial = self.sharing.serial.get();
        self.api_pool.spawn(move || {
            let starts = crate::journal::recent_at(&root, scope.backend, scope.account, life);
            let wanted = needed(&starts, &[]);
            post(move |ctl| {
                if !ctl.shared_journal_is_current(scope, serial, life) {
                    return;
                }
                let local = ctl.recent_local_songs(wanted);
                ctl.api_pool.spawn(move || {
                    let played = resolve_recent(starts, &[], local, |_| None);
                    post(move |ctl| ctl.apply_journal_recent(scope, serial, life, played));
                });
            });
        });
    }

    fn shared_journal_is_current(&self, scope: Scope, serial: u64, life: u64) -> bool {
        self.sharing.serial.get() == serial && self.sharing.recent.life.get() == Some(life)
            && self.sharing.entry.borrow().as_ref().is_some_and(|entry| entry.scope == scope)
    }

    fn apply_journal_recent(self: &Rc<Self>, scope: Scope, serial: u64, life: u64, played: Vec<Played>) {
        if !self.shared_journal_is_current(scope, serial, life) {
            return;
        }
        // Starts heard since the read began are already at the front.
        let mut journal = self.sharing.recent.journal.borrow_mut();
        journal.extend(played);
        journal.sort_by_key(|played| std::cmp::Reverse(played.at));
        journal.dedup_by(|a, b| a.song.id == b.song.id);
        journal.truncate(crate::sync::HISTORY_LENGTH);
        drop(journal);
        self.sync_history();
    }

    pub(super) fn fetch_recent(self: &Rc<Self>, network: Session, fetch: Fetch) {
        let revision = self.sharing.recent.remote.borrow().as_ref().map(|(revision, _)| *revision);
        let serial = self.sharing.network_serial.get();
        let music = self.client();
        let previous = self.sharing.recent.resolved.borrow().clone();
        HTTP.reads.spawn(move || {
            // A watermark from core cannot stand in for a locally held projection.
            let Some(page) = network.recent(revision) else { return fetch.done(None) };
            if revision == Some(page.revision) {
                return fetch.done(revision);
            }
            let wanted = needed(&page.starts, &previous);
            post(move |ctl| {
                if ctl.sharing.network_serial.get() != serial || !network.active() {
                    return fetch.done(None);
                }
                let local = ctl.recent_local_songs(wanted);
                ctl.api_pool.spawn(move || {
                    let mut reached = true;
                    let played = resolve_recent(page.starts, &previous, local, |id| {
                        let Some(music) = music.as_ref().filter(|_| reached && network.active()) else { return None };
                        match music.song(id) {
                            Ok(song) => Some(song),
                            Err(error) => {
                                reached = !matches!(error, crate::subsonic::ApiError::Network(_) | crate::subsonic::ApiError::NotSubsonic(_)) && !error.sign_in_refused();
                                None
                            }
                        }
                    });
                    let revision = page.revision;
                    post(move |ctl| {
                        if ctl.sharing.network_serial.get() != serial || !network.active() {
                            return fetch.done(None);
                        }
                        let played = Arc::new(played);
                        *ctl.sharing.recent.resolved.borrow_mut() = played.clone();
                        *ctl.sharing.recent.remote.borrow_mut() = Some((revision, played));
                        ctl.sync_history();
                        fetch.done(Some(revision));
                    });
                });
            });
        });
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

fn resolve_recent(
    starts: Vec<Start>, previous: &[Played], local: Vec<Song>, mut lookup: impl FnMut(&str) -> Option<Song>,
) -> Vec<Played> {
    let mut metadata: HashMap<_, _> = previous.iter().map(|played| played.song.clone()).chain(local)
        .map(|song| (song.id.clone(), Some(song))).collect();
    timed_songs(starts, |id| metadata.entry(id.to_owned()).or_insert_with(|| lookup(id)).clone())
}

fn timed_songs(starts: Vec<Start>, mut resolve: impl FnMut(&str) -> Option<Song>) -> Vec<Played> {
    starts.into_iter().filter_map(|start| {
        Some(Played { song: resolve(&start.song)?, at: (start.at_ms / 1000) as i64 })
    }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn another_start_does_not_resolve_the_previous_projection_again() {
        let song = |id: &str| Song { id: id.into(), ..Default::default() };
        let start = |id: &str, at_ms| Start { song: id.into(), at_ms };
        let first = resolve_recent(vec![start("remote-first", 1000)], &[], vec![], |id| Some(song(id)));
        let mut looked_up = vec![];
        let next = resolve_recent(vec![start("new", 3000), start("remote-first", 1000)], &first, vec![], |id| {
            looked_up.push(id.to_owned());
            Some(song(id))
        });
        assert_eq!(looked_up, ["new"]);
        assert_eq!(next.iter().map(|played| played.song.id.as_str()).collect::<Vec<_>>(), ["new", "remote-first"]);
    }
}
