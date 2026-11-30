//! The server's judge of which of an account's devices is the host (design D2, 4.3).
//!
//! One pure function, [`judge`]: what is kept for an account, one thing that happened (a
//! report, a line opening, a line closing by its cause, a timer) and the server's time go in;
//! what is now kept and what to tell each line come out. No I/O, no clock of its own, no
//! locks. The server keeps one [`Kept`] for each account in memory, under the live
//! registry's lock, and forgets it when it stops.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use super::account::DeviceId;
use super::line::{Epoch, MoveId, Offer, Picked, PlaceId, Press, Remote, RunId, Sound, SoundState, Word};

/// Milliseconds on the server's clock, which only goes forward. A span can begin before 0.
pub type Time = i64;

/// The host is away this long after its line closes (4.3).
pub const AWAY_MS: Time = 10_000;
/// Nobody is the host this long after the host first went quiet (4.3).
pub const QUIET_MS: Time = 15 * 60_000;
/// A car lease is fresh this long after each "sounding, in the car" report (4.9).
pub const LEASE_MS: Time = 12_000;
/// A closing line not heard from for longer than this gets no ten seconds (4.3).
pub const HEARD_WITHIN_MS: Time = 45_000;
/// An age of more than seven days gives an unknown press time (4.3).
pub const MAX_AGE_MS: u64 = 7 * 24 * 60 * 60 * 1000;
/// The cache of press estimates for presses still pending and presses sent elsewhere (4.3).
pub const ESTIMATES: usize = 32;
/// How many of the follower presses that caused the host's sound the seat remembers.
pub const COUNTED: usize = 8;

/// A line as the judge knows it: the server numbers its lines in the order they open.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LineId(pub u64);

/// The earliest and latest moment, on the server's clock, that a press can have been made.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Span {
    pub earliest: Time,
    pub latest: Time,
}

/// One press is later than another only when its whole span is later. A known time is later
/// than an unknown one; an unknown one is never later than anything.
pub fn later(a: Option<Span>, b: Option<Span>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => a.earliest > b.latest,
        (Some(_), None) => true,
        (None, _) => false,
    }
}

/// The estimate of a press time from one report (4.3). The press happened no later than the
/// arrival less the age, and no earlier than that less the round trip the server can see:
/// from its sending of the word the report names (`cited_at`) to the arrival, less the time
/// the device says it held that word. No age, an age of more than seven days, or a word the
/// server does not remember sending: unknown.
pub fn estimate(age_ms: Option<u64>, since_ms: u64, at: Time, cited_at: Option<Time>) -> Option<Span> {
    let age = age_ms.filter(|age| *age <= MAX_AGE_MS)? as Time;
    let cited_at = cited_at?;
    let latest = at - age;
    let round_trip = (at - cited_at - since_ms.min(MAX_AGE_MS) as Time).max(0);
    Some(Span { earliest: latest - round_trip, latest })
}

/// Why a line closed, as the close table of 4.3 tells them apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Cause {
    /// Closed by the device without "leaving".
    DeviceClosed,
    /// A read or a write failed, or a write did not finish in time.
    Transport,
    /// A newer line of the same device took its place.
    Replaced,
    /// The server closed it for 75 seconds of silence.
    Silence,
    /// The server closed it for a frame it could not read.
    Unreadable,
    /// The server closed it for too many messages.
    TooMany,
    /// The server closed it because its waiting words could not be written.
    Unwritable,
    /// The session ended, the device was signed out, or the data was put back.
    Ended,
}

impl Cause {
    /// The causes that give a host that was heard from lately its ten seconds.
    fn gives_ten_seconds(self) -> bool {
        matches!(self, Self::DeviceClosed | Self::Transport | Self::Replaced)
    }
}

/// One thing that happened to an account's lines.
#[derive(Debug, Clone)]
pub enum Happened {
    /// A line that asked for words is open and has had Ready. Its first word goes out now.
    Opened { line: LineId, device: DeviceId, place: PlaceId },
    /// A report on a line, and when the server sent the word the report names, if it
    /// remembers sending it.
    Reported { line: LineId, sound: Sound, cited_at: Option<Time> },
    /// A line closed, why, and when the server last heard anything on it.
    Closed { line: LineId, cause: Cause, heard_at: Time },
    /// Only time passed.
    Tick,
}

/// Which line of the order of precedence decided a report, and what it decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Decision {
    pub line: u8,
    pub outcome: Outcome,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Nothing changes (or a time is noted).
    Nothing,
    /// The press waits, and is judged again when the seat changes or when it sounds.
    Waits,
    /// The reporting device is the host.
    Host,
    /// The press is retired.
    Retired,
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
}

/// The host as the judge holds it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Host {
    pub device: DeviceId,
    pub act: Press,
    /// None while away.
    pub line: Option<LineId>,
    /// The press that orders the seat, by its span; None when unknown.
    pub order: Option<Span>,
    pub sounding: bool,
    pub quiet_since: Option<Time>,
    pub away_until: Option<Time>,
    pub lease_until: Option<Time>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Seat {
    host: Host,
    /// The follower presses already counted as the cause of the host's sound.
    counted: VecDeque<Remote>,
}

/// A press that waits, with the facts of its latest report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Waiting {
    press: Press,
    car: bool,
    moving: Option<MoveId>,
    picked: Option<Picked>,
    offer: Option<Offer>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Device {
    /// The run of the device's app, the line on which it was first named, the highest
    /// activation number named in it, and the retired mark (0 for none).
    run: Option<(RunId, LineId)>,
    highest: u64,
    mark: u64,
    line: Option<LineId>,
    waiting: Option<Waiting>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Line {
    device: DeviceId,
    place: PlaceId,
    /// The serial of the last word made for it.
    n: u64,
    /// The number of the last report from it dealt with.
    seen: u64,
}

/// What the judge keeps for one account, in memory only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Kept {
    epoch: Epoch,
    rev: u64,
    seat: Option<Seat>,
    devices: BTreeMap<DeviceId, Device>,
    lines: BTreeMap<LineId, Line>,
    /// Estimates of presses still pending and presses sent elsewhere, oldest first.
    estimates: VecDeque<(DeviceId, Press, Option<Span>)>,
}

impl Kept {
    pub fn new(epoch: Epoch) -> Self {
        Self { epoch, rev: 0, seat: None, devices: BTreeMap::new(), lines: BTreeMap::new(), estimates: VecDeque::new() }
    }

    pub fn epoch(&self) -> Epoch {
        self.epoch
    }

    pub fn rev(&self) -> u64 {
        self.rev
    }

    pub fn host(&self) -> Option<Host> {
        self.seat.as_ref().map(|seat| seat.host)
    }

    /// The device's retired mark in its current run.
    pub fn mark(&self, device: DeviceId) -> Option<Press> {
        let device = self.devices.get(&device)?;
        let (run, _) = device.run?;
        (device.mark > 0).then_some(Press { run, n: device.mark })
    }

    /// The press of the device that waits, if one does.
    pub fn waiting(&self, device: DeviceId) -> Option<Press> {
        self.devices.get(&device)?.waiting.map(|waiting| waiting.press)
    }

    /// The cached estimate of a press: None if it is not in the cache.
    pub fn estimate_of(&self, device: DeviceId, press: Press) -> Option<Option<Span>> {
        self.estimates.iter().find(|(d, p, _)| *d == device && *p == press).map(|(_, _, span)| *span)
    }

    pub fn estimates(&self) -> usize {
        self.estimates.len()
    }

    /// The lines the judge knows.
    pub fn lines(&self) -> impl Iterator<Item = LineId> + '_ {
        self.lines.keys().copied()
    }

    /// When the judge must next be called if nothing else happens first.
    pub fn due(&self) -> Option<Time> {
        let host = &self.seat.as_ref()?.host;
        [host.away_until, host.quiet_since.filter(|_| !host.sounding).map(|at| at + QUIET_MS), host.lease_until]
            .into_iter().flatten().min()
    }
}

/// The judge. Pure: the same kept record, happening and time always give the same result.
pub fn judge(kept: Kept, happened: Happened, now: Time) -> (Kept, Told) {
    let _ = (&happened, now);
    (kept, Told::default())
}

#[cfg(test)]
mod tests;
