//! What the hosting app's player and its queue come to for the rules, and what a guest's press
//! comes to at them: the choices alone, the same on every app. Nothing is remembered here, and
//! nothing is done: each player makes its own edits, at its own places.

use super::requests::{Ahead, Current, Queue};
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
