//! The model test of design D2, 4.14 (c), built first.
//!
//! The real judge, driven with a model clock, and a model of two or three devices: each with
//! a player, perhaps a car, and a line with reports in flight, one word slot, and the device
//! rules of 4.4 and 4.5. Any action may be taken at any step. From every state the search
//! reaches, the model is brought to rest with healthy lines (every line open, everything in
//! flight delivered, a second passed) and the properties of 4.14 (c) are checked there:
//!
//! 1. at most one device intends to sound (H1);
//! 2. after any press that can play, exactly one device sounds (H2);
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

use std::collections::{HashSet, VecDeque};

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
    CarOn(usize),
    CarOff(usize),
    Close(usize, Cause),
    Reconnect(usize),
    Leave(usize),
    Restart,
    DeliverReport(usize),
    DeliverWord(usize),
    DeliverCommand(usize),
    Advance(Time),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Line {
    id: LineId,
    first_word: bool,
    seq: u64,
    /// The report that first claimed the device's current activation on this line.
    claim: Option<u64>,
    /// Reports written and not yet delivered; each age was worked out at its write.
    outbox: VecDeque<Sound>,
    slot: Option<Word>,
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
    next: u64,
    commands: VecDeque<Command>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Ages {
    Known,
    Unknown,
}

#[derive(Debug, Clone)]
pub(super) struct World {
    kept: Kept,
    now: Time,
    devices: Vec<Device>,
    next_line: u64,
    /// Music is expected: set by a start that can play, cleared by a pause of the music.
    expected: bool,
    ages: Ages,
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
                phone: kind == 'P',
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
                next: 1,
                commands: VecDeque::new(),
            }).collect(),
            next_line: 0,
            expected: false,
            ages,
        };
        for i in 0..world.devices.len() {
            world.reconnect(i);
            world.deliver_word(i).unwrap();
        }
        world
    }

    fn key(&self) -> String {
        format!("{:?}|{}|{:?}|{}", self.kept, self.now, self.devices, self.expected)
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
        let unknown = self.ages == Ages::Unknown;
        let device = &mut self.devices[i];
        let Some(line) = device.line.as_mut() else { return };
        if !line.first_word {
            return;
        }
        line.seq += 1;
        let claims = device.act.is_some() && (device.sounding || device.holding);
        if claims && line.claim.is_none() {
            line.claim = Some(line.seq);
        }
        line.outbox.push_back(Sound {
            seq: line.seq,
            act: device.act,
            sounding: device.sounding,
            age_ms: device.act.filter(|_| !unknown).map(|_| (now - device.started_at) as u64),
            car: device.in_car,
            deliberate: device.act.is_some() && device.deliberate,
            leaving,
        });
    }

    /// A new activation on the device: a person's act, or a command it carries out.
    fn activate(&mut self, i: usize, deliberate: bool, paused: bool) {
        let device = &mut self.devices[i];
        device.act = Act::new(device.next * 10 + i as u64);
        device.next += 1;
        device.started_at = self.now;
        device.deliberate = deliberate;
        device.intends = !paused;
        device.sounding = false;
        device.stalled = false;
        device.holding = paused;
        if let Some(line) = device.line.as_mut() {
            line.claim = None;
        }
        if paused {
            self.report(i, false);
        } else {
            self.expected = true;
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
        self.devices[i].line = Some(Line { id, first_word: false, seq: 0, claim: None, outbox: VecDeque::new(), slot: None, newest: None });
        self.judge(Happened::Opened { line: id, device: device_id(i), session: session(i) });
    }

    fn deliver_word(&mut self, i: usize) -> Result<(), String> {
        let device = &mut self.devices[i];
        let Some(line) = device.line.as_mut() else { return Ok(()) };
        let Some(word) = line.slot.take() else { return Ok(()) };
        let first = !line.first_word;
        line.first_word = true;
        line.newest = Some(word.clone());
        // 4.4: stop an activation the word does not name, once the word has seen its claim.
        if let (Some(act), Some(claim)) = (device.act, line.claim)
            && word.seen >= claim
            && !(word.device == Some(device_id(i)) && word.act == Some(act))
        {
            device.act = None;
            device.intends = false;
            device.sounding = false;
            device.holding = false;
            line.claim = None;
        }
        if first {
            // After the first word on a socket, the device says how it stands (4.2).
            self.report(i, false);
        }
        Ok(())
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
        if !told.words.iter().any(|(line, _)| *line == id) {
            return Err(format!("report {sound:?} was not answered"));
        }
        if must_win && self.kept.seat().map(|seat| seat.device) != Some(device_id(i)) {
            return Err(format!("H4: a start more than three seconds later did not win: {sound:?} against {before:?}"));
        }
        Ok(())
    }

    fn deliver_command(&mut self, i: usize) {
        let Some(command) = self.devices[i].commands.pop_front() else { return };
        // 4.5: checked against the device's own newest word.
        let host = self.word_host(i);
        match command {
            Command::Play if host == Some(Some(i)) => self.activate(i, false, false),
            Command::Start if host == Some(None) => self.activate(i, true, false),
            Command::Adopt { from, paused } if host == Some(Some(from)) => self.activate(i, true, paused),
            _ => {}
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
                if j != i {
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
            if device.phone {
                actions.push(if device.in_car { Action::CarOff(i) } else { Action::CarOn(i) });
            }
            if line.is_some() {
                for cause in [Cause::Transport, Cause::Unreadable] {
                    actions.push(Action::Close(i, cause));
                }
                if !device.intends {
                    actions.push(Action::Leave(i));
                }
                if line.is_some_and(|l| !l.outbox.is_empty()) {
                    actions.push(Action::DeliverReport(i));
                }
                if line.is_some_and(|l| l.slot.is_some()) {
                    actions.push(Action::DeliverWord(i));
                }
            } else {
                actions.push(Action::Reconnect(i));
            }
            if !device.commands.is_empty() {
                actions.push(Action::DeliverCommand(i));
            }
        }
        actions.push(Action::Restart);
        for step in [1_000, 4_000, 13_000, 15 * 60_000] {
            actions.push(Action::Advance(step));
        }
        actions
    }

    pub(super) fn apply(&mut self, action: Action) -> Result<(), String> {
        match action {
            Action::Press(i) => self.activate(i, false, false),
            Action::Take(i) => self.activate(i, true, false),
            Action::TakePaused(i) => {
                self.activate(i, true, true);
            }
            Action::Sound(i) => {
                let device = &mut self.devices[i];
                device.sounding = true;
                self.report(i, false);
            }
            Action::Follower(i) => {
                if let Some(Some(host)) = self.word_host(i) {
                    self.devices[host].commands.push_back(Command::Play);
                }
            }
            Action::Pick(i, j) => match self.word_host(i) {
                Some(None) => self.devices[j].commands.push_back(Command::Start),
                Some(Some(host)) if host == i && self.devices[i].act.is_some() => {
                    let paused = !self.devices[i].intends;
                    self.devices[j].commands.push_back(Command::Adopt { from: i, paused });
                }
                _ => {}
            },
            Action::Pause(i) => {
                let was_host = self.kept.seat().is_some_and(|seat| seat.device == device_id(i));
                let device = &mut self.devices[i];
                device.intends = false;
                device.sounding = false;
                device.stalled = false;
                if was_host || !self.devices.iter().any(|d| d.intends) {
                    self.expected = false;
                }
                self.report(i, false);
            }
            Action::Stall(i) => {
                self.devices[i].sounding = false;
                self.devices[i].stalled = true;
                self.report(i, false);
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
            Action::DeliverWord(i) => self.deliver_word(i)?,
            Action::DeliverCommand(i) => self.deliver_command(i),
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
                let device = &self.devices[i];
                if device.intends && !device.sounding && !device.stalled {
                    self.apply(Action::Sound(i))?;
                    moved = true;
                }
                if Some(i) != hold_reports_of && self.devices[i].line.as_ref().is_some_and(|l| !l.outbox.is_empty()) {
                    self.deliver_report(i)?;
                    moved = true;
                }
                if self.devices[i].line.as_ref().is_some_and(|l| l.slot.is_some()) {
                    self.deliver_word(i)?;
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
            let mut tried = world.clone();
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
        let intending = self.devices.iter().filter(|d| d.intends).count();
        if intending > 1 {
            return Err(format!("H1: {intending} devices intend to sound"));
        }
        let stalled = self.devices.iter().any(|d| d.intends && d.stalled);
        let sounding = self.devices.iter().filter(|d| d.sounding).count();
        if self.expected && !stalled && sounding != 1 {
            return Err(format!("H2: music is expected and {sounding} devices sound"));
        }
        if let Some(seat) = self.kept.seat() {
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

/// Replay a sequence, skipping actions that are not enabled; the first failure, if any.
fn replay(devices: &str, ages: Ages, actions: &[Action]) -> Result<(), String> {
    let mut world = World::new(devices, ages);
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

/// Every sequence of actions up to `depth`, cutting off states already seen.
pub(super) fn exhaustive(devices: &str, ages: Ages, depth: usize) -> usize {
    let world = World::new(devices, ages);
    if let Err(why) = world.check_at_rest() {
        panic!("at the start: {why}");
    }
    let mut seen = HashSet::new();
    let mut path = Vec::new();
    fn walk(world: &World, depth: usize, seen: &mut HashSet<String>, path: &mut Vec<Action>, devices: &str, ages: Ages) {
        if depth == 0 || !seen.insert(world.key()) {
            return;
        }
        for action in world.enabled() {
            let mut next = world.clone();
            path.push(action);
            if next.apply(action).and_then(|()| next.check_at_rest()).is_err() {
                fail(devices, ages, path.clone());
            }
            walk(&next, depth - 1, seen, path, devices, ages);
            path.pop();
        }
    }
    walk(&world, depth, &mut seen, &mut path, devices, ages);
    seen.len()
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
    for ages in [Ages::Known, Ages::Unknown] {
        let states = exhaustive("AP", ages, DEPTH);
        eprintln!("two devices (a PC and a phone), ages {ages:?}: every sequence to depth {DEPTH}, {states} states");
    }
}

/// The depth of the exhaustive search for two devices.
const DEPTH: usize = 7;

#[test]
fn two_devices_at_random_beyond_the_depth() {
    random("AP", Ages::Known, 0..300, 60);
    random("AB", Ages::Unknown, 300..400, 60);
}

#[test]
fn three_devices_at_random() {
    random("ABP", Ages::Known, 1_000..1_400, 60);
    random("ABP", Ages::Unknown, 2_000..2_100, 60);
}

/// The long search the design asks for (a hundred thousand runs of sixty steps for three
/// devices), run by hand in a release build: `cargo test --release -p nexus-core -- --ignored`.
#[test]
#[ignore]
fn three_devices_at_random_long() {
    random("ABP", Ages::Known, 10_000..110_000, 60);
    random("ABP", Ages::Unknown, 200_000..220_000, 60);
}

#[test]
#[ignore]
fn two_devices_every_order_to_twelve() {
    for ages in [Ages::Known, Ages::Unknown] {
        let states = exhaustive("AP", ages, 12);
        eprintln!("two devices, ages {ages:?}: every sequence to depth 12, {states} states");
    }
}
