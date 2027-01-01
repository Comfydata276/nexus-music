//! Liked songs and the playlists, kept up to date on screen (C59).
//!
//! What to ask for and when, which answers to take, and which copies to write are decided in
//! `nexus_core::own_lists`; here they are asked for, drawn and kept:
//!
//! * Every reading of an own list goes one way ([`Controller::read_list`]): the first load, a
//!   reload with Ctrl+R, a look while it is on screen, a reading ahead of a click and the one
//!   the queue follows. Before anything is drawn, kept or handed to the queue its answer is
//!   put to the one decision (`Lists::answered`, and `Lists::took` for its later parts), and
//!   before that the account's turn is checked.
//! * Every copy written (memory and disk) is the newest for its account and list
//!   (`Copies`); a deleted playlist's is never written again, and a copy on disk is
//!   replaced whole or not at all. The copies on disk are read and written by one thread of
//!   their own, in order, never on the window's thread, whatever a list's length; a burst of
//!   changes is written once, as the last one left it ([`Controller::keep_list`]); and a copy
//!   read from the disk is taken only by the rule every writer goes by
//!   ([`Controller::read_kept`]).
//! * A like or unlike made here is drawn at once in Liked songs, on screen and in its kept
//!   copies ([`Controller::liked_here`]); any reading of Liked songs has the presses not yet on
//!   the server put over it.
//! * An answer is taken in without disturbing what the person is looking at: the song at the
//!   top of the view stays there, and the selection stays on its songs
//!   ([`Controller::take_list_in`]).

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use nexus_core::own_lists::{self as rule, Copies, Edit, Lists, Moment, Seen, Ticket, SIDEBAR};
use slint::{ComponentHandle as _, Model as _};

use super::{Controller, Route, file_name, let_go, post, read_page, store_page_within, with};
use crate::pool::Pool;
use crate::pages::PageData;
use crate::playlist_art::Figures;
use crate::subsonic::{ApiError, Playlist, Song};
use crate::ui;

/// Liked songs' key in the page cache.
pub(crate) const LIKED: &str = "liked";
/// The quickest the check comes round again, so a reading due "now" that is not asked (one is
/// on its way to its thread) cannot spin.
const LEAST_WAIT_MS: u64 = 250;
/// How long after a change to a list its copy on disk is written: changes made meanwhile go
/// into the one write (C59 A2-7).
const WRITE_AFTER_MS: u64 = 500;
/// The longest the end of the app waits for the copies still to be written.
const WRITE_WAIT_AT_EXIT: Duration = Duration::from_secs(10);

pub struct OwnLists {
    lists: RefCell<Lists>,
    /// When this PC last read or set each playlist's name (by id): a side bar listing asked
    /// before then does not put an older name over it (D4).
    named: RefCell<HashMap<String, Instant>>,
    /// What the server's list of playlists last said of each (by id), and how many songs the
    /// playlist itself had when it was read since.
    counted: RefCell<HashMap<String, (Figures, Option<u32>)>>,
    copies: Copies,
    /// The own list on screen, and whether it is drawn from a kept copy or a taken answer
    /// (not a hint or a blank panel): an answer is then taken in without a jump.
    shown: RefCell<Option<Shown>>,
    /// What is on screen is a kept copy, and the server hasn't said yet that it is so: a list kept
    /// downloaded isn't fetched by it (a flow's older songs are not to come again).
    older_copy: std::cell::Cell<bool>,
    timer: slint::Timer,
    epoch: Instant,
    /// The copies waiting to be written, by account and list: each the newest handed over,
    /// which is the one kept in memory (copied out of it only when written: B6).
    writes: RefCell<HashMap<(String, String), (PathBuf, u64)>>,
    write_timer: slint::Timer,
    /// When `write_timer` is due (the tests' loop runs no Slint timers: it writes then).
    write_due: std::cell::Cell<Option<Instant>>,
    /// The thread that reads and writes the copies on disk, one at a time and in order.
    disk: Pool,
    /// Looks, while a song followed from another device is on the player bar, whether Liked
    /// songs is to be read for its heart (B1).
    hearts_timer: slint::Timer,
    /// Wakes for the side bar's owed reading once the back-off allows (R2), and when.
    sidebar_wake: slint::Timer,
    sidebar_wake_ms: std::cell::Cell<Option<u64>>,
    /// True once `playlists_arrived` has replaced the side bar from the server in this turn.
    pub(super) sidebar_listed: std::cell::Cell<bool>,
    /// Last `Answer::Songs` received from Nexus for each playlist in this session, by key
    /// (`playlist:<id>`), so library-copy or playlist-song updates can re-run
    /// `recommended::shown` without another server call (9.7).
    recommended_answers: RefCell<HashMap<String, nexus_core::nexus::recommended::Answer>>,
    /// Token and playlist id of the single Recommended call currently in flight, if any
    /// (single-in-flight rule).
    recommended_in_flight: RefCell<Option<(u64, String)>>,
    /// At most one queued `(playlist_id, opening)` waiting behind `recommended_in_flight`.
    recommended_pending: RefCell<Option<(String, bool)>>,
    /// Monotonic token generator for Recommended calls.
    recommended_next: std::cell::Cell<u64>,
    /// Listed playlists already tried in this run, by id -> `(name, changed)` as listed when
    /// tried (WIN-FIX-10). Cleared on account switch and Clear cache so a failing playlist is
    /// not asked again at every 30 s sidebar look while unchanged.
    keep_tried: RefCell<HashMap<String, rule::ListedMark>>,
    /// True while one quiet listed-playlist fetch is in flight (strictly one at a time).
    keep_busy: std::cell::Cell<bool>,
    /// True after a network error stops the current round until the next `playlists_arrived`
    /// (or account switch / Clear cache).
    keep_stopped: std::cell::Cell<bool>,
    /// The playlist whose reading ended the last round with an error: the next begins after it,
    /// so one that always times out doesn't hold up the others.
    keep_after: RefCell<Option<String>>,
    /// The reads of copies on disk under way, by list.
    cold: RefCell<HashMap<String, Cold>>,
    /// Callers waiting on a read in `cold` (for example a playlist menu action), by list.
    cold_waiters: RefCell<HashMap<String, Vec<KeptWaiter>>>,
    /// The playlist edits made here still waiting on the server, each with what is done and
    /// said if it has not answered by the limit (C66), and when the next one is due.
    edit_limits: RefCell<rule::EditLimits>,
    pending_removes: RefCell<rule::PendingRemovals>,
    at_limit: RefCell<HashMap<u64, AtLimit>>,
    edit_timer: slint::Timer,
    edit_due_ms: std::cell::Cell<Option<u64>>,
    /// Moves the lists' clock on, in tests.
    #[cfg(test)]
    pub(crate) shift_ms: std::cell::Cell<u64>,
    /// How many copies have been written to disk, in tests.
    #[cfg(test)]
    pub(crate) disk_writes: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

/// What a playlist edit still waiting does and says at the limit.
pub(crate) type AtLimit = Box<dyn FnOnce(&Rc<Controller>)>;

/// A caller waiting on an in-flight disk read of a kept list.
type KeptWaiter = Box<dyn FnOnce(&Rc<Controller>, Option<PageData>)>;

/// The words a playlist edit ends in when the server has not answered by the limit (C66).
pub(crate) const NO_ANSWER: &str = "The server didn't answer in time.";

#[derive(Debug, Clone)]
struct Shown {
    key: String,
    drawn: bool,
    /// Where the page opens once drawn (a visit back keeps its place).
    scroll: f32,
    /// Its copy on disk is being read: the server is asked once that is in.
    waiting: bool,
    /// Whether this opening has sent (or queued) its `opening: true` Recommended ask.
    recommended_asked: bool,
}

/// A read of a copy on disk under way.
#[derive(Debug)]
struct Cold {
    owner: String,
    /// `Copies::reading` as it began.
    seen: u64,
    /// Changes made here meanwhile, put into it when it is in.
    edits: Vec<ListEdit>,
}

/// A change made here to an own list, put into every copy of it at once (and into a copy being
/// read from the disk when it is in).
#[derive(Debug, Clone)]
pub(crate) enum ListEdit {
    /// A like or unlike (Liked songs), with the song to put in.
    Like(String, bool, Option<Song>),
    /// Songs added at the end of a playlist (B2).
    Append(Vec<Song>),
    /// These songs, each with which copy of it, taken out of a playlist (B2).
    Remove(Vec<(String, usize)>),
    /// An add the server did not take, taken back (D1): the last copy of each of these songs
    /// comes out, the latest first; whatever else changed meanwhile stands.
    Unappend(Vec<String>),
}

/// What the page of a playlist deleted elsewhere says (B4, D2).
const DELETED: &str = "This playlist has been deleted.";

/// `edit` made to a kept list. Returns whether it changed anything.
fn apply_edit(page: &mut PageData, edit: &ListEdit) -> bool {
    match edit {
        ListEdit::Like(id, liked, song) => edit_liked(page, id, *liked, song.as_ref()),
        ListEdit::Append(songs) => {
            if songs.is_empty() {
                return false;
            }
            page.songs.extend(songs.iter().cloned());
            summed(page);
            true
        }
        ListEdit::Remove(chosen) => {
            let ids: Vec<&str> = page.songs.iter().map(|song| song.id.as_str()).collect();
            let places = rule::places_of(&ids, chosen);
            if places.is_empty() {
                return false;
            }
            for at in places.into_iter().rev() {
                page.songs.remove(at);
            }
            summed(page);
            true
        }
        ListEdit::Unappend(ids) => {
            let mut changed = false;
            for id in ids.iter().rev() {
                if let Some(at) = page.songs.iter().rposition(|song| &song.id == id) {
                    page.songs.remove(at);
                    changed = true;
                }
            }
            if changed {
                summed(page);
            }
            changed
        }
    }
}

/// A playlist's count of songs and running time, as its songs now are (B2).
fn summed(page: &mut PageData) {
    page.can_play = !page.songs.is_empty();
    page.meta = crate::pages::playlist_meta(&page.songs);
    if let Some(playlist) = page.playlist.as_mut() {
        playlist.song_count = page.songs.len() as u32;
        playlist.duration = page.songs.iter().map(|song| song.duration).sum();
    }
}

#[cfg(test)]
impl Drop for OwnLists {
    fn drop(&mut self) {
        self.disk.shutdown();
    }
}

impl Default for OwnLists {
    fn default() -> Self {
        Self {
            lists: RefCell::new(Lists::new()),
            named: RefCell::default(),
            counted: RefCell::default(),
            copies: Copies::default(),
            shown: RefCell::default(),
            older_copy: std::cell::Cell::new(false),
            timer: slint::Timer::default(),
            epoch: Instant::now(),
            writes: RefCell::default(),
            write_timer: slint::Timer::default(),
            write_due: Default::default(),
            disk: Pool::new("lists-disk", 1, false),
            hearts_timer: slint::Timer::default(),
            sidebar_wake: slint::Timer::default(),
            sidebar_wake_ms: Default::default(),
            sidebar_listed: std::cell::Cell::new(false),
            recommended_answers: RefCell::default(),
            recommended_in_flight: RefCell::default(),
            recommended_pending: RefCell::default(),
            recommended_next: std::cell::Cell::new(0),
            keep_tried: RefCell::default(),
            keep_busy: std::cell::Cell::new(false),
            keep_stopped: std::cell::Cell::new(false),
            keep_after: RefCell::default(),
            cold: RefCell::default(),
            cold_waiters: RefCell::default(),
            edit_limits: RefCell::default(),
            pending_removes: RefCell::default(),
            at_limit: RefCell::default(),
            edit_timer: slint::Timer::default(),
            edit_due_ms: Default::default(),
            #[cfg(test)]
            shift_ms: Default::default(),
            #[cfg(test)]
            disk_writes: Default::default(),
        }
    }
}

/// The key of a page that is one of the person's own lists, kept up to date on screen.
pub(crate) fn own_key(route: &Route) -> Option<String> {
    matches!(route, Route::Liked | Route::Playlist(_)).then(|| route.cache_key())
}

/// The page of an own list's key.
fn own_route(key: &str) -> Option<Route> {
    match key {
        LIKED => Some(Route::Liked),
        _ => key.strip_prefix("playlist:").map(|id| Route::Playlist(id.to_string())),
    }
}

/// A like or unlike made to Liked songs as kept. Returns whether it changed anything.
fn edit_liked(page: &mut PageData, id: &str, liked: bool, song: Option<&Song>) -> bool {
    edit_liked_at(page, id, liked, song).is_some()
}

/// As `edit_liked`, returning what was done: a song put in at a place, or taken out of these
/// places (highest first).
fn edit_liked_at(page: &mut PageData, id: &str, liked: bool, song: Option<&Song>) -> Option<Edit> {
    let edit = {
        let ids: Vec<_> = page.songs.iter().map(|song| crate::ids::recording(&song.id)).collect();
        rule::like_edit(&ids, &crate::ids::recording(id), liked)
    };
    match &edit {
        Edit::Nothing => return None,
        Edit::Insert(at) => {
            page.songs.insert(*at, song?.clone());
        }
        Edit::Remove(places) => {
            for &at in places {
                page.songs.remove(at);
            }
        }
    }
    page.can_play = !page.songs.is_empty();
    page.meta = super::count(page.songs.len() as u32, "song");
    Some(edit)
}

/// Where the song at `at` went in a list after `edit` (None: taken out).
fn moved_by(edit: &Edit, at: usize) -> Option<usize> {
    match edit {
        Edit::Nothing => Some(at),
        Edit::Insert(place) => Some(if at >= *place { at + 1 } else { at }),
        Edit::Remove(places) => (!places.contains(&at)).then(|| at - places.iter().filter(|&&place| place < at).count()),
    }
}

/// A song liked here, as Liked songs lists it.
fn liked_song(song: &Song) -> Song {
    Song { starred: Some(chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)), ..song.clone() }
}

/// How much of a list to read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    /// The list itself (a look at a list already drawn, or for the queue).
    List,
    /// With its extras, part by part (a first load, Ctrl+R, a reading ahead of a click).
    Whole,
}

impl Stage {
    /// How much to read for `ticket`: all of it when the person asked for it (a Ctrl+R, now or
    /// pressed while another reading was out), else `usual`.
    fn of(ticket: Ticket, usual: Stage) -> Stage {
        if ticket.forced() { Stage::Whole } else { usual }
    }
}

impl Controller {
    /// The lists' clock, in milliseconds.
    pub(crate) fn list_now_ms(&self) -> u64 {
        let now = self.own_lists.epoch.elapsed().as_millis() as u64;
        #[cfg(test)]
        let now = now + self.own_lists.shift_ms.get();
        now
    }

    /// The window is shown and not minimised (not hidden in the tray).
    pub(crate) fn window_shown(&self) -> bool {
        let window = self.ui.window();
        window.is_visible() && !window.is_minimized()
    }

    fn on_screen_key(&self) -> Option<String> {
        self.current_route().and_then(|route| own_key(&route))
    }

    fn list_seen(&self, key: &str) -> Seen {
        let on_screen = key == SIDEBAR || self.on_screen_key().as_deref() == Some(key);
        Seen { on_screen, window_shown: self.window_shown(), offline: self.is_offline() }
    }

    fn list_ask(&self, key: &str, moment: Moment) -> Option<Ticket> {
        if self.client().is_none() {
            return None;
        }
        let (now, seen) = (self.list_now_ms(), self.list_seen(key));
        self.own_lists.lists.borrow_mut().ask(key, moment, now, seen)
    }

    /// The ask for `ticket` came to nothing. Returns whether that counts (an answer to it would
    /// have been taken): only then is anything shown, told or backed off (A2-4).
    fn list_failed(&self, key: &str, ticket: Ticket) -> bool {
        let now = self.list_now_ms();
        self.own_lists.lists.borrow_mut().failed(key, ticket, now)
    }

    /// A new account's turn: nothing asked, read or drawn for the last one counts.
    pub(super) fn new_list_turn(&self) {
        // The last account's copies waiting are written first, from its memory.
        self.own_lists.write_timer.stop();
        self.write_lists();
        self.own_lists.lists.borrow_mut().new_turn(self.turn.get());
        *self.own_lists.shown.borrow_mut() = None;
        self.own_lists.timer.stop();
        self.own_lists.sidebar_wake.stop();
        self.own_lists.sidebar_wake_ms.set(None);
        self.own_lists.sidebar_listed.set(false);
        self.own_lists.recommended_answers.borrow_mut().clear();
        *self.own_lists.recommended_in_flight.borrow_mut() = None;
        *self.own_lists.recommended_pending.borrow_mut() = None;
        self.own_lists.keep_tried.borrow_mut().clear();
        self.own_lists.keep_busy.set(false);
        self.own_lists.keep_stopped.set(false);
        self.own_lists.keep_after.take();
        // (A read of the last account's copies still under way is not taken: `turn`.)
        self.own_lists.cold.borrow_mut().clear();
        self.own_lists.cold_waiters.borrow_mut().clear();
    }

    /// Offline mode was switched on or off: on, nothing is asked, and no answer on its way is
    /// taken.
    pub(crate) fn lists_offline(&self, on: bool) {
        self.own_lists.lists.borrow_mut().offline(on);
        if on {
            self.own_lists.keep_stopped.set(true);
            *self.own_lists.recommended_pending.borrow_mut() = None;
        }
        self.arm_list_check();
        if on { self.bar_heart_offline() } else { self.bar_heart_soon() }
    }

    /// Clears the per-run listed-playlist sync marks after Clear cache removes kept pages
    /// (WIN-FIX-10), so the next list reading keeps them again.
    pub(super) fn clear_kept_list_marks(&self) {
        self.own_lists.keep_tried.borrow_mut().clear();
        self.own_lists.keep_stopped.set(false);
        self.own_lists.recommended_answers.borrow_mut().clear();
    }

    /// An own change to `key` is on its way to the server.
    pub(crate) fn list_changing(&self, key: &str) {
        self.own_lists.lists.borrow_mut().changing(key);
        self.arm_list_check();
    }

    /// The server has answered an own change to `key`: a reading owed meanwhile is asked now,
    /// and the periodic check is re-armed.
    pub(crate) fn list_changed(self: &Rc<Self>, key: &str) {
        self.own_lists.lists.borrow_mut().changed(key);
        self.ask_owed(key);
        self.arm_list_check();
    }

    /// An own change to `key` ended and the server's copy is now newer than what is kept:
    /// fence older readings first, then settle the change so at most one fresh reading goes out
    /// once the last in-flight edit on `key` finishes.
    pub(crate) fn list_changed_outdated(self: &Rc<Self>, key: &str) {
        let now = self.list_now_ms();
        {
            let mut lists = self.own_lists.lists.borrow_mut();
            lists.outdated(key, now);
            lists.changed(key);
        }
        self.ask_owed(key);
        self.arm_list_check();
    }

    /// A reading of `key` owed (asked for while one was out, or one passed over) is asked as soon
    /// as nothing stands in its way, without the person doing anything (A2-5). A page's is
    /// asked while it is on screen in a shown window (else when next opened or brought to the
    /// front); the side bar's in a shown window (else on coming back).
    /// A Ctrl+R owed is done as a Ctrl+R, whatever the back-off; an automatic one held back by
    /// the back-off after a failed reading is asked by itself once that allows (R2): a page's at
    /// its check, the side bar's at a wake of its own.
    fn ask_owed(self: &Rc<Self>, key: &str) {
        let (owed, forced) = {
            let lists = self.own_lists.lists.borrow();
            (lists.owed_now(key), lists.owed_forced(key))
        };
        if !owed {
            return;
        }
        let moment = if forced { Moment::Forced } else { Moment::Changed };
        if key == SIDEBAR {
            match self.list_ask(SIDEBAR, moment) {
                Some(ticket) => self.read_sidebar(ticket),
                None => self.arm_sidebar_wake(),
            }
        } else if let Some(route) = own_route(key)
            && let Some(ticket) = self.list_ask(key, moment)
        {
            self.read_list(route, key.to_string(), ticket, Stage::of(ticket, Stage::List));
        }
        self.arm_list_check();
    }

    /// Wakes when the side bar's owed reading may be asked by itself (the back-off after a
    /// failed one is over), if one is owed.
    fn arm_sidebar_wake(&self) {
        let now = self.list_now_ms();
        let Some(at) = self.own_lists.lists.borrow().owed_wake_ms(SIDEBAR, now) else { return };
        self.own_lists.sidebar_wake_ms.set(Some(at));
        let wait = at.saturating_sub(now).max(LEAST_WAIT_MS);
        self.own_lists.sidebar_wake.start(slint::TimerMode::SingleShot, Duration::from_millis(wait), || {
            with(|ctl| ctl.sidebar_woken());
        });
    }

    fn sidebar_woken(self: &Rc<Self>) {
        self.own_lists.sidebar_wake_ms.set(None);
        self.ask_owed(SIDEBAR);
    }

    /// As `sidebar_wake` would, once due on the lists' clock (the tests' loop runs no Slint
    /// timers).
    #[cfg(test)]
    pub(crate) fn sidebar_wake_due(self: &Rc<Self>) {
        if self.own_lists.sidebar_wake_ms.get().is_some_and(|at| self.list_now_ms() >= at) {
            self.own_lists.sidebar_wake.stop();
            self.sidebar_woken();
        }
    }

    /// A playlist edit pressed here begins waiting on the server: it ends in words by
    /// `EDIT_LIMIT_MS` from now, by `at_limit` if nothing else has ended it (C66).
    pub(crate) fn edit_waits(&self, at_limit: AtLimit) -> u64 {
        let number = self.own_lists.edit_limits.borrow_mut().start(self.list_now_ms());
        self.own_lists.at_limit.borrow_mut().insert(number, at_limit);
        self.arm_edit_timer();
        number
    }

    /// What the edit `number` does at the limit is now `at_limit` (its next step has begun).
    pub(crate) fn edit_on_limit(&self, number: u64, at_limit: AtLimit) {
        if self.own_lists.edit_limits.borrow().waits(number) {
            self.own_lists.at_limit.borrow_mut().insert(number, at_limit);
        }
    }

    /// The edit `number` puts these songs into `playlist`: until it ends, their Recommended rows
    /// keep their places (`apply_recommended_on_screen`).
    pub(crate) fn edit_adds(&self, number: u64, playlist: &str, songs: Vec<String>) {
        self.own_lists.edit_limits.borrow_mut().adds(number, playlist, songs);
    }

    /// These songs were said not to have been added to `playlist`: if a reading has them after all,
    /// Nexus is asked for its Recommended songs then (`list_answer`).
    pub(crate) fn edit_not_added(&self, playlist: &str, songs: &[String]) {
        self.own_lists.edit_limits.borrow_mut().said_not_added(playlist, songs);
    }

    /// The edit `number` has not been ended by the limit.
    pub(crate) fn edit_still_waits(&self, number: u64) -> bool {
        self.own_lists.edit_limits.borrow().waits(number)
    }

    /// The server answered the edit `number` (or it needs it no more): true while the limit
    /// has not ended it. Answered after (late), the server's truth for `key` is read again and
    /// nothing more is said: the words were said at the limit.
    pub(crate) fn edit_answered(self: &Rc<Self>, number: u64, key: &str) -> bool {
        self.own_lists.at_limit.borrow_mut().remove(&number);
        if self.own_lists.edit_limits.borrow_mut().answered(number) {
            return true;
        }
        self.list_outdated(key);
        self.sidebar_changed();
        false
    }

    /// The edits the server has not answered by the limit end in words.
    pub(crate) fn edits_due(self: &Rc<Self>) {
        self.own_lists.edit_due_ms.set(None);
        let due = self.own_lists.edit_limits.borrow_mut().due(self.list_now_ms());
        for number in due {
            let at_limit = self.own_lists.at_limit.borrow_mut().remove(&number);
            if let Some(at_limit) = at_limit {
                at_limit(self);
            }
        }
        self.arm_edit_timer();
    }

    fn arm_edit_timer(&self) {
        let Some(at) = self.own_lists.edit_limits.borrow().next_ms() else {
            self.own_lists.edit_timer.stop();
            return self.own_lists.edit_due_ms.set(None);
        };
        if self.own_lists.edit_due_ms.get() == Some(at) {
            return;
        }
        self.own_lists.edit_due_ms.set(Some(at));
        let wait = at.saturating_sub(self.list_now_ms()).max(LEAST_WAIT_MS);
        self.own_lists.edit_timer.start(slint::TimerMode::SingleShot, Duration::from_millis(wait), || {
            with(|ctl| ctl.edits_due());
        });
    }

    /// The account is being left: no edit waiting for it ends in words under the next.
    pub(crate) fn forget_edits(&self) {
        self.own_lists.edit_limits.borrow_mut().forget();
        self.own_lists.pending_removes.borrow_mut().clear();
        self.own_lists.at_limit.borrow_mut().clear();
        self.own_lists.edit_timer.stop();
        self.own_lists.edit_due_ms.set(None);
    }

    pub(crate) fn start_pending_remove(&self, number: u64, playlist_id: &str, chosen: Vec<(String, usize)>) -> Vec<(String, usize)> {
        self.own_lists.pending_removes.borrow_mut().start(number, playlist_id, chosen)
    }

    pub(crate) fn finish_pending_remove(&self, number: u64) -> Option<(String, Vec<(String, usize)>, bool)> {
        self.own_lists.pending_removes.borrow_mut().finish(number)
    }

    pub(crate) fn want_pending_remove_undo(&self) -> bool {
        self.own_lists.pending_removes.borrow_mut().want_undo()
    }

    pub(crate) fn cancel_playlist_removes(&self, playlist_id: &str) {
        let dropped = self.own_lists.pending_removes.borrow_mut().clear_playlist(playlist_id);
        if dropped.is_empty() {
            return;
        }
        let key = format!("playlist:{playlist_id}");
        for number in dropped {
            self.own_lists.at_limit.borrow_mut().remove(&number);
            self.own_lists.edit_limits.borrow_mut().answered(number);
            self.own_lists.lists.borrow_mut().changed(&key);
            self.own_lists.lists.borrow_mut().changed(SIDEBAR);
        }
        self.arm_edit_timer();
        self.arm_list_check();
    }

    pub(crate) fn pending_remove_places(&self, page: &PageData) -> std::collections::HashSet<usize> {
        let Some(playlist) = &page.playlist else { return std::collections::HashSet::new() };
        let ids: Vec<&str> = page.songs.iter().map(|song| song.id.as_str()).collect();
        self.own_lists.pending_removes.borrow().pending_places(&playlist.id, &ids)
    }

    /// An own change to `key` the kept copy does not draw by itself was taken by the server:
    /// the copy stays, no reading asked before now is taken, and it is asked for again (at
    /// once while on screen in a shown window, taken in without a jump; else when next opened).
    pub(crate) fn list_outdated(self: &Rc<Self>, key: &str) {
        let now = self.list_now_ms();
        self.own_lists.lists.borrow_mut().outdated(key, now);
        if let Some(route) = own_route(key)
            && let Some(ticket) = self.list_ask(key, Moment::Changed)
        {
            self.read_list(route, key.to_string(), ticket, Stage::of(ticket, Stage::List));
        }
        self.arm_list_check();
    }

    /// The playlist `key` was deleted: its copies go, waiting removes and their timers are
    /// cancelled, and no copy is made again.
    pub(crate) fn list_deleted(self: &Rc<Self>, key: &str) {
        self.own_lists.lists.borrow_mut().deleted(key);
        if let Some(id) = key.strip_prefix("playlist:") {
            self.own_lists.keep_tried.borrow_mut().remove(id);
            self.own_lists.recommended_answers.borrow_mut().remove(key);
            let mut pending = self.own_lists.recommended_pending.borrow_mut();
            if pending.as_ref().is_some_and(|(queued, _)| queued == id) {
                *pending = None;
            }
            drop(pending);
            self.checked_collection(id, &[]);
            self.cancel_playlist_removes(id);
        }
        self.cache.borrow_mut().remove(key);
        let Some((owner, dir)) = self.list_owner() else { return };
        self.own_lists.copies.retire(&owner, key);
        let file = dir.join(file_name(key));
        // (Behind any write of it already under way, on the same thread; none queued is made.)
        self.own_lists.disk.spawn(move || {
            let _ = std::fs::remove_file(&file);
        });
    }

    /// Whom the copies kept now belong to (the account's folder of kept pages: the same
    /// after signing out and back in), and that folder.
    fn list_owner(&self) -> Option<(String, PathBuf)> {
        let dir = self.pages_dir()?;
        Some((dir.to_string_lossy().into_owned(), dir))
    }

    /// The kept copies of the own lists under `prefix` are dropped (`Controller::invalidate`):
    /// no write queued before now is made, and a write under way when they were dropped is
    /// taken off the disk after it.
    pub(super) fn lists_dropped(&self, prefix: &str) {
        let Some((owner, dir)) = self.list_owner() else { return };
        let copies = self.own_lists.copies.clone();
        let mut fenced = copies.fence_prefix(&owner, prefix);
        if own_route(prefix).is_some() && !fenced.iter().any(|(key, _)| key == prefix) {
            fenced.push((prefix.to_string(), copies.fence(&owner, prefix)));
        }
        for (key, fence) in fenced {
            let (file, copies, owner) = (dir.join(file_name(&key)), copies.clone(), owner.clone());
            self.own_lists.disk.spawn(move || {
                if copies.newest(&owner, &key, fence) {
                    let _ = std::fs::remove_file(&file);
                    copies.wrote(&owner, &key, fence);
                }
            });
        }
    }

    /// The side bar's playlists are asked for, as the person asked (a reload, a sign-in).
    pub(crate) fn reload_playlists(self: &Rc<Self>) {
        if let Some(ticket) = self.list_ask(SIDEBAR, Moment::Forced) {
            self.read_sidebar(ticket);
        }
        self.arm_list_check();
    }

    /// C89: the side bar says there are no playlists only once read; before, why not (as the chip,
    /// or that the reading failed and is tried again).
    pub(crate) fn sync_playlists_note(&self) {
        let (read, failed) = {
            let lists = self.own_lists.lists.borrow();
            (lists.sidebar_read(), lists.could_not_be_read(SIDEBAR))
        };
        let note = match () {
            () if read => "Playlists you create show up here.",
            () if self.is_offline() => self.offline_chip().title,
            () if failed => rule::PLAYLISTS_NOT_READ,
            () => "",
        };
        let app = self.ui.global::<ui::App>();
        app.set_playlists_note(note.into());
        app.set_playlists_read(read);
    }

    /// An own change to the playlists (a rename, a new one, a deletion, songs added) is on its
    /// way to the server: no side bar reading asked before its answer is taken.
    pub(crate) fn sidebar_changing(&self) {
        self.list_changing(SIDEBAR);
    }

    /// An own change to the playlists was answered (done or refused; or made by an import):
    /// every side bar reading asked before now is passed over, and the side bar is read again
    /// in a shown window (or on coming back to it), at once or as soon as the reading out ends.
    pub(crate) fn sidebar_changed(self: &Rc<Self>) {
        let moment = {
            let mut lists = self.own_lists.lists.borrow_mut();
            lists.changed(SIDEBAR);
            if lists.owed_forced(SIDEBAR) { Moment::Forced } else { Moment::Changed }
        };
        if let Some(ticket) = self.list_ask(SIDEBAR, moment) {
            self.read_sidebar(ticket);
        } else {
            self.arm_sidebar_wake();
        }
        self.arm_list_check();
    }

    fn read_sidebar(self: &Rc<Self>, ticket: Ticket) {
        let Some(client) = self.client() else { return };
        let turn = self.turn.get();
        let asked = Instant::now();
        self.api_pool.spawn(move || {
            post(move |ctl| ctl.list_started(SIDEBAR, ticket, turn));
            let answer = client.playlists();
            post(move |ctl| {
                if ctl.turn.get() != turn {
                    return;
                }
                match answer {
                    Ok(mut playlists) => {
                        if ctl.own_lists.lists.borrow_mut().answered(SIDEBAR, ticket) {
                            // A listing asked before this PC knew better is void for those
                            // playlists: one known deleted never comes back, and a name read
                            // or set since stays (D4).
                            playlists.retain(|playlist| !ctl.list_is_gone(&format!("playlist:{}", playlist.id)));
                            {
                                let (named, listed) = (ctl.own_lists.named.borrow(), ctl.playlists.borrow());
                                for playlist in playlists.iter_mut() {
                                    if named.get(&playlist.id).is_some_and(|&at| at > asked)
                                        && let Some(known) = listed.iter().find(|known| known.id == playlist.id)
                                    {
                                        playlist.name = known.name.clone();
                                    }
                                }
                            }
                            let before: Vec<String> = ctl.playlists.borrow().iter().map(|p| p.id.clone()).collect();
                            ctl.playlists_arrived(playlists);
                            // A playlist the side bar no longer lists was deleted elsewhere (or is
                            // no longer shared): its page and copies are retired (B4). (Only a
                            // reading taken by the one decision: none from before an own change.)
                            let now: Vec<String> = ctl.playlists.borrow().iter().map(|p| p.id.clone()).collect();
                            for id in rule::retired_playlists(&before, &now) {
                                ctl.playlist_gone(&format!("playlist:{id}"));
                            }
                        }
                    }
                    Err(error) => {
                        if ctl.list_failed(SIDEBAR, ticket) {
                            ctl.confirm_gateway_error(&error);
                        }
                        ctl.sync_playlists_note();
                    }
                }
                ctl.ask_owed(SIDEBAR);
                ctl.arm_list_check();
            });
        });
    }

    /// The side bar says the playlist on screen has another count of songs than the page:
    /// it is asked for again (while on screen in a shown window), and taken in without a jump.
    pub(super) fn playlist_count_changed(self: &Rc<Self>, key: &str) {
        if let Some(route) = own_route(key)
            && let Some(ticket) = self.list_ask(key, Moment::Changed)
        {
            self.read_list(route, key.to_string(), ticket, Stage::of(ticket, Stage::List));
        }
    }

    /// The side bar says the playlist the queue plays from (not on screen) has changed: it is
    /// read for the queue to follow, and kept.
    pub(super) fn playing_list_changed(self: &Rc<Self>, key: &str) {
        if let Some(route) = own_route(key)
            && let Some(ticket) = self.list_ask(key, Moment::Playing)
        {
            self.read_list(route, key.to_string(), ticket, Stage::of(ticket, Stage::List));
        }
    }

    /// A peer sent a live playlist hint over the link (C72).
    pub(crate) fn playlist_hint_received(self: &Rc<Self>, hint: nexus_core::link::message::PlaylistHint) {
        if self.client().is_none() { return; }
        let on_screen = self.on_screen_key();
        let playing = { let pb = self.playback.borrow(); (pb.knows_its_list() && pb.source.starts_with("playlist:")).then(|| pb.source.clone()) };
        for key in rule::playlist_hint_keys(&hint, on_screen.as_deref(), playing.as_deref()) {
            let Some(ticket) = self.list_ask(&key, Moment::Hint) else { continue };
            if key == SIDEBAR { self.read_sidebar(ticket); }
            else if let Some(route) = own_route(&key) { self.read_list(route, key, ticket, Stage::of(ticket, Stage::List)); }
        }
        self.arm_list_check();
    }

    /// The pointer rests on a link to a playlist with no kept copy: it is read ahead of the
    /// click, the same way as any reading, and kept.
    pub(super) fn read_list_ahead(self: &Rc<Self>, route: Route) {
        let Some(key) = own_key(&route) else { return };
        if let Some(ticket) = self.list_ask(&key, Moment::Hover) {
            self.read_list(route, key, ticket, Stage::Whole);
        }
    }

    /// A song followed from another device is on the player bar, and such a song says nothing
    /// of its like: Liked songs is read for its heart, in a shown window, if it has not been read
    /// and then at most every 30 s while one is there (B1, `Moment::Hearts`). Kept, and every
    /// heart follows it.
    pub(crate) fn hearts_look(self: &Rc<Self>) {
        let followed = self.link_steering() && !self.in_a_jam() && !self.ui.global::<ui::Player>().get_track_id().is_empty();
        if !followed {
            self.own_lists.hearts_timer.stop();
            return;
        }
        if !self.own_lists.hearts_timer.running() {
            self.own_lists.hearts_timer.start(slint::TimerMode::Repeated, Duration::from_secs(5), || {
                with(|ctl| ctl.hearts_look());
            });
        }
        if let Some(ticket) = self.list_ask(LIKED, Moment::Hearts) {
            self.read_list(Route::Liked, LIKED.to_string(), ticket, Stage::of(ticket, Stage::List));
        }
    }

    pub(crate) fn like_hint_list_state(&self, now: u64, list_known: bool) -> (bool, bool) {
        let busy = self.own_lists.lists.borrow().reading(LIKED, now);
        let wanted = self.on_screen_key().as_deref() == Some(LIKED) || list_known || self.cache.borrow().contains_key(LIKED);
        (busy, wanted)
    }

    pub(crate) fn like_hint_read_list(self: &Rc<Self>) -> bool {
        let moment = if self.on_screen_key().as_deref() == Some(LIKED) { Moment::Changed } else { Moment::Playing };
        let Some(ticket) = self.list_ask(LIKED, moment) else { return false };
        self.read_list(Route::Liked, LIKED.to_string(), ticket, Stage::of(ticket, Stage::List));
        true
    }

    /// The page on screen is not an own list: keep checking the side bar while signed in.
    pub(super) fn left_own_lists(&self) {
        *self.own_lists.shown.borrow_mut() = None;
        *self.own_lists.recommended_pending.borrow_mut() = None;
        self.arm_list_check();
    }

    /// Arms the check for the list on screen and the side bar at the earliest time due, or stops it.
    pub(crate) fn arm_list_check(&self) {
        if self.client().is_none() {
            return self.own_lists.timer.stop();
        }
        let now = self.list_now_ms();
        let lists = self.own_lists.lists.borrow();
        let page_due = self.on_screen_key().and_then(|key| lists.next_check_ms(&key, now, self.list_seen(&key)));
        let bar_due = lists.next_check_ms(SIDEBAR, now, self.list_seen(SIDEBAR));
        drop(lists);
        let due = match (page_due, bar_due) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        match due {
            None => self.own_lists.timer.stop(),
            Some(at) => {
                let wait = at.saturating_sub(now).max(LEAST_WAIT_MS);
                self.own_lists.timer.start(slint::TimerMode::SingleShot, Duration::from_millis(wait), || {
                    with(|ctl| ctl.own_list_tick());
                });
            }
        }
    }

    /// The check has come round: the side bar and any list on screen are asked for if due.
    pub(crate) fn own_list_tick(self: &Rc<Self>) {
        if self.client().is_none() {
            return self.own_lists.timer.stop();
        }
        if let Some(ticket) = self.list_ask(SIDEBAR, Moment::Tick) {
            self.read_sidebar(ticket);
        }
        if let (Some(route), Some(key)) = (self.current_route(), self.on_screen_key())
            && let Some(ticket) = self.list_ask(&key, Moment::Tick)
        {
            self.read_list(route, key, ticket, Stage::of(ticket, Stage::List));
        }
        self.arm_list_check();
    }

    /// The window has come to the front (activated, restored, or back from the tray): the
    /// side bar's playlists and the list on screen are asked for, unless just read.
    pub(crate) fn came_to_front(self: &Rc<Self>) {
        self.bar_heart_soon();
        if let Some(ticket) = self.list_ask(SIDEBAR, Moment::Front) {
            self.read_sidebar(ticket);
        }
        if let (Some(route), Some(key)) = (self.current_route(), self.on_screen_key())
            && let Some(ticket) = self.list_ask(&key, Moment::Front)
        {
            self.read_list(route, key, ticket, Stage::of(ticket, Stage::List));
        }
        if matches!(self.current_route(), Some(Route::Search(_) | Route::Artist(_) | Route::OutsideArtist(_) | Route::OutsideAlbum(_))) {
            self.look_requests_if_stale();
        }
        self.arm_list_check();
    }

    /// The server can be reached again: the list on screen and the side bar are asked for (in
    /// a shown window).
    pub(crate) fn lists_back_online(self: &Rc<Self>) {
        self.bar_heart_soon();
        if let Some(ticket) = self.list_ask(SIDEBAR, Moment::Changed) {
            self.read_sidebar(ticket);
        }
        if let (Some(route), Some(key)) = (self.current_route(), self.on_screen_key())
            && let Some(ticket) = self.list_ask(&key, Moment::Changed)
        {
            self.read_list(route, key, ticket, Stage::of(ticket, Stage::List));
        }
        self.arm_list_check();
    }

    /// The copy of `key` kept in memory, and its age. (One on disk only is read away from this
    /// thread: [`Controller::read_kept`].)
    pub(crate) fn kept_list(&self, key: &str) -> Option<(Duration, PageData)> {
        let (at, data) = self.cache.borrow().get(key).cloned()?;
        Some((at.elapsed(), data))
    }

    /// Starts reading the copy of `key` on disk into memory, on the copies' own thread, unless
    /// one is under way; `edit`, a like or unlike made here, goes into it when it is in.
    /// Returns whether a read is under way.
    pub(crate) fn read_kept(&self, key: &str, edit: Option<ListEdit>) -> bool {
        if self.own_lists.lists.borrow().is_gone(key) {
            return false;
        }
        let Some((owner, dir)) = self.list_owner() else { return false };
        let mut cold = self.own_lists.cold.borrow_mut();
        if let Some(read) = cold.get_mut(key) {
            read.edits.extend(edit);
            return true;
        }
        let seen = self.own_lists.copies.reading(&owner, key);
        cold.insert(key.to_string(), Cold { owner, seen, edits: edit.into_iter().collect() });
        let (file, key, turn) = (dir.join(file_name(key)), key.to_string(), self.turn.get());
        self.own_lists.disk.spawn(move || {
            let read = read_page(&file);
            post(move |ctl| ctl.kept_read(&key, turn, read));
        });
        true
    }

    /// Calls `then` on the UI thread with the kept copy of `key` (memory, or read from disk via
    /// [`Controller::read_kept`]), or `None` if there is no kept copy or the list is gone.
    pub(crate) fn with_kept_list(
        self: &Rc<Self>,
        key: &str,
        then: impl FnOnce(&Rc<Controller>, Option<PageData>) + 'static,
    ) {
        if self.own_lists.lists.borrow().is_gone(key) {
            then(self, None);
            return;
        }
        if let Some((_, data)) = self.kept_list(key) {
            then(self, Some(data));
            return;
        }
        if self.read_kept(key, None) {
            self.own_lists.cold_waiters.borrow_mut().entry(key.to_string()).or_default().push(Box::new(then));
        } else {
            then(self, None);
        }
    }

    /// Liked songs' copy on disk, and kept playlist pages for the side bar until the server's
    /// list is read, read into memory off the window's thread as an account is entered.
    pub(crate) fn preload_lists(&self) {
        if self.kept_list(LIKED).is_none() {
            self.read_kept(LIKED, None);
        }
        self.preload_kept_playlists();
    }

    /// Reads kept playlist pages from disk off the window's thread so the side bar can list them
    /// at an offline or unreachable start until the server's list arrives (BA14).
    fn preload_kept_playlists(&self) {
        let Some((owner, dir)) = self.list_owner() else { return };
        let turn = self.turn.get();
        let seen = self.own_lists.copies.reading_prefix(&owner, "playlist:");
        self.own_lists.disk.spawn(move || {
            let mut kept = Vec::new();
            if let Ok(entries) = std::fs::read_dir(&dir) {
                for entry in entries.flatten() {
                    let name = entry.file_name();
                    let name = name.to_string_lossy();
                    if !name.starts_with("playlist_") || !name.ends_with(".json") {
                        continue;
                    }
                    if let Some((age, page)) = read_page(&entry.path())
                        && page.playlist.is_some()
                    {
                        kept.push((age, page));
                    }
                }
            }
            post(move |ctl| ctl.kept_playlists_read(turn, &owner, &seen, kept));
        });
    }

    /// Fills the side bar from kept playlist pages read at start, only while the server's list
    /// has not been read yet. Never marks the side bar as read, never deletes or writes, and
    /// lets the server's first answer replace the whole list (BA14).
    fn kept_playlists_read(
        self: &Rc<Self>,
        turn: u64,
        owner: &str,
        seen: &HashMap<String, u64>,
        kept: Vec<(Duration, PageData)>,
    ) {
        if self.turn.get() != turn || self.list_owner().is_none_or(|(now, _)| now != owner) {
            return;
        }
        if self.own_lists.lists.borrow().sidebar_read() || self.own_lists.sidebar_listed.get() {
            // The server's list arrived before this disk scan finished: retire kept pages on disk
            // that are no longer in the list, never touching one made or kept here after that scan
            // began (WIN-FIX-10).
            let listed: Vec<String> = self.playlists.borrow().iter().map(|p| p.id.clone()).collect();
            let mut on_disk: Vec<String> = Vec::new();
            for (_, page) in kept {
                let Some(playlist) = page.playlist else { continue };
                if playlist.id.is_empty() || !nexus_core::playlists::page_may_be_kept(&playlist.comment) {
                    continue;
                }
                let key = format!("playlist:{}", playlist.id);
                let seen_key = seen.get(&key).copied().unwrap_or(0);
                if self.own_lists.lists.borrow().is_gone(&key)
                    || self.cache.borrow().contains_key(&key)
                    || !self.own_lists.copies.read_fits(owner, &key, seen_key)
                {
                    continue;
                }
                on_disk.push(playlist.id);
            }
            on_disk.sort_unstable();
            on_disk.dedup();
            for id in rule::retired_playlists(&on_disk, &listed) {
                self.playlist_gone(&format!("playlist:{id}"));
            }
            return;
        }
        let mut by_id: HashMap<String, (Duration, PageData)> = HashMap::new();
        let mut rows = Vec::new();
        for (age, page) in kept {
            let Some(playlist) = page.playlist.clone() else { continue };
            let key = format!("playlist:{}", playlist.id);
            if self.own_lists.lists.borrow().is_gone(&key) {
                continue;
            }
            let seen_key = seen.get(&key).copied().unwrap_or(0);
            if !self.own_lists.copies.read_fits(owner, &key, seen_key) {
                continue;
            }
            let age_ms = u64::try_from(age.as_millis()).unwrap_or(u64::MAX);
            rows.push(rule::KeptPlaylist { playlist: playlist.clone(), songs: page.songs.len(), age_ms });
            match by_id.entry(playlist.id) {
                std::collections::hash_map::Entry::Vacant(slot) => { slot.insert((age, page)); }
                std::collections::hash_map::Entry::Occupied(mut slot) if age < slot.get().0 => { slot.insert((age, page)); }
                _ => {}
            }
        }
        let playlists = rule::kept_sidebar_playlists(rows);
        if playlists.is_empty() {
            return;
        }
        self.covers.playlists_listed(self, &playlists);
        for playlist in &playlists {
            let key = format!("playlist:{}", playlist.id);
            if !self.cache.borrow().contains_key(&key)
                && !self.own_lists.cold.borrow().contains_key(&key)
                && let Some((age, page)) = by_id.remove(&playlist.id)
            {
                self.remember(&key, Instant::now().checked_sub(age).unwrap_or_else(Instant::now), page);
                self.playlist_picture(&key, false);
            }
        }
        *self.playlists.borrow_mut() = playlists;
        self.show_playlists();
    }

    /// The playlists' copies on disk, read into memory as the side bar lists them: opening one
    /// shows it at once, whatever its length, after a restart too (B5).
    pub(crate) fn preload_playlists(&self) {
        let ids: Vec<String> = self.playlists.borrow().iter().map(|playlist| playlist.id.clone()).collect();
        for id in ids {
            let key = format!("playlist:{id}");
            if self.kept_list(&key).is_none() && !self.own_lists.cold.borrow().contains_key(&key) {
                self.read_kept(&key, None);
            }
        }
    }

    /// A read of the copy of `key` on disk is in: taken (with the likes made meanwhile put
    /// into it) only if no copy was handed over or dropped since it began and every one handed
    /// over is on the disk (`Copies::read_fits`): else the disk may hold an older one. The page
    /// waiting for it is drawn from it, and the server asked.
    fn kept_read(self: &Rc<Self>, key: &str, turn: u64, read: Option<(Duration, PageData)>) {
        if self.turn.get() != turn {
            return;
        }
        let Some(cold) = self.own_lists.cold.borrow_mut().remove(key) else { return };
        let fits = self.own_lists.copies.read_fits(&cold.owner, key, cold.seen) && !self.cache.borrow().contains_key(key);
        let kept = match read.filter(|_| fits) {
            Some((age, mut data)) => {
                if key == LIKED {
                    // (With the presses made here in it: they are pending, or on the server.)
                    self.took_liked(&data.songs, true);
                }
                let mut edited = false;
                for edit in &cold.edits {
                    edited |= apply_edit(&mut data, edit);
                }
                if edited {
                    self.keep_list(key, &data);
                    Some((Duration::ZERO, data))
                } else {
                    self.remember(key, Instant::now().checked_sub(age).unwrap_or_else(Instant::now), data.clone());
                    self.playlist_picture(key, false);
                    Some((age, data))
                }
            }
            // (A copy handed over since is in memory: the newest known.)
            None => self.kept_list(key),
        };

        let waiters = self.own_lists.cold_waiters.borrow_mut().remove(key).unwrap_or_default();
        for waiter in waiters {
            waiter(self, kept.as_ref().map(|(_, data)| data.clone()));
        }
        if key.starts_with("playlist:") && self.own_lists.sidebar_listed.get() {
            self.keep_listed_playlists();
        }

        let shown = self.own_lists.shown.borrow().clone().filter(|shown| shown.key == key && shown.waiting);
        let Some(shown) = shown else { return };
        let Some(route) = own_route(key).filter(|route| self.current_route().as_ref() == Some(route)) else { return };
        let mut drawn = shown.drawn;
        if !drawn && let Some(kept) = kept {
            self.draw_kept(key, kept, shown.scroll);
            drawn = true;
        } else if !drawn && key == LIKED && self.is_offline() {
            // Liked songs never kept on this PC, opened offline: what is known of it, and that
            // the rest is not on this PC (B3). Neither kept nor taken as a reading: it is not
            // the whole list.
            self.apply_page(self.liked_known_here(), 0.0);
            self.ui.global::<ui::View>().set_loading(false);
            drawn = true;
        }
        if let Some(shown) = self.own_lists.shown.borrow_mut().as_mut() {
            shown.drawn = drawn;
            shown.waiting = false;
        }
        self.ask_shown(route, key.to_string(), false, drawn);
    }

    /// Draws a kept copy of `key` (Liked songs with the presses not yet on the server put
    /// over it), and notes its age.
    fn draw_kept(self: &Rc<Self>, key: &str, (age, mut data): (Duration, PageData), scroll: f32) {
        if key == LIKED {
            self.put_likes_over(&mut data);
        }
        self.own_lists.older_copy.set(true);
        self.apply_page(data, scroll);
        let view = self.ui.global::<ui::View>();
        view.set_loading(false);
        let now = self.list_now_ms();
        if let Some(at) = now.checked_sub(u64::try_from(age.as_millis()).unwrap_or(u64::MAX)) {
            self.own_lists.lists.borrow_mut().kept_from(key, at);
        }
    }

    /// Opens (or, with `force`, reloads) the own list `route`: its kept copy at once if there
    /// is one, else what is known of it (`hint`) or a blank panel; and the server is asked for
    /// it as `Lists::ask` decides.
    pub(super) fn show_own(self: &Rc<Self>, route: Route, key: String, scroll: f32, force: bool, hint: Option<PageData>) {
        let view = self.ui.global::<ui::View>();
        let was = self.own_lists.shown.borrow().clone().filter(|shown| shown.key == key);
        let mut drawn = force && was.as_ref().is_some_and(|shown| shown.drawn);
        if !drawn { self.own_lists.older_copy.set(false); }
        if !force {
            match self.kept_list(&key) {
                Some(kept) => {
                    self.draw_kept(&key, kept, scroll);
                    drawn = true;
                }
                None => {
                    match hint {
                        Some(hint) => self.apply_page(hint, 0.0),
                        None => {
                            view.set_loading(true);
                            view.set_scroll_y(0.0);
                        }
                    }
                    // A copy on disk only: drawn once read, and the server asked then.
                    if self.read_kept(&key, None) {
                        *self.own_lists.shown.borrow_mut() = Some(Shown {
                            key,
                            drawn: false,
                            scroll,
                            waiting: true,
                            recommended_asked: false,
                        });
                        return;
                    }
                }
            }
        }
        // A Ctrl+R while its copy is still being read from the disk: the copy is drawn when it
        // comes, and the reading asked for goes out meanwhile (R3).
        let waiting = !drawn && self.own_lists.cold.borrow().contains_key(&key);
        let recommended_asked = force && was.as_ref().is_some_and(|shown| shown.recommended_asked);
        *self.own_lists.shown.borrow_mut() = Some(Shown { key: key.clone(), drawn, scroll, waiting, recommended_asked });
        self.ask_shown(route, key, force, drawn);
    }

    /// The page on screen is `key`'s, and its copy on disk is being read to draw it: nothing
    /// says it is not there before that read is in (R3).
    fn disk_copy_coming(&self, key: &str) -> bool {
        self.own_lists.shown.borrow().as_ref().is_some_and(|shown| shown.key == key && shown.waiting)
    }

    /// The server asked for the own list on screen as `Lists::ask` decides, once what is kept
    /// of it is drawn (`drawn`) or known not to be there.
    fn ask_shown(self: &Rc<Self>, route: Route, key: String, force: bool, drawn: bool) {
        let view = self.ui.global::<ui::View>();
        if self.own_lists.lists.borrow().is_gone(&key) {
            // Deleted elsewhere: the page goes on saying so, through Ctrl+R and any reading,
            // until the person leaves it (D2); nothing is asked of the server.
            return self.show_deleted(&key, false);
        }
        if drawn {
            view.set_error("".into());
        }
        let ask_rec = match &route {
            Route::Playlist(id) => Some(id.clone()),
            _ => None,
        };
        // Opening with nothing kept is the person asking for it, as Ctrl+R is.
        let moment = if force || !drawn { Moment::Forced } else { Moment::Opened };
        match self.list_ask(&key, moment) {
            Some(ticket) => {
                let stage = if force || !drawn { Stage::Whole } else { Stage::of(ticket, Stage::List) };
                self.read_list(route, key, ticket, stage);
            }
            None if !drawn && self.is_offline() && !self.disk_copy_coming(&key) => {
                view.set_loading(false);
                let away = "This list isn't kept on this PC, and the server can't be reached.";
                self.page_away.replace(away.into());
                view.set_error(self.unreached(away).into());
            }
            // (One is on its way, or the kept copy is still fresh: if it is a downloaded flow
            // whose songs have left the queue since that reading, check the kept lists now.)
            None => {
                let fresh = drawn && !self.is_offline()
                    && self.own_lists.lists.borrow().age_ms(&key, self.list_now_ms()).is_some_and(|age| age < rule::FRESH_MS);
                if fresh && let Some(id) = key.strip_prefix("playlist:")
                    && let Some((_, page)) = self.kept_list(&key)
                {
                    self.flow_page_read(id, &page.songs);
                }
            }
        }
        if let Some(id) = ask_rec {
            self.ask_recommended(&id, !force);
        }
        self.arm_list_check();
    }

    /// Reads the own list `route` for `ticket`, away from this thread; every part of the answer
    /// is put to the one decision before it is drawn, kept or handed to the queue.
    fn read_list(self: &Rc<Self>, route: Route, key: String, ticket: Ticket, stage: Stage) {
        let Some(client) = self.client() else {
            self.list_failed(&key, ticket);
            return;
        };
        let turn = self.turn.get();
        self.api_pool.spawn(move || {
            {
                let key = key.clone();
                post(move |ctl| ctl.list_started(&key, ticket, turn));
            }
            let first = crate::pages::load(&client, &route);
            let page = first.as_ref().ok().cloned();
            {
                let (route, key) = (route.clone(), key.clone());
                // The copy to keep is made here: on the window's thread a long list's copy
                // costs a frame (B6).
                let spare = first.as_ref().ok().cloned();
                post(move |ctl| ctl.list_answer(&route, &key, ticket, turn, first.map(|page| (page, spare))));
            }
            let Some(page) = page.filter(|_| stage == Stage::Whole) else { return };
            let mut publish = {
                let key = key.clone();
                move |part: PageData| {
                    let key = key.clone();
                    post(move |ctl| ctl.list_part(&key, ticket, turn, part, false));
                }
            };
            let Some(whole) = crate::pages::enrich(&client, &route, &page, &mut publish, &crate::requests::always_wanted()) else {
                return;
            };
            let spare = whole.clone();
            post(move |ctl| ctl.list_part_last(&key, ticket, turn, whole, spare));
        });
    }

    fn list_started(&self, key: &str, ticket: Ticket, turn: u64) {
        if self.turn.get() == turn {
            let now = self.list_now_ms();
            self.own_lists.lists.borrow_mut().started(key, ticket, now);
            self.arm_list_check();
        }
    }

    fn list_answer(
        self: &Rc<Self>, route: &Route, key: &str, ticket: Ticket, turn: u64,
        answer: crate::subsonic::ApiResult<(PageData, Option<PageData>)>,
    ) {
        // Another account's: nothing of it is touched.
        if self.turn.get() != turn {
            return;
        }
        match answer {
            Ok((mut page, mut spare)) => {
                if self.own_lists.lists.borrow_mut().answered(key, ticket) {
                    let on_screen = self.on_screen_key().as_deref() == Some(key);
                    let drawn = on_screen && self.own_lists.shown.borrow().as_ref().is_some_and(|shown| shown.drawn);
                    let was_drawn_empty = drawn
                        && key.strip_prefix("playlist:").is_some_and(|id| {
                            self.page.borrow().playlist.as_ref().is_some_and(|playlist| playlist.id == id)
                        })
                        && self.page.borrow().songs.is_empty();
                    if let Some(id) = key.strip_prefix("playlist:") {
                        // A song said not to have been added is there after all: its row stays until
                        // Nexus, asked once as after any add, has given its place to another.
                        let listed = page.songs.iter().map(|song| song.id.as_str());
                        let found = self.own_lists.edit_limits.borrow_mut().found_added(id, listed);
                        if found && drawn {
                            self.ask_recommended(id, false);
                        }
                        if drawn && self.recommended_hold_for(id, key) {
                            let current = self.page.borrow();
                            page.offers = current.offers.clone();
                            page.offers_heading = current.offers_heading.clone();
                            page.offers_note = current.offers_note.clone();
                        } else {
                            let before_offers = if drawn {
                                self.page.borrow().offers.clone()
                            } else if let Some((_, kept)) = self.cache.borrow().get(key) {
                                kept.offers.clone()
                            } else {
                                Vec::new()
                            };
                            self.apply_recommended_offers(key, &mut page, &before_offers, None);
                        }
                        if let Some(spare) = spare.as_mut() {
                            spare.offers = page.offers.clone();
                            spare.offers_heading = page.offers_heading.clone();
                            spare.offers_note = page.offers_note.clone();
                        }
                    }
                    let ask_empty_filled = was_drawn_empty
                        && !page.songs.is_empty()
                        && page.offers.is_empty()
                        && self.own_lists.recommended_in_flight.borrow().is_none();
                    self.take_reading(key, page, spare);
                    if ask_empty_filled && let Some(id) = key.strip_prefix("playlist:") {
                        self.ask_recommended(id, false);
                    }
                }
            }
            Err(error) => {
                let gone = matches!(route, Route::Playlist(_)) && matches!(error, ApiError::Server { code: 70, .. });
                if gone && self.own_lists.lists.borrow_mut().gone(key, ticket) {
                    self.playlist_gone(key);
                } else if self.list_failed(key, ticket) {
                    // (A failure an answer to which would not have been taken changes nothing.)
                    // One reading lost on a weak line says nothing of the server: it is asked.
                    if matches!(error, ApiError::Network(_)) {
                        self.look_at_server();
                    }
                    self.confirm_gateway_error(&error);
                    let on_screen = self.on_screen_key().as_deref() == Some(key);
                    let drawn = self.own_lists.shown.borrow().as_ref().is_some_and(|shown| shown.drawn);
                    if on_screen && !drawn && !self.disk_copy_coming(key) {
                        let view = self.ui.global::<ui::View>();
                        view.set_loading(false);
                        self.page_failed(&error);
                    }
                }
            }
        }
        self.ask_owed(key);
        self.arm_list_check();
        if key == LIKED {
            self.like_hint_list_done();
        }
    }

    /// A later part of a whole reading: drawn (and, the last, kept) only if its first part was
    /// taken and nothing since would have passed it over.
    fn list_part(self: &Rc<Self>, key: &str, ticket: Ticket, turn: u64, page: PageData, last: bool) {
        self.list_part_spared(key, ticket, turn, page, last.then_some(None));
    }

    /// The last part of a whole reading, with a copy of it to keep (made off this thread).
    fn list_part_last(self: &Rc<Self>, key: &str, ticket: Ticket, turn: u64, page: PageData, spare: PageData) {
        self.list_part_spared(key, ticket, turn, page, Some(Some(spare)));
    }

    /// `last`: the part is the last, with a copy of it to keep if one was made.
    fn list_part_spared(self: &Rc<Self>, key: &str, ticket: Ticket, turn: u64, mut page: PageData, last: Option<Option<PageData>>) {
        if self.turn.get() != turn || !self.own_lists.lists.borrow_mut().took(key, ticket) {
            return;
        }
        if key == LIKED {
            self.took_liked(&page.songs, false);
            self.put_likes_over(&mut page);
        }
        if let Some(spare) = last {
            self.keep_list_spared(key, &page, spare);
            self.observe_playlist(&page);
            self.source_list_now(key, &page.songs);
        }
        if self.on_screen_key().as_deref() == Some(key) && self.own_lists.shown.borrow().as_ref().is_some_and(|shown| shown.drawn) {
            self.take_list_in(page);
        }
    }

    /// A reading taken: kept, handed to the queue playing from it, and drawn if on screen.
    fn take_reading(self: &Rc<Self>, key: &str, mut page: PageData, spare: Option<PageData>) {
        if key == LIKED {
            self.checked_collection(LIKED, &page.songs);
            self.took_liked(&page.songs, false);
            self.put_likes_over(&mut page);
        } else if let Some(id) = key.strip_prefix("playlist:") {
            self.checked_collection(id, &page.songs);
            self.flow_page_read(id, &page.songs);
        }
        // A reading that changes nothing only makes the copy kept as new as it: nothing is
        // written to disk or drawn again (B6).
        let unchanged = self.cache.borrow_mut().get_mut(key).is_some_and(|(at, kept)| {
            let same = *kept == page;
            if same {
                *at = Instant::now();
            }
            same
        });
        if unchanged {
            self.playlist_picture(key, true);
            spare.map(let_go);
        } else {
            self.keep_list_spared(key, &page, spare);
            self.observe_playlist(&page);
        }
        self.source_list_now(key, &page.songs);
        self.listing_follows(&page);
        if self.on_screen_key().as_deref() != Some(key) {
            return let_go(page);
        }
        let shown = self.own_lists.shown.borrow().clone();
        match shown {
            Some(shown) if shown.key == key && shown.drawn => self.take_list_in(page),
            Some(shown) if shown.key == key => {
                self.apply_page(page, shown.scroll);
                let view = self.ui.global::<ui::View>();
                view.set_loading(false);
                view.set_error("".into());
                if let Some(shown) = self.own_lists.shown.borrow_mut().as_mut() {
                    shown.drawn = true;
                }
            }
            _ => {}
        }
        if self.own_lists.older_copy.replace(false) { self.top_up_page(); }
    }

    /// Whether the list on screen is an older copy, which the server hasn't confirmed yet.
    pub(crate) fn older_copy_shown(&self) -> bool {
        self.own_lists.older_copy.get()
    }

    /// The playlist `key` is not on the server (deleted elsewhere, or no longer shared): its
    /// copies go and none is made again, the side bar drops it, and if its page is on screen
    /// nothing playable is left there and the person is told (B4).
    pub(crate) fn playlist_gone(self: &Rc<Self>, key: &str) {
        self.list_deleted(key);
        let Some(id) = key.strip_prefix("playlist:") else { return };
        let listed = {
            let mut playlists = self.playlists.borrow_mut();
            let before = playlists.len();
            playlists.retain(|playlist| playlist.id != id);
            playlists.len() != before
        };
        if listed {
            self.show_playlists();
        }
        // A rename prompt or a menu left open on it ends here, asking nothing (D2).
        self.playlist_retired_ui(id);
        if self.on_screen_key().as_deref() == Some(key) && self.ui.global::<ui::View>().get_error() != DELETED {
            self.show_deleted(key, true);
        }
    }

    /// The page on screen, `key`'s, drawn as a playlist deleted elsewhere: nothing playable
    /// is left, and it says so (with a toast the first time: `tell`) (B4, D2).
    fn show_deleted(self: &Rc<Self>, key: &str, tell: bool) {
        let title = self.page.borrow().title.clone();
        let retired = {
            let page = self.page.borrow();
            page.songs.is_empty() && page.playlist.is_none() && page.label == "Playlist"
        };
        if !retired {
            self.apply_page(PageData { label: "Playlist".into(), title: title.clone(), ..Default::default() }, 0.0);
        }
        if let Some(shown) = self.own_lists.shown.borrow_mut().as_mut().filter(|shown| shown.key == key) {
            shown.drawn = false;
            shown.waiting = false;
        }
        let view = self.ui.global::<ui::View>();
        view.set_loading(false);
        view.set_error(DELETED.into());
        if tell {
            self.toast(if title.is_empty() { DELETED.to_string() } else { format!("“{title}” has been deleted.") });
        }
    }

    /// The name of the playlist `id` was read or set just now (D4).
    pub(crate) fn name_known_now(&self, id: &str) {
        self.own_lists.named.borrow_mut().insert(id.to_string(), Instant::now());
    }

    /// Whether the own list `key` is known to be gone from the server (deleted elsewhere).
    pub(crate) fn list_is_gone(&self, key: &str) -> bool {
        self.own_lists.lists.borrow().is_gone(key)
    }

    /// A playlist read whole says another name or count of songs than the side bar lists: the
    /// side bar follows it (B4).
    fn listing_follows(&self, page: &PageData) {
        let Some(playlist) = &page.playlist else { return };
        let read = (page.title.as_str(), page.songs.len());
        if let Some((_, songs)) = self.own_lists.counted.borrow_mut().get_mut(&playlist.id) {
            *songs = Some(read.1 as u32);
        }
        let changed = {
            let mut playlists = self.playlists.borrow_mut();
            let Some(listed) = playlists.iter_mut().find(|listed| listed.id == playlist.id) else { return };
            let differs = rule::listing_differs(Some((listed.name.as_str(), listed.song_count as usize)), read);
            self.name_known_now(&playlist.id);
            if differs {
                listed.name = read.0.to_string();
                listed.song_count = read.1 as u32;
            }
            differs
        };
        if changed {
            self.show_playlists();
        }
    }

    /// The server lists these playlists. What was read of one stands while it is listed as before.
    pub(super) fn counts_listed(&self, playlists: &[Playlist]) {
        let mut counted = self.own_lists.counted.borrow_mut();
        let mut before = std::mem::take(&mut *counted);
        *counted = playlists.iter().map(|playlist| {
            let now = Figures::of(playlist);
            let read = before.remove(&playlist.id).and_then(|(listed, read)| read.filter(|_| listed.still(&now)));
            (playlist.id.clone(), (now, read))
        }).collect();
    }

    /// Aurral's list of playlists counts songs too that it hasn't got (yet), which the playlist itself
    /// leaves out: the side bar says how many there were when it was read.
    pub(super) fn counts_as_read(&self) {
        let counted = self.own_lists.counted.borrow();
        for listed in self.playlists.borrow_mut().iter_mut() {
            if let Some((_, Some(songs))) = counted.get(&listed.id) { listed.song_count = *songs; }
        }
    }

    /// Liked songs as far as this PC knows it with no copy kept: the songs liked here and not
    /// yet on the server, with a word that the rest is not on this PC (B3).
    fn liked_known_here(&self) -> PageData {
        let songs: Vec<Song> = self
            .pending_likes()
            .into_iter()
            .filter_map(|(_, liked, song)| song.filter(|_| liked).map(|song| liked_song(&song)))
            .collect();
        let mut page = crate::pages::liked_page(songs);
        let away = "It shows here once the server can be reached.";
        self.page_away.replace(away.into());
        page.notice = format!("The rest of Liked songs isn't kept on this PC. {}", self.unreached(away));
        page
    }

    /// Liked songs with the presses not yet on the server put over it.
    fn put_likes_over(&self, page: &mut PageData) {
        for (id, liked, song) in self.pending_likes() {
            let song = song.as_ref().map(liked_song);
            edit_liked(page, &id, liked, song.as_ref());
        }
    }

    /// Keeps a copy of a list: in memory now, and on disk unless a newer copy is handed over
    /// before its turn (or the list was deleted).
    /// The copy on disk is written `WRITE_AFTER_MS` after the first change of a burst, as the
    /// last one left it, on the copies' own thread, whatever its length (C59 A2-7).
    pub(crate) fn keep_list(&self, key: &str, page: &PageData) {
        let Some((owner, dir)) = self.list_owner() else { return };
        let Some(number) = self.own_lists.copies.hand(&owner, key) else { return };
        self.remember(key, Instant::now(), page.clone());
        self.write_kept(owner, dir, key, number);
    }

    /// Takes a mark of the current own-list turn and order before an outside read starts.
    pub(crate) fn list_mark(&self) -> rule::Mark {
        self.own_lists.lists.borrow().mark()
    }

    /// Starts a quiet round keeping pages for listed playlists that have no kept page here or
    /// whose name or `changed` stamp moved since they were kept (WIN-FIX-10).
    pub(super) fn start_keep_listed_playlists(self: &Rc<Self>) {
        self.own_lists.keep_stopped.set(false);
        self.keep_listed_playlists();
    }

    /// Quietly reads the next listed playlist that needs a kept page, one at a time, never in
    /// Offline mode, stopping the round at the first network error (WIN-FIX-10). The one that
    /// ended the last round so is tried last.
    fn keep_listed_playlists(self: &Rc<Self>) {
        if self.is_offline()
            || !self.own_lists.sidebar_listed.get()
            || self.own_lists.keep_busy.get()
            || self.own_lists.keep_stopped.get()
        {
            return;
        }
        let Some(client) = self.client() else { return };
        let now = self.list_now_ms();
        let next = {
            let playlists = self.playlists.borrow();
            let cache = self.cache.borrow();
            let cold = self.own_lists.cold.borrow();
            let lists = self.own_lists.lists.borrow();
            let tried = self.own_lists.keep_tried.borrow();
            let after = self.own_lists.keep_after.borrow();
            let first = playlists.iter().position(|listed| Some(&listed.id) == after.as_ref()).map_or(0, |at| at + 1);
            let (last, begin) = playlists.split_at(first);
            begin.iter().chain(last).find_map(|listed| {
                let key = format!("playlist:{}", listed.id);
                // (Its copy on this PC is being read: its turn comes when that is in, `kept_read`. Were
                // it passed over, one that failed would be before it again at every round.)
                if cold.contains_key(&key) {
                    return Some(None);
                }
                if lists.is_gone(&key) || lists.reading(&key, now) {
                    return None;
                }
                let kept = cache.get(&key).and_then(|(_, page)| page.playlist.as_ref());
                if rule::playlist_needs_keep(listed, kept, tried.get(&listed.id)) {
                    Some(Some((listed.id.clone(), rule::ListedMark::of(listed))))
                } else {
                    None
                }
            }).flatten()
        };
        let Some((id, listed_mark)) = next else { return };
        let turn = self.turn.get();
        let asked = Instant::now();
        let mark = self.list_mark();
        self.own_lists.keep_busy.set(true);
        self.own_lists.keep_tried.borrow_mut().insert(id.clone(), listed_mark.clone());
        self.api_pool.spawn(move || {
            let result = client.playlist(&id);
            post(move |ctl| {
                if ctl.turn.get() != turn {
                    return;
                }
                ctl.own_lists.keep_busy.set(false);
                if ctl.is_offline() {
                    let mut tried = ctl.own_lists.keep_tried.borrow_mut();
                    if tried.get(&id) == Some(&listed_mark) {
                        tried.remove(&id);
                    }
                    return;
                }
                match result {
                    Ok(playlist) => {
                        let key = format!("playlist:{id}");
                        if ctl.own_lists.lists.borrow().may_keep(&key, mark) {
                            ctl.keep_downloaded_playlist(playlist, asked, mark);
                            ctl.keep_listed_playlists();
                        } else {
                            let mut tried = ctl.own_lists.keep_tried.borrow_mut();
                            if tried.get(&id) == Some(&listed_mark) {
                                tried.remove(&id);
                            }
                            drop(tried);
                            if ctl.own_lists.lists.borrow().is_gone(&key) {
                                ctl.keep_listed_playlists();
                            } else {
                                ctl.own_lists.keep_stopped.set(true);
                            }
                        }
                    }
                    Err(ApiError::Network(_) | ApiError::Gateway(_) | ApiError::Busy(_)) => {
                        let mut tried = ctl.own_lists.keep_tried.borrow_mut();
                        if tried.get(&id) == Some(&listed_mark) {
                            tried.remove(&id);
                        }
                        ctl.own_lists.keep_stopped.set(true);
                        ctl.own_lists.keep_after.replace(Some(id));
                    }
                    Err(_) => {
                        ctl.keep_listed_playlists();
                    }
                }
            });
        });
    }

    /// Keeps the page of a playlist fetched for downloading (`with_songs_of` or `read_collections`)
    /// or quietly kept for the side bar (`keep_listed_playlists`), so an offline or unreachable
    /// start finds it in the side bar and opens it from disk even if the playlist was never opened
    /// on this PC. Does nothing if the playlist is neither listed nor kept downloaded, is a
    /// linking record, was deleted, has an own change in flight or settled/fenced since `mark`, or
    /// has a newer local edit or copy in memory.
    pub(crate) fn keep_downloaded_playlist(&self, playlist: Playlist, asked: Instant, mark: rule::Mark) {
        let key = format!("playlist:{}", playlist.id);
        let wanted = self.downloads.borrow().keeps_collection(&playlist.id)
            || self.playlists.borrow().iter().any(|listed| listed.id == playlist.id);
        if !self.own_lists.lists.borrow().may_keep(&key, mark)
            || !wanted
            || !nexus_core::playlists::page_may_be_kept(&playlist.comment)
            || self.own_lists.named.borrow().get(&playlist.id).is_some_and(|&at| at > asked)
            || self.cache.borrow().get(&key).is_some_and(|(at, _)| *at > asked)
            || self.own_lists.cold.borrow().get(&key).is_some_and(|cold| !cold.edits.is_empty())
        {
            return;
        }
        let mut page = crate::pages::playlist_page(playlist);
        let before_offers = self.cache.borrow().get(&key).map(|(_, kept)| kept.offers.clone()).unwrap_or_default();
        self.apply_recommended_offers(&key, &mut page, &before_offers, None);
        let unchanged = self.cache.borrow_mut().get_mut(&key).is_some_and(|(at, kept)| {
            let same = *kept == page;
            if same {
                *at = Instant::now();
            }
            same
        });
        if unchanged {
            self.playlist_picture(&key, true);
        } else {
            self.keep_list(&key, &page);
            self.observe_playlist(&page);
        }
    }

    /// As `keep_list`, with `spare`, a copy of the list as the server sent it made away from
    /// this thread (B6), kept in place of a copy made here; the presses not yet on the server
    /// are put over it as they were over `page`.
    fn keep_list_spared(&self, key: &str, page: &PageData, spare: Option<PageData>) {
        let Some(mut spare) = spare else { return self.keep_list(key, page) };
        if key == LIKED {
            self.put_likes_over(&mut spare);
        }
        // (Each overlay dates what it puts in when it is made: across a millisecond the two
        // copies differ, and the list taken is then kept as it is.)
        if spare != *page {
            return self.keep_list(key, page);
        }
        let Some((owner, dir)) = self.list_owner() else { return };
        let Some(number) = self.own_lists.copies.hand(&owner, key) else { return };
        self.remember(key, Instant::now(), spare);
        self.write_kept(owner, dir, key, number);
    }

    /// As `keep_list`, for a copy already put in memory (edited there: B6).
    fn kept_in_memory(&self, key: &str) {
        let Some((owner, dir)) = self.list_owner() else { return };
        let Some(number) = self.own_lists.copies.hand(&owner, key) else { return };
        self.write_kept(owner, dir, key, number);
    }

    /// Where Aurral has no picture of a playlist it is drawn from its songs' covers: they are those
    /// of the copy in memory, as the server has it now (`fresh`) or as it was kept on disk.
    pub(crate) fn playlist_picture(&self, key: &str, fresh: bool) {
        if let Some((_, page)) = self.cache.borrow().get(key)
            && let Some(playlist) = &page.playlist
        {
            self.covers.playlist_songs(self, playlist, &page.songs, fresh);
        }
    }

    /// The copy of `key` in memory, handed over as `number`, is written to disk in its turn.
    fn write_kept(&self, owner: String, dir: PathBuf, key: &str, number: u64) {
        self.playlist_picture(key, true);
        self.own_lists.writes.borrow_mut().insert((owner, key.to_string()), (dir.join(file_name(key)), number));
        if !self.own_lists.write_timer.running() {
            self.own_lists.write_due.set(Some(Instant::now() + Duration::from_millis(WRITE_AFTER_MS)));
            self.own_lists.write_timer.start(slint::TimerMode::SingleShot, Duration::from_millis(WRITE_AFTER_MS), || {
                with(|ctl| ctl.write_lists());
            });
        }
    }

    /// Hands the copies waiting to their thread: each is written only if it is still the
    /// newest of its list (one thread writes them, in order: checking first is enough).
    fn write_lists(&self) {
        self.own_lists.write_due.set(None);
        let writes: Vec<_> = self.own_lists.writes.borrow_mut().drain().collect();
        let now_owner = self.list_owner().map(|(owner, _)| owner);
        for ((owner, key), (file, number)) in writes {
            // The copy in memory is the newest handed over (a newer one replaces this write;
            // one dropped is not written, and nor is it when the account has changed).
            if now_owner.as_deref() != Some(owner.as_str()) {
                continue;
            }
            let Some(page) = self.cache.borrow().get(&key).map(|(_, page)| page.clone()) else { continue };
            let copies = self.own_lists.copies.clone();
            #[cfg(test)]
            let counted = self.own_lists.disk_writes.clone();
            self.own_lists.disk.spawn(move || {
                if copies.newest(&owner, &key, number) && store_page_within(&file, &page, None) {
                    copies.wrote(&owner, &key, number);
                    #[cfg(test)]
                    counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                }
            });
        }
    }

    /// As `write_timer` would, once due (the tests' loop runs no Slint timers).
    #[cfg(test)]
    pub(crate) fn write_lists_due(&self) {
        if self.own_lists.write_due.get().is_some_and(|due| Instant::now() >= due) {
            self.own_lists.write_timer.stop();
            self.write_lists();
        }
    }

    /// The app is ending: the copies waiting are written now, and the end waits for them (and
    /// any write under way) on their thread, bounded.
    pub(crate) fn write_lists_now(&self) {
        self.own_lists.write_timer.stop();
        self.write_lists();
        let (done, wait) = std::sync::mpsc::channel();
        self.own_lists.disk.spawn(move || {
            let _ = done.send(());
        });
        let _ = wait.recv_timeout(WRITE_WAIT_AT_EXIT);
    }

    /// Draws a new reading of the list on screen, keeping what the person is looking at: the
    /// song at the top of the view stays where it is, and the selection and the keyboard's row
    /// stay on their songs.
    pub(crate) fn take_list_in(self: &Rc<Self>, data: PageData) {
        if *self.page.borrow() == data {
            return let_go(data);
        }
        self.keep_view_over(|| {
            let scroll = self.ui.global::<ui::View>().get_scroll_y();
            self.apply_page(data, scroll);
        });
    }

    /// The rows of the list on screen drawn again after a change that came by itself (another
    /// device's dates added or order, the downloads' folder moved), keeping what the person is
    /// looking at as `take_list_in` does: no automatic update moves the first row seen or
    /// clears the selection (B5).
    pub(crate) fn redraw_keeping_view(&self) {
        self.keep_view_over(|| self.rebuild_tracks());
    }

    /// Draws the list on screen again by `draw`, keeping what the person is looking at: the
    /// song at the top of the view stays where it is, and the selection and the keyboard's row
    /// stay on their songs.
    fn keep_view_over(&self, draw: impl FnOnce()) {
        let view = self.ui.global::<ui::View>();
        let scroll = view.get_scroll_y();
        let ids = |ctl: &Controller| ctl.tracks_model.iter().map(|track| track.id).collect::<Vec<_>>();
        let old = ids(self);
        let chosen = rule::chosen_at(&old, self.selection.borrow().iter().copied());
        let cursor = rule::chosen_at(&old, self.selection_cursor.get());
        let anchor = rule::chosen_at(&old, self.selection_anchor.get());
        // The first row the person can see, below the controls once they stick (B5).
        let first = rule::first_visible_row(-scroll, view.get_rows_top());
        draw();
        let new = ids(self);
        if let Some(first) = first
            && let Some(place) = rule::kept_place(&old, &new, first)
        {
            view.set_scroll_y(scroll - (place as f32 - first as f32) * rule::ROW_HEIGHT);
        }
        if !chosen.is_empty() {
            self.set_selection(rule::places_of(&new, &chosen).into_iter().collect());
        }
        if let Some(&row) = rule::places_of(&new, &cursor).first() {
            self.set_cursor_row(Some(row), false);
        }
        self.selection_anchor.set(rule::places_of(&new, &anchor).first().copied());
    }

    /// A like or unlike of the song `id` made here (or put back), drawn at once in Liked
    /// songs: on screen, and in the copies kept in memory and on disk. `song` is the song, to
    /// put in.
    pub(crate) fn liked_here(self: &Rc<Self>, id: &str, liked: bool, song: Option<&Song>) {
        let song = song.filter(|song| crate::ids::same(&song.id, id)).map(liked_song);
        let on_screen = self.current_route() == Some(Route::Liked) && self.page.borrow().liked_songs;
        if on_screen {
            // (Changed where it is, not copied: a copy of a long list costs a frame: B6.)
            let had = self.page.borrow().songs.len();
            let edit = edit_liked_at(&mut self.page.borrow_mut(), id, liked, song.as_ref());
            if let Some(edit) = edit {
                // (Nothing the queue does on a change draws a page.)
                let page = self.page.borrow();
                self.source_list_now(LIKED, &page.songs);
                drop(page);
                self.keep_view_over(|| self.redraw_page_edited(&|at| moved_by(&edit, at), had));
            }
        }
        // The kept copy; one on disk only is read away from this thread and the edit put into
        // it then (an opening meanwhile waits for it). Nothing kept: the next reading has it,
        // with the presses put over it.
        // (Edited where it is kept, not copied: a copy of a long list costs a frame: B6.)
        let kept = self.cache.borrow_mut().remove(LIKED);
        let Some((at, mut page)) = kept else {
            self.read_kept(LIKED, Some(ListEdit::Like(id.to_string(), liked, song)));
            return;
        };
        let edited = edit_liked(&mut page, id, liked, song.as_ref());
        if edited && !on_screen {
            self.source_list_now(LIKED, &page.songs);
        }
        self.cache.borrow_mut().insert(LIKED.to_string(), (if edited { Instant::now() } else { at }, page));
        if edited {
            self.kept_in_memory(LIKED);
        }
    }

    /// A change made here to the playlist `id` (songs added or taken out), drawn at once
    /// wherever the playlist is shown: its rows, its count and running time, the side bar's
    /// count, the queue playing from it, and its copies in memory and on disk (B2). The server
    /// is told by the caller; a refusal drops the copies and reads it again.
    pub(crate) fn playlist_edited_here(self: &Rc<Self>, id: &str, edit: ListEdit) {
        let key = format!("playlist:{id}");
        let on_screen = self.on_screen_key().as_deref() == Some(key.as_str())
            && self.page.borrow().playlist.as_ref().is_some_and(|playlist| playlist.id == id);
        let count = if on_screen {
            let mut page = self.page.borrow().clone();
            if apply_edit(&mut page, &edit) {
                return self.playlist_page_now(id, page);
            }
            None
        } else {
            // (Edited where it is kept, not copied: B6.)
            let kept = self.cache.borrow_mut().remove(&key);
            match kept {
                Some((at, mut page)) => {
                    let edited = apply_edit(&mut page, &edit);
                    if edited {
                        self.source_list_now(&key, &page.songs);
                    }
                    let count = edited.then_some(page.songs.len());
                    self.cache.borrow_mut().insert(key.clone(), (if edited { Instant::now() } else { at }, page));
                    if edited {
                        self.kept_in_memory(&key);
                    }
                    count
                }
                None => {
                    // A copy on disk only: the edit goes into it when it is in.
                    self.read_kept(&key, Some(edit.clone()));
                    None
                }
            }
        };
        self.listed_count(id, count, &edit);
    }

    /// The playlist `id` on screen, as changed here (`page`): drawn without a jump, its count
    /// and running time with it, kept, and followed by the side bar and the queue (B2).
    pub(crate) fn playlist_page_now(self: &Rc<Self>, id: &str, mut page: PageData) {
        let key = format!("playlist:{id}");
        summed(&mut page);
        self.keep_list(&key, &page);
        self.source_list_now(&key, &page.songs);
        self.listed_count(id, Some(page.songs.len()), &ListEdit::Append(Vec::new()));
        self.take_list_in(page);
    }

    /// The side bar's count for the playlist `id`: `count` if known, else moved by `edit`.
    fn listed_count(&self, id: &str, count: Option<usize>, edit: &ListEdit) {
        let changed = {
            let mut playlists = self.playlists.borrow_mut();
            match playlists.iter_mut().find(|playlist| playlist.id == id) {
                Some(listed) => {
                    let was = listed.song_count;
                    listed.song_count = match (count, &edit) {
                        (Some(count), _) => count as u32,
                        (None, ListEdit::Append(songs)) => was.saturating_add(songs.len() as u32),
                        (None, ListEdit::Remove(chosen)) => was.saturating_sub(chosen.len() as u32),
                        (None, ListEdit::Unappend(ids)) => was.saturating_sub(ids.len() as u32),
                        (None, ListEdit::Like(..)) => was,
                    };
                    listed.song_count != was
                }
                None => false,
            }
        };
        if changed {
            self.show_playlists();
        }
    }

    /// The places in the list on screen now of `chosen` (each song with which copy of it it
    /// is), or None if any of them is gone: a menu acts on the songs it was opened on.
    pub(crate) fn chosen_now(&self, chosen: &[(String, usize)]) -> Option<Vec<usize>> {
        let ids: Vec<String> = self.page.borrow().songs.iter().map(|song| song.id.clone()).collect();
        let places = rule::places_of(&ids, chosen);
        (places.len() == chosen.len()).then_some(places)
    }

    /// Whether a Recommended question for playlist `id` is currently in flight or queued.
    fn recommended_busy_for(&self, id: &str) -> bool {
        self.own_lists.recommended_in_flight.borrow().as_ref().is_some_and(|(_, in_id)| in_id == id)
            || self.own_lists.recommended_pending.borrow().as_ref().is_some_and(|(pend_id, _)| pend_id == id)
    }

    /// Whether Recommended rows for playlist `id` (`key`) must stay as drawn until in-flight
    /// Recommended questions and in-flight own playlist changes settle.
    fn recommended_hold_for(&self, id: &str, key: &str) -> bool {
        self.recommended_busy_for(id) || self.own_lists.lists.borrow().in_flight(key) > 0
    }

    /// Clears the `requested` tick on any Recommended offer matching `ids` for `playlist_id`
    /// (both on screen and in the kept copy) when an add fails or times out.
    pub(crate) fn untick_recommended(&self, playlist_id: &str, ids: &[String]) {
        if ids.is_empty() {
            return;
        }
        let key = format!("playlist:{playlist_id}");
        let on_screen = self.on_screen_key().as_deref() == Some(key.as_str())
            && self.page.borrow().playlist.as_ref().is_some_and(|playlist| playlist.id == playlist_id);
        if on_screen {
            let mut changed = Vec::new();
            {
                let mut page = self.page.borrow_mut();
                for (index, offer) in page.offers.iter_mut().enumerate() {
                    if offer.requested && ids.iter().any(|id| crate::ids::same(&offer.song, id)) {
                        offer.requested = false;
                        changed.push(index);
                    }
                }
            }
            if !changed.is_empty() {
                let view = self.ui.global::<ui::View>();
                let offers = view.get_offers();
                for index in changed {
                    if let Some(mut row) = offers.row_data(index) {
                        row.requested = false;
                        offers.set_row_data(index, row);
                    }
                }
            }
        }
        let mut cache_changed = false;
        if let Some((_, kept)) = self.cache.borrow_mut().get_mut(&key) {
            for offer in &mut kept.offers {
                if offer.requested && ids.iter().any(|id| crate::ids::same(&offer.song, id)) {
                    offer.requested = false;
                    cache_changed = true;
                }
            }
        }
        if cache_changed {
            self.kept_in_memory(&key);
        }
    }

    /// Called when the Nexus server becomes ready to serve Recommended (`hello` arrived / session
    /// verified): if a playlist is already open on screen whose opening was never asked, asks once
    /// with `opening: true` (SHOULD 1).
    pub(crate) fn recommended_became_offered(self: &Rc<Self>) {
        let id = {
            let shown = self.own_lists.shown.borrow();
            let Some(shown) = shown.as_ref() else { return };
            if shown.waiting || shown.recommended_asked {
                return;
            }
            shown.key.strip_prefix("playlist:").map(str::to_owned)
        };
        if let Some(id) = id {
            self.ask_recommended(&id, true);
        }
    }

    /// Asks the Nexus server for playlist `id`'s Recommended set (`POST /nexus/api/recommended`),
    /// keeping at most one Recommended question out at a time so feature-call slots stay free
    /// for queue saving and Requests (9.7, 9.8).
    fn ask_recommended(self: &Rc<Self>, id: &str, opening: bool) {
        let key = format!("playlist:{id}");
        if self.is_offline()
            || !crate::nexus::recommended_offered()
            || self.own_lists.lists.borrow().is_gone(&key)
        {
            return;
        }
        let Some(context) = recommended_context() else { return };
        let Some(request) = nexus_core::nexus::recommended::Request::new(context.head(), id, opening) else { return };
        if opening && let Some(shown) = self.own_lists.shown.borrow_mut().as_mut().filter(|shown| shown.key == key) {
            shown.recommended_asked = true;
        }
        if self.own_lists.recommended_in_flight.borrow().is_some() {
            let mut pending = self.own_lists.recommended_pending.borrow_mut();
            let keep_opening = match pending.as_ref() {
                Some((same, was_opening)) if same == id => *was_opening || opening,
                _ => opening,
            };
            *pending = Some((id.to_string(), keep_opening));
            return;
        }
        let token = self.own_lists.recommended_next.get().wrapping_add(1);
        self.own_lists.recommended_next.set(token);
        *self.own_lists.recommended_in_flight.borrow_mut() = Some((token, id.to_string()));
        let turn = self.turn.get();
        let playlist_id = id.to_string();
        self.api_pool.spawn(move || {
            let answer = ask_recommended_call(context, &request);
            post(move |ctl| ctl.recommended_answered(token, turn, context, &playlist_id, answer));
        });
    }

    /// Applies a Recommended answer if the account and page are still the same, drops it
    /// otherwise, and starts any queued Recommended question for the playlist now on screen.
    fn recommended_answered(
        self: &Rc<Self>,
        token: u64,
        turn: u64,
        context: crate::app_nexus_calls::Context,
        id: &str,
        answer: Option<nexus_core::nexus::recommended::Answer>,
    ) {
        use nexus_core::nexus::recommended::{Answer, Why};

        if self.turn.get() != turn {
            return;
        }
        {
            let mut in_flight = self.own_lists.recommended_in_flight.borrow_mut();
            if in_flight.as_ref().is_some_and(|(active, _)| *active == token) {
                *in_flight = None;
            }
        }
        let pending = self.own_lists.recommended_pending.borrow_mut().take();
        let same_playlist_waiting = pending.as_ref().is_some_and(|(next_id, _)| next_id == id);
        let key = format!("playlist:{id}");
        let still_here = self.on_screen_key().as_deref() == Some(key.as_str());
        if still_here && recommended_owns(context) && !self.is_offline() && !self.own_lists.lists.borrow().is_gone(&key) {
            if let Some(answer) = answer.as_ref() {
                match answer {
                    Answer::Songs(_) => {
                        self.own_lists.recommended_answers.borrow_mut().insert(key.clone(), answer.clone());
                    }
                    Answer::None(Why::Nothing | Why::NotYours) => {
                        self.own_lists.recommended_answers.borrow_mut().remove(&key);
                    }
                    Answer::None(Why::Later) => {}
                }
            }
            // If a newer question for the same playlist is waiting, remember this answer above but
            // do not draw it: it may name a song added since, and the newer one will draw cleanly.
            // Otherwise always tidy/update the rows on screen, also on Later or no answer. While
            // another add waits for the music server, its row and all that have no new song keep
            // their places (`shown_while_adding`).
            if !same_playlist_waiting {
                self.apply_recommended_on_screen(&key, id, answer.as_ref());
            }
        }
        if let Some((next_id, next_opening)) = pending {
            let next_key = format!("playlist:{next_id}");
            if self.on_screen_key().as_deref() == Some(next_key.as_str()) {
                self.ask_recommended(&next_id, next_opening);
            }
        }
    }

    /// After an add to playlist `id` succeeds on the server, asks Nexus with `opening: false`
    /// while the playlist is still on screen so any removed Recommended row's gap fills in place.
    /// `songs`: those added. If an earlier add of them was said not to be made, this asks for it too.
    pub(crate) fn recommended_after_add(self: &Rc<Self>, id: &str, songs: &[String]) {
        self.own_lists.edit_limits.borrow_mut().added(id, songs);
        let key = format!("playlist:{id}");
        if self.on_screen_key().as_deref() == Some(key.as_str()) {
            self.ask_recommended(id, false);
        }
    }

    /// Re-runs `recommended::shown` on the open playlist page when a new copy of the library
    /// arrives, without making any server call (9.7). Held while a Recommended question or an
    /// own playlist change is in flight so rows do not jump mid-add.
    pub(super) fn refresh_recommended_from_library(self: &Rc<Self>) {
        let Some(key) = self.on_screen_key() else { return };
        let Some(id) = key.strip_prefix("playlist:") else { return };
        if self.recommended_hold_for(id, &key) {
            return;
        }
        self.apply_recommended_on_screen(&key, id, None);
    }

    /// Computes the Recommended rows for the playlist on screen first and only clones `PageData`
    /// when the rows, heading, or note actually changed (SHOULD 2, B6).
    fn apply_recommended_on_screen(
        self: &Rc<Self>,
        key: &str,
        id: &str,
        incoming: Option<&nexus_core::nexus::recommended::Answer>,
    ) {
        let drawn = self.own_lists.shown.borrow().as_ref().is_some_and(|shown| shown.key == key && shown.drawn)
            && self.page.borrow().playlist.as_ref().is_some_and(|playlist| playlist.id == id);
        if !drawn {
            return;
        }
        let next = {
            let current = self.page.borrow();
            let adding = self.own_lists.edit_limits.borrow().being_added(id);
            let (offers, heading, note) = self.compute_recommended_offers(key, &current.songs, &current.offers, incoming, &adding);
            if offers == current.offers && heading == current.offers_heading && note == current.offers_note {
                return;
            }
            let mut page = current.clone();
            page.offers = offers;
            page.offers_heading = heading;
            page.offers_note = note;
            page
        };
        self.keep_list(key, &next);
        self.take_list_in(next);
    }

    /// Updates `page.offers`, `page.offers_heading`, and `page.offers_note` from the Nexus
    /// server's Recommended set using `nexus_core::nexus::recommended::shown`.
    fn apply_recommended_offers(
        &self,
        key: &str,
        page: &mut PageData,
        before_offers: &[crate::pages::OfferData],
        incoming: Option<&nexus_core::nexus::recommended::Answer>,
    ) {
        let adding = key.strip_prefix("playlist:").map(|id| self.own_lists.edit_limits.borrow().being_added(id)).unwrap_or_default();
        let (offers, heading, note) = self.compute_recommended_offers(key, &page.songs, before_offers, incoming, &adding);
        page.offers = offers;
        page.offers_heading = heading;
        page.offers_note = note;
    }

    /// Computes `(offers, heading, note)` for playlist `key` using `recommended::shown`, looking
    /// each candidate song up in the library copy at most once (SHOULD 2). `adding`: the songs on
    /// their way into the playlist, whose rows keep their places.
    fn compute_recommended_offers(
        &self,
        key: &str,
        songs: &[Song],
        before_offers: &[crate::pages::OfferData],
        incoming: Option<&nexus_core::nexus::recommended::Answer>,
        adding: &[String],
    ) -> (Vec<crate::pages::OfferData>, String, String) {
        use nexus_core::nexus::recommended::{self, Answer, Why};

        let Some(id) = key.strip_prefix("playlist:") else {
            return (Vec::new(), String::new(), String::new());
        };
        if !recommended::may_have(id) {
            return (Vec::new(), String::new(), String::new());
        }
        let remembered = self.own_lists.recommended_answers.borrow().get(key).cloned();
        let answer = incoming.or(remembered.as_ref());
        let before_ids: Vec<String> = before_offers.iter().map(|offer| offer.song.clone()).collect();
        let listed: Vec<&str> = songs.iter().map(|song| song.id.as_str()).collect();
        let index = crate::search::current();
        let candidates: &[String] = match answer {
            Some(Answer::Songs(ids)) => ids.as_slice(),
            Some(Answer::None(Why::Nothing | Why::NotYours)) => &[],
            Some(Answer::None(Why::Later)) | None => before_ids.as_slice(),
        };
        let found: Vec<(&str, Option<&Song>)> = if let Some(index) = index.as_ref() {
            candidates.iter().map(|song_id| (song_id.as_str(), index.song(song_id))).collect()
        } else {
            Vec::new()
        };
        let lookup = |song_id: &str| -> Option<&Song> {
            found.iter().find(|(candidate, _)| *candidate == song_id).and_then(|(_, song)| *song)
        };
        let ids = recommended::shown_while_adding(&before_ids, answer, &listed, adding, |song_id| {
            if index.is_some() {
                lookup(song_id).is_some()
            } else {
                before_offers.iter().any(|offer| crate::ids::same(&offer.song, song_id))
            }
        });
        let offers: Vec<crate::pages::OfferData> = ids
            .iter()
            .filter_map(|song_id| {
                if let Some(song) = lookup(song_id) {
                    let mut offer = crate::pages::recommended_offer(song);
                    if let Some(prev) = before_offers.iter().find(|prev| crate::ids::same(&prev.song, song_id)) {
                        offer.requested = prev.requested;
                    }
                    Some(offer)
                } else {
                    before_offers.iter().find(|prev| crate::ids::same(&prev.song, song_id)).cloned()
                }
            })
            .collect();
        if offers.is_empty() {
            (Vec::new(), String::new(), String::new())
        } else {
            (offers, crate::pages::RECOMMENDED_HEADING.into(), crate::pages::RECOMMENDED_NOTE.into())
        }
    }
}

fn recommended_context() -> Option<crate::app_nexus_calls::Context> {
    #[cfg(test)]
    if let Some(context) = test_recommended_context() {
        return Some(context);
    }
    crate::app_nexus_calls::current().filter(|now| now.verified && !now.offline)
}

fn recommended_owns(context: crate::app_nexus_calls::Context) -> bool {
    #[cfg(test)]
    if test_recommended_context().is_some() {
        return true;
    }
    crate::app_nexus_calls::owns(context)
}

fn ask_recommended_call(
    context: crate::app_nexus_calls::Context,
    request: &nexus_core::nexus::recommended::Request,
) -> Option<nexus_core::nexus::recommended::Answer> {
    #[cfg(test)]
    {
        let stub = TEST_RECOMMENDED.lock().unwrap_or_else(|p| p.into_inner()).clone();
        if let Some(stub) = stub {
            return stub(request.playlist.clone(), request.opening);
        }
    }
    let body = nexus_core::nexus::account::encode(request).ok()?;
    let reply = crate::app_nexus_calls::post(context, nexus_core::nexus::recommended::PATH, body.bytes()).ok()?;
    (reply.status == 200).then(|| nexus_core::nexus::account::read(&reply.body).ok()).flatten()
}

#[cfg(test)]
fn test_recommended_context() -> Option<crate::app_nexus_calls::Context> {
    if TEST_RECOMMENDED.lock().unwrap_or_else(|p| p.into_inner()).is_none() {
        return None;
    }
    Some(crate::app_nexus_calls::Context {
        generation: 1,
        backend: crate::app_nexus_calls::BackendId::from_bytes([1; 16]),
        account: crate::app_nexus_calls::AccountId::new(1)?,
        session: crate::app_nexus_calls::SessionId::new(1)?,
        restore: 0,
        life: 1,
        offline: false,
        verified: true,
        checking: false,
    })
}

#[cfg(test)]
type RecommendedStub = std::sync::Arc<
    dyn Fn(String, bool) -> Option<nexus_core::nexus::recommended::Answer> + Send + Sync,
>;
#[cfg(test)]
static TEST_RECOMMENDED: std::sync::Mutex<Option<RecommendedStub>> = std::sync::Mutex::new(None);
#[cfg(test)]
static TEST_RECOMMENDED_OFFERED: std::sync::Mutex<Option<bool>> = std::sync::Mutex::new(None);

#[cfg(test)]
pub(crate) fn test_recommended_offered() -> Option<bool> {
    *TEST_RECOMMENDED_OFFERED.lock().unwrap_or_else(|p| p.into_inner())
}

#[cfg(test)]
pub(crate) struct RecommendedTest;

#[cfg(test)]
impl RecommendedTest {
    pub(crate) fn install(
        offered: bool,
        handler: impl Fn(String, bool) -> Option<nexus_core::nexus::recommended::Answer> + Send + Sync + 'static,
    ) -> Self {
        *TEST_RECOMMENDED.lock().unwrap_or_else(|p| p.into_inner()) = Some(std::sync::Arc::new(handler));
        *TEST_RECOMMENDED_OFFERED.lock().unwrap_or_else(|p| p.into_inner()) = Some(offered);
        Self
    }

    pub(crate) fn set_offered(&self, offered: bool) {
        *TEST_RECOMMENDED_OFFERED.lock().unwrap_or_else(|p| p.into_inner()) = Some(offered);
    }
}

#[cfg(test)]
impl Drop for RecommendedTest {
    fn drop(&mut self) {
        *TEST_RECOMMENDED.lock().unwrap_or_else(|p| p.into_inner()) = None;
        *TEST_RECOMMENDED_OFFERED.lock().unwrap_or_else(|p| p.into_inner()) = None;
    }
}

#[cfg(test)]
mod tests;
