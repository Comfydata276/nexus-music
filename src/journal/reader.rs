//! A separate reader can answer while the journal writer is waiting for the disk.

use std::path::Path;
use std::sync::mpsc::Sender;

use super::{Scope, events, writer::{JournalDirectory, Settlement, recap_lane}};
use events::{EventId, Placed};

pub(super) struct Read {
    pub(super) scope: Scope,
    pub(super) from: u64,
    pub(super) max_events: usize,
    pub(super) max_bytes: usize,
    pub(super) answered: Box<dyn FnOnce(Vec<Placed>) + Send>,
}

impl Read {
    pub(super) fn run(self, root: &Path) {
        let events = self.events(root).unwrap_or_default();
        (self.answered)(events);
    }

    fn events(&self, root: &Path) -> std::io::Result<Vec<Placed>> {
        let directory = JournalDirectory::new(root, self.scope.account);
        let limit = self.max_events.min(events::BATCH_EVENTS);
        let mut bytes_left = self.max_bytes.min(events::BATCH_BYTES);
        let mut pending = Vec::new();
        let numbers = directory.numbers()?;
        // A file ends before the next file's first sequence. Keep the possible
        // containing file, then read forwards from it.
        let start = numbers.partition_point(|number| *number <= self.from).saturating_sub(1);
        for number in numbers.into_iter().skip(start) {
            let Some(file) = directory.read(number)?.1 else { continue };
            if file.life != self.scope.life {
                continue;
            }
            let settled = directory.settled(number)?;
            if !directory.exists(number) {
                continue;
            }
            for event in file.events {
                if event.sequence() < self.from || settled.contains_key(&event.sequence()) {
                    continue;
                }
                if pending.len() == limit {
                    return Ok(pending);
                }
                let Ok(line) = event.line() else { continue };
                let Some(left) = bytes_left.checked_sub(line.len()) else { return Ok(pending) };
                bytes_left = left;
                pending.push(event);
            }
        }
        Ok(pending)
    }
}

pub(super) enum ReadJob {
    Legacy(Read),
    Recap(RecapRead),
}

impl ReadJob {
    pub(super) fn run(self, root: &Path) {
        match self {
            Self::Legacy(read) => read.run(root),
            Self::Recap(read) => {
                let rows = read.rows(root).unwrap_or_default();
                (read.answered)(rows);
            }
        }
    }
}

pub(super) struct RecapRead {
    pub(super) scope: Scope,
    pub(super) from: u64,
    pub(super) max_events: usize,
    pub(super) max_bytes: usize,
    pub(super) answered: Box<dyn FnOnce(Vec<events::recap::Row>) + Send>,
}

impl RecapRead {
    fn rows(&self, root: &Path) -> std::io::Result<Vec<events::recap::Row>> {
        let directory = recap_lane::directory(root, self.scope.account);
        let limit = self.max_events.min(events::BATCH_EVENTS);
        let mut bytes = self.max_bytes.min(events::BATCH_BYTES);
        let mut pending = Vec::new();
        let numbers = directory.numbers()?;
        let start = numbers.partition_point(|number| *number <= self.from).saturating_sub(1);
        for number in numbers.into_iter().skip(start) {
            let Some(file) = recap_lane::read(&directory, number)?.1 else { continue };
            if file.life != self.scope.life { continue; }
            let settled = directory.settled(number)?;
            if !directory.exists(number) { continue; }
            for row in file.rows {
                if row.sequence() < self.from || settled.contains_key(&row.sequence()) { continue; }
                if pending.len() == limit { return Ok(pending); }
                let Some(left) = bytes.checked_sub(row.original().len() + 1) else { return Ok(pending); };
                bytes = left;
                pending.push(row);
            }
        }
        Ok(pending)
    }
}

pub(super) enum Update {
    ScopeChanged(Option<Scope>),
    Settle(Scope, Vec<EventId>, Settlement),
    LifeMoved(Scope),
    ResendAll([u8; 16]),
    RecapSettle(Scope, Vec<EventId>, Settlement),
    RecapLifeMoved(Scope),
    RecapResendAll([u8; 16]),
    /// A2: core's `SwitchOn` (`true`) or `SwitchOff` (`false`) for this account and life.
    RecapSwitch(Scope, bool),
}

pub(super) struct ChangeRequest {
    pub(super) update: Update,
    pub(super) finished: Option<Sender<()>>,
    /// A2-OFFHOLD: for core's switch, its number (`journal::recap_decided`): once the writer has
    /// kept it, the hold is told.
    pub(super) decision: Option<u64>,
}

#[derive(Clone, Copy)]
pub(super) struct Waiting {
    pub(super) scope: Scope,
    pub(super) pending: u64,
    pub(super) from: u64,
    pub(super) recap: bool,
    /// The recap journal records this life (its switch, or a recap file of the life, and no
    /// off marker): the window records in the recap form by it until core says otherwise.
    pub(super) switched: bool,
}
