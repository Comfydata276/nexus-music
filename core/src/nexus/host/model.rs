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
use crate::nexus::account::{DeviceId, SessionId};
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
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Line {
    id: LineId,
    first_word: bool,
    seq: u64,
    /// The latest report on this line that claimed the device's current activation (as
    /// sounding or as holding). See [`stops`]: the design says the first such report.
    claim: Option<u64>,
    /// Reports written and not yet delivered; each age was worked out at its write.
    outbox: VecDeque<Sound>,
    /// The server's one slot for the line, and the one word being written.
    slot: Option<Word>,
    wire: Option<Word>,
    newest: Option<Word>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Device {
    phone: bool,
    in_car: bool,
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
    commands: VecDeque<Command>,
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
    ages: Ages,
    /// The reduced action set: no car, no pick from the list.
    reduced: bool,
}

fn device_id(i: usize) -> DeviceId {
    DeviceId::new(i as u64 + 1).unwrap()
}

fn session(i: usize) -> SessionId {
    SessionId::new(i as u64 + 100).unwrap()
}

impl World {
    pub(super) fn new(devices: &str, ages: Ages) -> Self {
        let mut world = World {
            kept: Kept::new(),
            now: 0,
            devices: devices.chars().map(|kind| Device {
                phone: kind == 'P' || kind == 'Q',
                in_car: false,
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
            ages,
            reduced: false,
        };
        for i in 0..world.devices.len() {
            world.reconnect(i);
            world.write_word(i);
            world.deliver_word(i).unwrap();
        }
        world
    }

    /// The state, as a hash of everything in it (the path that reached it left out).
    fn key(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        format!("{:?}|{}|{:?}|{:?}|{}|{:?}|{}|{}", self.kept, self.now, self.devices, self.expected, self.expected_at, self.lost_to,
            self.lost_to_sounding, self.lost_to_late).hash(&mut hasher);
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

    /// The device writes a report of how it stands, if its line has had its first word.
    fn report(&mut self, i: usize, leaving: bool) {
        let now = self.now;
        let unknown = self.ages == Ages::Unknown || (self.ages == Ages::Mixed && i % 2 == 1);
        let device = &mut self.devices[i];
        let Some(line) = device.line.as_mut() else { return };
        if !line.first_word {
            return;
        }
        line.seq += 1;
        let claims = device.act.is_some() && (device.sounding || device.holding);
        if claims {
            line.claim = Some(line.seq);
        }
        line.outbox.push_back(Sound {
            seq: line.seq,
            act: device.act,
            sounding: device.sounding,
            age_ms: device.act.filter(|_| !unknown).map(|_| (now - device.started_at) as u64),
            car: device.in_car,
            deliberate: device.act.is_some() && device.deliberate,
            holding: device.act.is_some() && device.holding,
            leaving,
        });
    }

    /// The person made a press that can play, on device `i`.
    fn expect(&mut self, i: usize, act: Option<Act>) {
        self.expected = Some((i, act));
        self.expected_at = self.now;
        self.lost_to = None;
        self.lost_to_sounding = false;
        self.lost_to_late = false;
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
        if let Some(line) = device.line.as_mut() {
            line.claim = None;
        }
        let act = device.act.expect("a new activation");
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
        self.next_line += 1;
        let id = LineId(self.next_line);
        self.devices[i].left = false;
        self.devices[i].line = Some(Line { id, first_word: false, seq: 0, claim: None, outbox: VecDeque::new(), slot: None, wire: None, newest: None });
        self.judge(Happened::Opened { line: id, device: device_id(i), session: session(i) });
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
        let first = !line.first_word;
        line.first_word = true;
        line.newest = Some(word);
        if first {
            // After the first word on a socket, the device says how it stands (4.2).
            self.report(i, false);
        }
        Ok(())
    }

    /// Whether the player's turn would stop the device's activation now.
    fn would_stop(&self, i: usize) -> bool {
        let device = &self.devices[i];
        device.line.as_ref().is_some_and(|line| line.newest.as_ref().is_some_and(|word| stops(device.act, line.claim, word, device_id(i))))
    }

    /// 4.4, on the player's turn: checked against the current line, the activation playing
    /// now, the newest word and the latest claim.
    fn player_turn(&mut self, i: usize) {
        if !self.would_stop(i) {
            return;
        }
        // A stalled player stopped here: its activation ended by the player, not by a person.
        if self.devices[i].stalled
            && let Some(act) = self.devices[i].act
        {
            let now = self.now;
            self.devices[i].ended.push((act, now));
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
        if let Some(line) = device.line.as_mut() {
            line.claim = None;
        }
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
        let told = self.judge(Happened::Reported { line: id, sound: sound.clone() });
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

    /// 4.5: a command is carried out only if the device's own newest word allows it.
    fn allowed(&self, i: usize, command: Command) -> bool {
        let host = self.word_host(i);
        match command {
            Command::Play => host == Some(Some(i)),
            Command::Start => host == Some(None),
            Command::Adopt { from, .. } => host == Some(Some(from)),
        }
    }

    /// The command to this device was refused or failed: the press it carried made nothing.
    fn command_lost(&mut self, i: usize) {
        if self.expected == Some((i, None)) {
            self.expected = None;
        }
    }

    /// Admission, on the newest word.
    fn deliver_command(&mut self, i: usize) {
        let Some(command) = self.devices[i].commands.pop_front() else { return };
        if self.allowed(i, command) {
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
        let before = (self.expected, self.expected_at, self.lost_to, self.lost_to_sounding, self.lost_to_late);
        match command {
            Command::Play => self.activate(i, false, false),
            Command::Start => self.activate(i, true, false),
            Command::Adopt { paused, .. } => self.activate(i, true, paused),
        }
        if !pending && !matches!(command, Command::Adopt { paused: true, .. }) {
            // A later press of the person's stands; if it was on this device, the music it
            // expects is now this activation, which replaced it there.
            let (expected, at, lost_to, sounding, late) = before;
            self.expected = expected.map(|(d, act)| if d == i { (d, self.devices[i].act) } else { (d, act) });
            (self.expected_at, self.lost_to, self.lost_to_sounding, self.lost_to_late) = (at, lost_to, sounding, late);
        }
    }

    pub(super) fn enabled(&self) -> Vec<Action> {
        let mut actions = Vec::new();
        let count = self.devices.len();
        for (i, device) in self.devices.iter().enumerate() {
            let line = device.line.as_ref();
            let other_host = self.word_host(i).flatten().filter(|h| *h != i);
            actions.push(Action::Press(i));
            if device.intends && !device.sounding && !device.stalled {
                actions.push(Action::Sound(i));
            }
            if other_host.is_some() {
                actions.push(Action::Follower(i));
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
            self.now += 100;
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
                self.report(i, false);
            }
            Action::Follower(i) => {
                if let Some(Some(host)) = self.word_host(i) {
                    self.devices[host].commands.push_back(Command::Play);
                    self.expect(host, None);
                }
            }
            Action::Pick(i, j) => match self.word_host(i) {
                Some(None) => {
                    self.devices[j].commands.push_back(Command::Start);
                    self.expect(j, None);
                }
                Some(Some(host)) if host == i && self.devices[i].act.is_some() => {
                    let paused = !self.devices[i].intends;
                    self.devices[j].commands.push_back(Command::Adopt { from: i, paused });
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
                self.report(i, false);
            }
            Action::Stall(i) => {
                // A stall suspends the expectation until it recovers (checked at rest).
                self.devices[i].sounding = false;
                self.devices[i].stalled = true;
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
                if let Some(line) = device.line.as_mut() {
                    line.claim = None;
                }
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
                self.report(i, false);
            }
            Action::CarOn(i) => {
                self.devices[i].in_car = true;
                self.report(i, false);
            }
            Action::CarOff(i) => {
                self.devices[i].in_car = false;
                self.report(i, false);
            }
            Action::Close(i, cause) => {
                if let Some(line) = self.devices[i].line.take() {
                    self.judge(Happened::Closed { line: line.id, cause, heard_at: self.now });
                }
            }
            Action::Reconnect(i) => self.reconnect(i),
            Action::Leave(i) => {
                self.report(i, true);
                // The leaving report reaches the server before the line closes.
                while self.devices[i].line.as_ref().is_some_and(|l| !l.outbox.is_empty()) {
                    self.deliver_report(i)?;
                }
                if let Some(line) = self.devices[i].line.take() {
                    self.judge(Happened::Closed { line: line.id, cause: Cause::DeviceClosed, heard_at: self.now });
                }
                self.devices[i].left = true;
            }
            Action::Restart => {
                self.kept = Kept::new();
                for device in &mut self.devices {
                    device.line = None;
                }
            }
            Action::DeliverReport(i) => self.deliver_report(i)?,
            Action::WriteWord(i) => self.write_word(i),
            Action::DeliverWord(i) => self.deliver_word(i)?,
            Action::PlayerTurn(i) => self.player_turn(i),
            Action::DeliverCommand(i) => self.deliver_command(i),
            Action::ApplyCommand(i) => self.apply_command(i),
            Action::CommandFail(i) => {
                self.devices[i].admitted.pop_front();
                self.command_lost(i);
            }
            Action::Advance(step) => {
                self.now += step;
                self.judge(Happened::Tick);
                // A phone sounding in the car renews its lease every five seconds.
                if step >= 5_000 {
                    for i in 0..self.devices.len() {
                        if self.devices[i].in_car && self.devices[i].sounding {
                            self.report(i, false);
                        }
                    }
                }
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
        // No verdict can see an ending that has not arrived. Finding 1 (a short delay, the host
        // already quiet at the server when the claim was judged) is not this family, and is caught.
        let winner_ended = self.lost_to.is_some_and(|(w, act)| {
            self.devices[w].ended.iter().any(|(ended, at)| {
                *ended == act && (*at >= self.expected_at || self.lost_to_sounding || self.lost_to_late)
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

/// The device rule of 4.4, as the model applies it (the real one is core's `link`, slice
/// C22): a device stops activation Z when its newest word does not name it the host under Z
/// and has seen the **latest** report in which the device claimed Z on this line (as sounding
/// or holding).
///
/// The design's 4.4 says the **first** such report. The model found that rule failing H2:
/// a phone's ordinary report ties with an older start and is answered "stop"; its car report
/// of the same activation, already written, then takes the seat (line 6) and stops the other
/// device; the phone has stopped on the first answer, so neither plays, and the server names
/// a host that does not hold its activation. With the latest claim the phone waits for the
/// answer to its car report. (The lead's sketch of the fifth round said "latest"; put to the
/// lead by S25.) A renewal cannot put a stop off for long: each is answered at once.
fn stops(act: Option<Act>, claim: Option<u64>, word: &Word, me: DeviceId) -> bool {
    match (act, claim) {
        (Some(act), Some(claim)) => word.seen >= claim && !(word.device == Some(me) && word.act == Some(act)),
        _ => false,
    }
}

/// a7, against the model's device rule.
#[test]
fn a_device_stops_on_the_first_word_that_has_seen_its_claim() {
    let me = device_id(0);
    let other = Word { n: 5, device: Some(device_id(1)), act: Act::new(77), away: false, car: false, seen: 6 };
    assert!(!stops(Act::new(11), Some(7), &other, me), "the word has not seen the claim");
    assert!(stops(Act::new(11), Some(7), &Word { seen: 7, ..other.clone() }, me));
    let mine = Word { device: Some(me), act: Act::new(11), seen: 9, ..other };
    assert!(!stops(Act::new(11), Some(7), &mine, me), "a word naming it under its activation");
    // In the model, on the player's turn: a sounding device and the two words in turn.
    let mut world = World::new("AB", Ages::Known);
    world.apply(Action::Press(0)).unwrap();
    world.apply(Action::Sound(0)).unwrap();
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
    world.player_turn(0);
    assert!(!world.devices[0].intends, "stopped on its turn, on the word that has seen its claim");
}

/// a8, against the model's device rule.
#[test]
fn a_stop_never_touches_a_newer_local_activation() {
    let me = device_id(0);
    let word = Word { n: 5, device: Some(device_id(1)), act: Act::new(77), away: false, car: false, seen: 9 };
    // The first activation, claimed in report 8, is over.
    assert!(stops(Act::new(11), Some(8), &word, me));
    // The new one, claimed in report 10, plays on.
    assert!(!stops(Act::new(21), Some(10), &word, me));
    // A new one not yet claimed on the line plays on too.
    assert!(!stops(Act::new(21), None, &word, me));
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
                    .filter(|a| matches!(a, Action::DeliverReport(_) | Action::DeliverWord(_) | Action::DeliverCommand(_) | Action::Sound(_)))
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



