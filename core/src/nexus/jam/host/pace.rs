//! When a Jam message may go. The line takes twenty messages of any kind a second and closes at
//! the next, with no way back, and the server cannot space what a host sends late and all at
//! once. So the host counts everything it sends.

use crate::nexus::jam::Time;
use crate::nexus::jam::limits::{HOST_ASKED_PER_SECOND, HOST_FRAMES_PER_SECOND};
use std::collections::VecDeque;

/// A Jam message waits while this many of any kind went in the last second. Four less than the
/// line allows, for the line's own that come at once after it.
pub const HELD_BACK_AT: usize = 16;
const SECOND: Time = 1_000;
/// The Jam's own messages are counted over a little more than a second: what is sent evenly
/// may arrive closer together.
const WIDE: Time = 1_250;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// The line's own: never held back here, only counted.
    Line,
    /// What the server asked for.
    Answer,
    /// What the host says of itself: its state, its wishes.
    Own,
}

#[derive(Debug, Clone, Default)]
pub struct Pace(VecDeque<(Time, Kind)>);

impl Pace {
    pub fn sent(&mut self, kind: Kind, now: Time) {
        while self.0.front().is_some_and(|(at, _)| now.saturating_sub(*at) >= WIDE) {
            self.0.pop_front();
        }
        self.0.push_back((now, kind));
    }

    /// The first moment, now or later, at which a message of `kind` may go if nothing else
    /// does before.
    pub fn opens(&self, kind: Kind, now: Time) -> Time {
        let full = |span: Time, most: usize, counts: fn(Kind) -> bool| {
            let mut times = self.0.iter().rev().filter(|(at, kind)| now.saturating_sub(*at) < span && counts(*kind)).map(|(at, _)| at + span);
            times.nth(most - 1).unwrap_or(now)
        };
        match kind {
            Kind::Line => now,
            _ => {
                let all = full(SECOND, HELD_BACK_AT, |_| true).max(full(WIDE, HOST_FRAMES_PER_SECOND + HOST_ASKED_PER_SECOND, |kind| kind != Kind::Line));
                if kind == Kind::Own { all.max(full(SECOND, HOST_FRAMES_PER_SECOND, |kind| kind == Kind::Own)) } else { all }
            }
        }
    }
}
