//! Reads the list, and the headers of the files whose sound the list doesn't tell for certain.
//! Its own thread, as the lyric index has; nothing of the accounts' store is held or needed.

use std::{path::PathBuf, sync::Arc, time::Duration};

use crate::{accounts::session::Clock, lyrics::{index::MAX_SONGS, source::{APART, ASKED_AT_MOST, COUNTED_OVER, Failure, Reader}, worker::{DAY, POLL, delay, idle_seconds, list_again, pause, rest}}, store::cache};
use super::{Shared, header, list, table::{self, Table}};

/// The least time from one question to the next. The lyrics are read with the same login: both
/// together stay within what Aurral lets it ask.
const SLOWLY: Duration = Duration::from_secs(1);
const _: () = assert!(COUNTED_OVER.as_millis() / SLOWLY.as_millis() + COUNTED_OVER.as_millis() / APART.as_millis() <= ASKED_AT_MOST);

pub struct Worker {
    pub dir: PathBuf,
    pub reader: Reader,
    pub clock: Clock,
    pub shared: Arc<Shared>,
}

impl Worker {
    fn now(&self) -> u64 { (self.clock)() / 1000 }

    pub async fn run(mut self) {
        self.reader = self.reader.slowed(SLOWLY);
        let mut failures = 0;
        loop {
            let Err(error) = self.fill(&mut failures).await;
            let (state, seconds) = match error {
                // It can be made again, so it is.
                Failure::Damaged if cache::set_aside(&self.dir, table::FILE).is_ok() => ("starting", 5),
                Failure::Damaged => rest(&Failure::Cache, self.now(), &mut failures),
                error => rest(&error, self.now(), &mut failures),
            };
            self.shared.say(state, None);
            tokio::time::sleep(Duration::from_secs(seconds.max(1))).await;
        }
    }

    async fn fill(&mut self, failures: &mut u32) -> Result<std::convert::Infallible, Failure> {
        let mut table = Table::open(&self.dir, &self.reader.identity)?;
        let (mut verify, mut check) = (0, 0);
        loop {
            if self.shared.was_damaged() { return Err(Failure::Damaged); }
            let now = self.now();
            if pause(now) > 0 { return Err(Failure::Maintenance); }
            if now >= verify {
                self.reader.verify().await?;
                verify = now + 3600;
            }
            if now >= check {
                let shelf = self.reader.shelf().await?;
                let listed = table.listed()?;
                // The newest come first, so that what is new is soon met. A file that was changed
                // where it is stands further down: for those the whole list is read once a day.
                let whole = listed.whole_at == 0 || listed.whole_at > now || now - listed.whole_at >= DAY;
                if whole || list_again(listed.stamp, listed.at, shelf, now) {
                    self.list(&mut table, whole).await?;
                    table.done(shelf, self.now(), whole)?;
                }
                check = self.now() + POLL;
            }
            let now = self.now();
            let due = table.next(now)?;
            self.shared.say(if due.is_some() { "filling" } else { "current" }, Some(table.counts()?));
            let Some(due) = due else {
                *failures = 0;
                let next = table.next_due()?.map_or(check, |due| check.min(due.max(now + 1)));
                self.shared.wait(idle_seconds(now, next)).await;
                continue;
            };
            let id = list::File::id(&due.recording, due.album);
            let reader = &mut self.reader;
            match header::read(due.size, async |from, count| reader.piece(&id, due.size, from, count).await).await {
                Ok(found) => table.read(&due, found.as_ref())?,
                Err(Failure::BadItem) => table.later(&due, now + DAY)?,
                Err(Failure::Later(after)) => {
                    // The others first, before this one again.
                    table.later(&due, now + delay(due.tries, after).min(DAY))?;
                    return Err(Failure::Later(after));
                }
                Err(error) => return Err(error),
            }
            *failures = 0;
        }
    }

    async fn list(&mut self, table: &mut Table, whole: bool) -> Result<(), Failure> {
        if whole { table.begin_whole()?; }
        let (mut place, mut smaller) = (0, list::PAGES.into_iter());
        let mut size = smaller.next().expect("a size");
        loop {
            let body = match self.reader.library(&list::path(place, size), list::PAGE_BYTES).await {
                Err(Failure::Oversized) => {
                    size = smaller.next().ok_or(Failure::Oversized)?;
                    continue;
                }
                body => body?,
            };
            let page = list::read(&body).ok_or(Failure::BadItem)?;
            let changed = table.take(&page.files)?;
            self.shared.say("filling", Some(table.counts()?));
            place += size;
            if page.songs == 0 || !page.more || place >= MAX_SONGS as u64 || !whole && changed == 0 { return Ok(()); }
        }
    }
}

#[cfg(test)]
mod tests;
