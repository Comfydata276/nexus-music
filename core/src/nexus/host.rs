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
pub fn judge(mut kept: Kept, happened: Happened, now: Time) -> (Kept, Told) {
    let mut tell = Tell::default();
    kept.expire(now, &mut tell);
    let decision = match happened {
        Happened::Opened { line, device, place } => {
            kept.open(line, device, place, now, &mut tell);
            None
        }
        Happened::Reported { line, sound, cited_at } => kept.report(line, &sound, cited_at, now, &mut tell),
        Happened::Closed { line, cause, heard_at } => {
            kept.close(line, cause, heard_at, now, &mut tell);
            None
        }
        Happened::Tick => None,
    };
    let words = kept.words(&tell);
    let due = kept.due();
    (kept, Told { words, decision, due })
}

/// The lines owed a word by this call.
#[derive(Default)]
struct Tell {
    all: bool,
    lines: BTreeSet<LineId>,
}

impl Tell {
    fn line(&mut self, line: LineId) {
        self.lines.insert(line);
    }
}

const fn decided(line: u8, outcome: Outcome) -> Option<Decision> {
    Some(Decision { line, outcome })
}

impl Kept {
    /// What time does by itself (4.3): the ten seconds away and the fifteen minutes quiet
    /// end the seat; an unrenewed lease lapses, and a word says so.
    fn expire(&mut self, now: Time, tell: &mut Tell) {
        let Some(seat) = &mut self.seat else { return };
        let host = &mut seat.host;
        let away_over = host.away_until.is_some_and(|until| now >= until);
        let quiet_over = !host.sounding && host.quiet_since.is_some_and(|since| now >= since + QUIET_MS);
        if away_over || quiet_over {
            self.seat = None;
            self.seat_changed(now, tell);
        } else if host.lease_until.is_some_and(|until| now >= until) {
            host.lease_until = None;
            tell.all = true;
        }
    }

    fn open(&mut self, line: LineId, device: DeviceId, place: PlaceId, now: Time, tell: &mut Tell) {
        // The server closes a replaced line first; if it has not, the newer line still wins.
        if let Some(old) = self.devices.get(&device).and_then(|record| record.line)
            && old != line
        {
            self.close(old, Cause::Replaced, now, now, tell);
        }
        self.lines.insert(line, Line { device, place, n: 0, seen: 0 });
        self.device(device).line = Some(line);
        tell.line(line);
    }

    /// The close table of 4.3.
    fn close(&mut self, line: LineId, cause: Cause, heard_at: Time, now: Time, tell: &mut Tell) {
        let Some(closed) = self.lines.remove(&line) else { return };
        if let Some(record) = self.devices.get_mut(&closed.device)
            && record.line == Some(line)
        {
            record.line = None;
        }
        let Some(seat) = &mut self.seat else { return };
        if seat.host.line != Some(line) {
            return;
        }
        if cause.gives_ten_seconds() && now - heard_at <= HEARD_WITHIN_MS {
            seat.host.line = None;
            seat.host.away_until = Some(now + AWAY_MS);
            // A car lease ends at once when its line closes.
            seat.host.lease_until = None;
        } else {
            self.seat = None;
        }
        self.seat_changed(now, tell);
    }

    fn device(&mut self, device: DeviceId) -> &mut Device {
        self.devices.entry(device).or_insert(Device { run: None, highest: 0, mark: 0, line: None, waiting: None })
    }

    /// The seat changed: the revision rises, every line is told, and every press still
    /// waiting is judged again by the line that made it wait.
    fn seat_changed(&mut self, now: Time, tell: &mut Tell) {
        self.rev += 1;
        tell.all = true;
        let waiting: Vec<(DeviceId, Waiting)> = self.devices.iter()
            .filter_map(|(device, record)| record.waiting.map(|waiting| (*device, waiting)))
            .collect();
        for (device, waiting) in waiting {
            if !self.still_waits(device, &waiting, now) {
                self.retire(device, waiting.press, tell);
            }
        }
    }

    /// Lines 4, 5, 9 and 13 for a pending press, against the seat as it is now.
    fn still_waits(&self, device: DeviceId, waiting: &Waiting, now: Time) -> bool {
        if let Some(id) = &waiting.moving {
            return self.move_is_valid(device, waiting.press, id);
        }
        if let Some(picked) = &waiting.picked {
            return self.pick_is_valid(picked);
        }
        if self.lease_is_fresh(now) {
            return waiting.car;
        }
        let plain = !waiting.car && waiting.offer.is_none();
        let span = self.estimate_of(device, waiting.press).flatten();
        !(plain && self.seat.as_ref().is_some_and(|seat| seat.host.away_until.is_none() && later(seat.host.order, span)))
    }

    fn lease_is_fresh(&self, now: Time) -> bool {
        self.seat.as_ref().and_then(|seat| seat.host.lease_until).is_some_and(|until| now < until)
    }

    /// A move is valid while its identity matches now: this epoch, this seat revision, and
    /// the source it names is the host on the line it names. It must name the reporting
    /// device as its destination and the reported press as its taker.
    fn move_is_valid(&self, device: DeviceId, press: Press, id: &MoveId) -> bool {
        let Some(seat) = &self.seat else { return false };
        let source_line = seat.host.line.and_then(|line| self.lines.get(&line)).map(|line| line.place);
        id.epoch == self.epoch && id.rev == self.rev && id.to == device && id.taker == press
            && seat.host.device == id.source && seat.host.act == id.source_act && source_line == Some(id.source_line)
    }

    /// A start from the list is valid while what it quotes matches now: this epoch, this
    /// seat revision, and nobody the host.
    fn pick_is_valid(&self, picked: &Picked) -> bool {
        picked.epoch == self.epoch && picked.rev == self.rev && self.seat.is_none()
    }

    /// Retiring an activation raises its device's mark to that activation's number; a word
    /// carrying the mark is made at once for the device's line, or waits for its next line.
    fn retire(&mut self, device: DeviceId, press: Press, tell: &mut Tell) {
        let record = self.device(device);
        let current = record.run.is_none_or(|(run, _)| run == press.run);
        if current {
            if record.run.is_none() {
                // Not named before on any line: the mark starts its run.
                record.run = Some((press.run, LineId(0)));
            }
            if press.n > record.mark {
                record.mark = press.n;
                record.highest = record.highest.max(press.n);
                if let Some(line) = record.line {
                    tell.line(line);
                }
            }
        }
        if record.waiting.is_some_and(|waiting| waiting.press.run != press.run || waiting.press.n <= press.n) {
            record.waiting = None;
        }
        self.forget(device, press);
    }

    fn forget(&mut self, device: DeviceId, press: Press) {
        self.estimates.retain(|(d, p, _)| !(*d == device && *p == press));
    }

    /// The one estimate of a press: the cached one, or one made now from this report.
    fn span(&self, device: DeviceId, press: Press, sound: &Sound, cited_at: Option<Time>, now: Time) -> Option<Span> {
        match self.estimate_of(device, press) {
            Some(span) => span,
            None => estimate(sound.age_ms, sound.since_ms, now, cited_at),
        }
    }

    fn remember(&mut self, device: DeviceId, press: Press, span: Option<Span>) {
        if self.estimate_of(device, press).is_some() {
            return;
        }
        if self.estimates.len() == ESTIMATES {
            self.estimates.pop_front();
        }
        self.estimates.push_back((device, press, span));
    }

    /// Whenever a device becomes the host: the revision rises and the activation it
    /// displaces is retired.
    #[allow(clippy::too_many_arguments)]
    fn make_host(&mut self, device: DeviceId, line: LineId, press: Press, state: SoundState, car: bool, order: Option<Span>, now: Time, tell: &mut Tell) {
        if let Some(old) = self.seat.take()
            && (old.host.device, old.host.act) != (device, press)
        {
            self.retire(old.host.device, old.host.act, tell);
        }
        let sounding = state == SoundState::Sounding;
        self.seat = Some(Seat {
            host: Host {
                device,
                act: press,
                line: Some(line),
                order,
                sounding,
                quiet_since: (!sounding).then_some(now),
                away_until: None,
                lease_until: (sounding && car).then_some(now + LEASE_MS),
            },
            counted: VecDeque::new(),
        });
        self.device(device).waiting = None;
        self.forget(device, press);
        self.seat_changed(now, tell);
    }

    fn wait(&mut self, device: DeviceId, press: Press, sound: &Sound, span: Option<Span>) {
        self.remember(device, press, span);
        self.device(device).waiting = Some(Waiting {
            press,
            car: sound.car,
            moving: sound.moving,
            picked: sound.picked,
            offer: sound.offer,
        });
    }

    /// The order of precedence of 4.3: the first line that applies decides.
    fn report(&mut self, line: LineId, sound: &Sound, cited_at: Option<Time>, now: Time, tell: &mut Tell) -> Option<Decision> {
        let device = {
            let Some(record) = self.lines.get_mut(&line) else { return None };
            record.seen = record.seen.max(sound.seq);
            record.device
        };
        tell.line(line);
        let is_host = self.seat.as_ref().is_some_and(|seat| seat.host.device == device);

        // 1. "Leaving" or "giving up".
        if sound.leaving || sound.release {
            if !is_host {
                return decided(1, Outcome::Nothing);
            }
            self.seat = None;
            self.seat_changed(now, tell);
            return decided(1, Outcome::Nobody);
        }
        let (Some(press), Some(state)) = (sound.press, sound.state) else {
            // 14. The report names no press.
            return decided(14, Outcome::Nothing);
        };

        // 2. The press is retired: at or below the mark, below a newer activation, or from
        // an earlier run of the app. A run named first on a newer line is a new run.
        let record = self.device(device);
        match record.run {
            Some((run, _)) if run == press.run => {}
            Some((_, named_on)) if line <= named_on => return decided(2, Outcome::Retired),
            _ => {
                record.run = Some((press.run, line));
                record.highest = 0;
                record.mark = 0;
                record.waiting = None;
            }
        }
        if press.n <= record.mark || press.n < record.highest {
            return decided(2, Outcome::Retired);
        }
        record.highest = press.n;
        if record.waiting.is_some_and(|waiting| waiting.press != press) {
            record.waiting = None;
        }
        let span = self.span(device, press, sound, cited_at, now);

        // 3. A press sent to another device: its time is noted. If the seat has counted it as
        // the cause of its sound, it orders the seat now when its whole span is later.
        if state == SoundState::Sent {
            self.remember(device, press, span);
            let remote = Remote { device, run: press.run, n: press.n };
            if let Some(seat) = &mut self.seat
                && seat.counted.contains(&remote)
                && later(span, seat.host.order)
            {
                seat.host.order = span;
                self.seat_changed(now, tell);
            }
            return decided(3, Outcome::Nothing);
        }

        // 4. A move: judged here and nowhere else.
        if let Some(id) = &sound.moving {
            let valid = self.move_is_valid(device, press, id);
            return match (valid, state) {
                (true, SoundState::Pending) => {
                    self.wait(device, press, sound, span);
                    decided(4, Outcome::Waits)
                }
                (true, _) => {
                    self.make_host(device, line, press, state, sound.car, span, now, tell);
                    decided(4, Outcome::Host)
                }
                (false, _) => {
                    self.retire(device, press, tell);
                    decided(4, Outcome::Retired)
                }
            };
        }

        // 5. A start from the list: judged here and nowhere else, and ordered by the press
        // made at the list.
        if let Some(picked) = &sound.picked {
            let valid = self.pick_is_valid(picked);
            return match (valid, state) {
                (true, SoundState::Pending | SoundState::Quiet) => {
                    self.wait(device, press, sound, span);
                    decided(5, Outcome::Waits)
                }
                (true, _) => {
                    let at_list = self.estimate_of(picked.press.device, picked.press.press()).flatten();
                    self.make_host(device, line, press, state, sound.car, at_list, now, tell);
                    decided(5, Outcome::Host)
                }
                (false, _) => {
                    self.retire(device, press, tell);
                    decided(5, Outcome::Retired)
                }
            };
        }

        if is_host {
            let seat = self.seat.as_mut().expect("the host's seat");
            let was_away = seat.host.away_until.take().is_some();
            let had_lease = seat.host.lease_until.is_some();
            seat.host.line = Some(line);
            let sounding = state == SoundState::Sounding;

            // 6. The host's own activation: its facts are brought up to date.
            if seat.host.act == press {
                seat.host.sounding = sounding;
                if sounding {
                    seat.host.quiet_since = None;
                } else if seat.host.quiet_since.is_none() {
                    seat.host.quiet_since = Some(now);
                }
                seat.host.lease_until = if sounding && sound.car {
                    Some(now + LEASE_MS)
                } else {
                    None
                };
                if was_away || had_lease != seat.host.lease_until.is_some() {
                    tell.all = true;
                }
                if let Some(by) = sound.by
                    && !seat.counted.contains(&by)
                {
                    if seat.counted.len() == COUNTED {
                        seat.counted.pop_front();
                    }
                    seat.counted.push_back(by);
                    let span = self.estimate_of(by.device, by.press()).flatten();
                    let seat = self.seat.as_mut().expect("the host's seat");
                    if later(span, seat.host.order) {
                        seat.host.order = span;
                    }
                    self.seat_changed(now, tell);
                }
                return decided(6, Outcome::Host);
            }

            // 7. A newer activation of the host's own takes the old one's place at once.
            let old = seat.host.act;
            seat.host.act = press;
            seat.host.order = span;
            seat.host.sounding = sounding;
            seat.host.quiet_since = (!sounding).then_some(now);
            seat.host.lease_until = (sounding && sound.car).then_some(now + LEASE_MS);
            seat.counted.clear();
            self.retire(device, old, tell);
            self.device(device).waiting = None;
            self.forget(device, press);
            self.seat_changed(now, tell);
            return decided(7, Outcome::Host);
        }

        // From here on the device is not the host.
        let sounding = state == SoundState::Sounding;

        // 8. A car press, sounding: whatever the host holds.
        if sound.car && sounding {
            self.make_host(device, line, press, state, true, span, now, tell);
            return decided(8, Outcome::Host);
        }

        // 9. The host holds a fresh car lease.
        if self.lease_is_fresh(now) {
            match state {
                SoundState::Sounding | SoundState::Pending if !sound.car => {
                    self.retire(device, press, tell);
                    return decided(9, Outcome::Retired);
                }
                SoundState::Pending => {
                    self.wait(device, press, sound, span);
                    return decided(9, Outcome::Waits);
                }
                _ => {}
            }
        }

        let away = self.seat.as_ref().is_none_or(|seat| seat.host.away_until.is_some());

        // 10. Sounding, and nobody is the host or the host is away: not compared.
        if sounding && away {
            self.make_host(device, line, press, state, sound.car, span, now, tell);
            return decided(10, Outcome::Host);
        }

        // 11. Sounding, and taken from the offer: its own seat, without comparison.
        if sounding && let Some(offer) = &sound.offer {
            let host = self.seat.as_ref().map(|seat| seat.host);
            if host.is_some_and(|host| offer.epoch == self.epoch && host.device == offer.device && host.act == offer.act) {
                self.make_host(device, line, press, state, sound.car, span, now, tell);
                return decided(11, Outcome::Host);
            }
            self.retire(device, press, tell);
            return decided(11, Outcome::Retired);
        }

        let order = self.seat.as_ref().and_then(|seat| seat.host.order);

        // 12. Sounding: the host if its press is later than the press that orders the seat.
        if sounding {
            if later(span, order) {
                self.make_host(device, line, press, state, sound.car, span, now, tell);
                return decided(12, Outcome::Host);
            }
            self.retire(device, press, tell);
            return decided(12, Outcome::Retired);
        }

        // 13. Pending: retired only on proof.
        if state == SoundState::Pending {
            let plain = !sound.car && sound.offer.is_none();
            if plain && self.seat.is_some() && later(order, span) {
                self.retire(device, press, tell);
                return decided(13, Outcome::Retired);
            }
            self.wait(device, press, sound, span);
            return decided(13, Outcome::Waits);
        }

        // 14. Quiet: nothing changes. A device that is not the host is never made the host
        // by a quiet report.
        self.remember(device, press, span);
        decided(14, Outcome::Nothing)
    }

    /// One word for each line owed one, made from what is kept at the end of the call.
    fn words(&mut self, tell: &Tell) -> Vec<(LineId, Word)> {
        let lines: Vec<LineId> = if tell.all {
            self.lines.keys().copied().collect()
        } else {
            tell.lines.iter().copied().filter(|line| self.lines.contains_key(line)).collect()
        };
        let host = self.host();
        let mut words = Vec::with_capacity(lines.len());
        for id in lines {
            let device = self.lines[&id].device;
            let retired = self.mark(device);
            let line = self.lines.get_mut(&id).expect("a known line");
            line.n += 1;
            words.push((id, Word {
                n: line.n,
                epoch: self.epoch,
                rev: self.rev,
                device: host.map(|host| host.device),
                act: host.map(|host| host.act),
                away: host.is_some_and(|host| host.away_until.is_some()),
                car: host.is_some_and(|host| host.lease_until.is_some()),
                seen: line.seen,
                retired,
            }));
        }
        words
    }
}

#[cfg(test)]
mod tests;
