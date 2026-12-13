//! When a Jam message may go. The line takes twenty messages of any kind a second and closes at
//! the next, with no way back, and the server cannot space what a host sends late and all at
//! once. So the host counts everything it sends.
//!
//! What has gone can be counted; what the line is about to need cannot. With a volume key held
//! that is fifteen messages in the next second, and a sign of life and a report of the sound may
//! be among them: seventeen. So the Jam never has more than the three that are left, whatever
//! the last second held, and has fewer while the line is in use.

use crate::nexus::jam::Time;
use crate::nexus::jam::limits::HOST_FRAMES_PER_SECOND;
use std::collections::VecDeque;

const SECOND: Time = 1_000;
/// The Jam's own messages are counted over a little more than a second: what is sent evenly
/// may arrive closer together.
const WIDE: Time = 1_250;
/// The most of the Jam's in a `WIDE`, and while the line is in use.
pub const JAM_IN_ALL: usize = 3;
const JAM_BESIDE_THE_LINE: usize = 2;
/// The line is in use while this many of any kind went in the last `WIDE`.
const IN_USE_AT: usize = 8;
/// No more than two go together. By the time of a third a held key has shown itself.
const AT_ONCE: usize = 2;
const TOGETHER: Time = 400;
/// A Jam message waits while this many of any kind went in the last second, and as many for its
/// length in the last `WIDE`.
pub const HELD_BACK_AT: usize = 16;
const HELD_BACK_WIDE: usize = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// The line's own: never held back here, only counted.
    Line,
    /// What the server asked for.
    Answer,
    /// What the host says of itself: its state, its wishes.
    Own,
    /// The word that the Jam is over: the line may close behind it. It is the last there is, and
    /// waits for none of the Jam's own, only for room on the line.
    Last,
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
            let mut times = self.0.iter().rev().filter(|(at, kind)| now.saturating_sub(*at) < span && counts(*kind)).map(|(at, _)| at.saturating_add(span));
            times.nth(most - 1).unwrap_or(now)
        };
        match kind {
            Kind::Line => now,
            _ => {
                let jam = |kind| kind != Kind::Line;
                let room = full(SECOND, HELD_BACK_AT, |_| true).max(full(WIDE, HELD_BACK_WIDE, |_| true));
                let all = room.max(full(WIDE, JAM_IN_ALL, jam));
                let beside = full(WIDE, IN_USE_AT, |_| true).min(full(WIDE, JAM_BESIDE_THE_LINE, jam));
                let spaced = all.max(full(TOGETHER, AT_ONCE, jam)).max(beside);
                match kind {
                    Kind::Last => room,
                    Kind::Own => spaced.max(full(SECOND, HOST_FRAMES_PER_SECOND, |kind| kind == Kind::Own)),
                    _ => spaced,
                }
            }
        }
    }
}
