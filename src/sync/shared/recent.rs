//! Recently played is a whole projection of starts in one listening life.

use nexus_core::nexus::{client::JournalAccount, record::Start};

use crate::config::Played;
use crate::subsonic::Song;

use super::*;

#[derive(Default)]
pub(super) struct Recent {
    life: Cell<Option<u64>>,
    remote: RefCell<Option<(u64, Vec<Played>)>>,
    journal: RefCell<Vec<Played>>,
}

impl Recent {
    pub(super) fn clear(&self) {
        self.life.set(None);
        self.remote.borrow_mut().take();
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
            with(|ctl| ctl.sync_history());
        }
    }

    pub(super) fn shared_recent_life(self: &Rc<Self>, entry: &Entry, life: u64) {
        if self.shared_enabled().is_none() || self.sharing.recent.life.get() == Some(life) {
            return;
        }
        self.sharing.recent.clear();
        self.sharing.recent.life.set(Some(life));
        self.sync_history();
        let root = self.paths.crash_log.with_file_name("listening-journal");
        let account = entry.scope.account;
        let backend = entry.scope.backend;
        let serial = self.sharing.serial.get();
        let known = self.known_shared_songs();
        self.api_pool.spawn(move || {
            let starts = crate::journal::recent_at(&root, backend, account, life);
            let played = timed_songs(starts, |id| known.get(id).cloned().flatten());
            post(move |ctl| {
                let recent = &ctl.sharing.recent;
                if ctl.sharing.serial.get() != serial || recent.life.get() != Some(life) {
                    return;
                }
                // Starts heard since the read began are already at the front.
                let mut journal = recent.journal.borrow_mut();
                journal.extend(played);
                journal.sort_by_key(|played| std::cmp::Reverse(played.at));
                journal.dedup_by(|a, b| a.song.id == b.song.id);
                journal.truncate(crate::sync::HISTORY_LENGTH);
                drop(journal);
                ctl.sync_history();
            });
        });
    }

    pub(super) fn fetch_recent(self: &Rc<Self>, network: Session, fetch: Fetch, cursor: Option<u64>) {
        let revision = self.sharing.recent.remote.borrow().as_ref().map(|(revision, _)| *revision);
        let serial = self.sharing.network_serial.get();
        let music = self.client();
        let known = self.known_shared_songs();
        HTTP.reads.spawn(move || {
            let Some(page) = network.recent(revision.or(cursor)) else { return fetch.done(None) };
            if revision == Some(page.revision) {
                return fetch.done(revision);
            }
            let revision = page.revision;
            let mut known = known;
            let played = timed_songs(page.starts, |id| {
                known.entry(id.to_owned()).or_insert_with(|| music.as_ref().and_then(|music| music.song(id).ok())).clone()
            });
            post(move |ctl| {
                if ctl.sharing.network_serial.get() != serial || !network.active() {
                    return fetch.done(None);
                }
                *ctl.sharing.recent.remote.borrow_mut() = Some((revision, played));
                ctl.sync_history();
                fetch.done(Some(revision));
            });
        });
    }
}

fn timed_songs(starts: Vec<Start>, mut resolve: impl FnMut(&str) -> Option<Song>) -> Vec<Played> {
    starts.into_iter().filter_map(|start| {
        Some(Played { song: resolve(&start.song)?, at: (start.at_ms / 1000) as i64 })
    }).collect()
}
