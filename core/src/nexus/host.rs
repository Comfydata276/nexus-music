//! The server's judge of which of an account's devices is the host (design D2, fifth round,
//! 4.3).
//!
//! One pure function, [`judge`]: what is kept for an account, one thing that happened (a
//! report, a line opening, a line closing by its cause, a session ending, a timer) and the
//! server's time go in; what is now kept and what to tell each line come out. No I/O, no
//! clock of its own, no locks. The server keeps one [`Kept`] for each account in memory,
//! under the live registry's lock, and forgets it when it stops.
//!
//! All it keeps is the seat (or nothing) and the account's word counter, beside the list of
//! judged lines and the last report number each has dealt with.

use std::collections::{BTreeMap, BTreeSet};

use super::account::{DeviceId, SessionId};
use super::line::{Act, Sound, Word};

/// Milliseconds on the server's clock, which only goes forward. A start can be before 0.
pub type Time = i64;

/// The host is away this long after its line closes (4.3).
pub const AWAY_MS: Time = 10_000;
/// Nobody is the host this long after the host first went quiet (4.3).
pub const QUIET_MS: Time = 15 * 60_000;
/// A car lease is fresh this long after each "sounding, in the car" report (4.9).
pub const LEASE_MS: Time = 12_000;
/// A closing line not heard from for longer than this gets no ten seconds (4.3).
pub const HEARD_WITHIN_MS: Time = 45_000;
/// An age of more than seven days makes the start's time unknown (4.3).
pub const MAX_AGE_MS: u64 = 7 * 24 * 60 * 60 * 1000;

/// A line as the judge knows it: the server numbers its judged lines as they open.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LineId(pub u64);

/// Why a line closed, as the close table of 4.3 tells them apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Cause {
    /// Closed by the device without "leaving".
    DeviceClosed,
    /// A real read or write failure, or a write that timed out.
    Transport,
    /// A newer line of the same device took its place.
    Replaced,
    /// The server closed it for 75 seconds of silence.
    Silence,
    /// A frame the server will not take: text it cannot parse, a binary frame, bytes that
    /// are not UTF-8, a frame over the size limit, a protocol error.
    Unreadable,
    /// Too many messages.
    TooMany,
    /// Its waiting word could not be handed to the line at all.
    Unwritable,
    /// The session ended, the device was signed out, or the store was put back.
    Ended,
}

impl Cause {
    /// The causes that give a host that was heard from lately its ten seconds.
    pub fn gives_ten_seconds(self) -> bool {
        matches!(self, Self::DeviceClosed | Self::Transport | Self::Replaced)
    }
}

/// One thing that happened to an account.
#[derive(Debug, Clone)]
pub enum Happened {
    /// A line that asked for words is open and has had Ready. Its first word goes out now.
    Opened { line: LineId, device: DeviceId, session: SessionId },
    /// A report on a line.
    Reported { line: LineId, sound: Sound },
    /// A line closed, why, and when the server last heard anything on it.
    Closed { line: LineId, cause: Cause, heard_at: Time },
    /// A session ended or its device was signed out (`Some`), or the store was put back
    /// (`None`). An away seat of that session, or any seat, is cleared at once.
    Ended { session: Option<SessionId> },
    /// Only time passed.
    Tick,
}

/// Which line of the order of precedence decided a report, and what it decided. Line 0 is
/// the report-number fence: a number that does not rise changes nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Decision {
    pub line: u8,
    pub outcome: Outcome,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Nothing changes.
    Nothing,
    /// The reporting device is the host.
    Host,
    /// The reporting device is told to stop: the answer names another host, or nobody.
    Stop,
    /// Nobody is the host.
    Nobody,
}

/// What to tell the lines, made at the end of one call: at most one word for each line.
#[derive(Debug, Clone, Default)]
pub struct Told {
    pub words: Vec<(LineId, Word)>,
    pub decision: Option<Decision>,
    /// When the judge must next be called if nothing else happens first.
    pub due: Option<Time>,
    /// The word counter could not rise: the seat was dropped, and the server closes this
    /// account's judged lines so that the devices rebuild it (4.2).
    pub exhausted: bool,
}

/// The seat (4.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Seat {
    pub device: DeviceId,
    /// None while away.
    pub line: Option<LineId>,
    pub act: Act,
    /// The start's time on the server's clock (arrival less age), fixed at the first report
    /// of this activation; None when unknown.
    pub start: Option<Time>,
    pub deliberate: bool,
    pub sounding: bool,
    pub quiet_since: Option<Time>,
    /// In the car, as last reported.
    pub car: bool,
    pub lease_until: Option<Time>,
    pub away_until: Option<Time>,
    /// The session of the line it was taken or last reported on, so a sign-out can clear it.
    pub session: SessionId,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Line {
    device: DeviceId,
    session: SessionId,
    /// The number of the last report from it dealt with.
    seen: u64,
}

/// What the judge keeps for one account, in memory only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Kept {
    n: u64,
    seat: Option<Seat>,
    lines: BTreeMap<LineId, Line>,
}

impl Default for Kept {
    fn default() -> Self {
        Self::new()
    }
}

impl Kept {
    pub fn new() -> Self {
        Self { n: 0, seat: None, lines: BTreeMap::new() }
    }

    /// For tests of the counter's end: a record whose word counter has reached `n`.
    pub fn with_counter(n: u64) -> Self {
        Self { n, ..Self::new() }
    }

    pub fn seat(&self) -> Option<Seat> {
        self.seat
    }

    /// The lines the judge knows.
    pub fn lines(&self) -> impl Iterator<Item = LineId> + '_ {
        self.lines.keys().copied()
    }

    /// When the judge must next be called if nothing else happens first.
    pub fn due(&self) -> Option<Time> {
        let seat = self.seat.as_ref()?;
        [seat.away_until, seat.quiet_since.filter(|_| !seat.sounding).map(|at| at + QUIET_MS), seat.lease_until]
            .into_iter().flatten().min()
    }
}

/// The judge. Pure: the same kept record, happening and time always give the same result.
pub fn judge(kept: Kept, happened: Happened, now: Time) -> (Kept, Told) {
    let _ = (&happened, now, BTreeSet::<LineId>::new());
    (kept, Told::default())
}

#[cfg(test)]
mod model;
#[cfg(test)]
mod tests;
