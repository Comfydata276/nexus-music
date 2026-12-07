//! Keeping the person's own lists up to date on screen: Liked songs and their playlists.
//!
//! These live on the music server, and other devices change them too. Nothing tells this
//! device when one does, so the list on screen is asked for again at chosen moments:
//!
//! * **opening it** (also Back and Forward): the kept copy is drawn at once and the server
//!   asked, unless the last reading is under [`FRESH_MS`] old;
//! * **the window coming to the front**, with the list on screen: the same;
//! * **while it stays on screen** in a window that is shown: at most once every
//!   [`LOOK_EVERY_MS`]. The app checks every [`CHECK_EVERY_MS`] whether that is due; the check
//!   itself sends nothing.
//!
//! Nothing is asked while offline or cut off from the server, while the window is hidden or
//! minimised, or for a list that is not on screen. A list already asked for is not asked for
//! again until that answer is in, or [`ASK_LOST_MS`] has gone by.
//!
//! A change the person makes here (a like, a song taken out of a playlist) is drawn at once
//! in the kept copy, and sent to the server. An answer the server gave while such a change was
//! on its way may be from before it: that answer is not taken, so the change does not flicker
//! out and back. The list is asked for again at the next check ([`ListReads::answered`]).
//!
//! Where a like goes in Liked songs and where the scroll place goes when a list changes under
//! it are here too ([`like_edit`], [`kept_place`]), so every app does them the same way.

/// A list read less than this long ago is not asked for again on opening it, or when the
/// window comes to the front.
pub const FRESH_MS: u64 = 5_000;
/// While a list is on screen it is asked for again at most this often.
pub const LOOK_EVERY_MS: u64 = 30_000;
/// How often the app checks whether a look is due. The check sends nothing.
pub const CHECK_EVERY_MS: u64 = 5_000;
/// An ask with no answer after this long is taken to be lost, and another may be made.
pub const ASK_LOST_MS: u64 = 60_000;

/// What has happened that might call for asking again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Moment {
    /// The list's page was opened, or gone back or forward to.
    Opened,
    /// The window came to the front with the list's page on screen.
    Front,
    /// The app's check came round ([`CHECK_EVERY_MS`]).
    Tick,
}

/// How things stand around the list at that moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Seen {
    /// The list's page is the one on screen.
    pub on_screen: bool,
    /// The window is shown and not minimised.
    pub window_shown: bool,
    /// Offline mode is on, or the server can't be reached.
    pub offline: bool,
}

/// An ask that has been made, to hand back with its answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ticket {
    number: u64,
    at_ms: u64,
}

/// One list's readings, and the person's own changes to it on their way to the server.
#[derive(Debug, Clone, Default)]
pub struct ListReads {
    /// Counts asks and settled changes, so they can be put in order.
    serial: u64,
    /// When the reading now kept was asked for (or read from the disk with that age).
    read_at_ms: Option<u64>,
    /// The newest ask still out.
    out: Option<Ticket>,
    /// The newest answer taken.
    taken: u64,
    /// Own changes sent and not yet answered (or held while offline).
    changing: u32,
    /// The serial at which the newest own change was answered.
    settled: u64,
    /// An answer was passed over: ask at the next check, whatever the time.
    again: bool,
    /// An own change was taken by the server at this time: a reading from then or before
    /// does not have all of it ([`ListReads::outdated`]).
    outdated_at_ms: Option<u64>,
}

impl ListReads {
    /// The kept copy was read from the server at `at_ms` (a copy from the disk, say).
    pub fn kept_from(&mut self, at_ms: u64) {
        if self.outdated_at_ms.is_some_and(|outdated| at_ms <= outdated) {
            return;
        }
        if self.read_at_ms.is_none_or(|read| at_ms > read) {
            self.read_at_ms = Some(at_ms);
        }
    }

    /// How old the kept reading is, if there is one.
    pub fn age_ms(&self, now_ms: u64) -> Option<u64> {
        self.read_at_ms.map(|read| now_ms.saturating_sub(read))
    }

    /// Whether to ask the server for the list now.
    pub fn due(&self, moment: Moment, now_ms: u64, seen: Seen) -> bool {
        if seen.offline || !seen.on_screen {
            return false;
        }
        if self.out.is_some_and(|out| now_ms.saturating_sub(out.at_ms) < ASK_LOST_MS) {
            return false;
        }
        let age = self.age_ms(now_ms);
        match moment {
            Moment::Opened => age.is_none_or(|age| age >= FRESH_MS),
            Moment::Front => seen.window_shown && age.is_none_or(|age| age >= FRESH_MS),
            Moment::Tick => seen.window_shown && (self.again || age.is_none_or(|age| age >= LOOK_EVERY_MS)),
        }
    }

    /// An ask is being made now.
    pub fn asking(&mut self, now_ms: u64) -> Ticket {
        self.serial += 1;
        let ticket = Ticket { number: self.serial, at_ms: now_ms };
        self.out = Some(ticket);
        ticket
    }

    /// The answer to `ticket` is in. Returns whether to take it: draw it and keep it.
    ///
    /// Not taken: an answer older than one already taken; and one asked for while an own
    /// change was on its way, or before one was answered, as it may not have it. In the
    /// second case the list is asked for again at the next check.
    pub fn answered(&mut self, ticket: Ticket) -> bool {
        if self.out == Some(ticket) {
            self.out = None;
        }
        if ticket.number <= self.taken {
            return false;
        }
        if self.changing > 0 || self.settled > ticket.number {
            self.again = true;
            return false;
        }
        self.taken = ticket.number;
        self.again = false;
        self.kept_from(ticket.at_ms);
        true
    }

    /// Whether a second part of the answer to `ticket` is to be taken too: the first part was
    /// taken, and no own change was made since it was asked (else the list is asked for again
    /// at the next check, as for an answer passed over).
    pub fn took(&mut self, ticket: Ticket) -> bool {
        if self.taken != ticket.number {
            return false;
        }
        if self.changing > 0 || self.settled > ticket.number {
            self.again = true;
            return false;
        }
        true
    }

    /// The ask for `ticket` came to nothing (no answer, or an error).
    pub fn failed(&mut self, ticket: Ticket) {
        if self.out == Some(ticket) {
            self.out = None;
        }
    }

    /// An own change to the list was made here and is on its way to the server (or held
    /// until it can be sent).
    pub fn changing(&mut self) {
        self.changing += 1;
    }

    /// The server has answered an own change: done or refused.
    pub fn changed(&mut self) {
        self.changing = self.changing.saturating_sub(1);
        self.serial += 1;
        self.settled = self.serial;
    }

    /// An own change the kept copy cannot draw by itself (songs added to a playlist; an edit
    /// the server carried out against a newer list) was taken by the server at `now_ms`: no
    /// reading from then or before counts as fresh. The list is asked for again when next
    /// opened or brought to the front, and at the next check while it is on screen.
    pub fn outdated(&mut self, now_ms: u64) {
        self.outdated_at_ms = Some(self.outdated_at_ms.map_or(now_ms, |at| at.max(now_ms)));
        if self.read_at_ms.is_some_and(|read| read <= now_ms) {
            self.read_at_ms = None;
        }
        self.again = true;
    }

    /// Own changes still on their way.
    pub fn in_flight(&self) -> u32 {
        self.changing
    }
}

/// What a like or unlike does to Liked songs, given the ids in the list as kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Edit {
    /// Nothing to do.
    Nothing,
    /// Put the song in at this place.
    Insert(usize),
    /// Take out the songs at these places (every copy), highest first.
    Remove(Vec<usize>),
}

/// Where a like or unlike made here goes in Liked songs. A like goes first (it is the newest,
/// and a list in the server's order has the newest first), unless the song is there already.
/// An unlike takes out every copy of it.
pub fn like_edit<S: AsRef<str>>(ids: &[S], id: &str, liked: bool) -> Edit {
    let at: Vec<usize> = ids.iter().enumerate().filter(|(_, other)| other.as_ref() == id).map(|(at, _)| at).collect();
    match (liked, at.is_empty()) {
        (true, true) => Edit::Insert(0),
        (false, false) => Edit::Remove(at.into_iter().rev().collect()),
        _ => Edit::Nothing,
    }
}

/// Where the row first in view should be after a list changed under it, so what the person is
/// looking at stays where it was: the same song's new place, as rows in the order shown.
///
/// `first` is the place in `old` of the row at the top of the view. If that song is gone, the
/// next one after it that is still there is followed, else the row after the one before.
/// Returns None when nothing of the old list is left (the place is then left as it is).
pub fn kept_place<S: AsRef<str>>(old: &[S], new: &[S], first: usize) -> Option<usize> {
    let place = |id: &str| new.iter().position(|other| other.as_ref() == id);
    // Which copy of a song that is in the list twice: the same count of copies above it.
    let place_of = |at: usize| {
        let id = old.get(at)?.as_ref();
        let nth = old[..at].iter().filter(|other| other.as_ref() == id).count();
        new.iter().enumerate().filter(|(_, other)| other.as_ref() == id).nth(nth).map(|(at, _)| at).or_else(|| place(id))
    };
    if first >= old.len() {
        return None;
    }
    // (A song gone from the top of the view: the one that came up into its place stays.)
    if let Some(new_at) = (first..old.len()).find_map(place_of) {
        return Some(new_at);
    }
    (0..first).rev().find_map(|at| place_of(at).map(|new_at| new_at + 1))
}

/// The places in `ids` of the songs in `chosen`, for a selection to follow its songs when the
/// list changes under it. A song in the list twice keeps the copies chosen, counted from the
/// top.
pub fn places_of<S: AsRef<str>>(ids: &[S], chosen: &[(String, usize)]) -> Vec<usize> {
    let mut places = Vec::new();
    for (id, nth) in chosen {
        if let Some((at, _)) = ids.iter().enumerate().filter(|(_, other)| other.as_ref() == id).nth(*nth) {
            places.push(at);
        }
    }
    places.sort_unstable();
    places.dedup();
    places
}

/// The songs at `rows` of `ids`, as [`places_of`] takes them: each id with which copy it is.
pub fn chosen_at<S: AsRef<str>>(ids: &[S], rows: impl IntoIterator<Item = usize>) -> Vec<(String, usize)> {
    rows.into_iter()
        .filter_map(|row| {
            let id = ids.get(row)?.as_ref();
            let nth = ids[..row].iter().filter(|other| other.as_ref() == id).count();
            Some((id.to_string(), nth))
        })
        .collect()
}

#[cfg(test)]
mod tests;
