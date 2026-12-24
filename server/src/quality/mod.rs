//! What sound each song's file holds, for the apps: format, kHz, bit depth, lossless or not.
//! Aurral's answers to an app leave it out, so this server collects it, with the same login that
//! reads the lyrics: from Aurral's own list, and for M4A, where that is not to be relied on,
//! from the file's own header. Every value was read from the file; what is not certain is left out.
pub(crate) mod facts;
mod header;
mod list;
mod table;
mod worker;

use std::{path::{Path, PathBuf}, sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}}, time::Duration};

use nexus_core::nexus::quality::Answer;
use tokio::sync::{Notify, Semaphore};

use crate::{accounts::session::Accounts, lyrics::{READER_FILE, source::{self, Reader}}};
use table::Counts;

#[derive(Clone, Copy, serde::Serialize)]
pub(crate) struct Status { state: &'static str, #[serde(flatten)] counts: Counts }

pub(crate) struct Shared { status: Mutex<Status>, damaged: AtomicBool, wake: Notify }

impl Shared {
    fn new(state: &'static str) -> Self {
        Self { status: Mutex::new(Status { state, counts: Counts::default() }), damaged: AtomicBool::new(false), wake: Notify::new() }
    }

    fn say(&self, state: &'static str, counts: Option<Counts>) {
        let mut status = self.status.lock().unwrap_or_else(|e| e.into_inner());
        *status = Status { state, counts: counts.unwrap_or(status.counts) };
    }

    fn damage(&self) {
        self.damaged.store(true, Ordering::Release);
        self.wake.notify_one();
    }

    fn was_damaged(&self) -> bool { self.damaged.swap(false, Ordering::AcqRel) }

    async fn wait(&self, seconds: u64) {
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(seconds)) => (),
            _ = self.wake.notified() => (),
        }
    }
}

#[derive(Clone)]
pub struct Quality {
    shared: Arc<Shared>,
    /// Where the table is, and whose library it is about.
    location: Option<Arc<(PathBuf, String)>>,
    readers: Arc<Semaphore>,
}

impl Quality {
    pub fn start(accounts: &Accounts, dir: PathBuf) -> Self { Self::from_file(accounts, dir, Path::new(READER_FILE)) }

    pub(crate) fn disabled() -> Self { Self::inactive("off") }

    fn inactive(state: &'static str) -> Self {
        Self { shared: Arc::new(Shared::new(state)), location: None, readers: Arc::new(Semaphore::new(2)) }
    }

    pub(crate) fn from_file(accounts: &Accounts, dir: PathBuf, path: &Path) -> Self {
        let reader = match Reader::load(path, accounts) {
            Err(()) => return Self::inactive("configuration"),
            Ok(None) => return Self::disabled(),
            Ok(Some(reader)) => reader,
        };
        let service = Self { location: Some(Arc::new((dir.clone(), reader.identity.clone()))), ..Self::inactive("starting") };
        let worker = worker::Worker { dir, reader, clock: accounts.clock.clone(), shared: service.shared.clone() };
        let runtime = tokio::runtime::Handle::current();
        let started = std::thread::Builder::new().name("song-quality".into()).spawn(move || runtime.block_on(worker.run()));
        if started.is_err() { return Self::inactive("cache"); }
        service
    }

    pub fn configured(&self) -> bool { self.location.is_some() }

    pub(crate) fn status(&self) -> Status { *self.shared.status.lock().unwrap_or_else(|e| e.into_inner()) }

    /// None: not now.
    pub(crate) async fn after(&self, list: Option<String>, after: u64) -> Option<Answer> {
        let location = self.location.clone()?;
        let slot = self.readers.clone().acquire_owned().await.ok()?;
        let answer = tokio::task::spawn_blocking(move || {
            let _slot = slot;
            table::after(&location.0, &location.1, list.as_deref(), after)
        }).await.ok()?;
        answer.inspect_err(|error| if source::damaged(error) { self.shared.damage(); }).ok()
    }
}

#[cfg(test)]
pub(crate) mod tests;
