//! What the hosting app's player and its queue come to for the rules, and what a guest's press
//! comes to at them: the choices alone, the same on every app. Nothing is remembered here, and
//! nothing is done: each player makes its own edits, at its own places.

use super::requests::{Ahead, Carry, Current, Mark, Queue};
use super::{Do, Host, Measure, Seat};
use crate::model::Song;
use crate::nexus::jam::Time;
use crate::nexus::jam::app::Repeat;
use crate::nexus::jam::limits::QUEUE_SHOWN;

impl Queue {
    /// The queue as the rules are to know it: what plays; ahead of it, everything queued by hand
    /// and at least the stretch the guests are shown, then every request further on; and how
    /// many more follow. `ahead`: every entry after the current one, in playing order, each with
    /// its number. `repeat`: as the player counts it ([`repeat_of`]).
    pub fn of<'a>(now: Option<Current>, ahead: impl Iterator<Item = &'a Song>, newest: u64, shuffle: bool, repeat: u8) -> Self {
        // Queued by hand are those straight after the current one, as far as they go unbroken.
        let (mut by_hand, mut more) = (true, 0);
        let ahead = ahead.enumerate().filter_map(|(place, song)| {
            by_hand &= song.queued;
            if !by_hand && place >= QUEUE_SHOWN && song.request == 0 {
                more += 1;
                return None;
            }
            Some(Ahead {
                mark: song.request, entry: song.entry, id: song.id.clone(), title: song.title.clone(), artist: song.artist_label().to_owned(),
                queued: by_hand,
            })
        }).collect();
        Self { now, ahead, more, newest, shuffle, repeat: repeat_of(repeat) }
    }
}

/// The players' own count of it: 0 off, 1 the whole queue, 2 the current song.
pub fn repeat_of(number: u8) -> Repeat {
    match number {
        1 => Repeat::All,
        2 => Repeat::One,
        _ => Repeat::Off,
    }
}

/// The same, for a guest's Repeat.
pub fn repeat_number(repeat: Repeat) -> u8 {
    match repeat {
        Repeat::Off => 0,
        Repeat::All => 1,
        Repeat::One => 2,
    }
}

// ----- Whether it is changing ----------------------------------------------------------------

/// The player as the app finds it, whenever it or its queue is not as it was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Look {
    /// The queue is another one than at the last look, or at Start.
    pub whole: bool,
    /// [`Told::keeps`] of the last look. The app lets it go as it begins a Jam, and as soon as
    /// it measures sound: it then looks once more **before** it says the measure
    /// ([`Host::measured`]), or the guests would be shown a song that moves and changes at once.
    pub changing: bool,
    /// The player means to play.
    pub wants: bool,
    /// It has the current song, or is getting it.
    pub loaded: bool,
    /// The queue ran out, and songs to go on with are on their way.
    pub waits_for_more: bool,
}

/// What the rules are told of it ([`Host::plays`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Told {
    pub whole: bool,
    pub wants: bool,
    /// What plays is being changed for something that is not there yet.
    pub changing: bool,
    /// For the app to keep until its next look: another queue was chosen and has not sounded yet.
    /// (Waiting for more songs is told, and never kept.)
    pub keeps: bool,
}

impl Look {
    pub fn told(self) -> Told {
        let keeps = (self.changing || self.whole) && self.wants && self.loaded;
        Told { whole: self.whole, wants: self.wants, changing: keeps || self.waits_for_more, keeps }
    }
}

/// What the rules are told as the host presses Start.
pub struct Begin {
    pub queue: Queue,
    pub wants: bool,
    pub measure: Measure,
    pub seat: Seat,
    /// The server is to keep a history of it, which is settled here for as long as it lasts.
    pub recorded: bool,
    /// The guests can steer.
    pub steer: bool,
}

impl Host {
    /// How things stand, and then Start ([`Host::start`]): all of it in one turn.
    pub fn begin(&mut self, begin: Begin, now: Time) -> Vec<Do> {
        let mut todo = self.let_steer(begin.steer, now);
        todo.extend(self.seated(begin.seat, now));
        todo.extend(self.player(begin.queue, begin.wants, false, now));
        todo.extend(self.measured(begin.measure, now));
        self.start(begin.recorded, now);
        todo
    }

    /// The player or its queue is not as it was: all of it in one turn. A queue that took the
    /// place of another, with what [`Host::carry`] gave, is said to have done so first: what was
    /// pressed on the one before is not meant for it.
    pub fn plays(&mut self, queue: Queue, told: Told, now: Time) -> Vec<Do> {
        let mut todo = if told.whole { self.carried(queue.clone(), told.wants, now) } else { Vec::new() };
        todo.extend(self.player(queue, told.wants, told.changing, now));
        todo
    }
}

// ----- What a guest's press comes to ---------------------------------------------------------

/// Where a moved entry lands, and whether it is queued by hand there. All of these are **places
/// after the current song**: `from`, its own; `after`, that of the entry it is to follow, or none
/// to go first; and the place it lands on, counted as they are with it taken out. `queued`: how
/// many straight after the current song are queued by hand.
///
/// After one queued by hand, or first, it is queued by hand; after one that is not, it is not.
pub fn lands(from: usize, after: Option<usize>, queued: usize) -> (usize, bool) {
    match after {
        None => (0, true),
        Some(after) => (if after < from { after + 1 } else { after }, after < queued),
    }
}

/// Whether a guest's Clear takes the entry ahead with this number: it was there by `upto`, or it
/// is one of `also`. One with no number is never taken.
///
/// With nothing on at all the app answers a Clear [`Gone`](crate::nexus::jam::app::WhyNot::Gone),
/// and an Add [`Unavailable`](crate::nexus::jam::app::WhyNot::Unavailable).
pub fn clears(entry: u64, upto: u64, also: &[u64]) -> bool {
    entry != 0 && (entry <= upto || also.contains(&entry))
}

/// The request the stopped player stands on, if a Clear names it with the rest that waited: it
/// goes too, as a request not begun. Asked before the Clear is made, and done after it.
pub fn clears_standing(current: &Song, playing: bool, also: &[u64]) -> Option<Mark> {
    (!playing && current.entry != 0 && also.contains(&current.entry)).then_some(current.request)
}

/// What a guest's Play or Jump of a request in the queue comes to ([`super::Do::Jump`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Goes {
    /// Taken from this place in the playing order and put before the song the player stands on,
    /// which then carries on where it was, as for one in no queue. (One that cannot be played
    /// just now is not taken from its place first.)
    Before(usize),
    /// The player goes to this place in the playing order.
    To(usize),
    /// The player is on it already, and it was not begun: it is begun.
    On,
    /// It is not in the queue any more.
    Gone,
}

/// `at`: where the entry is **in the playing order**, if it is ahead of the current one; `on`:
/// the current one is it; `before`: a Play, and not a Jump.
pub fn goes(at: Option<usize>, on: bool, playing: bool, before: bool) -> Goes {
    match at {
        Some(at) if before && !playing => Goes::Before(at),
        Some(at) => Goes::To(at),
        None if on => Goes::On,
        None => Goes::Gone,
    }
}

/// What taking a request out of the queue comes to ([`super::Do::Take`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Takes {
    /// Its entry ahead is taken out.
    Ahead,
    /// The stopped player stands on it, as it could not be begun: it is taken out, and the player
    /// is on the next, and past the last on the first, as silent as it was.
    Standing,
    Gone,
}

/// `ahead`: it is ahead of the current one; `on`: the current one is it. What plays is not taken.
pub fn takes(ahead: bool, on: bool, playing: bool) -> Takes {
    match (ahead, on && !playing) {
        (true, _) => Takes::Ahead,
        (false, true) => Takes::Standing,
        (false, false) => Takes::Gone,
    }
}

// ----- The requests that go along ------------------------------------------------------------

impl Carry {
    /// Whether the entry with this mark is one of these: it has its place in the queue already,
    /// and is moved, not asked for twice. An entry marked 0 is nobody's request and never one of
    /// these, though `first` is 0 whenever the first song is none.
    pub fn has(&self, mark: Mark) -> bool {
        mark != 0 && (mark == self.first || self.songs.iter().any(|song| song.request == mark))
    }

    /// `song` and these behind it, as they go in before the song the player stands on: `song`
    /// plays, so it is no longer queued by hand; the others are. What the player stood on comes
    /// after them, and is no longer queued by hand either.
    pub fn before(self, song: Song) -> Vec<Song> {
        let first = Song { request: self.first, queued: false, ..song };
        std::iter::once(first).chain(self.songs.into_iter().map(|song| Song { queued: true, ..song })).collect()
    }
}
