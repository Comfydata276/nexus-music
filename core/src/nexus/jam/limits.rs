//! Every bound of a Jam in one place (the plan's table, less the row that waits for a later
//! decision), and the two counters that hold them.

use super::Time;
use std::collections::VecDeque;

pub const MINUTE: Time = 60_000;

// The app line.
/// The whole envelope from the app, and the state inside it.
pub const FROM_HOST_MAX: usize = 36 * 1024;
pub const HOST_VIEW_MAX: usize = 32 * 1024;
/// What the server sends the host in one frame.
pub const TO_HOST_MAX: usize = 8 * 1024;
/// The server's slot for a line's unsent Jam frames.
pub const SLOT_FRAMES: usize = 16;
pub const SLOT_BYTES: usize = 64 * 1024;
/// What is written to the line since it was last heard from: past it, Jam frames wait until it
/// is. Far less than a connection holds on its way, so that a device that has stopped reading
/// is never found to have by a Jam frame.
pub const HOST_UNHEARD_MAX: usize = 32 * 1024;
/// What the app may send a second, after its ordinary frames.
pub const HOST_FRAMES_PER_SECOND: usize = 2;
/// What the server asks of the host in any second, each of which the app answers with a frame
/// more, in its own time: a device whose volume keys are held from another sends at most fifteen
/// of its own (`docs/applied-player-phone-contract.md`) beside a sign of life and a report of the
/// sound, and the line is closed at the twenty-first (`host::pace`).
pub const HOST_ASKED_PER_SECOND: usize = 3;

// The guest socket.
pub const FROM_GUEST_MAX: usize = 2 * 1024;
/// `{"steer":{"do":{"seek":{…}}}}` is the deepest a guest says.
pub const FROM_GUEST_DEPTH: usize = 4;
pub const GUEST_FRAMES_PER_SECOND: usize = 4;
pub const GUEST_VIEW_MAX: usize = 40 * 1024;
/// Everything waiting for one guest, the frame being written included.
pub const GUEST_OUT_MAX: usize = 192 * 1024;
pub const BEAT_MS: Time = 25_000;
pub const GUEST_SILENT_MS: Time = 60_000;
pub const JOIN_WITHIN_MS: Time = 5_000;

// A member.
pub const MEMBER_PICKS: usize = 5;
pub const MEMBER_CHANGES_PER_MINUTE: u32 = 10;
pub const MEMBER_CHANGES_AT_ONCE: u32 = 2;
pub const MEMBER_SEARCHES_PER_MINUTE: usize = 12;
/// Play, pause, skip, back, jump and seek: a share of their own, so that a person can pause and
/// skip freely beside what they add and move.
pub const MEMBER_STEERS_PER_MINUTE: u32 = 12;
pub const MEMBER_STEERS_AT_ONCE: u32 = 3;
/// The whole state is asked for again no more often than this.
pub const READ_EVERY_MS: Time = 1_000;
pub const OUTCOMES_KEPT: usize = 32;
pub const OUTCOMES_FOR_MS: Time = 2 * MINUTE;
/// A member whose numbers get this far joins again. Far inside what a browser counts exactly.
pub const NUMBERS_END: u64 = 1 << 40;

// A Jam.
pub const PLACES: usize = 20;
pub const PICKS: usize = 40;
/// The first stretch of the queue ahead that the guests are shown; the rest is counted.
pub const QUEUE_SHOWN: usize = 100;
/// Skip, back and jump, over all the guests of a Jam: ten presses a second become this.
pub const SKIPS_PER_MINUTE: usize = 20;
pub const CLEARS_PER_MINUTE: usize = 2;
pub const JOINS_PER_MINUTE: usize = 40;
/// Names of people who have left are kept for their picks; past this many, only for those.
pub const NAMES_KEPT: usize = 256;
pub const CHANGES_PER_MINUTE: usize = 60;
pub const SEARCHES_PER_MINUTE: usize = 45;
pub const CHANGES_WAITING: usize = 8;
pub const CHANGE_WITHIN_MS: Time = 5_000;
pub const SEARCHES_OUT: usize = 4;

// The server.
pub const JAMS: usize = 8;
pub const GUESTS: usize = 64;
pub const OPENINGS: usize = 8;
/// An opening is not closed for another by the same link before this: long enough for a slow
/// network to bring its first message.
pub const OPENING_KEPT_MS: Time = 1_500;
pub const ATTEMPTS_PER_MINUTE: usize = 240;
pub const ALL_JOINS_PER_MINUTE: usize = 120;
pub const ALL_CHANGES_PER_MINUTE: usize = 240;
pub const ALL_SEARCHES_PER_MINUTE: usize = 180;

// A search.
pub const QUERY_CHARS: usize = 64;
pub const QUERY_BYTES: usize = 192;
pub const FOUND_MAX: usize = 10;
pub const FOUND_BYTES: usize = 8 * 1024;
pub const SEARCH_WITHIN_MS: Time = 2_000;
pub const SETS_KEPT: usize = 2;
pub const SET_FOR_MS: Time = 60_000;

// A run.
pub const DRAFT_FOR_MS: Time = 30_000;
pub const QUIET_MS: Time = 15 * MINUTE;
pub const LASTS_MS: Time = 12 * 60 * MINUTE;
pub const FREEZE_MS: Time = 20_000;
/// Since the host's last word, on a line that is there or not: the whole of [`GRACE_MS`] even for
/// one that went just before the next word was due.
pub const EXPIRE_MS: Time = GRACE_MS + PULSE_MS;
/// How long a Jam waits for its host once the line has gone. The app and the server both count it.
/// A line that is refused outright is tried again at least every eight seconds of it
/// (`nexus::line::REOPEN_JAM_MS`). (How long the music stays the device's own is another rule, and
/// shorter: `nexus::host::AWAY_MS`.)
pub const GRACE_MS: Time = 70_000;
pub const PULSE_MS: Time = 10_000;

// A history.
/// What one Jam may leave in the server's data. Past so many people only those already written
/// are followed; past so many events nothing more of that Jam is.
pub const HISTORY_PEOPLE: u64 = 1_000;
pub const HISTORY_EVENTS: u64 = 4_000;
/// What the host says of it in one message, and holds while there is no room for one.
pub const NOTES_IN_ONE: usize = 8;
pub const NOTES_HELD: usize = 64;

// Text.
pub const NAME_CHARS: usize = 24;
pub const NAME_BYTES: usize = 96;
pub const SHOWN_CHARS: usize = 120;
pub const SHOWN_BYTES: usize = 240;

/// The largest whole number a browser holds exactly.
pub const WHOLE_MAX: u64 = (1 << 53) - 1;

/// At most `limit` in any `span`: the times of those counted, so never more than `limit` of
/// them, and room comes back as each grows old.
#[derive(Debug, Clone)]
pub struct Window {
    limit: usize,
    span: Time,
    times: VecDeque<Time>,
}

impl Window {
    pub fn new(limit: usize, span: Time) -> Self {
        Self { limit, span, times: VecDeque::new() }
    }

    /// How many more would be taken now.
    pub fn left(&mut self, now: Time) -> usize {
        while self.times.front().is_some_and(|at| now.saturating_sub(*at) >= self.span) {
            self.times.pop_front();
        }
        self.limit.saturating_sub(self.times.len())
    }

    /// Whether one more would be taken now.
    pub fn open(&mut self, now: Time) -> bool {
        self.left(now) > 0
    }

    /// When there is next room, if at the last look there was none.
    pub fn opens(&self) -> Option<Time> {
        self.times.front().filter(|_| self.times.len() >= self.limit).map(|at| at + self.span)
    }

    pub fn take(&mut self, now: Time) -> bool {
        let open = self.open(now);
        if open {
            self.times.push_back(now);
        }
        open
    }
}

/// `at_once` together, and then one as each share of a minute passes.
#[derive(Debug, Clone)]
pub struct Bucket {
    every: Time,
    full: Time,
    /// What is in it, in milliseconds' worth.
    holds: Time,
    at: Time,
}

impl Bucket {
    pub fn new(per_minute: u32, at_once: u32, now: Time) -> Self {
        let every = MINUTE / Time::from(per_minute.max(1));
        let full = every * Time::from(at_once);
        Self { every, full, holds: full, at: now }
    }

    /// Whether one more would be taken now.
    pub fn open(&mut self, now: Time) -> bool {
        self.holds = self.full.min(self.holds.saturating_add(now.saturating_sub(self.at)));
        self.at = self.at.max(now);
        self.holds >= self.every
    }

    pub fn take(&mut self, now: Time) -> bool {
        let enough = self.open(now);
        if enough {
            self.holds -= self.every;
        }
        enough
    }
}
