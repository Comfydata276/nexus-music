//! What only this device knows of a Jam that is recorded: which of the library's songs a request
//! is, what the host did with the list, and what was heard. Found by comparing how things stand
//! with how they stood, so that nothing has to be told here by whoever does them. It goes with
//! the other messages when there is nothing else to say, several at once.

use super::requests::Request;
use crate::model::Song;
use crate::nexus::jam::app::{Note, Noted, Record};
use crate::nexus::jam::form::Upto;
use crate::nexus::jam::ids::{RunId, SongId};
use crate::nexus::jam::limits::{NOTES_HELD, NOTES_IN_ONE};
use crate::nexus::jam::text::{Shown, Track};
use std::collections::{HashSet, VecDeque};

/// A song left with more than this still to come was skipped. Less is how songs end: one may
/// fade into the next for twelve seconds, and the player is looked at four times in one.
const SKIPPED_MS: u64 = 15_000;

/// The song the queue is on.
pub(super) struct On<'a> {
    pub turn: u64,
    pub pick: SongId,
    pub song: &'a Song,
    pub by: Option<u64>,
    /// There is sound of it now.
    pub heard: bool,
    pub position_ms: u64,
}

struct Was {
    turn: u64,
    note: Note,
    heard: bool,
    left_ms: u64,
}

#[derive(Default)]
pub(super) struct Notes {
    /// The number of the newest there has been.
    last: u64,
    unsent: VecDeque<Note>,
    list: Vec<Note>,
    on: Option<Was>,
    /// The guest whose steering is being made: what changes meanwhile is theirs.
    actor: Option<u64>,
    /// A clear is being made: the requests that go with it are in its one note.
    clearing: bool,
    /// A jump or a back is being made: leaving the song is in its own note, not a skip.
    leaving: bool,
    /// A guest's move is being made: it is said as made, not as the lists compare, and a request
    /// moved out from among those queued by hand is not taken out.
    moving: bool,
    /// What a guest has done to the song playing that is said once for it.
    once: HashSet<(u64, u64, Noted)>,
}

fn note(what: Noted, pick: SongId, by: Option<u64>, song: &Song) -> Note {
    Note { what, pick, song: Track::new(&song.id), title: Shown::new(&song.title), artist: Shown::new(song.artist_label()), by, actor: None, before: None, after: None }
}

impl Notes {
    fn push(&mut self, note: Note) {
        self.last += 1;
        self.unsent.push_back(note);
        // The oldest goes, and its number is missing from what is sent.
        while self.unsent.len() > NOTES_HELD {
            self.unsent.pop_front();
        }
    }

    /// Something happened that cannot be said any more: a number is missing for it.
    pub(super) fn lose(&mut self) {
        self.last += 1;
        self.unsent.clear();
    }

    /// How things stand: the song the queue is on, if it is one of the library, and what waits.
    /// `over` says whether a request has had its turn.
    pub(super) fn see<'a>(&mut self, on: Option<On<'_>>, waiting: impl Iterator<Item = &'a Request>, over: impl Fn(SongId) -> bool) {
        let list: Vec<Note> = waiting.map(|request| note(Noted::Number, request.pick, Some(request.by), &request.song)).collect();
        let playing = on.as_ref().map(|on| on.pick);
        let before = std::mem::replace(&mut self.list, list.clone());
        let place = |list: &[Note], pick| list.iter().position(|note| note.pick == pick);
        for new in list.iter().filter(|new| place(&before, new.pick).is_none()) {
            self.push(new.clone());
        }
        let (actor, clearing) = (self.actor, self.clearing);
        // What a guest took out is theirs, said as such; what went with a clear is in its note.
        let removed = if actor.is_some() { Noted::Removed } else { Noted::HostRemoved };
        let moving = self.moving;
        for gone in before.iter().filter(|gone| place(&list, gone.pick).is_none() && playing != Some(gone.pick) && !over(gone.pick) && !clearing && !moving) {
            self.push(Note { what: removed, actor, ..gone.clone() });
        }
        for pick in moved(&before, &list).into_iter().filter(|_| !moving) {
            if let (Some(from), Some(to)) = (place(&before, pick), place(&list, pick)) {
                self.push(Note { what: Noted::Moved, actor, before: Some(from as u64 + 1), after: Some(to as u64 + 1), ..list[to].clone() });
            }
        }
        self.turn_to(on);
    }

    fn turn_to(&mut self, on: Option<On<'_>>) {
        if self.on.as_ref().map(|was| was.turn) != on.as_ref().map(|on| on.turn)
            && let Some(was) = self.on.take()
            // What the host passes over of its own was never part of the Jam.
            && if was.heard { was.left_ms > SKIPPED_MS || self.actor.is_some() } else { was.note.by.is_some() }
            // A guest's jump or back is said once, as itself.
            && !(self.leaving && self.actor.is_some())
        {
            let actor = self.actor;
            self.push(Note { what: Noted::Skipped, actor, ..was.note });
        }
        // (Each is of one song's turn, so those of songs gone by are only kept from growing.)
        if self.once.len() > 256 {
            self.once.clear();
        }
        let Some(on) = on else { return };
        let was = self.on.get_or_insert_with(|| Was { turn: on.turn, note: note(Noted::Played, on.pick, on.by, on.song), heard: false, left_ms: 0 });
        was.left_ms = (u64::from(on.song.duration) * 1_000).saturating_sub(on.position_ms);
        if on.heard && !std::mem::replace(&mut was.heard, true) {
            let played = was.note.clone();
            self.push(played);
        }
    }

    /// What changes from now is this guest's doing, until it is said that it is nobody's: the
    /// steering is made. `clearing`: the requests that go are said in the clear's own note.
    /// `leaving`: a jump or a back, whose own note says that the song was left.
    pub(super) fn steering(&mut self, actor: Option<u64>, clearing: bool, leaving: bool) {
        (self.actor, self.clearing, self.leaving, self.moving) = (actor, clearing && actor.is_some(), leaving && actor.is_some(), false);
    }

    /// What is being steered is a guest's move, said as made: its going from the list (moved out
    /// from among those queued by hand) is not a taking out, nor its new place guessed.
    pub(super) fn moves_out(&mut self) {
        self.moving = self.actor.is_some();
    }

    /// What a guest did that is not seen by comparing: a pause, a song played from the queue, a
    /// clear and its count. A pause, a play and a move through the song are said once for each
    /// song and guest.
    pub(super) fn steered(&mut self, note: Note, turn: u64) {
        let Some(actor) = note.actor else { return };
        if matches!(note.what, Noted::Paused | Noted::Resumed | Noted::Seeked) && !self.once.insert((turn, actor, note.what)) {
            return;
        }
        self.push(note);
    }

    /// A guest took this back: the server knows.
    pub(super) fn taken_back(&mut self, pick: SongId) {
        self.list.retain(|note| note.pick != pick);
        self.never_began(pick);
    }

    /// It went off the list while the player only stood on it: it was not skipped.
    pub(super) fn never_began(&mut self, pick: SongId) {
        self.on.take_if(|was| was.note.pick == pick && !was.heard);
    }

    pub(super) fn is_empty(&self) -> bool {
        self.unsent.is_empty()
    }

    /// The number of the newest, and one more with something that was never noted.
    pub(super) fn count(&self, more: bool) -> u64 {
        self.last + u64::from(more)
    }

    /// The newest of what is unsent, to go with the word that the Jam is over. Older ones there
    /// is no room for are missing from it, and seen to be.
    pub(super) fn last(&mut self, run: RunId) -> Option<Record> {
        while self.unsent.len() > NOTES_IN_ONE {
            self.unsent.pop_front();
        }
        self.take(run)
    }

    /// The oldest of what is unsent, as many as go together.
    pub(super) fn take(&mut self, run: RunId) -> Option<Record> {
        let n = self.last + 1 - self.unsent.len() as u64;
        let notes: Vec<Note> = self.unsent.drain(..self.unsent.len().min(NOTES_IN_ONE)).collect();
        (!notes.is_empty()).then(|| Record { run, n, notes: Upto::new(notes).expect("no more than go together") })
    }
}

/// Those of both lists that are in another order than they were: the fewest whose moving makes
/// the one the other.
fn moved(before: &[Note], after: &[Note]) -> Vec<SongId> {
    let common = |a: &[Note], b: &[Note]| -> Vec<SongId> { a.iter().map(|note| note.pick).filter(|pick| b.iter().any(|note| note.pick == *pick)).collect() };
    let (before, after) = (common(before, after), common(after, before));
    if before == after {
        return Vec::new();
    }
    // The longest run of those that kept their order among themselves, by where each was.
    let was: Vec<usize> = after.iter().map(|pick| before.iter().position(|was| was == pick).unwrap_or(0)).collect();
    let mut best: Vec<(usize, Option<usize>)> = Vec::new();
    for at in 0..was.len() {
        let behind = (0..at).filter(|&earlier| was[earlier] < was[at]).max_by_key(|&earlier| best[earlier].0);
        best.push((behind.map_or(1, |behind| best[behind].0 + 1), behind));
    }
    let mut still = Vec::new();
    let mut at = (0..best.len()).max_by_key(|&at| best[at].0);
    while let Some(here) = at {
        still.push(after[here]);
        at = best[here].1;
    }
    after.into_iter().filter(|pick| !still.contains(pick)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// With nothing waiting too, a number is missing for what can not be said.
    #[test]
    fn what_is_lost_leaves_a_number_out() {
        let mut notes = Notes::default();
        let song = || note_of("A song");
        notes.push(song());
        assert_eq!(notes.take(RunId::from_bytes([1; 16])).unwrap().n, 1);
        notes.lose();
        notes.push(song());
        assert_eq!(notes.take(RunId::from_bytes([1; 16])).unwrap().n, 3);
    }

    fn note_of(title: &str) -> Note {
        Note { what: Noted::Played, pick: SongId::from_bytes([2; 16]), song: None, title: Shown::new(title), artist: Shown::new("A band"), by: None, actor: None, before: None, after: None }
    }
}
