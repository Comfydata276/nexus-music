//! How long the reads behind the Requests page took, in the server's log, in the form and
//! under the rule of `steps`: the read, its milliseconds and how it went, and never what was
//! in it or who asked.
//!
//! The apps read the page again and again for as long as it is open, so each kind of read is
//! said once a minute at the most. The slow ones after that are one line when the minute is
//! over, and the quick ones are not said.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nexus_core::nexus::requests::{Answer, Call, Refusal};
use tokio::runtime::Handle;

use super::steps::{Ended, Say, Steps, WAITED, Went};
use super::{Requests, lock};

const MINUTE: Duration = Duration::from_secs(60);
/// From here on a read at Lidarr is slow, and its line has its parts before it.
const SLOW: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum What {
    State,
    Queue,
    AskedFor,
    StillToArrive,
}

impl What {
    /// The first page of a read the Requests page makes as it opens. The pages after it are
    /// taken from what the first one found.
    fn of(call: &Call) -> Option<Self> {
        match call {
            Call::Status => Some(Self::State),
            Call::Queue { after: None } => Some(Self::Queue),
            Call::AskedHistory { after: None } => Some(Self::AskedFor),
            Call::Pending { after: None } => Some(Self::StillToArrive),
            _ => None,
        }
    }

    fn words(self) -> &'static str {
        match self {
            Self::State => "state",
            Self::Queue => "in progress",
            Self::AskedFor => "asked for",
            Self::StillToArrive => "still to arrive",
        }
    }

    /// Said however quick it was. The other two are asked for every few seconds while
    /// anything is in progress, whatever the person looks at, and are only said when slow.
    fn measured(self) -> bool {
        matches!(self, Self::AskedFor | Self::StillToArrive)
    }

    /// All but the last are answered from the server's own records.
    fn slow(self) -> Duration {
        if self == Self::StillToArrive { SLOW } else { WAITED }
    }
}

/// The slow and failed reads since the one that was said.
#[derive(Default)]
struct More {
    reads: u32,
    failed: u32,
    slowest: Duration,
}

#[derive(Default)]
pub(super) struct Pages {
    counted: AtomicU64,
    /// The kinds said within the last minute.
    said: Mutex<HashMap<What, More>>,
}

impl Pages {
    /// A read has ended. True if this one is to be said now.
    fn ended(&self, what: What, took: Duration, failed: bool) -> bool {
        let telling = took >= what.slow() || failed && what.measured();
        let mut said = lock(&self.said);
        let Some(more) = said.get_mut(&what) else {
            let now = telling || what.measured();
            if now {
                said.insert(what, More::default());
            }
            return now;
        };
        if telling {
            more.reads += 1;
            more.failed += u32::from(failed);
            more.slowest = more.slowest.max(took);
        }
        false
    }

    /// The minute after a line is over.
    pub(super) fn over(&self, what: What, say: &Say) {
        let Some(more) = lock(&self.said).remove(&what).filter(|more| more.reads != 0) else { return };
        let failed = if more.failed == 0 { String::new() } else { format!(", {} not ok", more.failed) };
        say(&format!("Requests: page, {}, {} ms, slowest of {} more in that minute{failed}", what.words(), more.slowest.as_millis(), more.reads));
    }
}

/// One read of the page, from its arrival to its answer.
pub(super) struct PageRead {
    service: Arc<Requests>,
    runtime: Handle,
    what: What,
    since: Instant,
    parts: Arc<Mutex<Vec<String>>>,
    steps: Arc<Steps>,
    say: Say,
    /// None if the caller left before its answer, or its session had ended.
    ended: Option<Result<(), Refusal>>,
}

impl PageRead {
    pub(super) fn of(service: &Arc<Requests>, call: &Call, since: Instant) -> Option<Self> {
        let what = What::of(call)?;
        let number = service.pages.counted.fetch_add(1, Ordering::Relaxed) + 1;
        let parts: Arc<Mutex<Vec<String>>> = Arc::default();
        let kept = parts.clone();
        let steps = Arc::new(Steps::new("page", number, None, Arc::new(move |line: &str| lock(&kept).push(line.to_owned()))));
        let say = lock(&service.say).clone();
        Some(Self { service: service.clone(), runtime: Handle::current(), what, since, parts, steps, say, ended: None })
    }

    /// Where the calls to Lidarr of this read are timed.
    pub(super) fn steps(&self) -> Arc<Steps> {
        self.steps.clone()
    }

    pub(super) fn answered(&mut self, answer: &Result<Answer, Refusal>) {
        self.ended = Some(answer.as_ref().map(drop).map_err(|reason| *reason));
    }
}

impl Drop for PageRead {
    fn drop(&mut self) {
        let took = self.since.elapsed();
        let ok = matches!(self.ended, Some(Ok(())));
        if !self.service.pages.ended(self.what, took, !ok) {
            return;
        }
        let went: &dyn std::fmt::Display = match self.ended {
            Some(Ok(())) => &Went::Ok,
            Some(Err(reason)) => &Ended::Failed(reason),
            None => &"not answered",
        };
        self.steps.whole(self.what.words(), took, went);
        let lines = std::mem::take(&mut *lock(&self.parts));
        let quick = ok && took < self.what.slow();
        // Saturating: this runs as an answer leaves, where nothing may panic.
        for line in lines.iter().skip(if quick { lines.len().saturating_sub(1) } else { 0 }) {
            (self.say)(line);
        }
        let (service, what, say) = (Arc::downgrade(&self.service), self.what, self.say.clone());
        self.runtime.spawn(async move {
            tokio::time::sleep(MINUTE).await;
            if let Some(service) = service.upgrade() {
                service.pages.over(what, &say);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_kind_of_read_is_said_once_a_minute_and_the_slow_rest_as_one() {
        let pages = Pages::default();
        let lines: Arc<Mutex<Vec<String>>> = Arc::default();
        let kept = lines.clone();
        let say: Say = Arc::new(move |line: &str| lock(&kept).push(line.to_owned()));
        let quick = Duration::from_millis(3);
        // What is polled is not said while it is quick, failed or not; the page's own reads are.
        assert!(!pages.ended(What::Queue, quick, false) && !pages.ended(What::State, quick, true));
        assert!(pages.ended(What::Queue, WAITED, false));
        assert!(pages.ended(What::AskedFor, quick, false));
        assert!(pages.ended(What::StillToArrive, quick, false));
        for (ms, failed) in [(900, false), (1_000, false), (8_004, true), (5, true)] {
            assert!(!pages.ended(What::StillToArrive, Duration::from_millis(ms), failed));
        }
        assert!(!pages.ended(What::AskedFor, quick, false));
        for what in [What::Queue, What::AskedFor, What::StillToArrive, What::StillToArrive] {
            pages.over(what, &say);
        }
        assert_eq!(*lock(&lines), ["Requests: page, still to arrive, 8004 ms, slowest of 3 more in that minute, 2 not ok"]);
        // A new minute begins with the next read.
        assert!(pages.ended(What::StillToArrive, quick, false));
    }
}
