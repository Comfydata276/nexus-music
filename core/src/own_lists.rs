//! Keeping the person's own lists up to date on screen: Liked songs and their playlists.
//!
//! These live on the music server, and other devices change them too. Nothing tells this
//! device when one does, so the list on screen is asked for again at chosen moments:
//!
//! * **opening it** (also Back and Forward): the kept copy is drawn at once and the server
//!   asked; if the last reading is under [`FRESH_MS`] old, it is asked once that reading is
//!   [`FRESH_MS`] old instead (so a change made meanwhile is still found);
//! * **the window coming to the front**, with the list on screen: the same; the side bar's
//!   playlists (on screen on every page) at most every [`SIDEBAR_EVERY_MS`];
//! * **while it stays on screen** in a window that is shown: at most once every
//!   [`LOOK_EVERY_MS`], at the time [`Lists::next_check_ms`] gives;
//! * **Ctrl+R**, and an own change the kept copy cannot draw (songs added, a rename).
//!
//! Nothing is asked while offline or cut off from the server, while the window is hidden,
//! minimised or in the tray, or for a list that is not on screen. At most one ask per list is
//! out at a time; one that has started and has had no answer for [`ASK_LOST_MS`] is taken to be
//! lost. A failed ask backs off, from [`LOOK_EVERY_MS`] doubling up to [`BACKOFF_MAX_MS`]; while
//! there is nothing of the list to show yet, it is first tried again sooner ([`FIRST_TRIES_MS`]).
//!
//! Every answer, whatever asked for it, passes one decision before anything is drawn, kept or
//! written ([`Lists::answered`], [`Lists::took`]): an answer from another account's turn, older
//! than one taken, asked before a fence (a rename; Offline mode switched on), or asked while an
//! own change was on its way, changes nothing anywhere. The copies written to memory and disk
//! are put in order the same way ([`Copies`]).
//!
//! Where a like goes in Liked songs and where the scroll place goes when a list changes under
//! it are here too ([`like_edit`], [`kept_place`]), so every app does them the same way.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

/// A list read less than this long ago is not asked for again at once on opening it, or when
/// the window comes to the front: it is asked for when the reading is this old instead, so a
/// change made meanwhile is still found.
pub const FRESH_MS: u64 = 5_000;
/// While a list is on screen it is asked for again at most this often.
pub const LOOK_EVERY_MS: u64 = 30_000;
/// The side bar's playlists (on screen on every page) are asked for when the window comes to
/// the front, at most this often. Nothing else asks for them by itself.
pub const SIDEBAR_EVERY_MS: u64 = 30_000;
/// The side bar's list of playlists, by the key the app knows it by.
pub const SIDEBAR: &str = "#playlists";
/// An ask that has started and has no answer after this long is taken to be lost, and another
/// may be made. (One not yet started, waiting for a thread, is never taken to be lost.)
pub const ASK_LOST_MS: u64 = 60_000;
/// A failed ask is not repeated by itself before [`LOOK_EVERY_MS`], doubling with each failure
/// in a row, up to this.
pub const BACKOFF_MAX_MS: u64 = 300_000;
/// While a list has not been read since the sign-in, and no copy of it is kept, there is nothing
/// on screen: the first failed asks are repeated by themselves after this long each. The ones
/// after wait as [`backoff_ms`] has it.
pub const FIRST_TRIES_MS: [u64; 3] = [2_000, 5_000, 15_000];
/// Said in place of the playlists while [`Lists::could_not_be_read`].
pub const PLAYLISTS_NOT_READ: &str = "Your playlists could not be read. Trying again.";
/// Kept for the app's check: how often at least it looks again (it arms its timer for
/// [`Lists::next_check_ms`], never later than this).
pub const CHECK_EVERY_MS: u64 = 5_000;

/// What has happened that might call for asking again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Moment {
    /// The list's page was opened, or gone back or forward to.
    Opened,
    /// The window came to the front with the list's page on screen (for the side bar: on any
    /// page).
    Front,
    /// The app's check came round ([`Lists::next_check_ms`]).
    Tick,
    /// An own change the kept copy cannot draw was taken by the server.
    Changed,
    /// The pointer rests on a link to a list that has no kept copy (a reading ahead of the
    /// click). Kept, never drawn.
    Hover,
    /// The person asked for it (Ctrl+R).
    Forced,
    /// The list the queue plays from, not on screen, has changed on the server (the side bar's
    /// reading says so): read for the queue to follow, in a shown window only.
    Playing,
    /// A heart is drawn that only Liked songs can tell (a song followed from another device
    /// carries no like): Liked songs is read in a shown window if it has not been read, and
    /// then at most every 30 s while such a heart is drawn (B1). Kept, not drawn unless on
    /// screen.
    Hearts,
    /// A peer sent a live playlist hint over the link (C72): read at once in a shown online
    /// window, defer to one trailing read while a read is already out, or ignore while an own
    /// edit is on its way (settlement reads afresh).
    Hint,
}

/// How things stand around the list at that moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Seen {
    /// The list's page is the one on screen.
    pub on_screen: bool,
    /// The window is shown and not minimised (not hidden in the tray).
    pub window_shown: bool,
    /// Offline mode is on, or the server can't be reached.
    pub offline: bool,
}

/// An ask that has been made, to hand back with its answer. It belongs to one account's turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ticket {
    turn: u64,
    number: u64,
    at_ms: u64,
    forced: bool,
}

impl Ticket {
    /// The account turn it was made under.
    pub fn turn(&self) -> u64 {
        self.turn
    }

    /// Whether this reading is one the person asked for (Ctrl+R, now or while another reading
    /// was out): it does all a Ctrl+R does (a page's suggestions are read again too).
    pub fn forced(&self) -> bool {
        self.forced
    }
}

/// A point in the account's own-list order, taken when an outside read (such as a download
/// sync) starts: [`Lists::may_keep`] accepts its answer only if no own change to the list is
/// still on its way and nothing has settled, fenced, or turned the account since.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mark {
    turn: u64,
    serial: u64,
}

#[derive(Debug, Clone, Copy)]
struct Out {
    ticket: Ticket,
    /// When its thread took it up: from then it is on the wire.
    started_ms: Option<u64>,
}

/// One list's readings, and the person's own changes to it on their way to the server.
#[derive(Debug, Clone, Default)]
struct Reads {
    /// When the reading now kept was asked for (or read from the disk with that age).
    read_at_ms: Option<u64>,
    /// There is something of it to show, however old: an answer was taken, or a copy is kept.
    to_show: bool,
    /// The ask still out (at most one).
    out: Option<Out>,
    /// The newest answer taken.
    taken: u64,
    /// Own changes sent and not yet answered (or held while offline).
    changing: u32,
    /// The serial at which the newest own change was answered.
    settled: u64,
    /// No answer asked at or before this serial is taken (a rename; an own change the kept
    /// copy cannot draw, taken by the server).
    fence: u64,
    /// An own change was taken by the server at this time: a copy from the disk from then or
    /// before does not have all of it.
    outdated_at_ms: Option<u64>,
    /// An answer was passed over, or the person asked while an ask was out: ask at the next
    /// check, whatever the reading's age.
    again: bool,
    /// The serial when the person last asked for a reading while one was out: only an answer
    /// asked after that settles it.
    wanted_after: u64,
    /// The person pressed Ctrl+R while a reading was out: the reading asked again for it does all
    /// a Ctrl+R does.
    forced_owed: bool,
    /// Opened or brought to the front within [`FRESH_MS`] of the reading: asked once it is that
    /// old.
    owed: bool,
    /// Failed asks in a row, and until when nothing is asked by itself.
    failures: u32,
    backoff_until_ms: Option<u64>,
    /// The server said the list is not there (a playlist deleted elsewhere).
    gone: bool,
}

impl Reads {
    /// How long nothing is asked by itself after the last failure.
    fn wait_ms(&self) -> u64 {
        if self.to_show {
            return backoff_ms(self.failures);
        }
        let first = FIRST_TRIES_MS.get(self.failures.saturating_sub(1) as usize).copied();
        first.unwrap_or_else(|| backoff_ms(self.failures - FIRST_TRIES_MS.len() as u32))
    }
}

/// Every list's readings for the account signed in: what to ask for and when, and which
/// answers to take. Every reading of a list (opening it, Ctrl+R, a first load and its second
/// part, a background look, a reading ahead of a click) goes through [`Lists::answered`] and
/// [`Lists::took`] before anything is drawn, kept in memory or written to disk.
#[derive(Debug, Clone, Default)]
pub struct Lists {
    turn: u64,
    /// Counts asks, settled changes and fences, so they can be put in order.
    serial: u64,
    /// No answer asked at or before this serial is taken: Offline mode was switched on after.
    offline_fence: u64,
    reads: HashMap<String, Reads>,
}

impl Lists {
    pub fn new() -> Self {
        Self::default()
    }

    /// Another account's turn (a sign-in, a sign-out): nothing read or asked under the last one
    /// counts, and no answer to its asks is taken.
    pub fn new_turn(&mut self, turn: u64) {
        self.turn = turn;
        self.reads.clear();
    }

    pub fn turn(&self) -> u64 {
        self.turn
    }

    /// Whether `ticket` was made under the account signed in now.
    pub fn current(&self, ticket: Ticket) -> bool {
        ticket.turn == self.turn
    }

    fn reads(&mut self, key: &str) -> &mut Reads {
        self.reads.entry(key.to_string()).or_default()
    }

    /// The kept copy of `key` was read from the server at `at_ms` (a copy from the disk, say).
    pub fn kept_from(&mut self, key: &str, at_ms: u64) {
        let reads = self.reads(key);
        reads.to_show = true;
        if reads.outdated_at_ms.is_some_and(|outdated| at_ms <= outdated) {
            return;
        }
        if reads.read_at_ms.is_none_or(|read| at_ms > read) {
            reads.read_at_ms = Some(at_ms);
        }
    }

    /// How old the kept reading of `key` is, if there is one.
    pub fn age_ms(&self, key: &str, now_ms: u64) -> Option<u64> {
        self.reads.get(key)?.read_at_ms.map(|read| now_ms.saturating_sub(read))
    }

    /// Whether the server's list of playlists has been answered in this turn.
    /// Kept pages shown before the server answers never set this (BA14).
    pub fn sidebar_read(&self) -> bool {
        self.reads.get(SIDEBAR).is_some_and(|reads| reads.taken > 0)
    }

    /// Whether the last ask for `key` failed and there is nothing of it to show yet: say so
    /// (for the playlists, [`PLAYLISTS_NOT_READ`]) and not that it is empty. It is tried again by
    /// itself, so this holds until an answer is taken. While offline the app has its own words,
    /// and one that draws a copy it did not tell of ([`Lists::kept_from`]) says nothing.
    pub fn could_not_be_read(&self, key: &str) -> bool {
        self.reads.get(key).is_some_and(|reads| reads.failures > 0 && !reads.to_show && !reads.gone)
    }

    /// Whether to ask the server for `key` now; if so, the ask is made (one is out from now).
    pub fn ask(&mut self, key: &str, moment: Moment, now_ms: u64, seen: Seen) -> Option<Ticket> {
        if seen.offline || (moment == Moment::Hint && !seen.window_shown) {
            return None;
        }
        let sidebar = key == SIDEBAR;
        let serial = self.serial;
        let reads = self.reads(key);
        if reads.gone {
            return None;
        }
        let backing_off = reads.backoff_until_ms.is_some_and(|until| now_ms < until);
        if let Some(out) = reads.out {
            match out.started_ms {
                Some(started) if now_ms.saturating_sub(started) >= ASK_LOST_MS => reads.out = None,
                _ => {
                    // One out at a time. What the person asked for meanwhile is asked once it is in.
                    if matches!(moment, Moment::Forced | Moment::Changed) || (moment == Moment::Hint && !backing_off) {
                        reads.again = true;
                        reads.wanted_after = serial;
                    }
                    if moment == Moment::Forced {
                        reads.forced_owed = true;
                    }
                    return None;
                }
            }
        }
        if reads.changing > 0 {
            if moment == Moment::Changed {
                reads.again = true;
                reads.wanted_after = serial;
                return None;
            }
            if matches!(moment, Moment::Hint | Moment::Tick) {
                return None;
            }
        }
        let age = reads.read_at_ms.map(|read| now_ms.saturating_sub(read));
        let due = match moment {
            Moment::Forced => true,
            Moment::Hover => seen.window_shown && age.is_none() && !backing_off,
            _ if backing_off => false,
            Moment::Hint => true,
            // The side bar: when the window comes to the front or on the periodic check, at most
            // every 30 s, and after an own change to the playlists (one made while hidden is read
            // on coming back).
            _ if sidebar => match moment {
                Moment::Changed if !seen.window_shown => {
                    reads.again = true;
                    reads.wanted_after = serial;
                    false
                }
                Moment::Changed => true,
                Moment::Front | Moment::Tick => seen.window_shown && (reads.again || age.is_none_or(|age| age >= SIDEBAR_EVERY_MS)),
                _ => false,
            },
            Moment::Playing => seen.window_shown,
            Moment::Hearts => seen.window_shown && age.is_none_or(|age| age >= LOOK_EVERY_MS),
            _ if !seen.on_screen || !seen.window_shown => false,
            Moment::Opened | Moment::Front => {
                let fresh = age.is_some_and(|age| age < FRESH_MS);
                if fresh {
                    reads.owed = true;
                }
                !fresh
            }
            Moment::Changed => true,
            Moment::Tick => {
                reads.again || age.is_none_or(|age| age >= LOOK_EVERY_MS) || (reads.owed && age.is_some_and(|age| age >= FRESH_MS))
            }
        };
        due.then(|| self.asking(key, now_ms, moment == Moment::Forced))
    }

    fn asking(&mut self, key: &str, now_ms: u64, forced: bool) -> Ticket {
        self.serial += 1;
        let (turn, number) = (self.turn, self.serial);
        let reads = self.reads(key);
        let forced = forced || std::mem::take(&mut reads.forced_owed);
        let ticket = Ticket { turn, number, at_ms: now_ms, forced };
        reads.out = Some(Out { ticket, started_ms: None });
        reads.owed = false;
        ticket
    }

    pub fn reading(&self, key: &str, now_ms: u64) -> bool {
        self.reads.get(key).and_then(|r| r.out).is_some_and(|o| o.started_ms.is_none_or(|s| now_ms.saturating_sub(s) < ASK_LOST_MS))
    }

    /// Whether a reading of `key` is owed now (the person, or an own change, asked for one while
    /// one was out, or an answer was passed over) and nothing stands in its way: none is out and
    /// no own change is on its way. The app asks for it at once (A2-5).
    pub fn owed_now(&self, key: &str) -> bool {
        self.reads.get(key).is_some_and(|reads| reads.again && reads.out.is_none() && reads.changing == 0 && !reads.gone)
    }

    /// Whether the reading owed for `key` is the person's: a Ctrl+R pressed while one was out.
    /// It is asked as a Ctrl+R is, whatever the back-off (R2).
    pub fn owed_forced(&self, key: &str) -> bool {
        self.owed_now(key) && self.reads.get(key).is_some_and(|reads| reads.forced_owed)
    }

    /// When a reading owed for `key`, held back by the back-off after a failed one, may be asked
    /// by itself: the app wakes then and asks it, without waiting for the person (R2). None if
    /// none is owed or nothing holds it back.
    pub fn owed_wake_ms(&self, key: &str, now_ms: u64) -> Option<u64> {
        let reads = self.reads.get(key).filter(|_| self.owed_now(key))?;
        reads.backoff_until_ms.filter(|&until| until > now_ms)
    }

    /// The ask for `ticket` has been taken up by its thread at `now_ms`: it is on the wire, and
    /// the reading it brings is the server's as of about then.
    pub fn started(&mut self, key: &str, ticket: Ticket, now_ms: u64) {
        if let Some(out) = self.reads.get_mut(key).and_then(|reads| reads.out.as_mut()).filter(|out| out.ticket == ticket) {
            out.started_ms = Some(now_ms);
        }
    }

    fn passed(&self, reads: &Reads, ticket: Ticket) -> bool {
        ticket.turn != self.turn || ticket.number <= reads.fence || ticket.number <= self.offline_fence || reads.gone
    }

    /// The answer to `ticket` for `key` is in. Returns whether to take it: draw it, keep it in
    /// memory and on disk, and hand it to the queue playing from it. An answer not taken
    /// changes nothing anywhere.
    ///
    /// Not taken: one from another account's turn; one older than one already taken; one asked
    /// before a fence (a rename, an own change the kept copy cannot draw, Offline mode switched
    /// on); one for a list the server said is gone; and one asked while an own change was on
    /// its way, or before one was answered, as it may not have it (the list is then asked for
    /// again at the next check).
    pub fn answered(&mut self, key: &str, ticket: Ticket) -> bool {
        if ticket.turn != self.turn {
            return false;
        }
        let started = {
            let reads = self.reads(key);
            match reads.out {
                Some(out) if out.ticket == ticket => {
                    reads.out = None;
                    out.started_ms
                }
                _ => None,
            }
        };
        let reads = &self.reads[key];
        if ticket.number <= reads.taken || self.passed(reads, ticket) {
            return false;
        }
        let reads = self.reads(key);
        if reads.changing > 0 || reads.settled > ticket.number {
            reads.again = true;
            return false;
        }
        reads.taken = ticket.number;
        if ticket.number > reads.wanted_after {
            reads.again = false;
        }
        reads.failures = 0;
        reads.backoff_until_ms = None;
        self.kept_from(key, started.unwrap_or(ticket.at_ms));
        true
    }

    /// Whether a second part of the answer to `ticket` is taken too: the first part was taken,
    /// and nothing since would have passed it over.
    pub fn took(&mut self, key: &str, ticket: Ticket) -> bool {
        let Some(reads) = self.reads.get(key) else { return false };
        if reads.taken != ticket.number || self.passed(reads, ticket) {
            return false;
        }
        let reads = self.reads(key);
        if reads.changing > 0 || reads.settled > ticket.number {
            reads.again = true;
            return false;
        }
        true
    }

    /// The ask for `ticket` came to nothing (no answer, or an error). Its slot is freed. Returns
    /// whether the failure counts: only one whose answer would have been taken, had it come,
    /// changes anything (the back-off, and what the person is shown or told); one that would
    /// have been passed over changes nothing.
    pub fn failed(&mut self, key: &str, ticket: Ticket, now_ms: u64) -> bool {
        if ticket.turn != self.turn {
            return false;
        }
        {
            let reads = self.reads(key);
            if reads.out.is_some_and(|out| out.ticket == ticket) {
                reads.out = None;
            }
        }
        let reads = &self.reads[key];
        if ticket.number <= reads.taken || self.passed(reads, ticket) {
            return false;
        }
        let reads = self.reads(key);
        if reads.changing > 0 || reads.settled > ticket.number {
            // As an answer would have been: passed over, and asked again.
            reads.again = true;
            return false;
        }
        reads.failures += 1;
        reads.backoff_until_ms = Some(now_ms.saturating_add(reads.wait_ms()));
        true
    }

    /// The server answered `ticket` saying the list is not there. Returns whether that is to be
    /// believed: an answer that would have been taken. The list is gone from then: nothing is
    /// asked for it, and no answer is taken.
    pub fn gone(&mut self, key: &str, ticket: Ticket) -> bool {
        if ticket.turn != self.turn {
            return false;
        }
        {
            let reads = self.reads(key);
            if reads.out.is_some_and(|out| out.ticket == ticket) {
                reads.out = None;
            }
        }
        let reads = &self.reads[key];
        if ticket.number <= reads.taken || self.passed(reads, ticket) || reads.changing > 0 || reads.settled > ticket.number {
            return false;
        }
        self.reads(key).gone = true;
        true
    }

    /// `key` was deleted here: nothing is asked for it from now, and no answer is taken.
    pub fn deleted(&mut self, key: &str) {
        let reads = self.reads(key);
        reads.gone = true;
        reads.out = None;
    }

    /// Whether the server has said `key` is gone.
    pub fn is_gone(&self, key: &str) -> bool {
        self.reads.get(key).is_some_and(|reads| reads.gone)
    }

    /// An own change to `key` was made here and is on its way to the server (or held until it
    /// can be sent).
    pub fn changing(&mut self, key: &str) {
        self.reads(key).changing += 1;
    }

    /// The server has answered an own change to `key`: done or refused.
    pub fn changed(&mut self, key: &str) {
        self.serial += 1;
        let serial = self.serial;
        let reads = self.reads(key);
        reads.changing = reads.changing.saturating_sub(1);
        reads.settled = serial;
    }

    /// An own change the kept copy cannot draw by itself (songs added to a playlist, a rename,
    /// an edit the server carried out against a newer list) was taken by the server at
    /// `now_ms`: no reading asked before now is taken, and none counts as fresh.
    pub fn outdated(&mut self, key: &str, now_ms: u64) {
        self.serial += 1;
        let serial = self.serial;
        let reads = self.reads(key);
        reads.fence = serial;
        reads.outdated_at_ms = Some(reads.outdated_at_ms.map_or(now_ms, |at| at.max(now_ms)));
        if reads.read_at_ms.is_some_and(|read| read <= now_ms) {
            reads.read_at_ms = None;
        }
        reads.again = true;
    }

    /// Offline mode was switched on (or off). On: nothing is asked, and no answer to an ask made
    /// before now is taken, wherever it is.
    pub fn offline(&mut self, on: bool) {
        if on {
            self.serial += 1;
            self.offline_fence = self.serial;
            for reads in self.reads.values_mut() {
                reads.out = None;
            }
        }
    }

    /// Own changes to `key` still on their way.
    pub fn in_flight(&self, key: &str) -> u32 {
        self.reads.get(key).map_or(0, |reads| reads.changing)
    }

    /// Takes a mark of the current account turn and order before an outside read starts
    /// (for [`Lists::may_keep`]).
    pub fn mark(&self) -> Mark {
        Mark { turn: self.turn, serial: self.serial }
    }

    /// Whether an answer from an outside read begun at `mark` may be kept as `key`'s copy:
    /// same account turn, the list is not gone, no own change to it is still on its way, and
    /// nothing has settled, outdated it, or switched Offline mode on since `mark`.
    /// Never alters `Lists`'s reading state.
    pub fn may_keep(&self, key: &str, mark: Mark) -> bool {
        if mark.turn != self.turn || self.offline_fence > mark.serial {
            return false;
        }
        let Some(reads) = self.reads.get(key) else {
            return true;
        };
        !reads.gone
            && reads.changing == 0
            && reads.settled <= mark.serial
            && reads.fence <= mark.serial
    }

    /// When the app is next to check whether `key` is due ([`Moment::Tick`]), if at all: never
    /// while it is not on screen in a shown window, offline, gone, nor while an own change is
    /// on its way.
    pub fn next_check_ms(&self, key: &str, now_ms: u64, seen: Seen) -> Option<u64> {
        if seen.offline || !seen.on_screen || !seen.window_shown {
            return None;
        }
        let Some(reads) = self.reads.get(key) else { return Some(now_ms) };
        if reads.gone || reads.changing > 0 {
            return None;
        }
        if let Some(out) = reads.out {
            return out.started_ms.map(|started| started.saturating_add(ASK_LOST_MS));
        }
        let every = if key == SIDEBAR { SIDEBAR_EVERY_MS } else { LOOK_EVERY_MS };
        let mut at = match reads.read_at_ms {
            None => now_ms,
            Some(read) if reads.again => read.min(now_ms),
            Some(read) if reads.owed => read.saturating_add(FRESH_MS),
            Some(read) => read.saturating_add(every),
        };
        if let Some(until) = reads.backoff_until_ms {
            at = at.max(until);
        }
        Some(at.max(now_ms))
    }
}

/// How long nothing is asked by itself after `failures` failed asks in a row: from
/// [`LOOK_EVERY_MS`], doubling, up to [`BACKOFF_MAX_MS`]. (A list never read is tried again sooner
/// at first: [`FIRST_TRIES_MS`]. A like's failed read-back waits the same.)
pub fn backoff_ms(failures: u32) -> u64 {
    LOOK_EVERY_MS.saturating_mul(1 << failures.saturating_sub(1).min(8)).min(BACKOFF_MAX_MS)
}

/// How long a playlist edit made here waits for the server before it is said not to have been
/// made (C66): counted from the press, whatever requests the edit makes on the way (an add's look
/// at what the playlist holds, then its write), so an add and a remove end in words by the same
/// limit. Inside the client's own wait for an answer (30 s), which no longer decides it.
pub const EDIT_LIMIT_MS: u64 = 20_000;

/// The playlist edits made here still waiting for the server (C66). Each ends once: by its
/// answer in time, or at its limit ([`EditLimits::due`]), when the app says it was not made and
/// puts back what it showed. An answer after that is not taken as the edit's: the playlist is
/// read again for what the server has, and nothing more is said.
#[derive(Debug, Clone, Default)]
pub struct EditLimits {
    serial: u64,
    /// The edits waiting, by number: when each one's limit passes.
    waiting: HashMap<u64, u64>,
    /// Of those, the adds: the playlist, and the songs on their way into it.
    adds: HashMap<u64, (String, Vec<String>)>,
    /// The songs said not to have been added, by playlist, until they are found in it after all.
    not_added: HashMap<String, Vec<String>>,
}

impl EditLimits {
    /// An edit pressed at `now_ms` starts to wait: its number.
    pub fn start(&mut self, now_ms: u64) -> u64 {
        self.serial += 1;
        self.waiting.insert(self.serial, now_ms.saturating_add(EDIT_LIMIT_MS));
        self.serial
    }

    /// Whether the edit `number` still waits: what it hears is its own (a step on the way, such
    /// as an add's look at the playlist, may carry on).
    pub fn waits(&self, number: u64) -> bool {
        self.waiting.contains_key(&number)
    }

    /// The edit `number` puts these songs into `playlist`, as far as is known now (an add's look at
    /// the playlist may find some there). Nothing once the edit has ended.
    pub fn adds(&mut self, number: u64, playlist: &str, songs: Vec<String>) {
        if self.waits(number) {
            self.adds.insert(number, (playlist.to_owned(), songs));
        }
    }

    /// The songs on their way into `playlist`: pressed here, and neither answered nor given up.
    pub fn being_added(&self, playlist: &str) -> Vec<String> {
        self.adds.values().filter(|(id, _)| id == playlist).flat_map(|(_, songs)| songs.iter().cloned()).collect()
    }

    /// An add of these songs to `playlist` ended with words that it was not made. The server may have
    /// done it all the same, or do it yet.
    pub fn said_not_added(&mut self, playlist: &str, songs: &[String]) {
        self.not_added.entry(playlist.to_owned()).or_default().extend(songs.iter().cloned());
    }

    /// These songs were added to `playlist` by a later add, answered in time.
    pub fn added(&mut self, playlist: &str, songs: &[String]) {
        self.found_added(playlist, songs.iter().map(String::as_str));
    }

    /// Whether any song of `listed`, a reading of `playlist`, was said not to have been added to it.
    /// Each is told once: later readings have nothing new in it.
    pub fn found_added<'a>(&mut self, playlist: &str, listed: impl Iterator<Item = &'a str>) -> bool {
        let Some(songs) = self.not_added.get_mut(playlist) else { return false };
        let before = songs.len();
        for id in listed {
            songs.retain(|song| !crate::ids::same(song, id));
        }
        let found = songs.len() < before;
        if songs.is_empty() {
            self.not_added.remove(playlist);
        }
        found
    }

    /// The edit's answer has come: true if in time (the edit ends with it); false if its limit
    /// already said it was not made (the answer is late: only the server's truth is read again).
    pub fn answered(&mut self, number: u64) -> bool {
        self.adds.remove(&number);
        self.waiting.remove(&number).is_some()
    }

    /// The edits whose limit has passed at `now_ms`, oldest first: each to be said not made,
    /// once. Their answers are not taken after this.
    pub fn due(&mut self, now_ms: u64) -> Vec<u64> {
        let mut due: Vec<u64> = self.waiting.iter().filter(|(_, at)| now_ms >= **at).map(|(number, _)| *number).collect();
        due.sort_unstable();
        for number in &due {
            self.adds.remove(number);
            self.waiting.remove(number);
        }
        due
    }

    /// When the next limit passes, if any edit waits.
    pub fn next_ms(&self) -> Option<u64> {
        self.waiting.values().min().copied()
    }

    /// Another account's turn: no edit of the last one is answered or said to have failed.
    pub fn forget(&mut self) {
        self.adds.clear();
        self.not_added.clear();
        self.waiting.clear();
    }
}

/// Playlist row removals waiting on the server (C71 R3), keyed by their [`EditLimits`] number.
/// Each entry holds the playlist id, the song occurrences `(song_id, occurrence)` waiting to be
/// removed, and whether Ctrl+Z was pressed to undo that remove once confirmed (C71 M1).
#[derive(Debug, Clone, Default)]
pub struct PendingRemovals {
    waiting: HashMap<u64, (String, Vec<(String, usize)>, bool)>,
}

impl PendingRemovals {
    /// Claims `chosen` on `playlist_id` under `number`, ignoring any song id already waiting on
    /// that playlist (C71 S1). Returns the newly claimed spots (empty if all were ignored).
    pub fn start(&mut self, number: u64, playlist_id: &str, chosen: Vec<(String, usize)>) -> Vec<(String, usize)> {
        let claimed: Vec<(String, usize)> = chosen
            .into_iter()
            .filter(|(song_id, _)| {
                !self.waiting.values().any(|(id, spots, _)| id == playlist_id && spots.iter().any(|(s, _)| s == song_id))
            })
            .collect();
        if !claimed.is_empty() {
            self.waiting.insert(number, (playlist_id.to_string(), claimed.clone(), false));
        }
        claimed
    }

    /// Ends the waiting removal `number`, returning its playlist id, spots, and whether Ctrl+Z
    /// was held for it.
    pub fn finish(&mut self, number: u64) -> Option<(String, Vec<(String, usize)>, bool)> {
        self.waiting.remove(&number)
    }

    /// Holds Ctrl+Z for the latest waiting removal across all playlists (C71 M1/F1). Returns
    /// whether any waiting removal took the shortcut.
    pub fn want_undo(&mut self) -> bool {
        let Some(&latest) = self.waiting.keys().max() else {
            return false;
        };
        if let Some(entry) = self.waiting.get_mut(&latest) {
            entry.2 = true;
            return true;
        }
        false
    }

    /// Row indices in `ids` currently waiting to be removed on `playlist_id`.
    pub fn pending_places<S: AsRef<str>>(&self, playlist_id: &str, ids: &[S]) -> HashSet<usize> {
        let mut all = Vec::new();
        for (id, spots, _) in self.waiting.values() {
            if id == playlist_id {
                all.extend(spots.iter().cloned());
            }
        }
        places_of(ids, &all).into_iter().collect()
    }

    /// Clears all waiting removals for a deleted playlist, returning their edit numbers.
    pub fn clear_playlist(&mut self, playlist_id: &str) -> Vec<u64> {
        let mut dropped: Vec<u64> = self
            .waiting
            .iter()
            .filter_map(|(&num, (id, _, _))| (id == playlist_id).then_some(num))
            .collect();
        dropped.sort_unstable();
        for num in &dropped {
            self.waiting.remove(num);
        }
        dropped
    }

    /// Another account's turn: drops all waiting removals.
    pub fn clear(&mut self) {
        self.waiting.clear();
    }
}

/// Coalesces and paces outgoing playlist hints after the music server confirms writes (C72).
#[derive(Debug, Clone, Default)]
pub struct PlaylistOutbox { pending: Option<crate::link::message::PlaylistHint>, since_ms: u64, last_sent: Option<u64> }

impl PlaylistOutbox {
    pub fn note(&mut self, id: Option<&str>, now_ms: u64) {
        let next = match id {
            Some(id) if crate::link::command::id_ok(id) => crate::link::message::PlaylistHint::Ids(vec![id.to_string()]),
            _ => crate::link::message::PlaylistHint::All,
        };
        self.pending = Some(match self.pending.take() {
            None => { self.since_ms = now_ms; next }
            Some(old) => old.merge(next),
        });
    }

    fn ready_ms(&self) -> u64 {
        let at = self.since_ms.saturating_add(crate::likes::LIKE_COALESCE_MS);
        self.last_sent.map_or(at, |last| at.max(last.saturating_add(1_000)))
    }

    pub fn take(&mut self, now_ms: u64, peer_count: usize) -> Option<crate::link::message::PlaylistHint> {
        self.pending.as_ref()?;
        if peer_count == 0 || now_ms.saturating_sub(self.since_ms) > crate::likes::LIKE_EXPIRE_MS { self.pending = None; return None; }
        if now_ms < self.ready_ms() { return None; }
        self.last_sent = Some(now_ms);
        self.pending.take()
    }

    pub fn next_ms(&self, now_ms: u64) -> Option<u64> { self.pending.as_ref().map(|_| self.ready_ms().max(now_ms)) }
    pub fn clear(&mut self) { self.pending = None; }
}

/// Keys to ask on a received playlist hint: always [`SIDEBAR`], plus the open and/or playing
/// playlist if named by `hint` (at most three keys).
pub fn playlist_hint_keys(hint: &crate::link::message::PlaylistHint, on_screen: Option<&str>, playing: Option<&str>) -> Vec<String> {
    let matches = |key: &str| match (key.strip_prefix("playlist:"), hint) {
        (Some(_), crate::link::message::PlaylistHint::All) => true,
        (Some(id), crate::link::message::PlaylistHint::Ids(ids)) => ids.iter().any(|h| h == id),
        _ => false,
    };
    let mut keys = vec![SIDEBAR.to_string()];
    for candidate in [on_screen, playing].into_iter().flatten() {
        if matches(candidate) && !keys.iter().any(|k| k == candidate) { keys.push(candidate.to_string()); }
    }
    keys
}

/// The order of every copy of a list written to memory or disk, keyed by what the copy belongs
/// to: the account (its folder of kept pages, the same after signing out and back in) and the
/// list. Each write is handed a number before it is queued, and made only if no newer one was
/// handed over since; a list taken out (deleted, or dropped) refuses every write queued before;
/// and a copy read from the disk is taken only if nothing has been handed over since the read
/// began and every copy handed over is on the disk ([`Copies::read_fits`]). Shared with the
/// thread that writes the copies.
#[derive(Debug, Clone, Default)]
pub struct Copies(Arc<Mutex<HashMap<(String, String), Slot>>>);

#[derive(Debug, Clone, Copy, Default)]
struct Slot {
    newest: u64,
    /// The newest number whose write (or removal) has been made on the disk.
    written: u64,
    retired: bool,
}

impl Copies {
    fn slots(&self) -> std::sync::MutexGuard<'_, HashMap<(String, String), Slot>> {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// A number for a copy of `key` about to be written, or None if the list was retired (a
    /// deleted playlist: no copy of it is made again).
    pub fn hand(&self, owner: &str, key: &str) -> Option<u64> {
        let mut slots = self.slots();
        let slot = slots.entry((owner.to_string(), key.to_string())).or_default();
        if slot.retired {
            return None;
        }
        slot.newest += 1;
        Some(slot.newest)
    }

    /// Whether the copy numbered `number` is still the newest of `key`: only then is it written.
    pub fn newest(&self, owner: &str, key: &str, number: u64) -> bool {
        self.slots().get(&(owner.to_string(), key.to_string())).is_some_and(|slot| !slot.retired && slot.newest == number)
    }

    /// The write (or removal) numbered `number` of `key` was made on the disk.
    pub fn wrote(&self, owner: &str, key: &str, number: u64) {
        let mut slots = self.slots();
        let slot = slots.entry((owner.to_string(), key.to_string())).or_default();
        slot.written = slot.written.max(number);
    }

    /// The copies of `key` are dropped: every write queued before now is skipped. Returns the
    /// fence's own number: a removal of the copy on disk queued with it is made only while
    /// [`Copies::newest`] holds for it (no newer copy handed over since).
    pub fn fence(&self, owner: &str, key: &str) -> u64 {
        let mut slots = self.slots();
        let slot = slots.entry((owner.to_string(), key.to_string())).or_default();
        slot.newest += 1;
        slot.newest
    }

    /// [`Copies::fence`] for every list of the owner whose key starts with `prefix` and has had
    /// a copy handed over: each with its fence's number.
    pub fn fence_prefix(&self, owner: &str, prefix: &str) -> Vec<(String, u64)> {
        let mut slots = self.slots();
        let mut fenced: Vec<(String, u64)> = slots
            .iter_mut()
            .filter(|((of, key), _)| of == owner && key.starts_with(prefix))
            .map(|((_, key), slot)| {
                slot.newest += 1;
                (key.clone(), slot.newest)
            })
            .collect();
        fenced.sort();
        fenced
    }

    /// `key` is gone for good (a deleted playlist): nothing queued before or handed after is
    /// written, and no copy of it is read from the disk.
    pub fn retire(&self, owner: &str, key: &str) {
        self.slots().entry((owner.to_string(), key.to_string())).or_default().retired = true;
    }

    /// A read of the copy of `key` on the disk is beginning: the number to hand back to
    /// [`Copies::read_fits`] with what it read.
    pub fn reading(&self, owner: &str, key: &str) -> u64 {
        self.slots().get(&(owner.to_string(), key.to_string())).map_or(0, |slot| slot.newest)
    }

    /// Snapshots the newest copy numbers for every list of `owner` whose key starts with `prefix`
    /// before an off-thread read of those kept pages begins, for [`Copies::read_fits`].
    pub fn reading_prefix(&self, owner: &str, prefix: &str) -> HashMap<String, u64> {
        self.slots()
            .iter()
            .filter(|((of, key), _)| of == owner && key.starts_with(prefix))
            .map(|((_, key), slot)| (key.clone(), slot.newest))
            .collect()
    }

    /// Whether a copy read from the disk, begun at `seen`, may be taken (kept in memory and
    /// drawn): nothing handed over or dropped since, every copy handed over already on the disk,
    /// and the list not retired. Else the disk may hold an older copy than the newest known.
    pub fn read_fits(&self, owner: &str, key: &str, seen: u64) -> bool {
        self.slots().get(&(owner.to_string(), key.to_string())).is_none_or(|slot| {
            !slot.retired && slot.newest == seen && slot.written >= slot.newest
        })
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
/// (One pass over the list: a large selection in a long list stays quick, B6.)
pub fn places_of<S: AsRef<str>>(ids: &[S], chosen: &[(String, usize)]) -> Vec<usize> {
    if chosen.is_empty() {
        return Vec::new();
    }
    let wanted: HashSet<&str> = chosen.iter().map(|(id, _)| id.as_str()).collect();
    let mut copies: HashMap<&str, Vec<usize>> = HashMap::new();
    for (at, id) in ids.iter().enumerate() {
        if let Some(&id) = wanted.get(id.as_ref()) {
            copies.entry(id).or_default().push(at);
        }
    }
    let mut places: Vec<usize> =
        chosen.iter().filter_map(|(id, nth)| copies.get(id.as_str()).and_then(|at| at.get(*nth)).copied()).collect();
    places.sort_unstable();
    places.dedup();
    places
}

/// The songs at `rows` of `ids`, as [`places_of`] takes them: each id with which copy it is.
/// (One pass over the list, B6.)
pub fn chosen_at<S: AsRef<str>>(ids: &[S], rows: impl IntoIterator<Item = usize>) -> Vec<(String, usize)> {
    let rows: Vec<usize> = rows.into_iter().filter(|&row| row < ids.len()).collect();
    let Some(&last) = rows.iter().max() else { return Vec::new() };
    // Which copy of its song each row is, counted from the top.
    let mut seen: HashMap<&str, usize> = HashMap::new();
    let nth: Vec<usize> = ids[..=last]
        .iter()
        .map(|id| {
            let count = seen.entry(id.as_ref()).or_default();
            *count += 1;
            *count - 1
        })
        .collect();
    rows.into_iter().map(|row| (ids[row].as_ref().to_string(), nth[row])).collect()
}

/// The height of a song's row on a list page (ui/pages.slint, `TrackListPage.row-height`).
pub const ROW_HEIGHT: f32 = 56.0;
/// The play and filter controls, stuck to the top of a list page once its cover has scrolled
/// away (ui/pages.slint: the bar is 72 px).
pub const BAR_HEIGHT: f32 = 72.0;
/// What lies between the cover and the first row (ui/pages.slint: `header-height` is the
/// cover's height + 72 + 36 + 8): the controls' room, the column heads and a gap.
pub const HEADER_TAIL: f32 = 72.0 + 36.0 + 8.0;

/// The first row the person can see on a list page scrolled down by `scrolled`, whose rows
/// start at `rows_top`: the first not wholly under the controls, which stick to the top once
/// the cover has scrolled away (B5). None while the view is above the rows.
pub fn first_visible_row(scrolled: f32, rows_top: f32) -> Option<usize> {
    let stuck = scrolled > rows_top - HEADER_TAIL;
    let top = scrolled + if stuck { BAR_HEIGHT } else { 0.0 };
    let below = top - rows_top;
    (below > 0.0).then(|| (below / ROW_HEIGHT).floor() as usize)
}

/// The playlists the side bar listed before and lists no longer (deleted elsewhere, or no
/// longer shared with this account): their pages and copies are retired (B4).
pub fn retired_playlists<S: AsRef<str>>(before: &[S], now: &[S]) -> Vec<String> {
    let now: HashSet<&str> = now.iter().map(AsRef::as_ref).collect();
    before.iter().map(AsRef::as_ref).filter(|id| !now.contains(id)).map(str::to_string).collect()
}

/// A playlist read whole says another name or count of songs than the side bar lists: the side
/// bar is to follow it (B4).
pub fn listing_differs(listed: Option<(&str, usize)>, read: (&str, usize)) -> bool {
    listed.is_some_and(|listed| listed != read)
}

/// A kept playlist page from disk, as the side bar considers it before the server's list is read.
#[derive(Debug, Clone)]
pub struct KeptPlaylist {
    pub playlist: crate::model::Playlist,
    /// How many songs the kept page itself holds.
    pub songs: usize,
    /// How old the file on disk is, in milliseconds (smaller is newer).
    pub age_ms: u64,
}

/// Builds the side bar's preliminary list of playlists from kept pages on disk until the server's
/// list is read (BA14): skips invalid entries and linking records, keeps the newest file per
/// playlist id, sets `song_count` from the kept page's songs, clears `songs`, and orders by id.
pub fn kept_sidebar_playlists(kept: Vec<KeptPlaylist>) -> Vec<crate::model::Playlist> {
    let mut by_id: HashMap<String, (u64, crate::model::Playlist)> = HashMap::new();
    for entry in kept {
        let mut playlist = entry.playlist;
        if playlist.id.is_empty() || playlist.name.is_empty() || !crate::playlists::page_may_be_kept(&playlist.comment) {
            continue;
        }
        playlist.song_count = u32::try_from(entry.songs).unwrap_or(u32::MAX);
        playlist.songs.clear();
        match by_id.entry(playlist.id.clone()) {
            std::collections::hash_map::Entry::Vacant(slot) => {
                slot.insert((entry.age_ms, playlist));
            }
            std::collections::hash_map::Entry::Occupied(mut slot) if entry.age_ms < slot.get().0 => {
                slot.insert((entry.age_ms, playlist));
            }
            _ => {}
        }
    }
    let mut out: Vec<crate::model::Playlist> = by_id.into_values().map(|(_, playlist)| playlist).collect();
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

/// The listed figures that decide whether a playlist's kept page is missing or out of date
/// (WIN-FIX-10): only its name and `changed` stamp, never its song count (Aurral's list counts
/// songs it hasn't got while the playlist itself leaves them out).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedMark {
    pub name: String,
    pub changed: String,
}

impl ListedMark {
    pub fn of(playlist: &crate::model::Playlist) -> Self {
        Self { name: playlist.name.clone(), changed: playlist.changed.clone() }
    }
}

/// Whether a listed playlist should be quietly read to keep its page for offline use (WIN-FIX-10):
/// - Empty ids and linking records are never kept.
/// - Already tried in this run at the same `(name, changed)` -> false (so a failing playlist is
///   not asked at every 30 s look).
/// - No kept page -> true.
/// - Kept page exists -> true when the listed name differs, or when the listed `changed` is
///   non-empty and differs from the kept `changed`. Empty `changed` means not known and never
///   re-reads an already-kept page. Song counts are never compared.
pub fn playlist_needs_keep(
    listed: &crate::model::Playlist,
    kept: Option<&crate::model::Playlist>,
    tried: Option<&ListedMark>,
) -> bool {
    if listed.id.is_empty() || !crate::playlists::page_may_be_kept(&listed.comment) {
        return false;
    }
    let mark = ListedMark::of(listed);
    if tried == Some(&mark) {
        return false;
    }
    let Some(kept) = kept else {
        return true;
    };
    if listed.name != kept.name {
        return true;
    }
    !listed.changed.is_empty() && listed.changed != kept.changed
}

#[cfg(test)]
mod tests;
