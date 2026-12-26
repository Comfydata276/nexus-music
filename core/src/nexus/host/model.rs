//! The model test of design D2, 4.14 (c), built first.
//!
//! The real judge, driven with a model clock, and a model of two or three devices: each with
//! a player, perhaps a car, and a line with reports in flight, one word slot, and the device
//! rules of 4.4 and 4.5. Any action may be taken at any step. From every state the search
//! reaches, the model is brought to rest with healthy lines (every line open, everything in
//! flight delivered, a second passed) and the properties of 4.14 (c) are checked there:
//!
//! 1. at most one device intends to sound (H1);
//! 2. after any press that can play, exactly one device sounds (H2). The expectation belongs
//!    to the activation the press made, and only the person cancels it: by pausing that
//!    activation, or by a later press (which makes its own). A stall that has not recovered,
//!    and a taker that never sounds, suspend or end it, as 4.14 (c) says. A verdict of the
//!    judge, a stop included, never cancels it: it is what is being tested;
//! 3. every host the server names holds the activation named, has an open line, and its own
//!    newest word names it under that activation;
//! 4. nobody is kept out: a start tried at rest takes the seat at once, unless the host holds
//!    a fresh car lease and the start is not deliberate, and then once twelve seconds pass
//!    without a renewal (H3);
//! 5. checked at every delivery: a sounding start more than three seconds later, as the server
//!    sees it, than the host's takes the seat, unless a fresh lease turns an ordinary start
//!    away (H4);
//! 6. every press changes the player in the same step (H5), by construction.
//!
//! Two devices are searched exhaustively to a stated depth; three are searched at random from
//! fixed seeds. A failure prints the action sequence, shortened as far as it still fails.

use std::collections::{HashMap, VecDeque};

use super::*;
use crate::link::host::{Asked, ClaimHold, Heard, Pressed, RivalRetirements, Route, Rule, State, REPORT_WATCHDOG_MS, REPORT_WRITE_MS};
use crate::link::host::recovery_overlap::{FIRST_REOPEN_OVERLAP_MS, OLD_OVERLAP_MS, PLAYER_STOP_MS, REVIEW_GRANT_MS, TWO_RETIRED_OVERLAP_MS, successful_writes};
use crate::nexus::account::{DeviceId, SessionId};
use crate::nexus::client;
use crate::nexus::line::{Act, Sound, Word};

const NEAR_MS: Time = 3_000;



#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Command {
    /// A Play or a tapped song from a follower, for the host to carry out.
    Play,
    /// `start`, from the list of devices with nobody the host.
    Start,
    /// `adopt`, the host giving its music to this device.
    Adopt { from: usize, paused: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Action {
    Press(usize),
    Sound(usize),
    Follower(usize),
    Take(usize),
    TakePaused(usize),
    Pick(usize, usize),
    Pause(usize),
    Stall(usize),
    Recover(usize),
    /// A taker asked to take that never sounds: the player gives up (4.7).
    Fail(usize),
    CarOn(usize),
    CarOff(usize),
    Close(usize, Cause),
    Reconnect(usize),
    Leave(usize),
    Restart,
    DeliverReport(usize),
    /// The socket starts writing the word in the line's slot: it is in flight.
    WriteWord(usize),
    /// The word in flight reaches the device and becomes its newest.
    DeliverWord(usize),
    /// The player's turn: it checks the stopping rule against what is current now.
    PlayerTurn(usize),
    /// A command reaches the device and is admitted (or refused) on its newest word.
    DeliverCommand(usize),
    /// The final apply of an admitted command, checked again on the newest word.
    ApplyCommand(usize),
    /// An admitted command that fails or times out before its apply.
    CommandFail(usize),
    Advance(Time),
    /// The delayed writer takes a permit and encodes the report without sending it yet.
    GrantReport(usize),
    /// C31 round 2: device 0's line writes the report it holds, late.
    WriteReport(usize),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct GrantedReport {
    sound: Sound,
    hold_from: Option<Time>,
    write_by: Time,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Line {
    id: LineId,
    seq: u64,
    granted: Option<GrantedReport>,
    /// On a fresh rival line the first recovered claim owes a covering word by this time.
    first_recovery_due: Option<Time>,
    /// The line client holds a state to report: the latest it was handed, unsent. A new socket
    /// owes one, sent first thing once it judges (4.10).
    owed: bool,
    /// The line client's claim record for this socket, made at each write: for each
    /// activation, the latest report that claimed it (`line_claim_for_stop`, read by the
    /// rule at the player's turn).
    claims: Vec<(Act, u64)>,
    /// Reports written and not yet delivered; each age was worked out at its write.
    outbox: VecDeque<Sound>,
    /// The server's one slot for the line, and the one word being written.
    slot: Option<Word>,
    wire: Option<Word>,
    newest: Option<Word>,
    /// When the first claim of the unwritten stretch became owed once the socket judged (C32,
    /// C34: the owed claim's hold is measured from then, as the line client's).
    hold_from: Option<Time>,
    /// The report last granted did not say that a start that gives way sounds, for the line had
    /// read the word that stops it (L28).
    withheld: bool,
}

impl Line {
    fn claim_out(&self, act: Act) -> Option<u64> {
        self.granted.as_ref().filter(|grant| grant.sound.act == Some(act) && (grant.sound.sounding || grant.sound.holding))
            .map(|grant| grant.sound.seq).or_else(|| written_claim(self, act))
    }

    /// As the line client's `start_gives_way`: asked when the writer takes its permit.
    fn start_gives_way(&self, report: &State, me: DeviceId) -> bool {
        let (Some(act), Some(way), Some(word)) =
            (report.held_claim(), report.gives_way.filter(|way| way.line == client_line(self.id)), self.newest.as_ref())
        else { return false };
        word.device.is_some_and(|host| host != me) && !word.away && word.n > way.under && self.claim_out(act).is_none()
            && way.before.and_then(|before| self.claim_out(before)).is_none_or(|claim| word.seen >= claim)
    }

    /// As the line client's `note_claim` (C32, C34): the first claim of the unwritten stretch.
    fn note_claim(&mut self, now: Time, claim: Option<Act>) {
        if claim.is_some() && self.hold_from.is_none() {
            self.hold_from = Some(now);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Device {
    phone: bool,
    /// As the device rule reports it: on at once, off after five seconds of staying off.
    in_car: bool,
    /// The real device rule, core's `link/host.rs` (slice C22): what it reports and when, the
    /// stopping rule, the command fence, where a press goes.
    rule: Rule,
    /// The latest state the rule handed the line client; kept across sockets, as the line
    /// client keeps it.
    policy: State,
    rival_retirements: RivalRetirements,
    line: Option<Line>,
    /// It left on purpose: its line stays closed until it reconnects by choice.
    left: bool,
    act: Option<Act>,
    started_at: Time,
    deliberate: bool,
    intends: bool,
    sounding: bool,
    stalled: bool,
    holding: bool,
    /// The current activation has sounded at least once.
    sounded: bool,
    /// The activation the person or the player last ended here (paused, replaced by another
    /// start, given up as a taker), and when.
    ended: Vec<(Act, Time)>,
    next: u64,
    /// Commands sent to this device and not yet read by it, and when each was sent.
    commands: VecDeque<(Command, Time)>,
    /// Commands admitted and not yet applied.
    admitted: VecDeque<Command>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Ages {
    Known,
    Unknown,
    /// Odd-numbered devices report no age; the others do.
    Mixed,
}

#[derive(Debug, Clone)]
pub(super) struct World {
    kept: Kept,
    now: Time,
    devices: Vec<Device>,
    next_line: u64,
    /// A press that can play, the device it is for, and the activation it made (none yet for
    /// a command not yet carried out): music is expected until the person pauses that
    /// activation or presses again, or the command is refused or fails. Nothing the judge
    /// says cancels it.
    expected: Option<(usize, Option<Act>)>,
    /// When the person made the expected press.
    expected_at: Time,
    /// The device and activation that won the race against the expected activation, if it
    /// lost one.
    lost_to: Option<(usize, Act)>,
    /// The expected activation lost at a verdict made while the winner was sounding at the
    /// server: its claim was told to stop by a sounding host, or a sounding claim took the
    /// seat from it.
    lost_to_sounding: bool,
    /// The winner's start reached the server more than three seconds later than it was made:
    /// a held-up report (b2).
    lost_to_late: bool,
    /// The expected activation was a command carried out here that gave way to the word naming
    /// the winner, without a claim of its own (L28, `link/host.rs`).
    gave_way: bool,
    ages: Ages,
    /// The reduced action set: no car, no pick from the list.
    reduced: bool,
}

/// How long a command may take to arrive: as long as its sender waits for the answer. (A tapped
/// song of the library, which has thirty seconds, is a `Play` here: the harness has that.)
fn arrives_within(command: Command) -> Time {
    match command {
        Command::Adopt { .. } => 30_000,
        Command::Play | Command::Start => 12_000,
    }
}

fn device_id(i: usize) -> DeviceId {
    DeviceId::new(i as u64 + 1).unwrap()
}

fn session(i: usize) -> SessionId {
    SessionId::new(i as u64 + 100).unwrap()
}

/// The line client's record, as `Client::line_claim_for_stop` reads it: none for a line that
/// is not the device's current one.
fn latest_claim(device: &Device, now: Time, line: client::LineId, act: Act, hold: ClaimHold) -> Option<u64> {
    let current = device.line.as_ref().filter(|current| client_line(current.id) == line)?;
    if hold == ClaimHold::GiveWay {
        return device.rival_retirements.give_way(act);
    }
    if hold == ClaimHold::TakeBack {
        // The report after a stop replaces the claim in the same step here, so there is nothing
        // to remember. (The harness lets the writer come between.)
        let out = current.claim_out(act);
        if !(current.owed || current.withheld) || current.newest.is_none() || device.policy.held_claim() != Some(act) {
            return out;
        }
        return Some(out.map_or(0, |_| current.seq + 1));
    }
    let from = current.hold_from.into_iter().chain(current.granted.as_ref().and_then(|grant| grant.hold_from)).min();
    let held = hold == ClaimHold::UntilWritten
        || from.is_some_and(|from| now < from.saturating_add(crate::link::host::OWED_HOLD_MS as Time));
    if held && current.newest.is_some() {
        if current.owed && device.policy.held_claim() == Some(act) {
            return Some(current.seq + 1);
        }
        if let Some(grant) = current.granted.as_ref().filter(|grant| grant.sound.act == Some(act)
            && (grant.sound.sounding || grant.sound.holding))
        {
            return Some(grant.sound.seq);
        }
    }
    written_claim(current, act)
}

fn written_claim(current: &Line, act: Act) -> Option<u64> {
    current.claims.iter().find(|(known, _)| *known == act).map(|(_, seq)| *seq)
}

/// The judge's line, as the device's line client names it.
fn client_line(line: LineId) -> client::LineId {
    client::LineId { account_generation: 1, line_generation: line.0 }
}

impl World {
    pub(super) fn new(devices: &str, ages: Ages) -> Self {
        let mut world = World {
            kept: Kept::new(),
            now: 0,
            devices: devices.chars().enumerate().map(|(i, kind)| Device {
                phone: kind == 'P' || kind == 'Q',
                in_car: false,
                rule: Rule::new(device_id(i)),
                policy: Rule::new(device_id(i)).state(),
                rival_retirements: RivalRetirements::default(),
                line: None,
                left: false,
                act: None,
                started_at: 0,
                deliberate: false,
                intends: false,
                sounding: false,
                stalled: false,
                holding: false,
                sounded: false,
                ended: Vec::new(),
                next: 1,
                commands: VecDeque::new(),
                admitted: VecDeque::new(),
            }).collect(),
            next_line: 0,
            expected: None,
            expected_at: 0,
            lost_to: None,
            lost_to_sounding: false,
            lost_to_late: false,
            gave_way: false,
            ages,
            reduced: false,
        };
        for i in 0..world.devices.len() {
            world.reconnect(i);
            world.write_word(i);
            world.deliver_word(i).unwrap();
            world.write(i);
        }
        world
    }

    /// The state, as a hash of everything in it (the path that reached it left out).
    fn key(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        format!("{:?}|{}|{:?}|{:?}|{}|{:?}|{}|{}|{}", self.kept, self.now, self.devices, self.expected, self.expected_at, self.lost_to,
            self.lost_to_sounding, self.lost_to_late, self.gave_way).hash(&mut hasher);
        hasher.finish()
    }

    fn judge(&mut self, happened: Happened) -> Told {
        let kept = std::mem::take(&mut self.kept);
        let (kept, told) = judge(kept, happened, self.now);
        self.kept = kept;
        for (line, word) in &told.words {
            if let Some(device) = self.devices.iter_mut().find(|d| d.line.as_ref().is_some_and(|l| l.id == *line)) {
                device.line.as_mut().unwrap().slot = Some(word.clone());
            }
        }
        told
    }

    /// The device writes the report its rule owes now, if any, or its leaving report. The
    /// rule says what and when (none before the line's first word); the line numbers it and
    /// works out its age at the write, and tells the rule which number it went out under.
    fn report(&mut self, i: usize, leaving: bool) {
        let now = self.now;
        let device = &mut self.devices[i];
        let state = if leaving { Some(device.rule.leaving()) } else { device.rule.report(now as u64) };
        let Some(state) = state else { return };
        device.policy = state;
        device.rival_retirements.activation(state.act);
        if let Some(line) = device.line.as_mut() {
            line.owed = true;
            line.withheld = false;
            if line.newest.is_some() {
                line.note_claim(now, state.held_claim());
            }
        }
        // C31 round 2: device 0's line writes late (its own action), so a turn can come while a
        // report it was handed is owed; the others write at once.
        if i != 0 {
            self.write(i);
        }
    }

    /// Freeze the report and its age at the grant. It cannot reach the judge before a write.
    fn grant(&mut self, i: usize) {
        let now = self.now;
        let unknown = self.ages == Ages::Unknown || (self.ages == Ages::Mixed && i % 2 == 1);
        let device = &mut self.devices[i];
        let Some(line) = device.line.as_mut() else { return };
        if !line.owed || line.newest.is_none() || line.granted.is_some() {
            return;
        }
        line.owed = false;
        line.seq += 1;
        let state = device.policy;
        let mut sound = state.frame(line.seq, now as u64);
        line.withheld = !state.leaving && line.start_gives_way(&state, device_id(i));
        if line.withheld {
            (sound.sounding, sound.holding) = (false, false);
        }
        if unknown {
            sound.age_ms = None;
        }
        let write_by = (now + REPORT_WRITE_MS as Time).min(line.first_recovery_due.unwrap_or(Time::MAX));
        line.granted = Some(GrantedReport { sound, hold_from: line.hold_from.take(), write_by });
    }

    fn write(&mut self, i: usize) {
        self.grant(i);
        let Some(line) = self.devices[i].line.as_mut() else { return };
        let Some(grant) = line.granted.take() else { return };
        let sound = grant.sound;
        if let Some(act) = sound.act.filter(|_| sound.sounding || sound.holding) {
            line.claims.retain(|(known, _)| *known != act);
            line.claims.push((act, sound.seq));
        }
        line.outbox.push_back(sound);
    }

    fn elapse(&mut self, step: Time) {
        let until = self.now + step;
        while let Some((deadline, i)) = self.devices.iter().enumerate().filter_map(|(i, device)| {
            let line = device.line.as_ref()?;
            line.first_recovery_due.into_iter().chain(line.granted.as_ref().map(|grant| grant.write_by))
                .min().map(|at| (at, i))
        })
            .filter(|(deadline, _)| *deadline <= until).min()
        {
            self.now = deadline;
            self.close_line(i, Cause::Transport);
        }
        self.now = until;
    }

    /// The person made a press that can play, on device `i`.
    fn expect(&mut self, i: usize, act: Option<Act>) {
        self.expected = Some((i, act));
        self.expected_at = self.now;
        self.lost_to = None;
        self.lost_to_sounding = false;
        self.lost_to_late = false;
        self.gave_way = false;
    }

    /// A new activation on the device: a person's act, or a command it carries out.
    fn activate(&mut self, i: usize, deliberate: bool, paused: bool) {
        let now = self.now;
        let device = &mut self.devices[i];
        if let Some(old) = device.act {
            device.ended.push((old, now));
        }
        device.act = Act::new(device.next * 10 + i as u64);
        device.next += 1;
        device.started_at = self.now;
        device.deliberate = deliberate;
        device.intends = !paused;
        device.sounding = false;
        device.stalled = false;
        device.holding = paused;
        device.sounded = false;
        // A device that intends to play, or holds a move, may hold a line (4.8): it opens one.
        device.left = false;
        let act = device.act.expect("a new activation");
        device.rule.activate(act, now as u64, deliberate, paused);
        if paused {
            // A paused take: the person moved the music paused; none is expected, and the
            // activation is one the person has paused from its making.
            self.devices[i].ended.push((act, self.now));
            self.expected = None;
            self.report(i, false);
        } else {
            self.expect(i, Some(act));
        }
    }

    fn newest(&self, i: usize) -> Option<&Word> {
        self.devices[i].line.as_ref().and_then(|line| line.newest.as_ref())
    }

    fn word_host(&self, i: usize) -> Option<Option<usize>> {
        self.newest(i).map(|word| word.device.map(|d| d.get() as usize - 1))
    }

    fn reconnect(&mut self, i: usize) {
        if self.devices[i].line.is_some() {
            let device = &mut self.devices[i];
            device.rival_retirements.retire(device.policy.sounding && !device.policy.leaving);
        }
        self.next_line += 1;
        let id = LineId(self.next_line);
        self.devices[i].left = false;
        self.devices[i].line = Some(Line { id, seq: 0, granted: None, first_recovery_due: None, owed: true, claims: Vec::new(), outbox: VecDeque::new(), slot: None, wire: None, newest: None, hold_from: None, withheld: false });
        let now = self.now;
        self.devices[i].rule.heard(Heard::Ready(client_line(id)), now as u64);
        self.judge(Happened::Opened { line: id, device: device_id(i), session: session(i) });
    }

    fn close_line(&mut self, i: usize, cause: Cause) {
        if let Some(line) = self.devices[i].line.take() {
            let now = self.now;
            let device = &mut self.devices[i];
            device.rival_retirements.retire(device.policy.sounding && !device.policy.leaving);
            device.rule.heard(Heard::Closed(client_line(line.id)), now as u64);
            self.judge(Happened::Closed { line: line.id, cause, heard_at: now });
        }
    }

    fn write_word(&mut self, i: usize) {
        if let Some(line) = self.devices[i].line.as_mut()
            && line.wire.is_none()
        {
            line.wire = line.slot.take();
        }
    }

    fn deliver_word(&mut self, i: usize) -> Result<(), String> {
        let device = &mut self.devices[i];
        let Some(line) = device.line.as_mut() else { return Ok(()) };
        let Some(word) = line.wire.take() else { return Ok(()) };
        if line.newest.is_none() && line.owed {
            line.note_claim(self.now, device.policy.held_claim());
            if i == 0 && device.sounding && device.policy.held_claim().is_some()
                && word.device.is_some_and(|host| host != device_id(i))
            {
                line.first_recovery_due = Some(self.now + REPORT_WATCHDOG_MS as Time);
            }
        }
        let covers = device.policy.held_claim().is_some_and(|act| {
            !line.owed && line.granted.as_ref().is_none_or(|grant| {
                grant.sound.act != Some(act) || !(grant.sound.sounding || grant.sound.holding) || word.seen >= grant.sound.seq
            }) && written_claim(line, act).is_some_and(|seq| word.seen >= seq)
        });
        let rival = word.device.is_some_and(|host| host != device_id(i));
        device.rival_retirements.word(rival, covers);
        if word.seen > 0 {
            line.first_recovery_due = None;
        }
        line.newest = Some(word.clone());
        if line.withheld && !line.start_gives_way(&device.policy, device_id(i)) {
            (line.withheld, line.owed) = (false, true);
            line.note_claim(self.now, device.policy.held_claim());
        }
        let heard = Heard::Word { line: client_line(line.id), word };
        let now = self.now;
        device.rule.heard(heard, now as u64);
        // Device 0's line writes late, by its own action: also between a word and the player's
        // turn. The others write what they owe at once.
        if i != 0 && line.granted.is_none() && line.first_recovery_due.is_none() {
            self.write(i);
        }
        Ok(())
    }

    /// Whether the player's turn would stop the device's activation now: the real rule.
    fn would_stop(&self, i: usize) -> bool {
        let device = &self.devices[i];
        let now = self.now;
        device.line.is_some() && device.rule.due(&|line, act, hold| latest_claim(device, now, line, act, hold)).is_some()
    }

    /// 4.4, on the player's turn: checked against the current line, the activation playing
    /// now, the newest word and the latest claim.
    fn player_turn(&mut self, i: usize) {
        let device = &self.devices[i];
        if device.line.is_none() {
            return;
        }
        let record = device.clone();
        let now = self.now;
        // A stop of an activation whose claim is not out: it gave way to the word (L28).
        let unclaimed = record.act.zip(record.line.as_ref()).is_some_and(|(act, line)| {
            let claim = |hold| latest_claim(&record, now, client_line(line.id), act, hold);
            matches!(claim(ClaimHold::TakeBack), None | Some(0)) && claim(ClaimHold::GiveWay).is_none()
        });
        let latest = move |line: client::LineId, act: Act, hold| latest_claim(&record, now, line, act, hold);
        if self.devices[i].rule.turn(&latest).is_none() {
            return;
        }
        // A stalled player stopped here: its activation ended by the player, not by a person.
        if self.devices[i].stalled
            && let Some(act) = self.devices[i].act
        {
            let now = self.now;
            self.devices[i].ended.push((act, now));
        }
        // The music that beat the expected press is itself beaten: the press's winner is now
        // what beat it (C31 round 2, ABP Unknown, seed 224927; as the harness has it since C30).
        if self.lost_to.is_some_and(|(w, act)| w == i && self.devices[i].act == Some(act))
            && let Some((Some(d), Some(act))) = self.newest(i).map(|w| (w.device, w.act))
        {
            let w = d.get() as usize - 1;
            if w != i {
                self.lost_to = Some((w, act));
            }
        }
        let expected_here = self.expected.is_some_and(|(d, act)| d == i && act.is_some() && act == self.devices[i].act);
        if expected_here {
            if self.devices[i].stalled {
                // A stall that never recovered, and now the seat is gone: none is expected.
                self.expected = None;
            } else if self.lost_to.is_none() {
                let word = self.newest(i).cloned();
                if let Some((Some(d), Some(act))) = word.map(|w| (w.device, w.act)) {
                    let w = d.get() as usize - 1;
                    if w != i {
                        self.lost_to = Some((w, act));
                        self.gave_way = unclaimed;
                    }
                }
            }
        }
        let device = &mut self.devices[i];
        device.act = None;
        device.intends = false;
        device.sounding = false;
        device.stalled = false;
        device.holding = false;
        // The rule owes a report: it has no activation now (4.2, "when it stops sounding").
        self.report(i, false);
    }

    fn deliver_report(&mut self, i: usize) -> Result<(), String> {
        let Some(line) = self.devices[i].line.as_mut() else { return Ok(()) };
        let Some(sound) = line.outbox.pop_front() else { return Ok(()) };
        let id = line.id;
        // H4, judged at the delivery: the state before it.
        let before = self.kept.seat();
        let lease_fresh = before.is_some_and(|seat| seat.lease_until.is_some_and(|until| self.now < until));
        let start = sound.age_ms.map(|age| self.now - age as Time);
        let must_win = sound.sounding && !sound.leaving
            && before.is_some_and(|seat| seat.device != device_id(i) && seat.away_until.is_none())
            && start.is_some_and(|start| before.unwrap().start.is_none_or(|host| start > host + NEAR_MS))
            && (!lease_fresh || sound.deliberate || sound.car);
        let coalesced_car_release = before.is_some_and(|seat| {
            seat.device == device_id(i) && seat.car && !sound.car && !sound.sounding
                && !sound.holding && sound.act.is_some_and(|act| act != seat.act)
        });
        let told = self.judge(Happened::Reported { line: id, sound: sound.clone() });
        if coalesced_car_release && self.kept.seat().is_some() {
            return Err(format!("car release: the coalesced report {sound:?} kept the seat {before:?}"));
        }
        // Where the expected activation lost, and to whom, as the verdict made it.
        let expected_claim = self.expected.is_some_and(|(d, act)| d == i && act.is_some() && act == sound.act);
        let refused = told.decision.is_some_and(|d| d.outcome == Outcome::Stop) && expected_claim;
        let displaced = before.is_some_and(|seat| {
            self.expected.is_some_and(|(d, act)| d != i && seat.device == device_id(d) && act == Some(seat.act))
        }) && self.kept.seat().is_some_and(|seat| seat.device == device_id(i));
        let winner = if refused { before } else if displaced { self.kept.seat() } else { None };
        // The first loss is the one that decided the race; later reports of the same lost
        // activation (a recovery, a renewal) do not rewrite it.
        if let Some(seat) = winner.filter(|_| self.lost_to.is_none()) {
            let w = seat.device.get() as usize - 1;
            self.lost_to = Some((w, seat.act));
            self.lost_to_sounding = seat.sounding;
            self.lost_to_late = seat.start.is_some_and(|start| start - self.devices[w].started_at > NEAR_MS);
        }
        if !told.words.iter().any(|(line, _)| *line == id) {
            return Err(format!("report {sound:?} was not answered"));
        }
        if must_win && self.kept.seat().map(|seat| seat.device) != Some(device_id(i)) {
            return Err(format!("H4: a start more than three seconds later did not win: {sound:?} against {before:?}"));
        }
        Ok(())
    }

    /// 4.5: a command is carried out only if the device's own newest word allows it: the
    /// real fence.
    fn allowed(&self, i: usize, command: Command) -> bool {
        let asked = match command {
            Command::Play => Asked::Other,
            Command::Start => Asked::Start,
            Command::Adopt { from, .. } => Asked::Adopt { from: device_id(from) },
        };
        self.devices[i].rule.admits(asked).is_ok()
    }

    /// Where a Play pressed on device `i` goes, by the real rule: the host it names, if not
    /// this device.
    fn routed(&self, i: usize) -> Option<usize> {
        match self.devices[i].rule.route(Pressed::Transport) {
            Route::Host(host) => Some(host.get() as usize - 1).filter(|host| *host != i),
            Route::Here | Route::Disabled => None,
        }
    }

    /// The command to this device was refused or failed: the press it carried made nothing.
    fn command_lost(&mut self, i: usize) {
        if self.expected == Some((i, None)) {
            self.expected = None;
        }
    }

    fn send_command(&mut self, i: usize, command: Command) {
        self.devices[i].commands.push_back((command, self.now));
    }

    /// Admission, on the newest word, of a command that is still in time. (What a command may
    /// be given besides its sender's wait is left out: the harness has it.)
    fn deliver_command(&mut self, i: usize) {
        let Some((command, sent)) = self.devices[i].commands.pop_front() else { return };
        if self.now - sent <= arrives_within(command) && self.allowed(i, command) {
            self.devices[i].admitted.push_back(command);
        } else {
            self.command_lost(i);
        }
    }

    /// The final apply, checked again on the newest word.
    fn apply_command(&mut self, i: usize) {
        let Some(command) = self.devices[i].admitted.pop_front() else { return };
        if !self.allowed(i, command) {
            self.command_lost(i);
            return;
        }
        // The activation belongs to the person's press that sent the command; if a later act
        // of theirs has replaced that press, it expects nothing of its own.
        let pending = self.expected == Some((i, None));
        let before = (self.expected, self.expected_at, self.lost_to, self.lost_to_sounding, self.lost_to_late, self.gave_way);
        match command {
            Command::Play => self.activate(i, false, false),
            Command::Start => self.activate(i, true, false),
            Command::Adopt { paused, .. } => self.activate(i, true, paused),
        }
        // As `carried_activation`: a press for the host gives way to the news that somebody
        // else has the music, a move does not (L28).
        if matches!(command, Command::Play | Command::Start) {
            self.devices[i].rule.gives_way();
        }
        if !pending && !matches!(command, Command::Adopt { paused: true, .. }) {
            // A later press of the person's stands; if it was on this device, the music it
            // expects is now this activation, which replaced it there.
            let (expected, at, lost_to, sounding, late, gave_way) = before;
            self.expected = expected.map(|(d, act)| if d == i { (d, self.devices[i].act) } else { (d, act) });
            (self.expected_at, self.lost_to, self.lost_to_sounding, self.lost_to_late, self.gave_way)
                = (at, lost_to, sounding, late, gave_way);
        }
    }

    pub(super) fn enabled(&self) -> Vec<Action> {
        let mut actions = Vec::new();
        let count = self.devices.len();
        for (i, device) in self.devices.iter().enumerate() {
            let line = device.line.as_ref();
            let taking_from = device.rule.may_take_from();
            actions.push(Action::Press(i));
            if device.intends && !device.sounding && !device.stalled {
                actions.push(Action::Sound(i));
            }
            if self.routed(i).is_some() {
                actions.push(Action::Follower(i));
            }
            if taking_from.is_some() {
                actions.push(Action::Take(i));
                actions.push(Action::TakePaused(i));
            }
            for j in 0..count {
                if j != i && !self.reduced {
                    actions.push(Action::Pick(i, j));
                }
            }
            if device.intends {
                actions.push(Action::Pause(i));
            }
            if device.sounding {
                actions.push(Action::Stall(i));
            }
            if device.stalled {
                actions.push(Action::Recover(i));
            }
            if device.intends && !device.sounding && !device.sounded && device.deliberate {
                actions.push(Action::Fail(i));
            }
            if device.phone && !self.reduced {
                actions.push(if device.in_car { Action::CarOff(i) } else { Action::CarOn(i) });
            }
            if line.is_some() {
                // Two causes that hold the seat ten seconds, and two that clear it at once.
                for cause in [Cause::Transport, Cause::DeviceClosed, Cause::Unreadable, Cause::Silence] {
                    actions.push(Action::Close(i, cause));
                }
                if !device.intends {
                    actions.push(Action::Leave(i));
                }
                if line.is_some_and(|l| !l.outbox.is_empty()) {
                    actions.push(Action::DeliverReport(i));
                }
                if i == 0 && let Some(line) = line.filter(|line| line.newest.is_some()) {
                    if line.granted.is_some() {
                        actions.push(Action::WriteReport(i));
                    } else if line.owed {
                        actions.extend([Action::WriteReport(i), Action::GrantReport(i)]);
                    }
                }
                if line.is_some_and(|l| l.slot.is_some() && l.wire.is_none()) {
                    actions.push(Action::WriteWord(i));
                }
                if line.is_some_and(|l| l.wire.is_some()) {
                    actions.push(Action::DeliverWord(i));
                }
                if self.would_stop(i) {
                    actions.push(Action::PlayerTurn(i));
                }
            } else {
                actions.push(Action::Reconnect(i));
            }
            if !device.commands.is_empty() {
                actions.push(Action::DeliverCommand(i));
            }
            if !device.admitted.is_empty() {
                actions.push(Action::ApplyCommand(i));
                actions.push(Action::CommandFail(i));
            }
        }
        actions.push(Action::Restart);
        for step in [1_000, 4_000, 13_000, 15 * 60_000] {
            actions.push(Action::Advance(step));
        }
        actions
    }

    pub(super) fn apply(&mut self, action: Action) -> Result<(), String> {
        // A person's acts are a moment apart; deliveries take no time of their own.
        if matches!(action, Action::Press(_) | Action::Take(_) | Action::TakePaused(_) | Action::Pick(..)
            | Action::Follower(_) | Action::Pause(_) | Action::CarOn(_) | Action::CarOff(_))
        {
            self.elapse(100);
        }
        match action {
            Action::Press(i) => self.activate(i, false, false),
            Action::Take(i) => self.activate(i, true, false),
            Action::TakePaused(i) => {
                self.activate(i, true, true);
            }
            Action::Sound(i) => {
                let device = &mut self.devices[i];
                device.sounding = true;
                device.sounded = true;
                device.rule.sounding(true);
                self.report(i, false);
            }
            Action::Follower(i) => {
                if let Some(host) = self.routed(i) {
                    self.send_command(host, Command::Play);
                    self.expect(host, None);
                }
            }
            Action::Pick(i, j) => match self.word_host(i) {
                Some(None) => {
                    self.send_command(j, Command::Start);
                    self.expect(j, None);
                }
                Some(Some(host)) if host == i && self.devices[i].act.is_some() => {
                    let paused = !self.devices[i].intends;
                    self.send_command(j, Command::Adopt { from: i, paused });
                    if !paused {
                        self.expect(j, None);
                    }
                }
                _ => {}
            },
            Action::Pause(i) => {
                let device = &mut self.devices[i];
                device.intends = false;
                device.sounding = false;
                // The person paused this activation: if it is the one expected, none is.
                if self.expected.is_some_and(|(d, act)| d == i && act.is_some() && device.act == act) {
                    self.expected = None;
                }
                if let Some(act) = device.act {
                    device.ended.push((act, self.now));
                }
                device.stalled = false;
                device.rule.paused();
                self.report(i, false);
            }
            Action::Stall(i) => {
                // A stall suspends the expectation until it recovers (checked at rest).
                self.devices[i].sounding = false;
                self.devices[i].stalled = true;
                self.devices[i].rule.sounding(false);
                self.report(i, false);
            }
            Action::Fail(i) => {
                // It reports nothing; the old host plays on (4.7). The music, if any, is the
                // host's again.
                let now = self.now;
                let device = &mut self.devices[i];
                if let Some(act) = device.act {
                    device.ended.push((act, now));
                }
                device.intends = false;
                device.act = None;
                device.rule.ended();
                // It says how it now stands (4.2): no activation. To the judge that changes
                // nothing, unless the device was itself the host under an older activation.
                self.report(i, false);
                // A taker that never sounds ends the expectation it made (4.14 c).
                if self.expected.is_some_and(|(d, _)| d == i) {
                    self.expected = None;
                }
            }
            Action::Recover(i) => {
                self.devices[i].sounding = true;
                self.devices[i].stalled = false;
                self.devices[i].rule.sounding(true);
                self.report(i, false);
            }
            Action::CarOn(i) => {
                let now = self.now;
                self.devices[i].rule.car(true, now as u64);
                self.devices[i].in_car = self.devices[i].rule.in_car();
                self.report(i, false);
            }
            Action::CarOff(i) => {
                // Taken as "not in the car" by the rule after five seconds of staying so.
                let now = self.now;
                self.devices[i].rule.car(false, now as u64);
            }
            Action::Close(i, cause) => self.close_line(i, cause),
            Action::Reconnect(i) => self.reconnect(i),
            Action::Leave(i) => {
                self.report(i, true);
                // The leaving report reaches the server before the line closes.
                while self.devices[i].line.as_ref().is_some_and(|l| !l.outbox.is_empty()) {
                    self.deliver_report(i)?;
                }
                self.close_line(i, Cause::DeviceClosed);
                self.devices[i].left = true;
                // The next socket's first report is how the device stands, not leaving.
                self.devices[i].policy = self.devices[i].rule.state();
            }
            Action::Restart => {
                self.kept = Kept::new();
                let now = self.now;
                for device in &mut self.devices {
                    if let Some(line) = device.line.take() {
                        device.rival_retirements.retire(device.policy.sounding && !device.policy.leaving);
                        device.rule.heard(Heard::Closed(client_line(line.id)), now as u64);
                    }
                }
            }
            Action::DeliverReport(i) => self.deliver_report(i)?,
            Action::GrantReport(i) => self.grant(i),
            Action::WriteReport(i) => self.write(i),
            Action::WriteWord(i) => self.write_word(i),
            Action::DeliverWord(i) => self.deliver_word(i)?,
            Action::PlayerTurn(i) => {
                self.player_turn(i);
                let device = &self.devices[i];
                if device.sounding && device.act.and_then(|act| device.rival_retirements.give_way(act)).is_some()
                    && self.word_host(i).flatten().is_some_and(|host| host != i)
                {
                    return Err(format!("C6: device {i} is still sounding after a player turn on the next rival verdict"));
                }
            }
            Action::DeliverCommand(i) => self.deliver_command(i),
            Action::ApplyCommand(i) => self.apply_command(i),
            Action::CommandFail(i) => {
                self.devices[i].admitted.pop_front();
                self.command_lost(i);
            }
            Action::Advance(step) => {
                self.elapse(step);
                self.judge(Happened::Tick);
                // The rule's own time: the car's five seconds, the renewal every five seconds
                // while sounding in the car, a held view's ten.
                let now = self.now;
                for i in 0..self.devices.len() {
                    self.devices[i].rule.tick(now as u64);
                    self.devices[i].in_car = self.devices[i].rule.in_car();
                    self.report(i, false);
                }
            }
        }
        self.check_rival_hold_during_write()
    }

    fn check_rival_hold_during_write(&self) -> Result<(), String> {
        for (i, device) in self.devices.iter().enumerate() {
            let Some(line) = device.line.as_ref() else { continue };
            if device.sounding
                && let Some(grant) = &line.granted
                && grant.sound.act == device.act && (grant.sound.sounding || grant.sound.holding)
                && grant.hold_from.is_some_and(|from| self.now >= from + crate::link::host::OWED_HOLD_MS as Time)
                && line.newest.as_ref().and_then(|word| word.device).is_some_and(|host| host != device_id(i))
                && device.rule.due(&|_, act, _| written_claim(line, act)).is_some()
                && !self.would_stop(i)
            {
                return Err(format!("H7: device {i}'s granted report prevents a rival stop while unwritten"));
            }
        }
        Ok(())
    }

    /// Deliver everything in flight, let every buffering player sound, reopen every line
    /// that was not left on purpose, until nothing moves.
    fn settle(&mut self, hold_reports_of: Option<usize>) -> Result<(), String> {
        for _ in 0..64 {
            let mut moved = false;
            for i in 0..self.devices.len() {
                if self.devices[i].line.is_none() && !self.devices[i].left {
                    self.reconnect(i);
                    moved = true;
                }
                if !self.devices[i].commands.is_empty() {
                    self.deliver_command(i);
                    moved = true;
                }
                if !self.devices[i].admitted.is_empty() {
                    self.apply_command(i);
                    moved = true;
                }
                let device = &self.devices[i];
                if device.intends && !device.sounding && !device.stalled {
                    self.apply(Action::Sound(i))?;
                    moved = true;
                }
                if self.devices[i].line.as_ref().is_some_and(|l| (l.owed || l.granted.is_some()) && l.newest.is_some()) {
                    self.write(i);
                    moved = true;
                }
                if Some(i) != hold_reports_of && self.devices[i].line.as_ref().is_some_and(|l| !l.outbox.is_empty()) {
                    self.deliver_report(i)?;
                    moved = true;
                }
                if self.devices[i].line.as_ref().is_some_and(|l| l.wire.is_some()) {
                    self.deliver_word(i)?;
                    moved = true;
                }
                if self.devices[i].line.as_ref().is_some_and(|l| l.slot.is_some() && l.wire.is_none()) {
                    self.write_word(i);
                    moved = true;
                }
                if self.would_stop(i) {
                    self.player_turn(i);
                    moved = true;
                }
            }
            if !moved {
                return Ok(());
            }
        }
        Err("the model did not come to rest".into())
    }

    /// Bring the model to rest with healthy lines and check the properties there.
    pub(super) fn check_at_rest(&self) -> Result<(), String> {
        let mut world = self.clone();
        world.settle(None)?;
        world.now += 1_000;
        world.judge(Happened::Tick);
        world.settle(None)?;
        world.properties()?;
        // 4: nobody is kept out.
        for i in 0..world.devices.len() {
            if world.devices[i].left || world.kept.seat().is_some_and(|seat| seat.device == device_id(i)) {
                continue;
            }
            let lease = world.kept.seat().and_then(|seat| seat.lease_until).is_some_and(|until| world.now < until);
            // A start tried by a healthy device knows its age. (With no age, a start does not
            // stop a sounding host unless deliberate: trace a13.)
            let mut tried = world.clone();
            tried.ages = Ages::Known;
            tried.now += 1_000;
            tried.apply(Action::Press(i))?;
            tried.apply(Action::Sound(i))?;
            tried.write(i);
            while tried.devices[i].line.as_ref().is_some_and(|l| !l.outbox.is_empty()) {
                tried.deliver_report(i)?;
            }
            let won = tried.kept.seat().is_some_and(|seat| seat.device == device_id(i));
            if !won && !lease {
                return Err(format!("H3: a start on device {i} at rest did not take the seat {:?}", world.kept.seat()));
            }
            if !won {
                // Turned away by a fresh lease: twelve seconds without a renewal, and it takes it.
                let holder = world.kept.seat().unwrap().device.get() as usize - 1;
                let mut later = world.clone();
                later.ages = Ages::Known;
                later.apply(Action::Advance(13_000))?;
                later.settle(Some(holder))?;
                later.now += 1_000;
                later.apply(Action::Press(i))?;
                later.apply(Action::Sound(i))?;
                later.write(i);
                while later.devices[i].line.as_ref().is_some_and(|l| !l.outbox.is_empty()) {
                    later.deliver_report(i)?;
                }
                if later.kept.seat().map(|seat| seat.device) != Some(device_id(i)) {
                    return Err(format!("H3: device {i} still kept out after a lapsed lease: {:?}", later.kept.seat()));
                }
            }
        }
        Ok(())
    }

    fn properties(&self) -> Result<(), String> {
        // The model's player and the real rule agree on the activation each device holds.
        for (i, device) in self.devices.iter().enumerate() {
            if device.act != device.rule.act() {
                return Err(format!("device {i}: the player holds {:?}, the rule {:?}", device.act, device.rule.act()));
            }
        }
        // A stalled player is not sounding; when it recovers it reports and is judged.
        let intending = self.devices.iter().filter(|d| d.intends && !d.stalled).count();
        if intending > 1 {
            return Err(format!("H1: {intending} devices intend to sound"));
        }
        let sounding = self.devices.iter().filter(|d| d.sounding).count();
        // A stall that has not recovered suspends the check: of the expected activation, or of
        // the host the server names (the music is the host's once a near race went its way).
        let host_stalled = self.kept.seat().is_some_and(|seat| {
            let host = &self.devices[seat.device.get() as usize - 1];
            host.stalled && host.act == Some(seat.act)
        });
        // And of the device that won the race against the expected press, if it still holds
        // the activation that won and has stalled since.
        let winner_stalled = self.lost_to.is_some_and(|(w, act)| self.devices[w].stalled && self.devices[w].act == Some(act));
        let suspended = host_stalled || winner_stalled
            || self.expected.is_some_and(|(d, act)| self.devices[d].stalled && self.devices[d].act == act);
        // "Cleared by a pause carried out on the host" (4.14 c), and the accepted family put to
        // the lead as a rule question (S25's fourth round). The expected press lost a race to an
        // activation that the person or the player then ended outside the judge's sight (paused
        // it, replaced it with another start, or it failed as a taker), and either:
        //  - the ending came after the expected press (the person stopped the music that won); or
        //  - the race went to it at a verdict made while it still sounded at the server (its end
        //    still on its way), or because its held-up report made its start look more than three
        //    seconds later than it was (b2: "the window is as wide as the delay").
        // Or the expected press was a command that gave way to the word naming the winner (L28):
        // the word cannot say that the winner has been paused since, so nobody plays until Play
        // is pressed again. Accepted with the cure, whenever the winner ended. But not when what
        // won in the end is an earlier start of the very device that gave way: that is the fault
        // the rule's `last_claimed` is there to prevent (both silent), and nothing excuses it.
        // No verdict can see an ending that has not arrived. Finding 1 (a short delay, the host
        // already quiet at the server when the claim was judged) is not this family, and is caught.
        let winner_ended = self.lost_to.is_some_and(|(w, act)| {
            let gave_way_to_itself = self.gave_way && self.expected.is_some_and(|(d, _)| d == w);
            !gave_way_to_itself && self.devices[w].ended.iter().any(|(ended, at)| {
                *ended == act && (*at >= self.expected_at || self.lost_to_sounding || self.lost_to_late || self.gave_way)
            })
        });
        // A command still in flight has not made its activation yet; at rest none are.
        if let Some((d, act)) = self.expected
            && act.is_some()
            && !suspended
            && !winner_ended
            && sounding != 1
        {
            return Err(format!("H2: a press that can play (device {d}, activation {act:?}) and {sounding} devices sound"));
        }
        // A seat shown as away is a host whose line is gone; its ten seconds run (4.3).
        if let Some(seat) = self.kept.seat().filter(|seat| seat.away_until.is_none()) {
            let i = seat.device.get() as usize - 1;
            let device = &self.devices[i];
            if device.act != Some(seat.act) {
                return Err(format!("the host {i} does not hold the activation named: {seat:?}"));
            }
            let word = self.newest(i);
            if device.line.is_none() || !word.is_some_and(|w| w.device == Some(seat.device) && w.act == Some(seat.act)) {
                return Err(format!("the host {i}'s own word does not let it play: {word:?}"));
            }
        }
        Ok(())
    }
}

/// a7, in the model with the real device rule (`link/host.rs` has its own a7 and a8): on the
/// player's turn, a sounding device and the two words in turn.
#[test]
fn a_device_stops_on_the_first_word_that_has_seen_its_claim() {
    let mut world = World::new("AB", Ages::Known);
    world.apply(Action::Press(0)).unwrap();
    world.apply(Action::Sound(0)).unwrap();
    // (C31 round 2: device 0's line writes late, as its own action.)
    world.apply(Action::WriteReport(0)).unwrap();
    while world.devices[0].line.as_ref().is_some_and(|l| !l.outbox.is_empty()) {
        world.deliver_report(0).unwrap();
    }
    world.write_word(0);
    world.deliver_word(0).unwrap();
    world.apply(Action::Advance(4_000)).unwrap();
    world.apply(Action::Press(1)).unwrap();
    world.apply(Action::Sound(1)).unwrap();
    while world.devices[1].line.as_ref().is_some_and(|l| !l.outbox.is_empty()) {
        world.deliver_report(1).unwrap();
    }
    assert!(world.devices[0].intends, "not before the word reaches it");
    world.write_word(0);
    world.deliver_word(0).unwrap();
    assert!(world.devices[0].intends, "not before the player's turn");
    assert!(world.would_stop(0));
    world.player_turn(0);
    assert!(!world.devices[0].intends, "stopped on its turn, on the word that has seen its claim");
    assert!(world.devices[0].rule.retired(Act::new(10).unwrap()), "the writer is fenced for it");
}

/// The re-check's finding 1, in the model: A plays and pauses, both reports held up; B is
/// pressed later and buffers; A's reports arrive together, a second late; B sounds. Nothing
/// was paused after B's press, so B's press must end with a device sounding.
#[test]
fn a_delayed_pause_report_does_not_silence_a_later_press() {
    let mut world = World::new("AB", Ages::Known);
    for action in [Action::Press(0), Action::Sound(0), Action::Pause(0), Action::Press(1), Action::Advance(1_000)] {
        world.apply(action).unwrap();
    }
    while world.devices[0].line.as_ref().is_some_and(|l| !l.outbox.is_empty()) {
        world.deliver_report(0).unwrap();
    }
    world.apply(Action::Sound(1)).unwrap();
    assert_eq!(world.check_at_rest(), Ok(()));
    // Counted directly: at rest, one device sounds.
    let mut rest = world.clone();
    rest.settle(None).unwrap();
    rest.now += 1_000;
    rest.judge(Happened::Tick);
    rest.settle(None).unwrap();
    assert_eq!(rest.devices.iter().filter(|d| d.sounding).count(), 1);
}

/// L28, in the model: A, the host, sleeps while B's Play for it waits. B takes the music. A
/// wakes, carries the Play out, and reads the word behind it: A stops without a claim, and B
/// plays on.
#[test]
fn a_command_carried_out_just_before_the_news_gives_way() {
    use Action::*;
    let mut world = World::new("AB", Ages::Known);
    world.apply(Press(0)).unwrap();
    world.settle(None).unwrap();
    for action in [Pause(0), WriteReport(0), DeliverReport(0)] {
        world.apply(action).unwrap();
    }
    world.settle(None).unwrap();
    assert_eq!(world.kept.seat().map(|seat| seat.device), Some(device_id(0)));
    for action in [Follower(1), Press(1), Sound(1), DeliverReport(1), Advance(4_000), DeliverCommand(0), ApplyCommand(0)] {
        world.apply(action).unwrap();
    }
    assert!(world.devices[0].intends, "the old Play is carried out");
    for action in [WriteWord(0), DeliverWord(0), PlayerTurn(0)] {
        world.apply(action).unwrap();
    }
    assert!(!world.devices[0].intends, "it gives way before it has sounded");
    assert_eq!(world.check_at_rest(), Ok(()));
    world.settle(None).unwrap();
    assert!(world.devices[1].sounding && !world.devices[0].sounding);
    assert_eq!(world.kept.seat().map(|seat| seat.device), Some(device_id(1)));
}

/// The same, but A's player sounds before A has come to the word. While A's claim is not out it
/// gives way, whichever comes first, the line's writer or the player's turn. Once the claim is
/// out the judge has the last word, and A's later start wins. Never silence on both.
#[test]
fn a_command_that_sounds_just_before_the_news_gives_way_until_its_claim_is_out() {
    use Action::*;
    for (name, then, winner) in [
        ("the turn comes first", &[Sound(0), WriteWord(0), DeliverWord(0), PlayerTurn(0)][..], 1),
        ("the writer comes first", &[Sound(0), WriteWord(0), DeliverWord(0), WriteReport(0), DeliverReport(0), PlayerTurn(0)][..], 1),
        ("the quiet start was written", &[WriteReport(0), WriteWord(0), DeliverWord(0), Sound(0), WriteReport(0), DeliverReport(0),
            DeliverReport(0), PlayerTurn(0)][..], 1),
        ("the writer has it", &[Sound(0), GrantReport(0), WriteWord(0), DeliverWord(0), PlayerTurn(0)][..], 0),
        ("written", &[Sound(0), WriteReport(0), WriteWord(0), DeliverWord(0), PlayerTurn(0)][..], 0),
    ] {
        let mut world = World::new("AB", Ages::Known);
        world.apply(Press(0)).unwrap();
        world.settle(None).unwrap();
        for action in [Pause(0), WriteReport(0), DeliverReport(0)] {
            world.apply(action).unwrap();
        }
        world.settle(None).unwrap();
        for action in [Follower(1), Press(1), Sound(1), DeliverReport(1), Advance(4_000), DeliverCommand(0), ApplyCommand(0)].iter().chain(then) {
            world.apply(*action).unwrap_or_else(|why| panic!("{name}: {why}"));
        }
        assert_eq!(world.devices[0].sounding, winner == 0, "{name}");
        assert_eq!(world.check_at_rest(), Ok(()), "{name}");
        world.settle(None).unwrap();
        assert_eq!([world.devices[0].sounding, world.devices[1].sounding], [winner == 0, winner == 1], "{name}");
        assert_eq!(world.kept.seat().map(|seat| seat.device), Some(device_id(winner)), "{name}");
    }
}

/// O10's case (L28): B, the host, is told that A has the music while a press on B itself has
/// claimed and that claim is on its way; C's Play, sent before, is carried out at B over it.
/// If B gave way to that word, the judge would then give it the music for the claim and stop
/// A, and nobody would play.
#[test]
fn a_command_gives_way_only_to_a_word_that_saw_the_claim_before_it() {
    use Action::*;
    let mut world = World::new("ABC", Ages::Known);
    world.apply(Press(1)).unwrap();
    world.settle(None).unwrap();
    for action in [Advance(4_000), Follower(2), Press(0), Sound(0), WriteReport(0), DeliverReport(0), WriteWord(1), Advance(4_000),
        Press(1), Sound(1), DeliverCommand(1), ApplyCommand(1), DeliverWord(1)]
    {
        world.apply(action).unwrap();
    }
    assert_eq!(world.word_host(1), Some(Some(0)), "B hears that A has the music");
    assert!(!world.devices[1].line.as_ref().unwrap().outbox.is_empty(), "B's claim is on its way");
    world.apply(PlayerTurn(1)).unwrap();
    assert!(world.devices[1].intends, "B goes on until its claim is answered");
    assert_eq!(world.check_at_rest(), Ok(()));
    world.settle(None).unwrap();
    assert_eq!(world.devices.iter().filter(|device| device.sounding).count(), 1);
}

/// L28f: a follower's Play waits at the paused host, which sleeps. Read in time it is carried
/// out; read later it makes nothing, and nobody is expected to play.
#[test]
fn a_command_read_after_its_time_makes_nothing() {
    use Action::*;
    for (waited, carried_out) in [(0, true), (12_000, true), (12_001, false), (60_000, false)] {
        let mut world = World::new("AP", Ages::Known);
        world.apply(Press(0)).unwrap();
        world.settle(None).unwrap();
        world.apply(Pause(0)).unwrap();
        world.settle(None).unwrap();
        assert_eq!(world.expected, None);
        world.apply(Follower(1)).unwrap();
        assert_eq!(world.expected, Some((0, None)), "the phone's Play is sent to the PC");
        world.apply(Advance(waited)).unwrap();
        world.apply(DeliverCommand(0)).unwrap();
        assert_eq!(world.devices[0].admitted.len(), usize::from(carried_out), "read after {waited} ms");
        assert_eq!(world.expected.is_some(), carried_out);
        world.settle(None).unwrap();
        assert_eq!(world.devices[0].sounding, carried_out, "read after {waited} ms");
        assert_eq!(world.check_at_rest(), Ok(()));
    }
}

/// A move is waited for longer: thirty seconds. Its giver plays on either way.
#[test]
fn a_move_read_after_its_time_moves_nothing() {
    use Action::*;
    for (waited, carried_out) in [(12_001, true), (30_000, true), (30_001, false)] {
        let mut world = World::new("AP", Ages::Known);
        world.apply(Press(0)).unwrap();
        world.settle(None).unwrap();
        world.apply(Pick(0, 1)).unwrap();
        assert_eq!(world.devices[1].commands.len(), 1, "the PC gives its music to the phone");
        world.apply(Advance(waited)).unwrap();
        world.apply(DeliverCommand(1)).unwrap();
        assert_eq!(world.devices[1].admitted.len(), usize::from(carried_out), "read after {waited} ms");
        world.settle(None).unwrap();
        assert_eq!([world.devices[0].sounding, world.devices[1].sounding], [!carried_out, carried_out], "read after {waited} ms");
        assert_eq!(world.check_at_rest(), Ok(()));
    }
}

/// Replay a sequence, skipping actions that are not enabled; the first failure, if any.
fn replay(devices: &str, ages: Ages, actions: &[Action]) -> Result<(), String> {
    let mut world = World::new(devices, ages);
    world.reduced = REDUCED.with(|r| r.get());
    world.check_at_rest()?;
    for action in actions {
        if world.enabled().contains(action) {
            world.apply(*action)?;
            world.check_at_rest()?;
        }
    }
    Ok(())
}

/// Shorten a failing sequence while it still fails.
fn shorten(devices: &str, ages: Ages, mut actions: Vec<Action>) -> (Vec<Action>, String) {
    let mut why = replay(devices, ages, &actions).unwrap_err();
    let mut i = 0;
    while i < actions.len() {
        let mut shorter = actions.clone();
        shorter.remove(i);
        match replay(devices, ages, &shorter) {
            Err(reason) => {
                actions = shorter;
                why = reason;
            }
            Ok(()) => i += 1,
        }
    }
    (actions, why)
}

fn fail(devices: &str, ages: Ages, actions: Vec<Action>) -> ! {
    let (actions, why) = shorten(devices, ages, actions);
    panic!("{why}\n  devices {devices}, ages {ages:?}\n  the shortest failing sequence found ({} actions):\n    {}",
        actions.len(), actions.iter().map(|a| format!("{a:?}")).collect::<Vec<_>>().join("\n    "));
}

thread_local! {
    /// The reduced action set for this thread's searches.
    static REDUCED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The limits every search carries inside itself (the lead's rule after the third round): a
/// depth, a number of states and a deadline, each from an environment variable with a
/// default. A search that reaches its state count or deadline stops and says how far it got.
#[derive(Clone, Copy)]
pub(super) struct Limits {
    pub depth: usize,
    pub states: usize,
    pub seconds: u64,
}

impl Limits {
    fn from_env(depth: usize, states: usize, seconds: u64) -> Self {
        let read = |name: &str, default: u64| std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(default);
        Limits {
            depth: read("NEXUS_MODEL_DEPTH", depth as u64) as usize,
            states: read("NEXUS_MODEL_STATES", states as u64) as usize,
            seconds: read("NEXUS_MODEL_SECONDS", seconds),
        }
    }
}

/// How an exhaustive search ended.
#[derive(Debug)]
#[allow(dead_code)] // read through Debug, in what the searches print
pub(super) struct Searched {
    pub states: usize,
    pub complete: bool,
    pub elapsed: std::time::Duration,
}

/// Every sequence of actions up to the depth. A state is cut off only if it has already been
/// explored with at least as much depth left (so a shorter path to a state seen first by a
/// longer one is still explored to its full depth).
pub(super) fn exhaustive(devices: &str, ages: Ages, limits: Limits) -> Searched {
    let mut world = World::new(devices, ages);
    world.reduced = REDUCED.with(|r| r.get());
    if let Err(why) = world.check_at_rest() {
        panic!("at the start: {why}");
    }
    let started = std::time::Instant::now();
    let deadline = started + std::time::Duration::from_secs(limits.seconds);
    let mut seen: HashMap<u64, usize> = HashMap::new();
    let mut path = Vec::new();
    let mut complete = true;
    #[allow(clippy::too_many_arguments)]
    fn walk(world: &World, depth: usize, seen: &mut HashMap<u64, usize>, path: &mut Vec<Action>, devices: &str, ages: Ages,
        limits: Limits, deadline: std::time::Instant, complete: &mut bool)
    {
        if depth == 0 || !*complete {
            return;
        }
        let key = world.key();
        if seen.get(&key).is_some_and(|explored| *explored >= depth) {
            return;
        }
        seen.insert(key, depth);
        if seen.len() >= limits.states || (seen.len() % 4_096 == 0 && std::time::Instant::now() >= deadline) {
            *complete = false;
            return;
        }
        for action in world.enabled() {
            let mut next = world.clone();
            path.push(action);
            if next.apply(action).and_then(|()| next.check_at_rest()).is_err() {
                fail(devices, ages, path.clone());
            }
            walk(&next, depth - 1, seen, path, devices, ages, limits, deadline, complete);
            path.pop();
        }
    }
    walk(&world, limits.depth, &mut seen, &mut path, devices, ages, limits, deadline, &mut complete);
    Searched { states: seen.len(), complete, elapsed: started.elapsed() }
}

/// A small fixed generator, so a seed always gives the same run.
struct Seeded(u64);

impl Seeded {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
}

pub(super) fn random(devices: &str, ages: Ages, seeds: std::ops::Range<u64>, steps: usize) {
    for seed in seeds {
        let mut chance = Seeded(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let mut world = World::new(devices, ages);
        let mut path = Vec::new();
        for _ in 0..steps {
            let actions = world.enabled();
            // Deliveries are drawn more often than the rest, so that things get somewhere.
            let action = if chance.below(3) == 0 {
                actions[chance.below(actions.len())]
            } else {
                let deliveries: Vec<Action> = actions.iter().copied()
                    .filter(|a| matches!(a, Action::DeliverReport(_) | Action::WriteReport(_) | Action::GrantReport(_) | Action::DeliverWord(_) | Action::DeliverCommand(_) | Action::Sound(_)))
                    .collect();
                if deliveries.is_empty() { actions[chance.below(actions.len())] } else { deliveries[chance.below(deliveries.len())] }
            };
            path.push(action);
            if world.apply(action).and_then(|()| world.check_at_rest()).is_err() {
                eprintln!("seed {seed} failed");
                fail(devices, ages, path);
            }
        }
    }
}

#[test]
fn two_devices_every_order_to_depth() {
    for ages in [Ages::Known, Ages::Unknown, Ages::Mixed] {
        let searched = exhaustive("AP", ages, Limits { depth: DEPTH, states: usize::MAX, seconds: 600 });
        assert!(searched.complete);
        eprintln!("two devices (a PC and a phone), ages {ages:?}: every sequence to depth {DEPTH}, {searched:?}");
    }
}

/// The depth of the exhaustive search for two devices in the ordinary test run (a debug
/// build); the ignored searches below go further in a release build.
const DEPTH: usize = 5;

#[test]
fn two_devices_at_random_beyond_the_depth() {
    random("AP", Ages::Known, 0..300, 60);
    random("AB", Ages::Unknown, 300..400, 60);
    random("PQ", Ages::Mixed, 400..600, 60);
}

#[test]
fn three_devices_at_random() {
    random("ABP", Ages::Known, 1_000..1_400, 60);
    random("ABP", Ages::Unknown, 2_000..2_100, 60);
    random("APQ", Ages::Mixed, 3_000..3_300, 60);
    random("APQ", Ages::Known, 4_000..4_200, 60);
}

fn runs(default: u64) -> u64 {
    std::env::var("NEXUS_MODEL_RUNS").ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

/// The long seeded search, by hand in a release build: `cargo test --release -p nexus-core --
/// --ignored three_devices_at_random_long`. `NEXUS_MODEL_RUNS` is the runs for each of the
/// four configurations (default 30,000: 120,000 runs of sixty steps in all).
#[test]
#[ignore]
fn three_devices_at_random_long() {
    let n = runs(30_000);
    random("ABP", Ages::Known, 10_000..10_000 + n, 60);
    random("ABP", Ages::Unknown, 200_000..200_000 + n, 60);
    random("APQ", Ages::Mixed, 400_000..400_000 + n, 60);
    random("APQ", Ages::Known, 600_000..600_000 + n, 60);
}

/// The deeper exhaustive search, by hand in a release build, with its limits inside it:
/// `NEXUS_MODEL_DEPTH` (default 8), `NEXUS_MODEL_STATES` (default 40 million) and
/// `NEXUS_MODEL_SECONDS` (default 1,200 for each age setting). `NEXUS_MODEL_REDUCED=1` drops the
/// car and the list pick.
#[test]
#[ignore]
fn two_devices_every_order_deeper() {
    let limits = Limits::from_env(8, 40_000_000, 1_200);
    let reduced = std::env::var("NEXUS_MODEL_REDUCED").is_ok_and(|v| v == "1");
    REDUCED.with(|r| r.set(reduced));
    let devices = if reduced { "AB" } else { "AP" };
    for ages in [Ages::Known, Ages::Unknown, Ages::Mixed] {
        let searched = exhaustive(devices, ages, limits);
        eprintln!("two devices ({devices}, reduced {reduced}), ages {ages:?}, depth {}: {searched:?}", limits.depth);
    }
}




/// M3: a claim written after a word arrived and before the player's turn. The turn reads the
/// line's record as it stands then (`line_claim_for_stop`), so the stop waits for the
/// answer to the later claim (the lead's ruling 1). Handed up only with words, the record
/// failed here: nothing sounded (H2).
#[test]
fn a_claim_written_between_a_word_and_the_turn_puts_the_stop_off() {
    let mut world = World::new("AP", Ages::Known);
    let step = |world: &mut World, action: Action| {
        assert!(world.enabled().contains(&action), "{action:?} is not enabled");
        world.apply(action).unwrap();
    };
    for action in [Action::Press(1), Action::Sound(1), Action::DeliverReport(1), Action::DeliverReport(1)] {
        if world.enabled().contains(&action) {
            step(&mut world, action);
        }
    }
    while world.devices[1].line.as_ref().is_some_and(|l| l.slot.is_some() || l.wire.is_some()) {
        world.write_word(1);
        world.deliver_word(1).unwrap();
    }
    assert_eq!(world.kept.seat().map(|s| s.device), Some(device_id(1)));
    for action in [Action::Advance(4_000), Action::Press(0), Action::Sound(0), Action::WriteReport(0)] {
        step(&mut world, action);
    }
    while world.devices[0].line.as_ref().is_some_and(|l| !l.outbox.is_empty()) {
        world.deliver_report(0).unwrap();
    }
    assert_eq!(world.kept.seat().map(|s| s.device), Some(device_id(0)), "the later start won");
    world.write_word(1);
    world.deliver_word(1).unwrap();
    assert!(world.would_stop(1), "the word has seen the phone's claim");
    // The car connects before the player's turn: a report claiming the same activation is written.
    step(&mut world, Action::CarOn(1));
    assert_eq!(world.devices[1].line.as_ref().unwrap().outbox.len(), 1);
    let stops = world.would_stop(1);
    eprintln!("after the car report, the turn would stop the phone: {stops}");
    if stops {
        step(&mut world, Action::PlayerTurn(1));
    }
    let result = world.check_at_rest();
    eprintln!("at rest: {result:?}");
    assert_eq!(result, Ok(()));
}

/// S29, H2: a phone recovers after its quiet car-release report. Its line can hear
/// Nobody while the recovered claim is still waiting to be written.
#[test]
fn a_recovered_start_keeps_sounding_while_its_claim_is_unwritten() {
    use Action::*;
    let mut world = World::new("PA", Ages::Known);
    world.apply(CarOn(0)).unwrap();
    world.apply(Press(0)).unwrap();
    world.settle(None).unwrap();

    for action in [Stall(0), CarOff(0), Advance(5_000), WriteReport(0), DeliverReport(0),
        WriteWord(0), DeliverWord(0), Recover(0), Advance(13_000)]
    {
        world.apply(action).unwrap();
    }
    assert_eq!(world.word_host(0), Some(None));
    let line = world.devices[0].line.as_ref().unwrap();
    assert!(line.owed && line.outbox.is_empty(), "the recovered claim is unwritten");
    assert!(world.devices[0].sounding);
    world.apply(PlayerTurn(0)).unwrap();
    assert!(world.devices[0].sounding, "Nobody cannot stop the recovered start while it owes a claim");
    world.check_at_rest().unwrap();
}

// An older Nobody word can still be in flight while the judge seats the incumbent's new
// quiet activation. The new start has to survive that word until its own claim is written.
#[test]
fn a_quiet_replacement_survives_an_older_nobody_word_with_its_claim_owed() {
    use Action::*;
    let mut world = World::new("PA", Ages::Known);
    world.apply(CarOn(0)).unwrap();
    world.apply(Press(0)).unwrap();
    world.settle(None).unwrap();
    let old = world.kept.seat().unwrap();
    assert_eq!(old.device, device_id(0));
    assert!(old.sounding);
    let line = world.devices[0].line.as_ref().unwrap();
    let old_claim = latest_claim(&world.devices[0], world.now, client_line(line.id), old.act,
        ClaimHold::Bounded).unwrap();

    // The car release creates a Nobody word that covers the old claim. The word stays
    // in flight while the old activation recovers and becomes the incumbent again.
    for action in [Stall(0), CarOff(0), Advance(5_000), WriteReport(0), DeliverReport(0),
        WriteWord(0), Recover(0), WriteReport(0), DeliverReport(0), WriteWord(1), DeliverWord(1)]
    {
        world.apply(action).unwrap();
    }
    let incumbent = world.kept.seat().unwrap();
    assert_eq!((incumbent.device, incumbent.act), (old.device, old.act));
    assert!(incumbent.sounding);
    assert_eq!(world.newest(1).unwrap().act, Some(old.act));

    for action in [Press(0), Advance(1), WriteReport(0), DeliverReport(0), WriteWord(1),
        DeliverWord(1)]
    {
        world.apply(action).unwrap();
    }
    let replacement = world.kept.seat().unwrap();
    assert_eq!(replacement.device, old.device);
    assert_ne!(replacement.act, old.act);
    assert!(!replacement.sounding);
    assert_eq!(world.newest(1).unwrap().act, Some(replacement.act));

    for action in [DeliverWord(0), Sound(0), Advance(2_100)] {
        world.apply(action).unwrap();
    }
    assert_eq!(world.word_host(0), Some(None));
    assert!(world.newest(0).unwrap().seen >= old_claim);
    let line = world.devices[0].line.as_ref().unwrap();
    assert!(line.owed && line.outbox.is_empty());
    assert_eq!(world.devices[0].policy.held_claim(), Some(replacement.act));
    world.apply(PlayerTurn(0)).unwrap();
    assert!(world.devices[0].sounding);
    world.check_at_rest().unwrap();
    world.settle(None).unwrap();
    let seated = world.kept.seat().unwrap();
    assert_eq!((seated.device, seated.act), (replacement.device, replacement.act));
    assert!(seated.sounding);
}

/// Exercise the phone whose writer can coalesce reports before they reach the open line.
#[test]
fn car_release_with_coalesced_reports_at_random() {
    random("PA", Ages::Known, 0..10_000, 60);
}

/// S31: an issued sound frame has yet to enter the wire when the rival hold ends.
#[test]
fn a_grant_does_not_cover_a_recovered_claim_on_the_model_s_line() {
    use Action::*;
    let mut world = World::new("AP", Ages::Known);
    world.settle(None).unwrap();
    for action in [Press(0), Sound(0), WriteReport(0), DeliverReport(0), Stall(0), WriteReport(0),
        DeliverReport(0), Advance(4_000), Press(1), Sound(1), DeliverReport(1), WriteWord(0),
        DeliverWord(0), Recover(0), Advance(1_800), GrantReport(0)]
    {
        world.apply(action).unwrap();
    }
    assert_eq!(world.word_host(0), Some(Some(1)));
    assert!(world.devices[0].line.as_ref().unwrap().granted.is_some());
    world.apply(Advance(200)).unwrap();
    assert!(world.would_stop(0));
    world.apply(PlayerTurn(0)).unwrap();
    assert!(!world.devices[0].sounding);
    assert!(world.devices[1].sounding);
}

fn open_recovery_line(world: &mut World) {
    use Action::*;
    for action in [Reconnect(0), WriteWord(0), DeliverWord(0), PlayerTurn(0)] {
        world.apply(action).unwrap();
    }
    assert_eq!(world.word_host(0), Some(Some(1)));
    let line = world.devices[0].line.as_ref().unwrap();
    assert_eq!(line.seq, 0);
    assert_eq!(line.first_recovery_due, Some(world.now + REPORT_WATCHDOG_MS as Time));
}

fn recover_after_nobody() -> (World, Time) {
    use Action::*;
    let mut world = World::new("PA", Ages::Known);
    world.settle(None).unwrap();
    for action in [CarOn(0), Press(0), Sound(0), WriteReport(0), DeliverReport(0), Stall(0),
        WriteReport(0), DeliverReport(0), CarOff(0), Advance(5_000), WriteReport(0),
        DeliverReport(0), WriteWord(0), DeliverWord(0), Press(1), Sound(1), DeliverReport(1),
        Recover(0)]
    {
        world.apply(action).unwrap();
    }
    assert_eq!(world.word_host(0), Some(None));
    assert_eq!(world.kept.seat().unwrap().device, device_id(1));
    let began = world.now;
    // The real watchdog on the old line is covered by the live-device and client tests.
    for action in [
        Advance(REPORT_WATCHDOG_MS as Time), Close(0, Cause::Transport),
        Advance(crate::nexus::line::REOPEN_FIRST_MS as Time)
    ] {
        world.apply(action).unwrap();
    }
    open_recovery_line(&mut world);
    (world, began)
}

#[test]
fn first_reopen_overlap_search_in_the_judge_model() {
    use Action::*;
    let (fresh, began) = recover_after_nobody();
    let mut longest = 0;
    let mut count = 0;
    for (grant, written, seen) in successful_writes() {
        let mut world = fresh.clone();
        for action in [Advance(grant as Time), GrantReport(0), Advance((written - grant) as Time),
            PlayerTurn(0), WriteReport(0), Advance((seen - written) as Time), PlayerTurn(0)]
        {
            world.apply(action).unwrap();
        }
        assert!(world.devices.iter().all(|device| device.sounding));
        for action in [DeliverReport(0), WriteWord(0), DeliverWord(0), PlayerTurn(0)] {
            world.apply(action).unwrap();
        }
        assert!(!world.devices[0].sounding && world.devices[1].sounding);
        let elapsed = (world.now - began) as u64;
        assert!(elapsed <= FIRST_REOPEN_OVERLAP_MS - PLAYER_STOP_MS);
        longest = longest.max(elapsed);
        count += 1;
    }
    assert_eq!(longest, FIRST_REOPEN_OVERLAP_MS - PLAYER_STOP_MS - 1);
    assert!(longest > OLD_OVERLAP_MS);
    eprintln!("S32 model recovery timing: {count} schedules, longest {longest} ms with a synchronous stop");
}

#[test]
fn two_retired_uncovered_rival_lines_end_a_recovery_on_the_next_verdict() {
    use Action::*;
    let (mut world, began) = recover_after_nobody();
    for retry in 0..2 {
        for action in [Advance(REVIEW_GRANT_MS as Time), GrantReport(0), Advance(REPORT_WRITE_MS as Time)] {
            world.apply(action).unwrap();
        }
        assert!(world.devices[0].line.is_none());
        assert!(world.devices.iter().all(|device| device.sounding));
        assert_eq!(world.kept.seat().unwrap().device, device_id(1));

        let delay = (crate::nexus::line::REOPEN_FIRST_MS << retry).min(crate::nexus::line::REOPEN_MAX_MS);
        world.apply(Advance(delay as Time)).unwrap();
        open_recovery_line(&mut world);
        assert_eq!(world.devices[0].sounding, retry == 0);
    }
    assert!(world.devices[1].sounding);
    assert_eq!(world.now - began, 16_600);
    assert!((world.now - began) as u64 <= TWO_RETIRED_OVERLAP_MS - PLAYER_STOP_MS);
}

#[test]
fn c6_a_newer_start_loses_after_two_reports_miss_judging_by_the_watchdog() {
    use Action::*;
    let mut world = World::new("PA", Ages::Known);
    world.settle(None).unwrap();
    for action in [Press(1), Sound(1), DeliverReport(1), Press(0), Sound(0),
        Close(0, Cause::Transport), Advance(crate::nexus::line::REOPEN_FIRST_MS as Time)]
    {
        world.apply(action).unwrap();
    }
    // B was seated before A's local press. Before A's report is judged, B's
    // first word on each fresh socket is accurate, but it has seen no claim from A.
    open_recovery_line(&mut world);
    let b = device_id(1);
    for _ in 0..2 {
        world.apply(WriteReport(0)).unwrap();
        assert_eq!(world.kept.seat().unwrap().device, b);
        let mut timely = world.clone();
        for action in [Advance(REPORT_WATCHDOG_MS as Time - 1), DeliverReport(0), WriteWord(0),
            DeliverWord(0), PlayerTurn(0)]
        {
            timely.apply(action).unwrap();
        }
        assert_eq!(timely.kept.seat().unwrap().device, device_id(0));
        assert!(timely.devices[0].sounding);
        world.apply(Advance(REPORT_WATCHDOG_MS as Time)).unwrap();
        world.apply(DeliverReport(0)).unwrap();
        assert!(world.devices[0].line.is_none());
        assert!(world.devices[0].sounding);
        world.apply(Advance(crate::nexus::line::REOPEN_FIRST_MS as Time)).unwrap();
        open_recovery_line(&mut world);
    }
    assert!(!world.devices[0].sounding && world.devices[1].sounding);
    assert_eq!(world.kept.seat().unwrap().device, b);
}
