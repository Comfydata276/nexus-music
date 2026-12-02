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
/// Starts within this of each other, as the server sees them, are near: either may win, as
/// long as exactly one does (4.3, the accepted window).
pub const NEAR_MS: Time = 3_000;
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
    /// The activation of this line's device that last lost here: displaced from the seat, or
    /// told to stop. A report of it again on this line is not a fresh claim (line 8).
    lost: Option<Act>,
}

/// What the judge keeps for one account, in memory only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Kept {
    n: u64,
    seat: Option<Seat>,
    lines: BTreeMap<LineId, Line>,
    /// The device and activation that last lost the seat by the fifteen minutes. A holding
    /// report alone never takes the seat again for that pair (the re-check's MUST 2). One pair,
    /// replaced by the next expiry.
    expired: Option<(DeviceId, Act)>,
}

impl Default for Kept {
    fn default() -> Self {
        Self::new()
    }
}

impl Kept {
    pub fn new() -> Self {
        Self { n: 0, seat: None, lines: BTreeMap::new(), expired: None }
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
pub fn judge(mut kept: Kept, happened: Happened, now: Time) -> (Kept, Told) {
    let mut tell = Tell::default();
    kept.expire(now, &mut tell);
    let decision = match happened {
        Happened::Opened { line, device, session } => {
            kept.lines.insert(line, Line { device, session, seen: 0, lost: None });
            tell.lines.insert(line);
            None
        }
        Happened::Reported { line, sound } => kept.report(line, &sound, now, &mut tell),
        Happened::Closed { line, cause, heard_at } => {
            kept.close(line, cause, heard_at, now, &mut tell);
            None
        }
        Happened::Ended { session } => {
            if kept.seat.is_some_and(|seat| session.is_none_or(|ended| seat.session == ended)) {
                kept.vacate(&mut tell);
            }
            None
        }
        Happened::Tick => None,
    };
    match kept.words(&tell) {
        Some(words) => {
            let due = kept.due();
            (kept, Told { words, decision, due, exhausted: false })
        }
        // The counter has reached its end: drop the seat and the lines; the server closes
        // them and the devices rebuild the seat on new lines.
        None => (Kept::new(), Told { words: Vec::new(), decision, due: None, exhausted: true }),
    }
}

/// The lines owed a word by this call.
#[derive(Default)]
struct Tell {
    all: bool,
    lines: BTreeSet<LineId>,
}

const fn decided(line: u8, outcome: Outcome) -> Option<Decision> {
    Some(Decision { line, outcome })
}

/// This start is later than the other: its time is known, and the other's is unknown or a
/// smaller number. Equal numbers are not later.
fn later(this: Option<Time>, other: Option<Time>) -> bool {
    match (this, other) {
        (Some(this), Some(other)) => this > other,
        (Some(_), None) => true,
        (None, _) => false,
    }
}

impl Kept {
    /// What time does by itself: the ten seconds away and the fifteen minutes quiet end the
    /// seat; an unrenewed lease lapses, and a word says so.
    fn expire(&mut self, now: Time, tell: &mut Tell) {
        let Some(seat) = &mut self.seat else { return };
        let away_over = seat.away_until.is_some_and(|until| now >= until);
        let quiet_over = !seat.sounding && seat.quiet_since.is_some_and(|since| now >= since.saturating_add(QUIET_MS));
        if quiet_over {
            self.expired = Some((seat.device, seat.act));
        }
        if away_over || quiet_over {
            self.vacate(tell);
        } else if seat.lease_until.is_some_and(|until| now >= until) {
            seat.lease_until = None;
            tell.all = true;
        }
    }

    fn vacate(&mut self, tell: &mut Tell) {
        self.seat = None;
        tell.all = true;
    }

    /// The close table of 4.3.
    fn close(&mut self, line: LineId, cause: Cause, heard_at: Time, now: Time, tell: &mut Tell) {
        if self.lines.remove(&line).is_none() {
            return;
        }
        let Some(seat) = &mut self.seat else { return };
        if seat.line != Some(line) {
            return;
        }
        if cause.gives_ten_seconds() && now.saturating_sub(heard_at) <= HEARD_WITHIN_MS {
            seat.line = None;
            seat.away_until = Some(now.saturating_add(AWAY_MS));
            // A car lease ends at once when its line closes.
            seat.lease_until = None;
            tell.all = true;
        } else {
            self.vacate(tell);
        }
    }

    /// The device takes the seat with this report's activation and facts.
    fn take(&mut self, device: DeviceId, line: LineId, session: SessionId, sound: &Sound, act: Act, start: Option<Time>, now: Time, tell: &mut Tell) {
        // The device displaced, if another: its activation lost here.
        if let Some(old) = self.seat
            && old.device != device
        {
            self.lost(old.line, old.act);
        }
        self.seat = Some(Seat {
            device,
            line: Some(line),
            act,
            start,
            deliberate: sound.deliberate,
            sounding: sound.sounding,
            quiet_since: (!sound.sounding).then_some(now),
            car: sound.car,
            lease_until: (sound.sounding && sound.car).then(|| now.saturating_add(LEASE_MS)),
            away_until: None,
            session,
        });
        tell.all = true;
    }

    fn lost(&mut self, line: Option<LineId>, act: Act) {
        if let Some(record) = line.and_then(|line| self.lines.get_mut(&line)) {
            record.lost = Some(act);
        }
    }

    /// The order of precedence of 4.3: the first line that applies decides.
    fn report(&mut self, line: LineId, sound: &Sound, now: Time, tell: &mut Tell) -> Option<Decision> {
        let (device, session) = {
            let record = self.lines.get_mut(&line)?;
            tell.lines.insert(line);
            // Report numbers must rise on a line: a repeated or lower one changes nothing
            // and is answered with the current word.
            if sound.seq <= record.seen {
                return decided(0, Outcome::Nothing);
            }
            record.seen = sound.seq;
            (record.device, record.session)
        };
        let start = sound.age_ms.filter(|age| *age <= MAX_AGE_MS).map(|age| now.saturating_sub(age as Time));
        let holding = sound.holding;

        if let Some(seat) = &mut self.seat
            && seat.device == device
        {
            // 1. Leaving.
            if sound.leaving {
                self.vacate(tell);
                return decided(1, Outcome::Nobody);
            }
            // 2. The seat's activation: its facts are brought up to date, and nothing else.
            if sound.act == Some(seat.act) {
                if seat.car && !sound.car && !sound.sounding {
                    // The car's release: not in the car and not sounding.
                    self.vacate(tell);
                    return decided(2, Outcome::Nobody);
                }
                let had_lease = seat.lease_until.is_some();
                if seat.away_until.take().is_some() {
                    tell.all = true;
                }
                seat.line = Some(line);
                seat.session = session;
                seat.sounding = sound.sounding;
                if sound.sounding {
                    seat.quiet_since = None;
                } else if seat.quiet_since.is_none() {
                    seat.quiet_since = Some(now);
                }
                seat.car = sound.car;
                seat.lease_until = (sound.sounding && sound.car).then(|| now.saturating_add(LEASE_MS));
                if had_lease != seat.lease_until.is_some() {
                    tell.all = true;
                }
                return decided(2, Outcome::Nothing);
            }
            // 3. A different activation: sounding or holding, it takes the old one's place,
            // its start taken afresh. While it is quiet, keep the incumbent and its activation.
            return match sound.act {
                Some(act) if sound.sounding || holding => {
                    self.take(device, line, session, sound, act, start, now, tell);
                    decided(3, Outcome::Host)
                }
                Some(_) => {
                    seat.sounding = false;
                    seat.quiet_since.get_or_insert(now);
                    decided(3, Outcome::Nothing)
                }
                None => {
                    self.vacate(tell);
                    decided(3, Outcome::Nobody)
                }
            };
        }

        // From any other device. A device about to close its line takes nothing.
        if sound.leaving {
            return decided(1, Outcome::Nothing);
        }
        let Some(act) = sound.act else { return decided(4, Outcome::Nothing) };
        let seat = self.seat;
        let open = seat.is_none_or(|seat| seat.away_until.is_some());

        // 4. Not sounding: a holding report takes a seat that is empty or away, or quiet
        // with an earlier start. Anything else changes nothing.
        if !sound.sounding {
            // A paused activation that has already had its fifteen minutes does not hold its way
            // back in; a new paused move is a new activation, and real sound is always eligible.
            let renewed = self.expired == Some((device, act));
            let takes = holding && !renewed && (open || seat.is_some_and(|seat| !seat.sounding && later(start, seat.start)));
            if takes {
                self.take(device, line, session, sound, act, start, now, tell);
                return decided(4, Outcome::Host);
            }
            return decided(4, Outcome::Nothing);
        }

        // 5. Sounding, and the seat is empty or away.
        let Some(seat) = seat.filter(|_| !open) else {
            self.take(device, line, session, sound, act, start, now, tell);
            return decided(5, Outcome::Host);
        };

        // 6. Sounding, in the car: the host, unless the host is itself in the car or was
        // started deliberately, and its start is not earlier than this one.
        if sound.car && !((seat.car || seat.deliberate) && !later(start, seat.start)) {
            self.take(device, line, session, sound, act, start, now, tell);
            return decided(6, Outcome::Host);
        }

        // 7. The host holds a fresh car lease: told to stop, unless deliberate.
        if seat.lease_until.is_some() && !sound.deliberate {
            self.lost(Some(line), act);
            return decided(7, Outcome::Stop);
        }

        // 8. Otherwise: later, or unknown and either deliberate or against a host that is
        // not sounding. Against a quiet host, a fresh claim (not the activation that last lost
        // on this line) also wins when its start is near the host's, even a little earlier:
        // the re-check's MUST 1, the lead's ruling of 19:20. Otherwise equal times stay.
        let fresh = self.lines.get(&line).is_none_or(|record| record.lost != Some(act));
        let near_a_quiet_host = !seat.sounding && fresh
            && start.is_some_and(|start| seat.start.is_some_and(|host| start >= host.saturating_sub(NEAR_MS)));
        if later(start, seat.start) || (start.is_none() && (sound.deliberate || !seat.sounding)) || near_a_quiet_host {
            self.take(device, line, session, sound, act, start, now, tell);
            return decided(8, Outcome::Host);
        }
        self.lost(Some(line), act);
        decided(8, Outcome::Stop)
    }

    /// One word for each line owed one, made from the seat as it is at the end of the call.
    /// None when the counter cannot rise far enough.
    fn words(&mut self, tell: &Tell) -> Option<Vec<(LineId, Word)>> {
        let lines: Vec<LineId> = if tell.all {
            self.lines.keys().copied().collect()
        } else {
            tell.lines.iter().copied().filter(|line| self.lines.contains_key(line)).collect()
        };
        let mut words = Vec::with_capacity(lines.len());
        for id in lines {
            self.n = self.n.checked_add(1)?;
            let seat = self.seat;
            words.push((id, Word {
                n: self.n,
                device: seat.map(|seat| seat.device),
                act: seat.map(|seat| seat.act),
                away: seat.is_some_and(|seat| seat.away_until.is_some()),
                // A lease ends when the line closes, so an away seat never holds one.
                car: seat.is_some_and(|seat| seat.lease_until.is_some() && seat.away_until.is_none()),
                seen: self.lines[&id].seen,
            }));
        }
        Some(words)
    }
}

#[cfg(test)]
mod model;
#[cfg(test)]
mod tests;
