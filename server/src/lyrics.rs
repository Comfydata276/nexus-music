//! Optional lyric search over a separate, rebuildable library cache.
pub(crate) mod index;
mod search;
pub(crate) mod source;
pub(crate) mod worker;

#[cfg(test)]
pub(crate) mod tests;

use std::{path::{Path, PathBuf}, sync::Arc, time::{Duration, Instant}};
use tokio::sync::Semaphore;
use nexus_core::nexus::lyrics::{self, Answer};
use crate::accounts::session::Accounts;

/// The login that reads for this server: an ordinary Aurral user, no admin.
pub(crate) const READER_FILE: &str = "/run/secrets/nexus-lyrics-reader";

#[derive(Clone)]
pub struct Lyrics {
    shared: Arc<worker::Shared>,
    location: Option<Arc<(PathBuf, String)>>,
    readers: Arc<Semaphore>,
}

impl Lyrics {
    pub fn start(accounts: &Accounts, dir: PathBuf) -> Self {
        Self::from_file(accounts, dir, Path::new(READER_FILE))
    }

    pub(crate) fn disabled() -> Self {
        Self::inactive("off")
    }

    fn inactive(state: &'static str) -> Self {
        Self { shared: Arc::new(worker::Shared::new(state)), location: None, readers: Arc::new(Semaphore::new(2)) }
    }

    pub(crate) fn from_file(accounts: &Accounts, dir: PathBuf, path: &Path) -> Self {
        let reader = match source::Reader::load(path, accounts) {
            Err(why) => {
                // Said here alone: the song facts are read with the same file, and start after this.
                eprintln!("The lyric reader's file, {}, can't be used: {why}. Until it is put right and the server started again, there is no lyric search, and the apps show no kHz or bit depth.", path.display());
                return Self::inactive("configuration");
            }
            Ok(None) => return Self::disabled(),
            Ok(Some(reader)) => reader,
        };
        let mut service = Self::inactive("starting");
        service.location = Some(Arc::new((dir.clone(), reader.identity.clone())));
        let worker = worker::Worker { dir, reader, clock: accounts.clock.clone(), shared: service.shared.clone() };
        // SQLite work belongs to this thread, away from the account writer
        // and both listener threads. Network I/O uses the server runtime.
        let runtime = tokio::runtime::Handle::current();
        let started = std::thread::Builder::new().name("lyric-index".into())
            .spawn(move || runtime.block_on(worker.run()));
        if started.is_err() { return Self::inactive("cache"); }
        service
    }

    pub fn configured(&self) -> bool { self.location.is_some() }

    pub(crate) fn status(&self) -> worker::Status { self.shared.status() }

    pub(crate) fn rebuild(&self) -> bool { self.shared.queue() }

    pub(crate) async fn search(&self, words: String) -> Answer {
        let Some(location) = self.location.clone() else { return Answer::default(); };
        if !self.shared.can_search() || lyrics::query_words(&words).is_none() {
            return Answer::default();
        }
        // For a place it waits, within its caller's time: "nothing found" would not be true.
        let Ok(slot) = self.readers.clone().acquire_owned().await else { return Answer::default(); };
        let deadline = Instant::now() + Duration::from_millis(100);
        let result = tokio::task::spawn_blocking(move || {
            let _slot = slot;
            search::find(&location.0, &location.1, &words, deadline)
        }).await;
        if !self.shared.can_search() { return Answer::default(); }
        match result {
            Ok(Ok(answer)) => {
                self.shared.search_result(false);
                answer
            }
            Ok(Err(error)) if source::damaged(&error) => {
                self.shared.damage();
                Answer::default()
            }
            _ => {
                // An expired search is an ordinary local limit, not a broken index.
                if Instant::now() < deadline { self.shared.search_result(true); }
                Answer::default()
            }
        }
    }
}
