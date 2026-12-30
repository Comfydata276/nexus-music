//! How long a run lives, and when its changes freeze. Nothing here touches playback.

use super::Time;
use super::app::Ending;
use super::limits::{EXPIRE_MS, FREEZE_MS, GRACE_MS, LASTS_MS, QUIET_MS};

#[derive(Debug, Clone)]
pub struct Life {
    started: Time,
    /// Since when nothing is confirmed to sound. Only confirmed sound ends it: not an add, a
    /// new queue, a reconnection or a new link.
    quiet_since: Option<Time>,
    /// The host's last fresh word.
    heard: Time,
    /// When the host's line was lost, while the wait for it runs.
    lost: Option<Time>,
}

impl Life {
    /// `quiet_since`: an earlier quiet is carried in, not begun again.
    pub fn new(now: Time, quiet_since: Option<Time>) -> Self {
        Self { started: now, quiet_since: quiet_since.map(|since| since.min(now)), heard: now, lost: None }
    }

    pub fn sound(&mut self, sounding: bool, now: Time) {
        if sounding {
            self.quiet_since = None;
        } else {
            self.quiet_since.get_or_insert(now);
        }
    }

    pub fn heard(&mut self, now: Time) {
        self.heard = now;
    }

    pub fn line_lost(&mut self, now: Time) {
        self.lost.get_or_insert(now);
    }

    pub fn line_back(&mut self, now: Time) {
        self.lost = None;
        self.heard = now;
    }

    pub fn lost(&self) -> bool {
        self.lost.is_some()
    }

    /// Changes are closed: the host has not been heard from lately, or its line is gone.
    pub fn frozen(&self, now: Time) -> bool {
        self.lost() || now >= self.heard + FREEZE_MS
    }

    /// The ends that only time brings, each with its moment.
    fn ends(&self) -> [(Time, Ending); 4] {
        [
            (self.lost.map_or(Time::MAX, |at| at + GRACE_MS), Ending::HostLost),
            (self.heard + EXPIRE_MS, Ending::HostLost),
            (self.quiet_since.map_or(Time::MAX, |at| at + QUIET_MS), Ending::Quiet),
            (self.started + LASTS_MS, Ending::TwelveHours),
        ]
    }

    pub fn ended(&self, now: Time) -> Option<Ending> {
        self.ends().into_iter().filter(|(at, _)| now >= *at).min_by_key(|(at, _)| *at).map(|(_, why)| why)
    }

    /// When this must next be looked at.
    pub fn due(&self, now: Time) -> Time {
        let end = self.ends().into_iter().map(|(at, _)| at).min().unwrap_or(Time::MAX);
        if self.frozen(now) { end } else { end.min(self.heard + FREEZE_MS) }
    }

    pub fn lasts_ms(&self, now: Time) -> Time {
        (self.started + LASTS_MS).saturating_sub(now)
    }

    pub fn quiet_ms(&self, now: Time) -> Option<Time> {
        self.quiet_since.map(|at| (at + QUIET_MS).saturating_sub(now))
    }
}
