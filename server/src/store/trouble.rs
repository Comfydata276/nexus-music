//! What the owner reads in the log when writing fails while the backend serves. The apps and the
//! page are told no more than that it couldn't be done, and the health check only reads: without
//! these lines a full disk is told to nobody.
//!
//! One line when it begins, the same again at most every [`AGAIN`] while it lasts, and one when
//! it has worked for [`SETTLED`]. On a disk that is almost full a small write works and the next
//! fails, many times a minute: that is one trouble, not many.

use std::time::{Duration, Instant};

pub(crate) const AGAIN: Duration = Duration::from_secs(15 * 60);
pub(crate) const SETTLED: Duration = Duration::from_secs(60);

/// One thing that can go wrong, and when it was last said.
#[derive(Debug, Default)]
pub(crate) struct Trouble {
    failed: Option<Instant>,
    said: Option<Instant>,
    open: bool,
}

impl Trouble {
    /// It failed at `now`: whether to say so.
    pub(crate) fn failed(&mut self, now: Instant) -> bool {
        self.failed = Some(now);
        if self.said.is_some_and(|said| now.saturating_duration_since(said) < AGAIN) { return false; }
        self.said = Some(now);
        self.open = true;
        true
    }

    /// The backend stops, and says itself what fails from now on.
    pub(crate) fn leave(&mut self, now: Instant) { self.said = Some(now); }

    /// It worked at `now`: whether to say that it works again.
    pub(crate) fn worked(&mut self, now: Instant) -> bool {
        if !self.open || self.failed.is_some_and(|failed| now.saturating_duration_since(failed) < SETTLED) { return false; }
        self.open = false;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trouble_is_said_once_again_every_quarter_of_an_hour_and_once_when_it_is_over() {
        let mut trouble = Trouble::default();
        let start = Instant::now();
        let at = |seconds: u64| start + Duration::from_secs(seconds);
        assert!(!trouble.worked(at(0)), "nothing was wrong");
        assert!(trouble.failed(at(1)));
        assert!(!trouble.failed(at(2)));
        assert!(!trouble.worked(at(3)), "a small write between two that fail");
        assert!(!trouble.failed(at(4)));
        assert!(!trouble.failed(at(900)));
        assert!(trouble.failed(at(901)));
        assert!(!trouble.worked(at(960)));
        assert!(trouble.worked(at(961)));
        assert!(!trouble.worked(at(962)));
        // It comes back soon after: said a quarter of an hour after the last time, and closed again.
        assert!(!trouble.failed(at(970)));
        assert!(trouble.failed(at(1801)));
        assert!(trouble.worked(at(1861)));
        trouble.leave(at(5000));
        assert!(!trouble.failed(at(5001)), "said by the backend's own last words");
    }
}
