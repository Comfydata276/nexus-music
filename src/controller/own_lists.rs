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
//!   replaced whole or not at all.
//! * A like or unlike made here is drawn at once in Liked songs, on screen and in its kept
//!   copies ([`Controller::liked_here`]); any reading of Liked songs has the presses not yet on
//!   the server put over it.
//! * An answer is taken in without disturbing what the person is looking at: the song at the
//!   top of the view stays there, and the selection stays on its songs
//!   ([`Controller::take_list_in`]).

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use nexus_core::own_lists::{self as rule, Copies, Edit, Lists, Moment, Seen, Ticket, SIDEBAR};
use slint::{ComponentHandle as _, Model as _};

use super::{Controller, Route, file_name, post, read_page, store_page, with};
use crate::pages::PageData;
use crate::subsonic::{ApiError, Song};
use crate::ui;

/// The height of a song's row on a list page (ui/pages.slint, `TrackListPage.row-height`).
const ROW_HEIGHT: f32 = 56.0;
/// Liked songs' key in the page cache.
pub(crate) const LIKED: &str = "liked";
/// The quickest the check comes round again, so a reading due "now" that is not asked (one is
/// on its way to its thread) cannot spin.
const LEAST_WAIT_MS: u64 = 250;

pub struct OwnLists {
    lists: RefCell<Lists>,
    copies: Copies,
    /// The own list on screen, and whether it is drawn from a kept copy or a taken answer
    /// (not a hint or a blank panel): an answer is then taken in without a jump.
    shown: RefCell<Option<Shown>>,
    timer: slint::Timer,
    epoch: Instant,
    /// Moves the lists' clock on, in tests.
    #[cfg(test)]
    pub(crate) shift_ms: std::cell::Cell<u64>,
}

#[derive(Debug, Clone)]
struct Shown {
    key: String,
    drawn: bool,
    /// Where the page opens once drawn (a visit back keeps its place).
    scroll: f32,
}

impl Default for OwnLists {
    fn default() -> Self {
        Self {
            lists: RefCell::new(Lists::new()),
            copies: Copies::default(),
            shown: RefCell::default(),
            timer: slint::Timer::default(),
            epoch: Instant::now(),
            #[cfg(test)]
            shift_ms: Default::default(),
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
    let ids: Vec<&str> = page.songs.iter().map(|song| song.id.as_str()).collect();
    match rule::like_edit(&ids, id, liked) {
        Edit::Nothing => return false,
        Edit::Insert(at) => {
            let Some(song) = song else { return false };
            page.songs.insert(at, song.clone());
        }
        Edit::Remove(places) => {
            for at in places {
                page.songs.remove(at);
            }
        }
    }
    page.can_play = !page.songs.is_empty();
    page.meta = super::count(page.songs.len() as u32, "song");
    true
}

/// A song liked here, as Liked songs lists it.
fn liked_song(song: &Song) -> Song {
    Song { starred: Some(chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)), ..song.clone() }
}

/// What a background reading of a list leaves as it was: the songs suggested for a playlist
/// (picked afresh at random each time it is opened, so not changed under the person's eyes).
/// Those now in the list are no longer suggested.
fn keep_extras(page: &mut PageData, kept: &PageData) {
    let listed: std::collections::HashSet<&str> = page.songs.iter().map(|song| song.id.as_str()).collect();
    page.offers = kept.offers.iter().filter(|offer| !listed.contains(offer.song.as_str())).cloned().collect();
    page.offers_heading = kept.offers_heading.clone();
    page.offers_note = kept.offers_note.clone();
}

/// How much of a list to read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    /// The list itself (a look at a list already drawn, or for the queue).
    List,
    /// With its extras, part by part (a first load, Ctrl+R, a reading ahead of a click).
    Whole,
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

    fn list_failed(&self, key: &str, ticket: Ticket) {
        let now = self.list_now_ms();
        self.own_lists.lists.borrow_mut().failed(key, ticket, now);
    }

    /// A new account's turn: nothing asked, read or drawn for the last one counts.
    pub(super) fn new_list_turn(&self) {
        self.own_lists.lists.borrow_mut().new_turn(self.turn.get());
        *self.own_lists.shown.borrow_mut() = None;
        self.own_lists.timer.stop();
    }

    /// Offline mode was switched on or off: on, nothing is asked, and no answer on its way is
    /// taken.
    pub(crate) fn lists_offline(&self, on: bool) {
        self.own_lists.lists.borrow_mut().offline(on);
        self.arm_list_check();
    }

    /// An own change to `key` is on its way to the server.
    pub(crate) fn list_changing(&self, key: &str) {
        self.own_lists.lists.borrow_mut().changing(key);
    }

    /// The server has answered an own change to `key`.
    pub(crate) fn list_changed(&self, key: &str) {
        self.own_lists.lists.borrow_mut().changed(key);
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
            self.read_list(route, key.to_string(), ticket, Stage::List);
        }
        self.arm_list_check();
    }

    /// The playlist `key` was deleted: its copies go, and none is made again.
    pub(crate) fn list_deleted(self: &Rc<Self>, key: &str) {
        self.own_lists.lists.borrow_mut().deleted(key);
        let turn = self.turn.get();
        self.own_lists.copies.retire(turn, key);
        self.cache.borrow_mut().remove(key);
        if let Some(dir) = self.pages_dir() {
            let file = dir.join(file_name(key));
            let _ = std::fs::remove_file(&file);
            // (Behind any write of it already under way, on the same thread.)
            self.quick_pool.spawn(move || {
                let _ = std::fs::remove_file(&file);
            });
        }
    }

    /// The kept copies of the own lists under `prefix` are dropped (`Controller::invalidate`):
    /// no write queued before now is made, and a write under way when they were dropped is
    /// taken off the disk after it.
    pub(super) fn lists_dropped(&self, prefix: &str) {
        let Some(dir) = self.pages_dir() else { return };
        let (turn, copies) = (self.turn.get(), self.own_lists.copies.clone());
        let mut fenced = copies.fence_prefix(turn, prefix);
        if own_route(prefix).is_some() && !fenced.iter().any(|(key, _)| key == prefix) {
            fenced.push((prefix.to_string(), copies.fence(turn, prefix)));
        }
        for (key, fence) in fenced {
            let file = dir.join(file_name(&key));
            let copies = copies.clone();
            self.quick_pool.spawn(move || {
                if copies.newest(turn, &key, fence) {
                    let _ = std::fs::remove_file(&file);
                }
            });
        }
    }

    /// The side bar's playlists are asked for, as the person asked (a reload, a sign-in).
    pub(crate) fn reload_playlists(self: &Rc<Self>) {
        if let Some(ticket) = self.list_ask(SIDEBAR, Moment::Forced) {
            self.read_sidebar(ticket);
        }
    }

    /// An own change to the playlists was made: the side bar is read in a shown window (or on
    /// coming back to it).
    pub(crate) fn sidebar_changed(self: &Rc<Self>) {
        if let Some(ticket) = self.list_ask(SIDEBAR, Moment::Changed) {
            self.read_sidebar(ticket);
        }
    }

    fn read_sidebar(self: &Rc<Self>, ticket: Ticket) {
        let Some(client) = self.client() else { return };
        let turn = self.turn.get();
        self.api_pool.spawn(move || {
            post(move |ctl| ctl.list_started(SIDEBAR, ticket, turn));
            let answer = client.playlists();
            post(move |ctl| {
                if ctl.turn.get() != turn {
                    return;
                }
                match answer {
                    Ok(playlists) => {
                        if ctl.own_lists.lists.borrow_mut().answered(SIDEBAR, ticket) {
                            ctl.playlists_arrived(playlists);
                        }
                    }
                    Err(_) => ctl.list_failed(SIDEBAR, ticket),
                }
            });
        });
    }

    /// The side bar says the playlist on screen has another count of songs than the page:
    /// it is asked for again (while on screen in a shown window), and taken in without a jump.
    pub(super) fn playlist_count_changed(self: &Rc<Self>, key: &str) {
        if let Some(route) = own_route(key)
            && let Some(ticket) = self.list_ask(key, Moment::Changed)
        {
            self.read_list(route, key.to_string(), ticket, Stage::List);
        }
    }

    /// The side bar says the playlist the queue plays from (not on screen) has changed: it is
    /// read for the queue to follow, and kept.
    pub(super) fn playing_list_changed(self: &Rc<Self>, key: &str) {
        if let Some(route) = own_route(key)
            && let Some(ticket) = self.list_ask(key, Moment::Playing)
        {
            self.read_list(route, key.to_string(), ticket, Stage::List);
        }
    }

    /// The pointer rests on a link to a playlist with no kept copy: it is read ahead of the
    /// click, the same way as any reading, and kept.
    pub(super) fn read_list_ahead(self: &Rc<Self>, route: Route) {
        let Some(key) = own_key(&route) else { return };
        if let Some(ticket) = self.list_ask(&key, Moment::Hover) {
            self.read_list(route, key, ticket, Stage::Whole);
        }
    }

    /// The page on screen is not an own list: nothing is checked.
    pub(super) fn left_own_lists(&self) {
        *self.own_lists.shown.borrow_mut() = None;
        self.own_lists.timer.stop();
    }

    /// Arms the check for the list on screen at the time it is next due, or stops it.
    pub(crate) fn arm_list_check(&self) {
        let Some(key) = self.on_screen_key() else { return self.own_lists.timer.stop() };
        let now = self.list_now_ms();
        let due = self.own_lists.lists.borrow().next_check_ms(&key, now, self.list_seen(&key));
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

    /// The check has come round: the list on screen is asked for again if that is due.
    pub(crate) fn own_list_tick(self: &Rc<Self>) {
        let (Some(route), Some(key)) = (self.current_route(), self.on_screen_key()) else {
            return self.own_lists.timer.stop();
        };
        if let Some(ticket) = self.list_ask(&key, Moment::Tick) {
            self.read_list(route, key, ticket, Stage::List);
        }
        self.arm_list_check();
    }

    /// The window has come to the front (activated, restored, or back from the tray): the
    /// side bar's playlists and the list on screen are asked for, unless just read.
    pub(crate) fn came_to_front(self: &Rc<Self>) {
        if let Some(ticket) = self.list_ask(SIDEBAR, Moment::Front) {
            self.read_sidebar(ticket);
        }
        if let (Some(route), Some(key)) = (self.current_route(), self.on_screen_key())
            && let Some(ticket) = self.list_ask(&key, Moment::Front)
        {
            self.read_list(route, key, ticket, Stage::List);
        }
        self.arm_list_check();
    }

    /// The server can be reached again: the list on screen and the side bar are asked for (in
    /// a shown window).
    pub(crate) fn lists_back_online(self: &Rc<Self>) {
        if let Some(ticket) = self.list_ask(SIDEBAR, Moment::Changed) {
            self.read_sidebar(ticket);
        }
        if let (Some(route), Some(key)) = (self.current_route(), self.on_screen_key())
            && let Some(ticket) = self.list_ask(&key, Moment::Changed)
        {
            self.read_list(route, key, ticket, Stage::List);
        }
        self.arm_list_check();
    }

    /// The copy of `key` kept on this PC, and its age: from memory, else from disk, whatever
    /// its size (so opening it never shows a blank panel first).
    pub(crate) fn kept_list(&self, key: &str) -> Option<(Duration, PageData)> {
        if let Some((at, data)) = self.cache.borrow().get(key) {
            return Some((at.elapsed(), data.clone()));
        }
        if self.own_lists.lists.borrow().is_gone(key) {
            return None;
        }
        let (age, data) = read_page(&self.pages_dir()?.join(file_name(key)))?;
        self.remember(key, Instant::now().checked_sub(age).unwrap_or_else(Instant::now), data.clone());
        Some((age, data))
    }

    /// Opens (or, with `force`, reloads) the own list `route`: its kept copy at once if there
    /// is one, else what is known of it (`hint`) or a blank panel; and the server is asked for
    /// it as `Lists::ask` decides.
    pub(super) fn show_own(self: &Rc<Self>, route: Route, key: String, scroll: f32, force: bool, hint: Option<PageData>) {
        let view = self.ui.global::<ui::View>();
        let was = self.own_lists.shown.borrow().clone().filter(|shown| shown.key == key);
        let mut drawn = force && was.as_ref().is_some_and(|shown| shown.drawn);
        if !force {
            match self.kept_list(&key) {
                Some((age, mut data)) => {
                    if key == LIKED {
                        self.put_likes_over(&mut data);
                    }
                    self.apply_page(data, scroll);
                    let now = self.list_now_ms();
                    if let Some(at) = now.checked_sub(u64::try_from(age.as_millis()).unwrap_or(u64::MAX)) {
                        self.own_lists.lists.borrow_mut().kept_from(&key, at);
                    }
                    drawn = true;
                }
                None => match hint {
                    Some(hint) => self.apply_page(hint, 0.0),
                    None => {
                        view.set_loading(true);
                        view.set_scroll_y(0.0);
                    }
                },
            }
        }
        *self.own_lists.shown.borrow_mut() = Some(Shown { key: key.clone(), drawn, scroll });
        if drawn {
            view.set_error("".into());
        }
        // Opening with nothing kept is the person asking for it, as Ctrl+R is.
        let moment = if force || !drawn { Moment::Forced } else { Moment::Opened };
        let gone = self.own_lists.lists.borrow().is_gone(&key);
        match self.list_ask(&key, moment) {
            Some(ticket) => {
                let stage = if force || !drawn { Stage::Whole } else { Stage::List };
                self.read_list(route, key, ticket, stage);
            }
            None if !drawn && gone => {
                view.set_loading(false);
                view.set_error("This playlist has been deleted.".into());
            }
            None if !drawn && self.is_offline() => {
                view.set_loading(false);
                view.set_error("This list isn't kept on this PC, and the server can't be reached.".into());
            }
            // (One is on its way: its answer is drawn when it is in.)
            None => {}
        }
        self.arm_list_check();
    }

    /// Reads the own list `route` for `ticket`, away from this thread; every part of the answer
    /// is put to the one decision before it is drawn, kept or handed to the queue.
    fn read_list(self: &Rc<Self>, route: Route, key: String, ticket: Ticket, stage: Stage) {
        let Some(client) = self.client() else { return self.list_failed(&key, ticket) };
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
                post(move |ctl| ctl.list_answer(&route, &key, ticket, turn, first, stage == Stage::Whole));
            }
            let Some(page) = page.filter(|_| stage == Stage::Whole) else { return };
            let mut publish = {
                let key = key.clone();
                move |part: PageData| {
                    let key = key.clone();
                    post(move |ctl| ctl.list_part(&key, ticket, turn, part, false));
                }
            };
            let whole = crate::pages::enrich(&client, &route, &page, &mut publish, &crate::requests::always_wanted()).unwrap_or(page);
            post(move |ctl| ctl.list_part(&key, ticket, turn, whole, true));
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
        self: &Rc<Self>, route: &Route, key: &str, ticket: Ticket, turn: u64, answer: crate::subsonic::ApiResult<PageData>,
        whole: bool,
    ) {
        // Another account's: nothing of it is touched.
        if self.turn.get() != turn {
            return;
        }
        match answer {
            Ok(mut page) => {
                if self.own_lists.lists.borrow_mut().answered(key, ticket) {
                    let on_screen = self.on_screen_key().as_deref() == Some(key);
                    let drawn = on_screen && self.own_lists.shown.borrow().as_ref().is_some_and(|shown| shown.drawn);
                    // A look at a list already drawn leaves its suggestions as they were; a
                    // whole reading brings its own in its later parts.
                    if !whole {
                        if drawn {
                            keep_extras(&mut page, &self.page.borrow());
                        } else if let Some((_, kept)) = self.cache.borrow().get(key) {
                            keep_extras(&mut page, kept);
                        }
                    }
                    self.take_reading(key, page);
                }
            }
            Err(error) => {
                let gone = matches!(route, Route::Playlist(_)) && matches!(error, ApiError::Server { code: 70, .. });
                if gone && self.own_lists.lists.borrow_mut().gone(key, ticket) {
                    self.playlist_gone(key);
                } else {
                    self.list_failed(key, ticket);
                    if matches!(error, ApiError::Network(_)) && !self.settings.borrow().offline {
                        self.set_unreachable(true);
                    }
                    let on_screen = self.on_screen_key().as_deref() == Some(key);
                    let drawn = self.own_lists.shown.borrow().as_ref().is_some_and(|shown| shown.drawn);
                    if on_screen && !drawn {
                        let view = self.ui.global::<ui::View>();
                        view.set_loading(false);
                        view.set_error(error.to_string().into());
                    }
                }
            }
        }
        self.arm_list_check();
    }

    /// A later part of a whole reading: drawn (and, the last, kept) only if its first part was
    /// taken and nothing since would have passed it over.
    fn list_part(self: &Rc<Self>, key: &str, ticket: Ticket, turn: u64, mut page: PageData, last: bool) {
        if self.turn.get() != turn || !self.own_lists.lists.borrow_mut().took(key, ticket) {
            return;
        }
        if key == LIKED {
            self.put_likes_over(&mut page);
        }
        if last {
            self.keep_list(key, &page);
            self.observe_playlist(&page);
            self.source_list_now(key, &page.songs);
        }
        if self.on_screen_key().as_deref() == Some(key) && self.own_lists.shown.borrow().as_ref().is_some_and(|shown| shown.drawn) {
            self.take_list_in(page);
        }
    }

    /// A reading taken: kept, handed to the queue playing from it, and drawn if on screen.
    fn take_reading(self: &Rc<Self>, key: &str, mut page: PageData) {
        if key == LIKED {
            self.put_likes_over(&mut page);
        }
        self.keep_list(key, &page);
        self.observe_playlist(&page);
        self.source_list_now(key, &page.songs);
        if self.on_screen_key().as_deref() != Some(key) {
            return;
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
    }

    /// The server says the playlist `key` is not there (deleted elsewhere): its copies go.
    fn playlist_gone(self: &Rc<Self>, key: &str) {
        self.list_deleted(key);
        if self.on_screen_key().as_deref() == Some(key) {
            let view = self.ui.global::<ui::View>();
            view.set_loading(false);
            view.set_error("This playlist has been deleted.".into());
        }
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
    pub(crate) fn keep_list(&self, key: &str, page: &PageData) {
        let turn = self.turn.get();
        let Some(number) = self.own_lists.copies.hand(turn, key) else { return };
        self.remember(key, Instant::now(), page.clone());
        let Some(dir) = self.pages_dir() else { return };
        let (file, page, copies, key) = (dir.join(file_name(key)), page.clone(), self.own_lists.copies.clone(), key.to_string());
        self.quick_pool.spawn(move || {
            // (One thread writes them: checking first is enough.)
            if copies.newest(turn, &key, number) {
                store_page(&file, &page);
            }
        });
    }

    /// Draws a new reading of the list on screen, keeping what the person is looking at: the
    /// song at the top of the view stays where it is, and the selection and the keyboard's row
    /// stay on their songs.
    pub(crate) fn take_list_in(self: &Rc<Self>, data: PageData) {
        if *self.page.borrow() == data {
            return;
        }
        let view = self.ui.global::<ui::View>();
        let scroll = view.get_scroll_y();
        let ids = |ctl: &Controller| ctl.tracks_model.iter().map(|track| track.id.to_string()).collect::<Vec<_>>();
        let old = ids(self);
        let chosen = rule::chosen_at(&old, self.selection.borrow().iter().copied());
        let cursor = rule::chosen_at(&old, self.selection_cursor.get());
        let anchor = rule::chosen_at(&old, self.selection_anchor.get());
        // The row at the top of the view, once the view is down among the rows.
        let below = -scroll - view.get_rows_top();
        let first = (below > 0.0).then(|| (below / ROW_HEIGHT).floor() as usize);
        self.apply_page(data, scroll);
        let new = ids(self);
        if let Some(first) = first
            && let Some(place) = rule::kept_place(&old, &new, first)
        {
            view.set_scroll_y(scroll - (place as f32 - first as f32) * ROW_HEIGHT);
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
        let song = song.filter(|song| song.id == id).map(liked_song);
        let on_screen = self.current_route() == Some(Route::Liked) && self.page.borrow().liked_songs;
        if on_screen {
            let mut page = self.page.borrow().clone();
            if edit_liked(&mut page, id, liked, song.as_ref()) {
                self.source_list_now(LIKED, &page.songs);
                self.take_list_in(page);
            }
        }
        // The kept copy, read from disk now if not in memory (an opening straight after then
        // has the edit). Nothing kept: the next reading has it, with the presses put over it.
        let Some((_, mut page)) = self.kept_list(LIKED) else { return };
        if edit_liked(&mut page, id, liked, song.as_ref()) {
            if !on_screen {
                self.source_list_now(LIKED, &page.songs);
            }
            self.keep_list(LIKED, &page);
        }
    }

    /// The places in the list on screen now of `chosen` (each song with which copy of it it
    /// is), or None if any of them is gone: a menu acts on the songs it was opened on.
    pub(crate) fn chosen_now(&self, chosen: &[(String, usize)]) -> Option<Vec<usize>> {
        let ids: Vec<String> = self.page.borrow().songs.iter().map(|song| song.id.clone()).collect();
        let places = rule::places_of(&ids, chosen);
        (places.len() == chosen.len()).then_some(places)
    }
}

#[cfg(test)]
mod tests;
