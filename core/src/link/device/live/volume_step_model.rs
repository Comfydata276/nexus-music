//! A finite model of independent relative keys. One tick represents six seconds.
use std::collections::{HashSet, VecDeque};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Key { id: usize, by: i8, until: u8 }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum End { Applied, Refused, Unknown, Expired, Gone }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Write { Slider(i8), Step(usize) }

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct World {
    now: u8,
    live: bool,
    level: i8,
    issued: Vec<i8>,
    ended: Vec<(usize, End)>,
    waiting: VecDeque<Key>,
    active: Option<(usize, u8)>,
    wire: Vec<Key>,
    last: Option<Key>,
    reply: VecDeque<(usize, End)>,
    writes: Vec<Write>,
}

#[derive(Debug, Clone, Copy)]
enum Action { Key(i8), Slider(i8), Tick, First, Last, Duplicate, Answer, Close, Reopen }

const ACTIONS: [Action; 11] = [Action::Key(-1), Action::Key(1), Action::Slider(1), Action::Slider(3),
    Action::Tick, Action::First, Action::Last, Action::Duplicate, Action::Answer, Action::Close, Action::Reopen];

impl World {
    fn new() -> Self {
        Self { now: 0, live: true, level: 3, issued: Vec::new(), ended: Vec::new(), waiting: VecDeque::new(),
            active: None, wire: Vec::new(), last: None, reply: VecDeque::new(), writes: Vec::new() }
    }

    fn dispatch(&mut self) {
        while self.waiting.front().is_some_and(|key| key.until <= self.now) {
            self.ended.push((self.waiting.pop_front().unwrap().id, End::Expired));
        }
        if self.active.is_none() && let Some(key) = self.waiting.pop_front() {
            self.active = Some((key.id, self.now + 2));
            self.wire.push(key);
        }
    }

    fn apply(&mut self, key: Key) {
        if let Some(last) = self.last && last.id >= key.id {
            self.reply.push_back((key.id, if last.id == key.id { End::Applied } else { End::Refused }));
            return;
        }
        self.last = Some(key);
        self.level = (self.level + key.by).clamp(0, 4);
        self.writes.push(Write::Step(key.id));
        self.reply.push_back((key.id, End::Applied));
    }

    fn turn(&mut self, action: Action) -> bool {
        match action {
            Action::Key(by) if self.live && self.issued.len() < 4 => {
                let id = self.issued.len();
                self.issued.push(by);
                self.waiting.push_back(Key { id, by, until: self.now + 5 });
                self.dispatch();
            }
            Action::Slider(level) if self.live => {
                self.level = level;
                self.writes.push(Write::Slider(level));
            }
            Action::Tick if self.live => {
                self.now += 1;
                if let Some((id, _)) = self.active.take_if(|(_, until)| *until <= self.now) {
                    self.ended.push((id, End::Unknown));
                }
                self.dispatch();
            }
            Action::First | Action::Last if self.live && !self.wire.is_empty() => {
                let index = if matches!(action, Action::First) { 0 } else { self.wire.len() - 1 };
                let key = self.wire.remove(index);
                self.apply(key);
            }
            Action::Duplicate if self.live && self.last.is_some() => self.apply(self.last.unwrap()),
            Action::Answer if self.live && !self.reply.is_empty() => {
                let (id, end) = self.reply.pop_front().unwrap();
                if self.active.take_if(|(active, _)| *active == id).is_some() {
                    self.ended.push((id, end));
                    self.dispatch();
                }
            }
            Action::Close if self.live => {
                self.live = false;
                self.wire.clear();
                self.reply.clear();
                self.last = None;
                self.ended.extend(self.waiting.drain(..).map(|key| (key.id, End::Gone)));
                if let Some((id, _)) = self.active.take() { self.ended.push((id, End::Unknown)); }
            }
            Action::Reopen if !self.live => self.live = true,
            _ => return false,
        }
        true
    }

    fn check(&self) {
        let mut explained = 3;
        for &write in &self.writes {
            explained = match write {
                Write::Slider(level) => level,
                Write::Step(id) => (explained + self.issued[id]).clamp(0, 4),
            };
        }
        assert_eq!(self.level, explained, "{self:?}");
        for id in 0..self.issued.len() {
            let writes = self.writes.iter().filter(|write| **write == Write::Step(id)).count();
            assert!(writes <= 1, "{self:?}");
            let outcomes: Vec<_> = self.ended.iter().filter(|(key, _)| *key == id).map(|(_, end)| end).collect();
            assert_eq!(outcomes.len() + self.waiting.iter().filter(|key| key.id == id).count()
                + usize::from(self.active.is_some_and(|(key, _)| key == id)), 1, "{self:?}");
            match outcomes.first() {
                Some(End::Applied) => assert_eq!(writes, 1, "{self:?}"),
                Some(End::Expired | End::Gone | End::Refused) => assert_eq!(writes, 0, "{self:?}"),
                _ => {}
            }
        }
    }
}

#[test]
fn c45_relative_keys_exhaustive_and_seeded() {
    let mut seen = HashSet::new();
    let mut queue = VecDeque::from([(World::new(), 0)]);
    while let Some((world, depth)) = queue.pop_front() {
        if !seen.insert(world.clone()) { continue; }
        world.check();
        if depth == 8 { continue; }
        for action in ACTIONS {
            let mut child = world.clone();
            if child.turn(action) { queue.push_back((child, depth + 1)); }
        }
    }
    for seed in 1..=8_000u64 {
        let mut random = seed;
        let mut world = World::new();
        for _ in 0..48 {
            random ^= random << 13;
            random ^= random >> 7;
            random ^= random << 17;
            world.turn(ACTIONS[(random % ACTIONS.len() as u64) as usize]);
            world.check();
        }
        world.turn(Action::Close);
        world.check();
    }
    eprintln!("C45 relative keys: {} states to depth 8 and 8,000 seeds of 48 turns", seen.len());
}
