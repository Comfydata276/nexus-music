//! What a Jam that is recorded leaves in the host's account: who came and went, and what was
//! asked for, moved and heard. Here is what is written and when there is too much of it; the
//! server writes it, with its own clock, and nothing waits for that. Never read to let anybody
//! in, and never sent to a guest.

use super::app::{Ending, Note, Noted, Record};
use super::ids::{JamId, SongId};
use super::limits::{HISTORY_EVENTS, HISTORY_PEOPLE};
use super::text::{Label, Shown, Track};
use std::collections::HashSet;

pub mod past;

/// The number of the words the host is shown before Start about what is kept. Another number
/// when they say something else.
pub const NOTICE: u64 = 1;

words!(
    /// How somebody came to be gone.
    Gone {
        Left => "left",
        Removed => "removed",
        LinkReplaced => "link_replaced",
        /// Their connection went, and they did not come back in time.
        NotBack => "not_back",
        /// They were there at the end.
        Ended => "ended",
        /// In a way that only a newer version knows. Read, and never written.
        Other => "other",
    } any other => Other
);

words!(
    /// One thing done.
    Did {
        Added => "added",
        Withdrawn => "withdrawn",
        Moved => "moved",
        HostRemoved => "host_removed",
        Played => "played",
        Skipped => "skipped",
        LinkReplaced => "link_replaced",
        // J6: what a guest steered. `actor` is that guest.
        /// Taken out of the queue, whoever's it was.
        Removed => "removed",
        /// Played from the queue.
        Jumped => "jumped",
        WentBack => "went_back",
        /// The queue ahead cleared: `before` is how many songs went.
        Cleared => "cleared",
        Paused => "paused",
        Resumed => "resumed",
        /// Moved through the song playing, once however often or far.
        Seeked => "seeked",
        /// `after`: 1 on, 0 off.
        Shuffle => "shuffle",
        /// `after`: 0 off, 1 all, 2 one.
        Repeat => "repeat",
        /// What only a newer version knows. Read, and never written.
        Other => "other",
    } any other => Other
);

/// One event, numbered in its Jam from 1.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    pub n: u64,
    pub what: Did,
    /// 0 is the host, any other number that guest, and none nobody: the player went on.
    pub actor: Option<u64>,
    /// Whose pick it was.
    pub participant: Option<u64>,
    pub pick: Option<SongId>,
    pub song: Option<Track>,
    pub title: Option<Shown>,
    pub artist: Option<Shown>,
    pub before: Option<u64>,
    pub after: Option<u64>,
}

/// One thing to write of one Jam, in the order they come.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entry {
    Began { notice: u64 },
    Joined { participant: u64, name: Label },
    Gone { participant: u64, why: Gone },
    Event(Event),
    /// The library's number for a pick that has its event already.
    Number { pick: SongId, song: Track },
    /// `whole`: nothing is missing from it, as far as the host itself knows.
    Over { why: Ending, whole: bool },
}

/// How a Jam's history stands while the Jam is on.
pub(super) struct History {
    pub jam: JamId,
    events: u64,
    /// The last of the host's notes that came.
    noted: u64,
    /// The host has ended it, and everything it noted came.
    finished: bool,
    /// Requests that have their event.
    known: HashSet<SongId>,
    /// Something is missing, and the host is to be told.
    pub holed: bool,
    pub told: bool,
    /// Nothing more is written.
    pub stopped: bool,
}

impl History {
    pub fn new(jam: JamId) -> Self {
        Self { jam, events: 0, noted: 0, finished: false, known: HashSet::new(), holed: false, told: false, stopped: false }
    }

    pub fn joined(&mut self, participant: u64, name: Label) -> Option<Entry> {
        if self.stopped {
            return None;
        }
        // Numbers go to each who joins, one after another.
        if participant > HISTORY_PEOPLE {
            self.holed = true;
            return None;
        }
        Some(Entry::Joined { participant, name })
    }

    pub fn gone(&self, participant: u64, why: Gone) -> Option<Entry> {
        (!self.stopped && participant <= HISTORY_PEOPLE).then_some(Entry::Gone { participant, why })
    }

    /// The host's own end, and the number of the last thing it noted. Only by this is it known
    /// that nothing is missing: with any other end the host may have had more to say.
    pub fn ended(&mut self, last: Option<u64>) {
        self.finished = last == Some(self.noted);
    }

    pub fn over(&self, why: Ending) -> Option<Entry> {
        (!self.stopped).then_some(Entry::Over { why, whole: self.finished && !self.holed })
    }

    fn event(&mut self, event: Event) -> Option<Entry> {
        if self.stopped {
            return None;
        }
        if self.events >= HISTORY_EVENTS {
            (self.holed, self.stopped) = (true, true);
            return None;
        }
        self.events += 1;
        Some(Entry::Event(Event { n: self.events, ..event }))
    }

    /// A request is on the host's list, or plays: the first time it is seen there it was added.
    pub fn added(&mut self, pick: SongId, by: u64, title: &Shown, artist: &Shown, place: Option<u64>) -> Option<Entry> {
        if self.stopped || !self.known.insert(pick) {
            return None;
        }
        self.event(Event { actor: Some(by), after: place, ..song(Did::Added, pick, Some(by), title, artist) })
    }

    pub fn withdrawn(&mut self, pick: SongId, by: u64, shown: Option<(Shown, Shown)>) -> Option<Entry> {
        let (title, artist) = shown.unzip();
        self.event(Event { n: 0, what: Did::Withdrawn, actor: Some(by), participant: Some(by), pick: Some(pick), song: None, title, artist, before: None, after: None })
    }

    pub fn link_replaced(&mut self) -> Option<Entry> {
        self.event(Event {
            n: 0, what: Did::LinkReplaced, actor: Some(0), participant: None, pick: None, song: None, title: None, artist: None, before: None, after: None,
        })
    }

    /// What the host says of its player. `was` says whether a number was ever a guest's here.
    pub fn noted(&mut self, record: Record, was: impl Fn(u64) -> bool) -> Vec<Entry> {
        let mut entries = Vec::new();
        self.holed |= record.n > self.noted + 1;
        for (n, note) in (record.n..).zip(record.notes.iter()) {
            if n <= self.noted {
                continue;
            }
            self.noted = n;
            if note.by.is_some_and(|by| !was(by)) || note.actor.is_some_and(|actor| !was(actor)) {
                self.holed = true;
                continue;
            }
            entries.extend(self.note(note));
        }
        entries
    }

    fn note(&mut self, note: &Note) -> Option<Entry> {
        // The host's own doings are the host's (0); a guest's steering is that guest's; what the
        // player did by itself is nobody's.
        let host = Some(note.actor.unwrap_or(0));
        let (what, actor) = match note.what {
            Noted::Number => return note.song.clone().filter(|_| !self.stopped).map(|song| Entry::Number { pick: note.pick, song }),
            Noted::Moved => (Did::Moved, host),
            Noted::HostRemoved => (Did::HostRemoved, Some(0)),
            Noted::Played => (Did::Played, None),
            Noted::Skipped => (Did::Skipped, note.actor),
            Noted::Removed => (Did::Removed, note.actor),
            Noted::Jumped => (Did::Jumped, note.actor),
            Noted::WentBack => (Did::WentBack, note.actor),
            Noted::Cleared => (Did::Cleared, note.actor),
            Noted::Paused => (Did::Paused, note.actor),
            Noted::Resumed => (Did::Resumed, note.actor),
            Noted::Seeked => (Did::Seeked, note.actor),
            Noted::Shuffle => (Did::Shuffle, note.actor),
            Noted::Repeat => (Did::Repeat, note.actor),
        };
        let about = song(what, note.pick, note.by, &note.title, &note.artist);
        self.event(Event { actor, song: note.song.clone(), before: note.before, after: note.after, ..about })
    }
}

fn song(what: Did, pick: SongId, participant: Option<u64>, title: &Shown, artist: &Shown) -> Event {
    Event { n: 0, what, actor: None, participant, pick: Some(pick), song: None, title: Some(title.clone()), artist: Some(artist.clone()), before: None, after: None }
}
