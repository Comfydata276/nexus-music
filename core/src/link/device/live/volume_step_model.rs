//! Explore the edit-revision protocol without a player or network clock.
use std::collections::{HashSet, VecDeque};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Reading {
    level: i8,
    edit: u8,
    slider: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct PressedKey {
    id: usize,
    by: i8,
    edit: u8,
    slider: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Result {
    Applied(Reading),
    Refused,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Terminal {
    Answered,
    Dropped,
    Refused,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct World {
    live: bool,
    relative: bool,
    target: Reading,
    known: Reading,
    held: Option<Reading>,
    pending: VecDeque<PressedKey>,
    wire: Option<(PressedKey, Option<Result>)>,
    issued: Vec<i8>,
    applied: Vec<usize>,
    terminal: Vec<(usize, Terminal)>,
    writes: Vec<Write>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Write {
    Slider(i8),
    Key(usize),
    NewAuthority,
}

#[derive(Debug, Clone, Copy)]
enum Action {
    Key(i8),
    TargetSlider(i8),
    ControllerSlider(i8),
    Capture,
    Hear,
    Snapshot,
    Send,
    Apply,
    Refuse,
    Answer,
    Loss,
    Renew,
}

impl World {
    fn new(relative: bool) -> Self {
        let initial = Reading { level: 3, edit: 1, slider: 0 };
        Self { live: true, relative, target: initial, known: initial, held: None, pending: VecDeque::new(), wire: None,
            issued: Vec::new(), applied: Vec::new(), terminal: Vec::new(), writes: Vec::new() }
    }

    fn hear(&mut self, reading: Reading) {
        if reading.edit >= self.known.edit {
            self.known = reading;
        }
    }

    fn drop_where(&mut self, mut drop: impl FnMut(&PressedKey) -> bool) {
        self.pending.retain(|key| {
            if drop(key) {
                self.terminal.push((key.id, Terminal::Dropped));
                false
            } else {
                true
            }
        });
    }

    fn write(&mut self, level: i8, write: Write) {
        let slider = self.target.slider + u8::from(matches!(write, Write::Slider(_)));
        self.target = Reading { level, edit: self.target.edit + 1, slider };
        self.writes.push(write);
    }

    fn step(&mut self, action: Action) -> bool {
        use Action::*;
        match action {
            Key(by) if self.live && self.issued.len() < 4 => {
                let id = self.issued.len();
                self.issued.push(by);
                if self.relative {
                    self.pending.push_back(PressedKey { id, by, edit: self.known.edit, slider: self.known.slider });
                } else {
                    // A legacy caller uses the existing absolute path outside this operation.
                    self.terminal.push((id, Terminal::Dropped));
                }
            }
            TargetSlider(level) if self.live => self.write(level, Write::Slider(level)),
            ControllerSlider(level) if self.live && self.wire.is_none() => {
                self.drop_where(|_| true);
                self.write(level, Write::Slider(level));
                self.hear(self.target);
            }
            Capture if self.live && self.held.is_none() => self.held = Some(self.target),
            Hear if self.live && self.held.is_some() => {
                let held = self.held.take().unwrap();
                self.hear(held);
            }
            Snapshot if self.live && self.target != self.known => self.hear(self.target),
            Send if self.live && self.wire.is_none() && !self.pending.is_empty() => {
                let edit = self.known.edit;
                self.drop_where(|key| key.edit != edit);
                self.wire = self.pending.pop_front().map(|key| (key, None));
            }
            Apply | Refuse if self.live && self.wire.is_some_and(|(_, result)| result.is_none()) => {
                let (key, _) = self.wire.take().unwrap();
                let result = if matches!(action, Apply) && key.edit == self.target.edit {
                    assert_eq!(key.slider, self.target.slider, "a rebased old key crossed a slider write: {self:?}");
                    self.write((self.target.level + key.by).clamp(0, 4), Write::Key(key.id));
                    self.applied.push(key.id);
                    Result::Applied(self.target)
                } else {
                    Result::Refused
                };
                self.wire = Some((key, Some(result)));
            }
            Answer if self.live && self.wire.is_some_and(|(_, result)| result.is_some()) => {
                let (key, result) = self.wire.take().unwrap();
                match result.unwrap() {
                    Result::Applied(reading) => {
                        self.terminal.push((key.id, Terminal::Answered));
                        for pending in self.pending.iter_mut().filter(|pending| pending.edit == key.edit) {
                            pending.edit = reading.edit;
                        }
                        self.hear(reading);
                    }
                    Result::Refused => {
                        self.terminal.push((key.id, Terminal::Refused));
                        self.drop_where(|pending| pending.edit <= key.edit);
                    }
                }
            }
            Loss if self.live => {
                self.live = false;
                self.held = None;
                self.drop_where(|_| true);
                if let Some((key, _)) = self.wire.take() {
                    self.terminal.push((key.id, Terminal::Unknown));
                }
            }
            Renew if !self.live => {
                self.live = true;
                self.write(self.target.level, Write::NewAuthority);
                self.hear(self.target);
            }
            _ => return false,
        }
        true
    }

    fn check(&self) {
        let mut explained = 3;
        for write in &self.writes {
            explained = match *write {
                Write::Slider(level) => level,
                Write::Key(id) => (explained + self.issued[id]).clamp(0, 4),
                Write::NewAuthority => explained,
            };
        }
        assert_eq!(self.target.level, explained, "{self:?}");
        for id in 0..self.issued.len() {
            let applied = self.applied.iter().filter(|&&sent| sent == id).count();
            assert!(applied <= 1, "{self:?}");
            let complete: Vec<_> = self.terminal.iter().filter_map(|(sent, kind)| (*sent == id).then_some(*kind)).collect();
            assert_eq!(complete.len() + self.pending.iter().filter(|key| key.id == id).count()
                + usize::from(self.wire.is_some_and(|(key, _)| key.id == id)), 1, "{self:?}");
            match complete.first() {
                Some(Terminal::Answered) => assert_eq!(applied, 1, "{self:?}"),
                Some(Terminal::Dropped | Terminal::Refused) => assert_eq!(applied, 0, "{self:?}"),
                _ => {}
            }
        }
        if !self.relative {
            assert!(self.writes.iter().all(|write| matches!(write, Write::Slider(_) | Write::NewAuthority)));
        }
        assert!(self.known.edit <= self.target.edit, "{self:?}");
    }
}

const ACTIONS: [Action; 14] = [Action::Key(-1), Action::Key(1), Action::TargetSlider(1), Action::TargetSlider(3),
    Action::ControllerSlider(2), Action::Capture, Action::Hear, Action::Snapshot, Action::Send, Action::Apply,
    Action::Refuse, Action::Answer, Action::Loss, Action::Renew];

#[test]
fn c45_edit_revision_exhaustive_and_seeded() {
    let mut seen = HashSet::new();
    let mut queue = VecDeque::from([(World::new(true), 0), (World::new(false), 0)]);
    while let Some((world, depth)) = queue.pop_front() {
        if !seen.insert(world.clone()) {
            continue;
        }
        world.check();
        if depth == 7 { continue; }
        for action in ACTIONS {
            let mut child = world.clone();
            if child.step(action) {
                queue.push_back((child, depth + 1));
            }
        }
    }
    for seed in 1..=8_000u64 {
        let mut random = seed;
        let mut world = World::new(seed % 2 == 0);
        for _ in 0..48 {
            random ^= random << 13;
            random ^= random >> 7;
            random ^= random << 17;
            world.step(ACTIONS[(random % ACTIONS.len() as u64) as usize]);
            world.check();
        }
        if world.live { world.step(Action::Loss); }
        world.check();
    }
    eprintln!("C45 edit revisions: {} states to depth 7 and 8,000 seeds of 48 steps", seen.len());
}
