//! What a device knows of a person's requests: the rows the server last gave, and the presses
//! still out. Everything that draws a request (the page, a mark in a search, the number beside
//! "Requests") draws from here, so that they agree.
//!
//! It knows of no window, thread, file or connection. The app makes the calls, and says when
//! they ended, `at_ms` on a clock that only goes on (also while the device sleeps); this says
//! what to send, when to look again, and what is shown meanwhile. (`now_ms` is the time of day.)

use super::many::Many;
use super::{FoundAlbum, FoundSong, Here, Own, Refusal, Row, RowId, Song, State, Trouble, What};
use crate::nexus::account::RequestId;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// What has arrived is shown on the page for this long.
pub const ARRIVED_SHOWN_MS: u64 = 14 * 24 * 60 * 60 * 1000;
/// Between two looks while the page is in front, for each page of the list the last one read:
/// a list with hundreds that couldn't be had is read less often.
pub const LOOK_MS: u64 = 10_000;
/// But no longer than this, however long the list.
pub const LOOK_LONGEST_MS: u64 = 60_000;
/// After a press or a change, answered or not: the server knows by then whether the song was
/// here all along, and what became of a press whose answer was lost.
pub const LOOK_AFTER_MS: u64 = 10_000;
/// Between two looks while anything else is in front.
pub const LOOK_ELSEWHERE_MS: u64 = 5 * 60 * 1000;
/// After this long without a look, returning to a search, artist or album page reads the list
/// again so marks made on another device are not stale.
pub const STALE_MARKS_MS: u64 = LOOK_MS;
/// Hard time limit for holding Play on a newly arrived album while waiting for the library
/// refresh (so nothing waits for ever, e.g. while offline or when scanning stalls).
pub const ALBUM_WAIT_MS: u64 = 60_000;
/// Maximum completed post-arrival library refreshes before stopping automatic rechecks on a
/// still-short album (ordinary album Play remains withheld while a known total is short).
pub const ALBUM_WAIT_LOOKS: u8 = 2;

/// How one thing that is not in the library stands with the person.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(tag = "mark", content = "row", rename_all = "snake_case")]
pub enum Mark {
    /// Not asked for: it can be.
    #[default]
    Free,
    /// Pressed, and not answered yet: no button.
    Asking,
    /// A tick that leads to the Requests page.
    Requested(RowId),
    /// It couldn't be had, or not all of it: pressing tries the same request again.
    TryAgain(RowId),
    /// It failed in a way that cannot be tried again (not allowed or unclear): shown without a
    /// retry button and skipped by batches.
    CannotAsk(RowId),
    /// It is in the library, or came while the app was open; the search that shows it may have
    /// been made before that.
    Here,
}

/// What a press sends.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Go {
    Ask(RequestId, What),
    Again(RowId),
}

/// How the server answered a single press ([`Known::pressed_row`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pressed {
    /// No matching press was out for this connection.
    Ignored,
    /// Already in the library: no request was needed.
    Here,
    /// Matched an open row already on this account (for example from another device).
    Reused,
    /// Made a new request for this press.
    Asked,
}

#[derive(Debug, Clone)]
struct Held {
    row: Row,
    /// The read or the press it was last heard in: an older one does not change it.
    turn: u64,
    /// It was seen here before it had arrived.
    awaited: bool,
}

#[derive(Debug)]
struct Press {
    what: What,
    id: RequestId,
    out: bool,
    /// Sent again after an unanswered attempt of this device's own press.
    retried: bool,
    /// Highest row id already known on this connection when this press was first made.
    seen: Option<RowId>,
}

/// What a list of songs still asks for, now that it was pressed ([`Known::left_of`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Left {
    /// These, in their order: they are asked about first ([`super::Question::songs`]). None:
    /// say [`super::NOTHING_LEFT`].
    Songs(Vec<What>),
    /// What was taken of the last list is not read yet: look at the list, and ask again when
    /// that has ended. Without an answer, say [`Trouble::sentence`].
    LookFirst,
    /// Say [`super::Note::still_asking`].
    StillAsking,
}

/// One look at the list, page by page: `mine` with this `before`, and [`super::Which::All`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Look {
    connection: u64,
    turn: u64,
    pub before: Option<RowId>,
    pages: u32,
}

/// The parts of the page, each with the newest first.
#[derive(Debug, Default, PartialEq)]
pub struct Parts<'a> {
    pub arrived: Vec<&'a Row>,
    pub coming: Vec<&'a Row>,
    pub missing: Vec<&'a Row>,
}

#[derive(Debug, Clone, Copy)]
struct AlbumWait {
    /// A library refresh must have started strictly after this generation.
    after_gen: u64,
    /// Monotonic clock (`at_ms`) when the arrival was observed.
    since_ms: u64,
    /// Completed post-arrival refreshes that still saw the album short.
    looks: u8,
}

#[derive(Debug, Default)]
pub struct Known {
    connection: u64,
    turn: u64,
    /// The look that is out. An older one's answer is not taken.
    looking: Option<u64>,
    rows: BTreeMap<RowId, Held>,
    /// Monotonic counter of library refreshes started on this connection.
    library_started: u64,
    /// Newly arrived albums whose Play is held until a post-arrival library refresh completes
    /// (and matches `row.of` when known), bounded by [`ALBUM_WAIT_LOOKS`] and [`ALBUM_WAIT_MS`].
    album_waits: BTreeMap<RowId, AlbumWait>,
    /// The end of the list has been seen: from then on a look goes only as far as it must.
    whole: bool,
    /// The newest row of the last look that was finished: a look that has not come down to it
    /// may have left some out.
    seen: Option<RowId>,
    /// The highest row id ever seen on this connection: any open row at or below it already
    /// existed before a fresh press.
    highest: Option<RowId>,
    /// The newest row of the look that is out.
    top: Option<RowId>,
    /// Presses out, and those that got no answer: pressed again they go as they were.
    presses: Vec<Press>,
    /// What the server had already when it was asked for (and its expected track total, if known):
    /// no request was made.
    had: Vec<(What, u32)>,
    /// Several asked for with one press, while calls of it are to be sent.
    many: Option<Many>,
    /// Those before it, until their rows are read.
    ended: Vec<Many>,
    /// Rows being taken off or tried again.
    changing: BTreeSet<RowId>,
    /// When the last look ended, and how many pages it read.
    looked: Option<(u64, u32)>,
    /// When the look that is out began.
    began: u64,
    /// When to look for what became of the last press or change. It stays until a look that
    /// began no sooner was answered.
    after: Option<u64>,
    /// How many looks have had no answer since one had.
    failures: u32,
    trouble: Option<Trouble>,
    /// The server said not to ask before this.
    held_until: u64,
}

impl Known {
    /// Nothing is carried from one connection (an account, or a server put back) to another.
    pub fn select(&mut self, connection: u64) {
        if self.connection != connection {
            *self = Self { connection, ..Self::default() };
        }
    }

    pub fn connection(&self) -> u64 {
        self.connection
    }

    /// Whether the list has been read to its end, and so "nothing asked for" can be said.
    pub fn ready(&self) -> bool {
        self.whole
    }

    /// Why the last look had no answer. What is known may be old.
    pub fn trouble(&self) -> Option<Trouble> {
        self.trouble
    }

    // ---- reading ---------------------------------------------------------------------------------

    /// A look at the list begins: the page is opened, somebody presses "Try again", or
    /// [`Known::look_in`] says it is time. None: one is out, or the server said to wait.
    pub fn look(&mut self, at_ms: u64) -> Option<Look> {
        if self.connection == 0 || self.looking.is_some() || at_ms < self.held_until {
            return None;
        }
        self.turn += 1;
        self.looking = Some(self.turn);
        self.began = at_ms;
        self.top = None;
        Some(Look { connection: self.connection, turn: self.turn, before: None, pages: 1 })
    }

    /// Returning to a page that shows request marks (search, artist or album): begins a look if
    /// the last completed look is at least [`STALE_MARKS_MS`] old, respecting exponential backoff
    /// after repeated failures. None: fresh, not yet read once (handled by [`Known::look_in`]),
    /// one is out, or held by the server.
    pub fn look_if_stale(&mut self, at_ms: u64) -> Option<Look> {
        let wait = match self.failures {
            0 => STALE_MARKS_MS,
            failures => LOOK_MS.saturating_mul(1 << (failures - 1).min(10)).min(LOOK_ELSEWHERE_MS).max(STALE_MARKS_MS),
        };
        let stale = self.looked.is_some_and(|(ended, _)| at_ms.saturating_sub(ended) >= wait);
        if !stale {
            return None;
        }
        self.look(at_ms)
    }

    /// The look ended with no answer: what is known stays.
    pub fn failed(&mut self, look: Look, trouble: Trouble, at_ms: u64) {
        if !self.is_out(look) {
            return;
        }
        self.looking = None;
        self.looked = Some((at_ms, look.pages));
        self.failures = self.failures.saturating_add(1);
        self.trouble = Some(trouble).filter(|trouble| *trouble != Trouble::Stopped);
        if let Trouble::Busy { wait_ms } = trouble {
            self.held_until = at_ms.saturating_add(wait_ms);
        }
    }

    /// One page of the list. Gives the next to read, if there is a reason to.
    pub fn took(&mut self, look: Look, rows: Vec<Row>, more: bool, at_ms: u64) -> Option<Look> {
        if !self.is_out(look) {
            return None;
        }
        let first = rows.first().map(|row| row.row);
        let last = rows.last().map(|row| row.row).filter(|_| more);
        self.top = self.top.max(first);
        // What stood in this stretch of the list and is not there now is gone; a row that was
        // changed here after the look began is newer than the look.
        let there: BTreeSet<RowId> = rows.iter().map(|row| row.row).collect();
        self.rows.retain(|id, held| {
            let covered = look.before.is_none_or(|before| *id < before) && last.is_none_or(|last| *id >= last);
            !covered || held.turn > look.turn || there.contains(id)
        });
        self.album_waits.retain(|id, _| self.rows.contains_key(id));
        for row in rows {
            // The press was taken, though its answer was lost. Pressed once more, when this has
            // been taken off, it is a new request.
            self.presses.retain(|press| press.out || !press.what.same(&row.what));
            self.put(row, look.turn, at_ms);
        }
        let further = last.filter(|last| look.before.is_none_or(|before| *last < before)).filter(|last| {
            !self.whole || self.seen.is_none_or(|seen| *last > seen)
                || self.rows.range(..*last).any(|(_, held)| held.row.state.open() || held.row.state.missing())
        });
        match further {
            Some(last) => Some(Look { before: Some(last), pages: look.pages.saturating_add(1), ..look }),
            None => {
                self.whole |= !more;
                self.seen = self.top;
                self.looking = None;
                self.looked = Some((at_ms, look.pages));
                (self.failures, self.trouble) = (0, None);
                self.after = self.after.filter(|after| *after > self.began);
                // What was asked for with one press has its rows now.
                self.ended.retain(|many| many.ended().is_none_or(|turn| turn >= look.turn));
                None
            }
        }
    }

    fn is_out(&self, look: Look) -> bool {
        self.connection == look.connection && self.looking == Some(look.turn)
    }

    fn put(&mut self, row: Row, turn: u64, at_ms: u64) {
        let before = self.rows.get(&row.row);
        if before.is_some_and(|held| held.turn > turn) {
            return;
        }
        let just_arrived = row.state == State::Here && before.is_some_and(|held| held.row.state != State::Here);
        let awaited = row.state != State::Here || before.is_some_and(|held| held.awaited);
        let id = row.row;
        let is_album = matches!(row.what, What::Album(_));
        let is_here = row.state == State::Here;
        self.highest = self.highest.max(Some(id));
        self.rows.insert(id, Held { row, turn, awaited });
        if is_album && just_arrived {
            self.album_waits.entry(id).or_insert(AlbumWait { after_gen: self.library_started, since_ms: at_ms, looks: 0 });
        } else if !is_here {
            self.album_waits.remove(&id);
        }
    }

    /// Records that a library refresh has started; pass the returned generation to
    /// [`Known::library_read`] when that refresh completes.
    pub fn library_started(&mut self) -> u64 {
        self.library_started = self.library_started.saturating_add(1);
        self.library_started
    }

    /// The generation of the latest library refresh that has started.
    pub fn library_gen(&self) -> u64 {
        self.library_started
    }

    /// Holds Play for any arrived albums reported from [`super::Kept`] (for example after an app
    /// restart where `Known` did not see the earlier open state).
    pub fn wait_for_albums(&mut self, rows: &[Row], at_ms: u64) {
        for row in rows {
            if row.state == State::Here && matches!(row.what, What::Album(_)) {
                self.album_waits.entry(row.row).or_insert(AlbumWait {
                    after_gen: self.library_started,
                    since_ms: at_ms,
                    looks: 0,
                });
            }
        }
    }

    /// Whether any arrived album is currently waiting for a library refresh.
    pub fn has_album_waits(&self) -> bool {
        !self.album_waits.is_empty()
    }

    /// Whether this row is an arrived album waiting for the post-arrival library refresh.
    pub fn album_updating(&self, row: RowId) -> bool {
        self.album_waits.contains_key(&row)
    }

    /// Whether any arrived album matching `what` is currently waiting for the library refresh.
    pub fn album_updating_what(&self, what: &What) -> bool {
        self.album_waits.keys().any(|id| self.rows.get(id).is_some_and(|held| held.row.what.same(what)))
    }

    /// When the newest row (or an already-here press reply before `Mine`) for `what` is an arrived
    /// album whose known total is still short in `own`, returns the status line (for example
    /// `"4 of 12 songs on this PC"` or `"4 of 12 songs on this phone"`).
    pub fn album_short_line(&self, what: &What, own: &dyn Own, here: Here) -> Option<String> {
        self.rows.values().rev()
            .find(|held| held.row.what.same(what))
            .and_then(|held| held.row.short_line(own, here))
            .or_else(|| self.had.iter().rev()
                .find(|(had, _)| had.same(what))
                .and_then(|(had, of)| super::found::album_short(had, *of, own, here)))
    }

    /// Ends any album wait that has hit the [`ALBUM_WAIT_MS`] deadline. True: at least one ended.
    pub fn expire_album_waits(&mut self, at_ms: u64) -> bool {
        let before = self.album_waits.len();
        self.album_waits.retain(|_, wait| at_ms.saturating_sub(wait.since_ms) < ALBUM_WAIT_MS);
        self.album_waits.len() != before
    }

    /// A library refresh started at `refresh` has completed. Stops automatic checking for any
    /// waited album whose post-arrival refresh now shows all expected tracks (or whose check
    /// reached [`ALBUM_WAIT_LOOKS`] or [`ALBUM_WAIT_MS`]). True: at least one album is still short
    /// after a post-arrival refresh and wants another refresh.
    pub fn library_read(&mut self, refresh: u64, own: &dyn Own, at_ms: u64) -> bool {
        let mut wants_more = false;
        let started = self.library_started;
        let rows = &self.rows;
        self.album_waits.retain(|id, wait| {
            if at_ms.saturating_sub(wait.since_ms) >= ALBUM_WAIT_MS {
                return false;
            }
            let Some(held) = rows.get(id).filter(|held| held.row.state == State::Here) else {
                return false;
            };
            if refresh <= wait.after_gen {
                return true;
            }
            if held.row.ready_in(own) {
                return false;
            }
            wait.looks = wait.looks.saturating_add(1);
            if wait.looks >= ALBUM_WAIT_LOOKS {
                return false;
            }
            wait.after_gen = started.max(refresh);
            wants_more = true;
            true
        });
        wants_more
    }

    /// How long until it is time to look, 0 for now. None: not as things are; ask again when
    /// something changes (a page opened or left, a press or a look answered).
    ///
    /// `in_front`: the Requests page is. `waiting`: [`super::Kept::waiting`].
    ///
    /// - Once after a start or a sign-in, for the number beside "Requests" and what came since.
    /// - Once [`LOOK_AFTER_MS`] after a press or a change.
    /// - While the page is in front, every [`LOOK_MS`] for each page of the list read, up to
    ///   [`LOOK_LONGEST_MS`].
    /// - Elsewhere every [`LOOK_ELSEWHERE_MS`], and only while something is waited for.
    /// - With no answer: after 10 seconds, and twice as long each time up to 5 minutes.
    /// - Never before the time the server said to wait.
    pub fn look_in(&self, at_ms: u64, in_front: bool, waiting: bool) -> Option<u64> {
        if self.connection == 0 || self.looking.is_some() {
            return None;
        }
        let Some((ended, pages)) = self.looked else { return Some(self.held_until.saturating_sub(at_ms)) };
        let every = if !self.ended.is_empty() {
            0
        } else if in_front {
            LOOK_MS.saturating_mul(pages.into()).min(LOOK_LONGEST_MS)
        } else if waiting || self.on_their_way() > 0 {
            LOOK_ELSEWHERE_MS
        } else if self.seen.is_none() && !self.whole {
            0
        } else {
            u64::MAX
        };
        let next = ended.saturating_add(every).min(self.after.unwrap_or(u64::MAX));
        if next == u64::MAX {
            return None;
        }
        let again = match self.failures {
            0 => 0,
            failures => LOOK_MS.saturating_mul(1 << (failures - 1).min(10)).min(LOOK_ELSEWHERE_MS),
        };
        Some(next.max(ended.saturating_add(again)).max(self.held_until).saturating_sub(at_ms))
    }

    // ---- drawing ---------------------------------------------------------------------------------

    pub fn rows(&self) -> impl Iterator<Item = &Row> {
        self.rows.values().rev().map(|held| &held.row)
    }

    pub fn row(&self, id: RowId) -> Option<&Row> {
        self.rows.get(&id).map(|held| &held.row)
    }

    /// `now_ms`: the time of day, as in [`Row::arrived_ms`].
    pub fn parts(&self, now_ms: u64) -> Parts<'_> {
        let mut parts = Parts::default();
        for row in self.rows() {
            match row.state {
                State::Here if now_ms.saturating_sub(row.came_ms()) <= ARRIVED_SHOWN_MS => parts.arrived.push(row),
                State::Here | State::TakenBack => {}
                state if state.missing() => parts.missing.push(row),
                _ => parts.coming.push(row),
            }
        }
        // What waits for a check is first: it is the one thing here a person can move on.
        parts.coming.sort_by_key(|row| row.state != State::Check && row.held.is_empty());
        // (A song asked for last week can come after one of today's.)
        parts.arrived.sort_by_key(|row| std::cmp::Reverse((row.came_ms(), row.row)));
        parts
    }

    /// How many are on their way: the number beside "Requests".
    pub fn on_their_way(&self) -> usize {
        self.rows().filter(|row| row.state.open()).count()
    }

    /// A song of an album that is asked for is asked for with it.
    pub fn mark(&self, what: &What) -> Mark {
        let alone = self.mark_of(|other| other.same(what));
        let What::Song(Song { album_id: Some(album_id), .. }) = what else { return alone };
        if !matches!(alone, Mark::Free | Mark::TryAgain(_)) {
            return alone;
        }
        // (Where the album couldn't be had, or not all of it, the song can be asked for by itself;
        // and where it isn't out yet, the song may be out on a single.)
        match self.mark_of(|other| matches!(other, What::Album(album) if album.album_id == *album_id)) {
            Mark::Free | Mark::TryAgain(_) | Mark::CannotAsk(_) => alone,
            Mark::Requested(row) if self.row(row).is_some_and(|row| row.state == State::NotOut) => alone,
            with_album => with_album,
        }
    }

    fn mark_of(&self, it: impl Fn(&What) -> bool) -> Mark {
        let pressed = self.presses.iter().any(|press| press.out && it(&press.what));
        if pressed || self.many.iter().chain(&self.ended).any(|many| many.asks_for(&it)) {
            return Mark::Asking;
        }
        let without = || if self.had.iter().any(|(had, _)| it(had)) { Mark::Here } else { Mark::Free };
        // The newest request for it says how it stands.
        let Some(held) = self.rows.values().rev().find(|held| it(&held.row.what)) else { return without() };
        let id = held.row.row;
        match held.row.state {
            State::TakenBack if self.changing.contains(&id) => Mark::Asking,
            State::Here if held.awaited => Mark::Here,
            // Taken off; or here long ago, by the row, and yet the search says it is not.
            State::TakenBack | State::Here => without(),
            state if state.missing() => if self.changing.contains(&id) {
                Mark::Asking
            } else if held.row.retryable() {
                Mark::TryAgain(id)
            } else {
                Mark::CannotAsk(id)
            },
            _ => Mark::Requested(id),
        }
    }

    /// The same for something a search or a page found: what is in the library is here whatever
    /// was asked for.
    pub fn mark_song(&self, found: &FoundSong) -> Mark {
        if found.have { Mark::Here } else { self.mark(&What::Song(found.song.clone())) }
    }

    pub fn mark_album(&self, found: &FoundAlbum) -> Mark {
        if found.have { Mark::Here } else { self.mark(&What::Album(found.album.clone())) }
    }

    /// "Request the whole album", in the menu of a song: what it asks for. None: no such entry,
    /// as the album is here, asked for, or not known well enough.
    pub fn album_to_ask(&self, song: &Song) -> Option<What> {
        song.whole_album().map(What::Album).filter(|album| matches!(self.mark(album), Mark::Free | Mark::TryAgain(_)))
    }

    /// What "Request all 9 albums" asks for: the albums, not the singles and EPs, that are
    /// neither here nor asked for nor blocked from retry. It is offered where there are two or more.
    pub fn to_ask(&self, albums: &[FoundAlbum]) -> Vec<What> {
        albums.iter().filter(|album| !album.single && matches!(self.mark_album(album), Mark::Free | Mark::TryAgain(_)))
            .map(|album| What::Album(album.album.clone())).collect()
    }

    /// Non-single albums of an artist that [`Known::to_ask`] skips because their failed row
    /// cannot be tried again.
    pub fn skipped_albums(&self, albums: &[FoundAlbum]) -> Vec<String> {
        albums.iter().filter(|album| !album.single && matches!(self.mark_album(album), Mark::CannotAsk(_)))
            .map(|album| album.album.title.as_str().to_owned()).collect()
    }

    // ---- pressing --------------------------------------------------------------------------------

    /// The plus was pressed. None: it is asked for already, cannot be tried again, or that press
    /// is still out. A press that got no answer goes again as it was, so that nothing is asked
    /// for twice.
    pub fn press(&mut self, what: What, new_id: RequestId) -> Option<Go> {
        match self.mark(&what) {
            Mark::Asking | Mark::Requested(_) | Mark::Here | Mark::CannotAsk(_) => return None,
            Mark::TryAgain(row) => return self.change(row).then_some(Go::Again(row)),
            Mark::Free => {}
        }
        if let Some(press) = self.presses.iter_mut().find(|press| press.what.same(&what)) {
            press.out = true;
            press.retried = true;
            return Some(Go::Ask(press.id, press.what.clone()));
        }
        self.presses.push(Press { what: what.clone(), id: new_id, out: true, retried: false, seen: self.highest });
        Some(Go::Ask(new_id, what))
    }

    /// The answer to a press: the row made for it. True: it is in the library already, and no
    /// request was needed.
    pub fn pressed(&mut self, connection: u64, id: RequestId, row: Row, at_ms: u64) -> bool {
        self.pressed_row(connection, id, row, at_ms) == Pressed::Here
    }

    /// The answer to a press: whether it was ignored, already in the library, reused an open row
    /// already on this account, or created a new request.
    pub fn pressed_row(&mut self, connection: u64, id: RequestId, row: Row, at_ms: u64) -> Pressed {
        let Some((retried, seen)) = self.answered(connection, id, true, at_ms) else {
            return Pressed::Ignored;
        };
        if row.state == State::Here {
            self.highest = self.highest.max(Some(row.row));
            self.had.push((row.what, row.of));
            return Pressed::Here;
        }
        let reused = !retried && row.state.open()
            && (row.state != State::Asked || row.why.is_some() || seen.is_some_and(|seen| row.row <= seen));
        self.turn += 1;
        self.put(row, self.turn, at_ms);
        if reused { Pressed::Reused } else { Pressed::Asked }
    }

    /// A press that was turned down, or that got no answer.
    pub fn not_pressed(&mut self, connection: u64, id: RequestId, trouble: Trouble, at_ms: u64) {
        self.answered(connection, id, !trouble.may_have_been_taken(), at_ms);
    }

    fn answered(&mut self, connection: u64, id: RequestId, for_good: bool, at_ms: u64) -> Option<(bool, Option<RowId>)> {
        if self.connection != connection {
            return None;
        }
        let at = self.presses.iter().position(|press| press.id == id)?;
        let (retried, seen) = (self.presses[at].retried, self.presses[at].seen);
        if for_good {
            self.presses.remove(at);
        } else {
            self.presses[at].out = false;
        }
        self.after = Some(at_ms.saturating_add(LOOK_AFTER_MS));
        Some((retried, seen))
    }

    /// A row is to be taken off or tried again. False: that is being done already.
    pub fn change(&mut self, row: RowId) -> bool {
        self.rows.contains_key(&row) && self.changing.insert(row)
    }

    pub fn changing(&self, row: RowId) -> bool {
        self.changing.contains(&row)
    }

    /// The row as it is after the change; None: there was no answer, or no such change, and a
    /// look shows how it is.
    pub fn changed(&mut self, connection: u64, id: RowId, row: Option<Row>, at_ms: u64) {
        if self.connection != connection || !self.changing.remove(&id) {
            return;
        }
        self.after = Some(at_ms.saturating_add(LOOK_AFTER_MS));
        if let Some(row) = row {
            self.turn += 1;
            self.put(row, self.turn, at_ms);
        }
    }

    // ---- several at once ---------------------------------------------------------------------------

    /// All of an artist's albums, or a list of songs, asked for with one press. False: there is
    /// nothing to ask for, or calls of the press before are still to be sent: say
    /// [`super::Note::still_asking`]. Else send [`Known::many_call`], and after each answer the
    /// next, until there is none.
    pub fn press_many(&mut self, wants: Vec<What>, new_id: impl FnMut() -> Option<RequestId>) -> bool {
        if self.many.is_some() {
            return false;
        }
        let wants: Vec<What> = wants.into_iter().filter(|what| !matches!(self.mark(what), Mark::CannotAsk(_))).collect();
        self.many = Many::new(wants, new_id);
        self.many.is_some()
    }

    /// A list of songs was pressed: the ones that are neither on their way nor here nor blocked
    /// from retry. So a list longer than may be open at once is finished by pressing it again,
    /// when some have arrived. `own`: the app's own copy of the library. (The list itself is left
    /// as it is: which of its songs were taken is not known by their number.)
    pub fn left_of(&self, wants: &[What], own: &dyn Own) -> Left {
        if self.many.is_some() {
            return Left::StillAsking;
        }
        if !self.whole || !self.ended.is_empty() {
            return Left::LookFirst;
        }
        Left::Songs(self.partition_list(wants, own).0)
    }

    /// Titles of `wants` skipped by [`Known::left_of`] because their failed row cannot be tried
    /// again.
    pub fn skipped_of(&self, wants: &[What], own: &dyn Own) -> Vec<String> {
        if self.many.is_some() || !self.whole || !self.ended.is_empty() {
            return Vec::new();
        }
        self.partition_list(wants, own).1
    }

    /// Splits a list into `(left_to_ask, skipped_titles)`.
    fn partition_list(&self, wants: &[What], own: &dyn Own) -> (Vec<What>, Vec<String>) {
        // As `What::same` and `Known::mark` have it, but for a long list and many rows. By the
        // rows' states: a song that came before the app was opened is here, too.
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum Standing { Ask, Done, Skipped }
        type Name = (bool, String, String);
        fn name(what: &What) -> Name {
            (matches!(what, What::Song(_)), what.title().to_lowercase(), what.artist().to_lowercase())
        }
        fn id(what: &What) -> Option<(bool, &str)> {
            match what {
                What::Song(song) => song.recording_id.as_ref().map(|id| (true, id.as_str())),
                What::Album(album) => Some((false, album.album_id.as_str())),
            }
        }
        let mut ids: HashMap<(bool, &str), (RowId, Standing)> = HashMap::new();
        let mut names: HashMap<Name, (RowId, Standing)> = HashMap::new();
        let mut without_id: HashMap<Name, (RowId, Standing)> = HashMap::new();
        // (The newest is last, and says how it stands.)
        for (row, held) in &self.rows {
            let standing = if held.row.state.open() || held.row.state == State::Here {
                Standing::Done
            } else if held.row.state.missing() && !held.row.retryable() {
                Standing::Skipped
            } else {
                Standing::Ask
            };
            let what = &held.row.what;
            names.insert(name(what), (*row, standing));
            match id(what) {
                Some(id) => ids.insert(id, (*row, standing)),
                None => without_id.insert(name(what), (*row, standing)),
            };
        }
        let mut left = Vec::new();
        let mut skipped = Vec::new();
        for what in wants {
            if self.had.iter().any(|(had, _)| had.same(what))
                || self.presses.iter().any(|press| press.out && press.what.same(what))
                || what.own(own).is_some()
            {
                continue;
            }
            let newest = match id(what) {
                Some(id) => [ids.get(&id), without_id.get(&name(what))].into_iter().flatten().max_by_key(|(r, _)| *r),
                None => names.get(&name(what)),
            };
            match newest.map(|(_, standing)| *standing) {
                Some(Standing::Done) => {}
                Some(Standing::Skipped) => skipped.push(what.title().to_owned()),
                Some(Standing::Ask) | None => left.push(what.clone()),
            }
        }
        (left, skipped)
    }

    /// The `ask_many` to send now.
    pub fn many_call(&self) -> Option<(RequestId, Vec<What>)> {
        self.many.as_ref()?.call()
    }

    /// The answer to it. Gives how it went once it has ended: say it ([`Went::note`]), and look
    /// at the list. (What was asked for stays marked "Asking…" until its rows are read.)
    pub fn many_answered(&mut self, connection: u64, id: RequestId, answer: Result<u32, Trouble>, at_ms: u64) -> Option<super::Went> {
        if self.connection != connection {
            return None;
        }
        let turn = self.turn;
        let many = self.many.as_mut().filter(|many| many.call().is_some_and(|(sent, _)| sent == id))?;
        let went = many.answered(answer, turn)?;
        self.ended.extend(self.many.take().filter(|_| went.taken > 0));
        self.after = Some(at_ms.saturating_add(LOOK_AFTER_MS));
        Some(went)
    }

    /// Whether the last refusal of a look says this person cannot ask at all: the app looks
    /// again at who may.
    pub fn turned_away(&self) -> bool {
        matches!(self.trouble, Some(Trouble::Refused { reason: Refusal::SwitchedOff | Refusal::NotSetUp }))
    }
}

#[cfg(test)]
mod tests;
