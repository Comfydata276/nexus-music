//! Recently played is a whole projection of starts in one listening life.

use std::collections::{HashMap, HashSet};

use nexus_core::nexus::{client::JournalAccount, record::Start};
use serde::{Deserialize, Serialize};

use crate::config::Played;
use crate::subsonic::Song;

use super::*;

#[derive(Default)]
pub(super) struct Recent {
    scope: Cell<Option<(Scope, u64)>>,
    remote: RefCell<Option<(u64, Arc<Vec<Played>>)>>,
    cached: RefCell<Arc<Vec<Played>>>,
    journal: RefCell<Vec<Played>>,
}

impl Recent {
    pub(super) fn clear(&self) {
        self.scope.set(None);
        self.remote.borrow_mut().take();
        self.cached.take();
        self.journal.borrow_mut().clear();
    }
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct RecentIdentity {
    backend: String,
    account: u64,
    restore: u64,
    life: u64,
}

impl RecentIdentity {
    fn new(scope: Scope, life: u64) -> Self {
        Self { backend: scope.backend.to_hex(), account: scope.account.get(), restore: scope.restore, life }
    }
}

#[derive(Serialize, Deserialize)]
struct RecentCache {
    identity: RecentIdentity,
    played: Vec<Played>,
}

fn cache_for(entry: &Entry) -> PathBuf {
    entry.path.with_extension("recent.json")
}

fn read_cache(path: &Path, identity: &RecentIdentity) -> Vec<Played> {
    let Some(cache) = std::fs::read(path).ok().and_then(|bytes| serde_json::from_slice::<RecentCache>(&bytes).ok()) else { return Vec::new() };
    if &cache.identity != identity {
        return Vec::new();
    }
    cache.played.into_iter().take(crate::sync::HISTORY_LENGTH).collect()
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
            let journal = recent.journal.borrow();
            let cached = recent.cached.borrow();
            if journal.is_empty() {
                use_plays(&cached)
            } else if cached.is_empty() {
                use_plays(&journal)
            } else {
                let mut played = journal.clone();
                merge_recent(&mut played, cached.iter().cloned());
                use_plays(&played)
            }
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
                if let Some((scope, life)) = ctl.sharing.recent.scope.get() {
                    // The startup read can race the journal writer. Read the
                    // kept starts again when they become the visible source.
                    ctl.read_shared_journal(scope, life);
                }
            });
        }
    }

    pub(super) fn shared_recent_life(self: &Rc<Self>, entry: &Entry, life: u64) {
        let recent = &self.sharing.recent;
        if self.shared_enabled().is_none() || recent.scope.get() == Some((entry.scope, life)) {
            return;
        }
        recent.clear();
        recent.scope.set(Some((entry.scope, life)));
        let cached = read_cache(&cache_for(entry), &RecentIdentity::new(entry.scope, life));
        *recent.cached.borrow_mut() = Arc::new(cached);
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
        self.sharing.serial.get() == serial && self.sharing.recent.scope.get() == Some((scope, life))
            && self.sharing.entry.borrow().as_ref().is_some_and(|entry| entry.scope == scope)
    }

    fn apply_journal_recent(self: &Rc<Self>, scope: Scope, serial: u64, life: u64, played: Vec<Played>) {
        if !self.shared_journal_is_current(scope, serial, life) {
            return;
        }
        // Starts heard since the read began are already at the front.
        let mut journal = self.sharing.recent.journal.borrow_mut();
        merge_recent(&mut journal, played);
        drop(journal);
        self.sync_history();
    }

    pub(super) fn fetch_recent(self: &Rc<Self>, network: Session, fetch: Fetch) {
        let revision = self.sharing.recent.remote.borrow().as_ref().map(|(revision, _)| *revision);
        let serial = self.sharing.network_serial.get();
        let music = self.client();
        let previous = self.sharing.recent.cached.borrow().clone();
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
                    if !reached {
                        return fetch.done(None);
                    }
                    let revision = page.revision;
                    post(move |ctl| {
                        if ctl.sharing.network_serial.get() != serial || !network.active() {
                            return fetch.done(None);
                        }
                        let played = Arc::new(played);
                        *ctl.sharing.recent.cached.borrow_mut() = played.clone();
                        *ctl.sharing.recent.remote.borrow_mut() = Some((revision, played.clone()));
                        if let Some(entry) = ctl.sharing.entry.borrow().as_ref()
                            && let Some((scope, life)) = ctl.sharing.recent.scope.get()
                            && network.scope().life == life && entry.matches(network.scope())
                        {
                            let identity = RecentIdentity::new(scope, life);
                            ctl.saver.write(cache_for(entry), move || {
                                serde_json::to_vec(&RecentCache { identity, played: (*played).clone() }).ok()
                            });
                        }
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

fn merge_recent(played: &mut Vec<Played>, source: impl IntoIterator<Item = Played>) {
    played.extend(source);
    played.sort_by_key(|played| std::cmp::Reverse(played.at));
    played.dedup_by(|a, b| a.song.id == b.song.id);
    played.truncate(crate::sync::HISTORY_LENGTH);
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
    fn a_kept_projection_is_reopened_in_both_directions_and_fenced_by_life_and_restore() {
        let folder = std::env::temp_dir().join(format!("nexus-recent-{}-{}", std::process::id(), fastrand::u64(..)));
        std::fs::create_dir(&folder).unwrap();
        let identity = |account, restore, life| RecentIdentity { backend: "fixture".into(), account, restore, life };
        let keep = |account, id: &str| {
            let path = folder.join(format!("profile-{account}.recent.json"));
            let cache = RecentCache {
                identity: identity(account, 3, 7),
                played: vec![Played { song: Song { id: id.into(), ..Default::default() }, at: 100 }],
            };
            std::fs::write(&path, serde_json::to_vec(&cache).unwrap()).unwrap();
            path
        };
        let first = keep(1, "first");
        let second = keep(2, "second");
        for (path, account, id) in [(&first, 1, "first"), (&second, 2, "second"), (&first, 1, "first")] {
            assert_eq!(read_cache(path, &identity(account, 3, 7))[0].song.id, id);
            assert!(read_cache(path, &identity(3 - account, 3, 7)).is_empty());
            assert!(read_cache(path, &identity(account, 4, 7)).is_empty());
            assert!(read_cache(path, &identity(account, 3, 8)).is_empty());
        }
        std::fs::remove_dir_all(folder).unwrap();
    }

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
