//! The guests' requests, in the host's own hands: which entry of the queue each one is, the
//! list that waits while nothing plays, and whose each was.
//!
//! An entry of the queue that a guest asked for carries a **mark**, a number of this device's
//! own that moves with it (`Song::request`). Where the app says the marks are is where the
//! requests are: nothing here counts places, compares titles or guesses. A request waits while
//! its entry is ahead, among the songs queued by hand. Moved out from among them, or cleared, it
//! waits no more, and is still known as that guest's if it plays.

use crate::model::Song;
use crate::nexus::jam::app::{Repeat, WhyNot};
use crate::nexus::jam::ids::SongId;
use crate::nexus::jam::limits::{MEMBER_PICKS, NAMES_KEPT, PICKS};
use std::collections::{HashSet, VecDeque};

/// The request an entry of the queue is, or 0.
pub type Mark = u64;

/// What the queue is on: playing, paused, or chosen and not begun.
#[derive(Clone, Default)]
pub struct Current {
    /// Rises each time an entry becomes the one the queue is on, the same one again included.
    pub turn: u64,
    /// The entry itself. A radio station has its address in `radio_url`.
    pub song: Song,
}

/// An entry after the current one.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct Ahead {
    pub mark: Mark,
    /// A number of the app's own for this entry, which moves with it and is never another's:
    /// what a guest steers by. 0: it has none, and cannot be steered.
    pub entry: u64,
    pub id: String,
    pub title: String,
    pub artist: String,
    /// Queued by hand: among those that go before the rest of the list.
    pub queued: bool,
}

/// The host's queue as it is, from the song it is on.
#[derive(Clone, Default)]
pub struct Queue {
    pub now: Option<Current>,
    /// In the order they will play: every one queued by hand or marked, and at least the first
    /// that the guests are shown of the rest.
    pub ahead: Vec<Ahead>,
    /// How many follow those in `ahead`.
    pub more: u64,
    /// The newest entry number the app has given ([`Ahead::entry`]): numbers only rise, so every
    /// entry numbered at or below it now was in the queue by now, shown or not.
    pub newest: u64,
    pub shuffle: bool,
    pub repeat: Repeat,
}

#[derive(Clone)]
pub(super) struct Request {
    pub mark: Mark,
    /// What the guests know it by.
    pub pick: SongId,
    /// The participant who asked.
    pub by: u64,
    pub song: Song,
    /// Its turn is over: it has been heard, or the player stood on it and went on without it
    /// (one that cannot be played is skipped). Standing on it is not yet that.
    over: bool,
    /// The revision of the first state the guests were sent with it in ([`NOT_SHOWN`] until
    /// then): a guest's Clear takes it only if they had been shown it.
    pub first: u64,
}

/// A request no state has yet been sent with.
pub(super) const NOT_SHOWN: u64 = u64::MAX;

/// What goes behind the first song of a queue that takes the place of another.
#[derive(Clone, Default)]
pub struct Carry {
    /// The request that first song is itself: its entry carries this mark.
    pub first: Mark,
    /// The others, in order, marked and as queued by hand, to go straight after it.
    pub songs: Vec<Song>,
}

#[derive(Default)]
pub(super) struct Requests {
    last: Mark,
    known: VecDeque<Request>,
    /// Waiting in no queue, in order: nothing plays yet.
    held: Vec<Mark>,
    /// The one the player stood on when the queue was last looked at.
    on: Mark,
}

impl Requests {
    /// A new Jam knows none of the last one's. Marks go on rising, as that one's may still be
    /// in the queue.
    pub(super) fn forget(&mut self) {
        *self = Self { last: self.last, ..Self::default() };
    }

    #[cfg(test)]
    pub(super) fn kept(&self) -> usize {
        self.known.len()
    }

    pub(super) fn of(&self, mark: Mark) -> Option<&Request> {
        self.known.iter().find(|request| request.mark == mark)
    }

    /// Whether this request is known still, and has had its turn.
    pub(super) fn is_over(&self, pick: SongId) -> bool {
        self.known.iter().find(|request| request.pick == pick).is_some_and(|request| request.over)
    }

    /// Take the queue as it is now.
    pub(super) fn see(&mut self, queue: &Queue, sounding: bool) {
        // A mark on two entries: which was meant can no longer be told, so neither is.
        let (mut seen, mut lost) = (HashSet::new(), HashSet::new());
        for mark in queue.now.iter().map(|now| now.song.request).chain(queue.ahead.iter().map(|entry| entry.mark)) {
            if !seen.insert(mark) {
                lost.insert(mark);
            }
        }
        self.known.retain(|request| !lost.contains(&request.mark));
        // In the queue, it is no longer held, however it came there.
        self.held.retain(|mark| !seen.contains(mark) && !lost.contains(mark));
        let on = queue.now.as_ref().map_or(0, |now| now.song.request);
        let passed = std::mem::replace(&mut self.on, on);
        for request in &mut self.known {
            request.over |= sounding && request.mark == on || request.mark == passed && !seen.contains(&passed);
        }
    }

    /// Those waiting, in the order they will play: none whose turn is over, wherever the player
    /// has it. With `silent` nothing plays, and the one the queue is on waits still, before the
    /// others.
    pub(super) fn waiting<'a>(&'a self, queue: &'a Queue, silent: bool) -> impl Iterator<Item = &'a Request> {
        let first = queue.now.iter().map(|now| now.song.request).filter(move |_| silent);
        let first = first.filter_map(|mark| self.of(mark));
        let queued = queue.ahead.iter().filter(|entry| entry.queued).filter_map(|entry| self.of(entry.mark));
        let held = self.held.iter().filter_map(|mark| self.of(*mark));
        first.chain(queued).chain(held).filter(|request| !request.over).take(PICKS)
    }

    /// Whether this member's `song` may wait too. `playing` is the queue's current song, if the
    /// guests are shown one: while nothing plays, what the host has in a paused queue is the
    /// host's own business, and so is that it has it.
    pub(super) fn may_add(&self, queue: &Queue, playing: bool, by: u64, song: &Song) -> Result<(), WhyNot> {
        if playing && queue.now.as_ref().is_some_and(|now| crate::ids::same(&now.song.id, &song.id)) {
            return Err(WhyNot::Playing);
        }
        let mut waiting = self.waiting(queue, !playing);
        if waiting.any(|request| crate::ids::same(&request.song.id, &song.id)) || playing && queue.ahead.iter().any(|entry| entry.queued && crate::ids::same(&entry.id, &song.id)) {
            return Err(WhyNot::AlreadyWaiting);
        }
        let (all, own) = self.waiting(queue, !playing).fold((0, 0), |(all, own), request| (all + 1, own + usize::from(request.by == by)));
        if all >= PICKS || own >= MEMBER_PICKS { Err(WhyNot::Full) } else { Ok(()) }
    }

    /// A request made, and held: last of those held, or with `next` first. Its song is marked
    /// as the entry it will be.
    pub(super) fn add(&mut self, queue: &Queue, pick: SongId, by: u64, song: Song, next: bool) -> Mark {
        self.last += 1;
        let mark = self.last;
        self.known.push_back(Request { mark, pick, by, song: Song { request: mark, queued: true, ..song }, over: false, first: NOT_SHOWN });
        if next { self.held.insert(0, mark) } else { self.held.push(mark) }
        while self.known.len() > NAMES_KEPT {
            let waits: HashSet<Mark> = self.waiting(queue, true).map(|request| request.mark).collect();
            let Some(at) = self.known.iter().position(|request| !waits.contains(&request.mark)) else { break };
            self.known.remove(at);
        }
        mark
    }

    /// The state of this revision goes with these requests in it: for any not shown before, it
    /// is the first.
    pub(super) fn shown(&mut self, picks: &[SongId], revision: u64) {
        for request in self.known.iter_mut().filter(|request| request.first == NOT_SHOWN && picks.contains(&request.pick)) {
            request.first = revision;
        }
    }

    /// Forget a request altogether: taken back, or never put in the queue after all.
    pub(super) fn drop(&mut self, mark: Mark) {
        self.held.retain(|held| *held != mark);
        self.known.retain(|request| request.mark != mark);
    }

    pub(super) fn is_held(&self, mark: Mark) -> bool {
        self.held.contains(&mark)
    }

    /// Move a held one to go after another held one, or first.
    pub(super) fn move_held(&mut self, mark: Mark, after: Option<Mark>) -> bool {
        let there = after.is_none_or(|after| after != mark && self.held.contains(&after));
        if !there || !self.held.contains(&mark) {
            return false;
        }
        self.held.retain(|held| *held != mark);
        let at = after.and_then(|after| self.held.iter().position(|held| *held == after)).map_or(0, |at| at + 1);
        self.held.insert(at, mark);
        true
    }

    /// The marks of those held, in order.
    pub(super) fn held_marks(&self) -> Vec<Mark> {
        self.held.clone()
    }

    /// The songs waiting in no queue, to go behind what the host has queued by hand.
    pub(super) fn held(&self) -> Vec<Song> {
        self.held.iter().filter_map(|mark| self.of(*mark)).map(|request| request.song.clone()).collect()
    }

    /// What goes with a queue that begins with `first`. If that is itself a waiting request it
    /// is that request, once: the one the host pressed, or the earliest for that
    /// song, on whichever of its albums.
    pub(super) fn carry(&self, queue: &Queue, silent: bool, first: &Song) -> Carry {
        let waiting: Vec<&Request> = self.waiting(queue, silent).collect();
        let pressed = waiting.iter().find(|request| request.mark == first.request);
        let same = || waiting.iter().find(|request| first.radio_url.is_empty() && !first.id.is_empty() && crate::ids::same(&request.song.id, &first.id));
        let first = pressed.or_else(same).map_or(0, |request| request.mark);
        Carry { first, songs: waiting.iter().filter(|request| request.mark != first).map(|request| request.song.clone()).collect() }
    }
}
