//! What the hosting app's player and its queue come to for the rules, and what a guest's press
//! comes to at them: the choices alone, the same on every app. Nothing is remembered here, and
//! nothing is done: each player makes its own edits, at its own places.

use super::requests::{Ahead, Carry, Current, Mark, Queue};
use crate::model::Song;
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
