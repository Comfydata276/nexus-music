//! Single writer. No SQLite lock or account turn is held during a network call.
use std::{
    path::PathBuf,
    sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}},
    time::Duration,
};

use nexus_core::library::{Look, Stamp};
use serde::Serialize;
use tokio::sync::Notify;

use crate::accounts::session::Clock;
use super::{index::{Counts, Index}, source::{Failure, Reader}};

pub(crate) const DAY: u64 = 86400;
const BRISBANE: u64 = 10 * 3600;
const PAUSE: u64 = 2 * 3600;
const MISSING: u64 = 5 * 3600 + 15 * 60;
const RECENT: u64 = MISSING + 4 * 3600;
pub(crate) const POLL: u64 = 300;

#[derive(Clone, Serialize)]
pub struct Status {
    pub state: &'static str,
    pub counts: Counts,
    pub bytes: u64,
    pub last_list: u64,
    pub retry_at: u64,
}

pub struct Shared {
    status: Mutex<Status>,
    pub ready: AtomicBool,
    requested: AtomicBool,
    damaged: AtomicBool,
    search_failed: AtomicBool,
    wake: Notify,
}

impl Shared {
    pub fn new(state: &'static str) -> Self {
        Self {
            status: Mutex::new(Status { state, counts: Counts::default(), bytes: 0, last_list: 0, retry_at: 0 }),
            damaged: AtomicBool::new(false), search_failed: AtomicBool::new(false),
            ready: AtomicBool::new(false), requested: AtomicBool::new(false), wake: Notify::new(),
        }
    }

    pub fn status(&self) -> Status {
        let mut status = self.status.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if self.damaged.load(Ordering::Acquire) {
            status.state = "damaged";
            status.retry_at = 0;
        } else if status.state == "current" && self.search_failed.load(Ordering::Acquire) {
            status.state = "search_error";
        }
        status
    }

    pub fn can_search(&self) -> bool {
        self.ready.load(Ordering::Acquire) && !self.damaged.load(Ordering::Acquire)
    }

    pub fn search_result(&self, failed: bool) {
        self.search_failed.store(failed, Ordering::Release);
    }

    pub fn damage(&self) {
        // A successful poll or a concurrent search cannot clear confirmed damage.
        self.damaged.store(true, Ordering::Release);
        self.wake.notify_one();
    }

    pub fn queue(&self) -> bool {
        let mut status = self.status.lock().unwrap_or_else(|e| e.into_inner());
        if status.state != "current" || self.damaged.load(Ordering::Acquire)
            || self.search_failed.load(Ordering::Acquire) || self.requested.swap(true, Ordering::AcqRel)
        { return false; }
        status.state = "queued";
        self.wake.notify_one();
        true
    }

    fn report(&self, state: &'static str, retry_at: u64) {
        let mut status = self.status.lock().unwrap_or_else(|e| e.into_inner());
        status.state = state;
        status.retry_at = retry_at;
    }
}

pub fn pause(now: u64) -> u64 {
    let local = (now + BRISBANE) % DAY;
    let end = 4 * 3600 + 900;
    if (PAUSE..end).contains(&local) { end - local } else { 0 }
}

// A poll can straddle a daily boundary. Wake to check local work then,
// keeping the next upstream scan on its original five-minute schedule.
pub(crate) fn idle_seconds(now: u64, check: u64) -> u64 {
    let local = (now + BRISBANE) % DAY;
    let poll = check.saturating_sub(now);
    [PAUSE, MISSING, RECENT].into_iter().find(|&at| at > local)
        .map_or(poll, |at| poll.min(at - local))
}

/// When a song without words is asked for again: a new one twice a day for two days, as its
/// words may be on their way; after that once a week, as each question sends Aurral to a
/// public lyrics site.
fn missing_due(now: u64, added: u64) -> u64 {
    let local = (now + BRISBANE) % DAY;
    let next = if now.saturating_sub(added) >= 2 * DAY {
        MISSING + 7 * DAY
    } else if local < MISSING {
        MISSING
    } else if local < RECENT {
        RECENT
    } else {
        MISSING + DAY
    };
    now + (next - local)
}

/// Whether the library is to be listed again: never listed, a clock that went back, or another
/// library than was listed. A library that only moved its time has its list read again, and no
/// lyric is asked for again because of it.
pub(crate) fn list_again(listed: Stamp, checked: u64, shelf: Stamp, now: u64) -> bool {
    checked == 0 || checked > now || listed.look_index(shelf, false) == Look::Fetch
}

pub(crate) fn delay(failures: u32, requested: u64) -> u64 {
    (30u64 << failures.min(5)).min(900).max(requested)
}

/// What a worker says of itself after that, and for how long it leaves Aurral alone.
pub(crate) fn rest(error: &Failure, now: u64, failures: &mut u32) -> (&'static str, u64) {
    let mut longer = |after| {
        let seconds = delay(*failures, after);
        *failures = failures.saturating_add(1);
        seconds
    };
    match error {
        Failure::Maintenance => ("paused", pause(now)),
        Failure::Oversized => ("oversized", 900),
        Failure::Scanning => ("scanning", 30),
        Failure::Denied => ("denied", 900),
        Failure::Damaged => ("damaged", 0),
        Failure::Cache => ("cache", 300),
        Failure::Later(after) => ("waiting", longer(*after)),
        Failure::Mismatch => ("mismatch", longer(0)),
        Failure::BadItem => ("invalid", 300),
    }
}

pub struct Worker {
    pub dir: PathBuf,
    pub reader: Reader,
    pub clock: Clock,
    pub shared: Arc<Shared>,
}

impl Worker {
    fn now(&self) -> u64 { (self.clock)() / 1000 }

    async fn wait(&self, seconds: u64) {
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(seconds.min(DAY))) => (),
            _ = self.shared.wake.notified() => (),
        }
    }

    pub async fn run(mut self) {
        let mut failures = 0;
        loop {
            let Err(error) = self.fill(&mut failures).await else { return; };
            match error {
                Failure::Damaged => {
                    self.shared.damage();
                    return;
                }
                Failure::Denied | Failure::Cache => self.shared.ready.store(false, Ordering::Release),
                _ => {}
            }
            let (state, seconds) = rest(&error, self.now(), &mut failures);
            let retry = self.now().saturating_add(seconds);
            self.shared.report(state, retry);
            // No rebuild or notification can bypass a Retry-After.
            while self.now() < retry {
                if self.shared.damaged.load(Ordering::Acquire) { return; }
                self.wait(retry.saturating_sub(self.now())).await;
            }
        }
    }

    async fn fill(&mut self, failures: &mut u32) -> Result<(), Failure> {
        let mut index = Index::open(&self.dir, &self.reader.identity)?;
        let mut verify = 0;
        let mut check = 0;
        let mut processed = 0u32;
        loop {
            if self.shared.damaged.load(Ordering::Acquire) { return Ok(()); }
            let now = self.now();
            if pause(now) > 0 { return Err(Failure::Maintenance); }
            if now >= verify {
                self.reader.verify().await?;
                verify = now + 3600;
            }
            if self.shared.requested.swap(false, Ordering::AcqRel) {
                index.rebuild()?;
                check = 0;
            }
            if now >= check {
                let shelf = self.reader.shelf().await?;
                let (listed, checked) = index.stamp()?;
                if list_again(listed, checked, shelf, now) {
                    let songs = self.reader.list(shelf).await?;
                    index.reconcile(&songs, shelf, self.now())?;
                }
                self.shared.ready.store(true, Ordering::Release);
                check = self.now() + POLL;
                processed = 0;
            }
            let due = index.next(self.now())?;
            if due.is_none() || processed % 32 == 0 {
                let counts = index.counts()?;
                let bytes = super::index::bytes(&self.dir);
                let (_, last_list) = index.stamp()?;
                let mut status = self.shared.status.lock().unwrap_or_else(|e| e.into_inner());
                status.state = if due.is_some() { "filling" } else { "current" };
                status.counts = counts;
                status.bytes = bytes;
                status.last_list = last_list;
                status.retry_at = 0;
            }
            let Some(due) = due else {
                *failures = 0;
                self.wait(idle_seconds(self.now(), check)).await;
                continue;
            };
            let answer = self.reader.words(&due.id, &due.more).await;
            if self.shared.damaged.load(Ordering::Acquire) { return Ok(()); }
            let now = self.now();
            match answer {
                Ok(body) => {
                    // Stagger the first rotation across two months. Subsequent
                    // checks keep that spread instead of rereading all at once.
                    let next = match &body {
                        Some(_) if now.saturating_sub(due.added) < DAY => {
                            let bucket = due.id.bytes().fold(0u64, |n, b| (n * 257 + b as u64) % (59 * DAY));
                            now + DAY + bucket
                        }
                        Some(_) => now + 60 * DAY,
                        None => missing_due(now, due.added),
                    };
                    index.put(&due.id, body.as_deref(), now, next)?;
                }
                Err(Failure::BadItem) => index.skip(&due.id, now + DAY)?,
                Err(Failure::Later(after)) => {
                    // Even a single problematic file can time out or return
                    // 500. Back off globally, then let the other songs through
                    // before asking for this one again. Keep any good text.
                    index.skip(&due.id, now + delay(*failures, after).min(DAY))?;
                    return Err(Failure::Later(after));
                }
                Err(error) => return Err(error),
            }
            *failures = 0;
            processed += 1;
        }
    }
}

#[cfg(test)]
mod tests;
