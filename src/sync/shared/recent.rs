//! Recently played is a whole projection of starts in one listening life.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use nexus_core::nexus::{client::JournalAccount, record::Start};
use serde::Deserialize;

use crate::config::Played;
use crate::subsonic::Song;

use super::*;

#[derive(Default)]
pub(super) struct Recent {
    scope: Cell<Option<(Scope, u64)>>,
    serial: Cell<u64>,
    remote: RefCell<Option<(u64, Arc<Vec<Played>>)>>,
    local: RefCell<Vec<Played>>,
    loading: Cell<bool>,
    pending: Cell<Option<Fetch>>,
    retry: slint::Timer,
}

impl Recent {
    pub(super) fn clear(&self) {
        self.scope.set(None);
        self.serial.set(self.serial.get().wrapping_add(1));
        self.remote.borrow_mut().take();
        self.local.borrow_mut().clear();
        self.loading.set(false);
        self.retry.stop();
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

#[derive(Deserialize)]
struct RecentIdentity {
    backend: String,
    account: u64,
    restore: u64,
    life: u64,
}

#[derive(Deserialize)]
struct RecentCache {
    identity: RecentIdentity,
}

fn remove_stale_cache(path: &Path, owner: JournalAccount, restore: u64, life: u64) {
    let Some(cache) = std::fs::read(path).ok().and_then(|bytes| serde_json::from_slice::<RecentCache>(&bytes).ok()) else { return };
    let id = cache.identity;
    if id.backend == owner.backend_id.to_hex() && id.account == owner.account.get()
        && (id.restore, id.life) != (restore, life)
    {
        let _ = std::fs::remove_file(path);
    }
}

pub(crate) fn cache_path(settings: &Path, owner: JournalAccount) -> PathBuf {
    let person = config::person_folder(&owner.backend_id.to_hex(), owner.account.get());
    settings.with_file_name(format!("sharing-{person}.recent.json"))
}

pub(crate) fn expire_cache(settings: &Path, scope: AppScope) {
    let owner = JournalAccount { backend_id: scope.backend, account: scope.account };
    remove_stale_cache(&cache_path(settings, owner), owner, scope.restore, scope.life);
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
        let owner = JournalAccount { backend_id: entry.scope.backend, account: entry.scope.account };
        remove_stale_cache(&entry.path.with_extension("recent.json"), owner, entry.scope.restore, life);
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
                let local = ctl.recent_local_songs(wanted);
                ctl.api_pool.spawn(move || {
                    let mut reached = true;
                    let played = resolve_recent(page.starts, &previous, local, |id| {
                        if !reached || !network.active() {
                            return None;
                        }
                        match music.song(id) {
                            Ok(song) => Some(song),
                            Err(error) => {
                                reached = matches!(error, crate::subsonic::ApiError::Server { .. }) && !error.sign_in_refused();
                                None
                            }
                        }
                    });
                    let result = reached.then(|| (page.revision, Arc::new(played)));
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
    use nexus_core::nexus::{account::{AccountId, DeviceId}, proto::BackendId};

    #[test]
    fn a_stale_life_or_restore_removes_only_this_accounts_cache() {
        let dir = std::env::temp_dir().join(format!("nexus-recent-{}", fastrand::u64(..)));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("recent.json");
        let scope = Scope { backend: BackendId::from_bytes([8; 16]), account: AccountId::new(1).unwrap(),
            device: DeviceId::new(1).unwrap(), restore: 3 };
        for (backend, account, restore, life, remains) in [
            (scope.backend, 1, 3, 9, true),
            (scope.backend, 1, 3, 8, false),
            (scope.backend, 1, 2, 9, false),
            (scope.backend, 2, 2, 8, true),
            (BackendId::from_bytes([9; 16]), 1, 2, 8, true),
        ] {
            let cache = serde_json::json!({ "identity": {
                "backend": backend.to_hex(), "account": account, "restore": restore, "life": life
            } });
            std::fs::write(&path, serde_json::to_vec(&cache).unwrap()).unwrap();
            let owner = JournalAccount { backend_id: scope.backend, account: scope.account };
            remove_stale_cache(&path, owner, scope.restore, 9);
            assert_eq!(path.exists(), remains);
        }
        std::fs::remove_dir_all(dir).unwrap();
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
