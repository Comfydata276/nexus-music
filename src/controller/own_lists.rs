//! Liked songs and the playlists, kept up to date on screen (C59).
//!
//! What to ask for and when, and which answers to take, are decided in
//! `nexus_core::own_lists`; here they are asked for and drawn:
//!
//! * A like or unlike made here is drawn at once in Liked songs: on screen, in the copy kept in
//!   memory, and in the one kept on disk ([`Controller::liked_here`]). The kept copy is never
//!   dropped for it, so Liked songs opens at once, online or offline.
//! * The list on screen is asked for again when it is opened, when the window comes to the
//!   front, and every 30 s while it stays on screen ([`Controller::own_list_tick`]). An answer
//!   is taken in without disturbing what the person is looking at: the song at the top of the
//!   view stays there, and the selection stays on its songs ([`Controller::take_list_in`]).

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nexus_core::own_lists::{self as rule, Edit, ListReads, Moment, Seen, Ticket};
use slint::{ComponentHandle as _, Model as _};

use super::{Controller, Route, file_name, post, read_page, store_page, with};
use crate::pages::PageData;
use crate::subsonic::{ApiError, Song};
use crate::ui;

/// The height of a song's row on a list page (ui/pages.slint, `TrackListPage.row-height`).
const ROW_HEIGHT: f32 = 56.0;
/// The side bar's list of playlists, asked for when the window comes to the front.
const SIDEBAR: &str = "#playlists";
/// Liked songs' key in the page cache.
pub(crate) const LIKED: &str = "liked";

pub struct OwnLists {
    reads: RefCell<HashMap<String, ListReads>>,
    /// For each list, the number of its newest copy handed to the disk: the pool that writes
    /// them runs the newest job first, so an older copy found behind a newer one is skipped.
    written: Arc<Mutex<HashMap<String, u64>>>,
    /// Likes and unlikes made while a large Liked songs is being read from disk, to apply in
    /// order once it is in.
    liked_waiting: RefCell<Vec<(String, bool, Option<Song>)>>,
    timer: slint::Timer,
    epoch: Instant,
    /// Moves the lists' clock on, in tests.
    #[cfg(test)]
    pub(crate) shift_ms: std::cell::Cell<u64>,
}

impl Default for OwnLists {
    fn default() -> Self {
        Self {
            reads: RefCell::default(),
            written: Arc::default(),
            liked_waiting: RefCell::default(),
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

/// What a background reading of a list leaves as it was: the songs suggested for a playlist
/// (picked afresh at random each time it is opened, so not changed under the person's eyes).
/// Those now in the list are no longer suggested.
fn keep_extras(page: &mut PageData, kept: &PageData) {
    let listed: std::collections::HashSet<&str> = page.songs.iter().map(|song| song.id.as_str()).collect();
    page.offers = kept.offers.iter().filter(|offer| !listed.contains(offer.song.as_str())).cloned().collect();
    page.offers_heading = kept.offers_heading.clone();
    page.offers_note = kept.offers_note.clone();
}

impl Controller {
    /// The lists' clock, in milliseconds.
    pub(crate) fn list_now_ms(&self) -> u64 {
        let now = self.own_lists.epoch.elapsed().as_millis() as u64;
        #[cfg(test)]
        let now = now + self.own_lists.shift_ms.get();
        now
    }

    fn list_seen(&self, key: &str) -> Seen {
        let window = self.ui.window();
        let on_screen = key == SIDEBAR || self.current_route().and_then(|route| own_key(&route)).as_deref() == Some(key);
        Seen { on_screen, window_shown: window.is_visible() && !window.is_minimized(), offline: self.is_offline() }
    }

    fn with_reads<T>(&self, key: &str, run: impl FnOnce(&mut ListReads) -> T) -> T {
        run(self.own_lists.reads.borrow_mut().entry(key.to_string()).or_default())
    }

    /// Whether `key` is to be asked for at this moment.
    pub(super) fn list_due(&self, key: &str, moment: Moment) -> bool {
        let (now, seen) = (self.list_now_ms(), self.list_seen(key));
        self.with_reads(key, |reads| reads.due(moment, now, seen))
    }

    /// The copy of `key` drawn is `age` old.
    pub(super) fn list_kept(&self, key: &str, age: Duration) {
        // (A copy older than the clock's start is as good as never read.)
        if let Some(at) = self.list_now_ms().checked_sub(u64::try_from(age.as_millis()).unwrap_or(u64::MAX)) {
            self.with_reads(key, |reads| reads.kept_from(at));
        }
    }

    pub(super) fn list_asking(&self, key: &str) -> Ticket {
        let now = self.list_now_ms();
        self.with_reads(key, |reads| reads.asking(now))
    }

    /// Whether the answer to `ticket` is to be taken (see `ListReads::answered`).
    pub(super) fn list_answered(&self, key: &str, ticket: Ticket) -> bool {
        self.with_reads(key, |reads| reads.answered(ticket))
    }

    /// Whether the second part of the answer to `ticket` is taken too (`show`'s extras).
    pub(super) fn list_took(&self, key: &str, ticket: Ticket) -> bool {
        self.with_reads(key, |reads| reads.took(ticket))
    }

    /// Another account's turn: nothing read for the last one counts.
    pub(super) fn forget_list_reads(&self) {
        self.own_lists.reads.borrow_mut().clear();
    }

    /// An own change to `key` the kept copy does not draw by itself was taken by the server:
    /// the copy stays, and is asked for again (at once if `showing` it, taken in without a
    /// jump; else when next opened).
    pub(crate) fn list_outdated(self: &Rc<Self>, key: &str, showing: bool) {
        let now = self.list_now_ms();
        self.with_reads(key, |reads| reads.outdated(now));
        if showing
            && let Some(route) = self.current_route().filter(|route| own_key(route).as_deref() == Some(key))
            && self.list_due(key, Moment::Opened)
        {
            self.recheck_list(route, key.to_string());
        }
    }

    pub(super) fn list_failed(&self, key: &str, ticket: Ticket) {
        self.with_reads(key, |reads| reads.failed(ticket));
    }

    /// An own change to `key` is on its way to the server.
    pub(crate) fn list_changing(&self, key: &str) {
        self.with_reads(key, ListReads::changing);
    }

    /// The server has answered an own change to `key`.
    pub(crate) fn list_changed(&self, key: &str) {
        self.with_reads(key, ListReads::changed);
    }

    /// The page now on screen is `route`: the check runs while it is one of the lists.
    pub(super) fn watch_own_list(&self, route: &Route) {
        if own_key(route).is_none() {
            self.own_lists.timer.stop();
        } else if !self.own_lists.timer.running() {
            self.own_lists.timer.start(slint::TimerMode::Repeated, Duration::from_millis(rule::CHECK_EVERY_MS), || {
                with(|ctl| ctl.own_list_tick());
            });
        }
    }

    /// The check has come round: the list on screen is asked for again if that is due.
    pub(crate) fn own_list_tick(self: &Rc<Self>) {
        let Some(route) = self.current_route() else { return };
        let Some(key) = own_key(&route) else {
            return self.own_lists.timer.stop();
        };
        if self.list_due(&key, Moment::Tick) {
            self.recheck_list(route, key);
        }
    }

    /// The window has come to the front (activated, restored, or back from the tray): the
    /// list on screen and the side bar's playlists are asked for, unless just read.
    pub(crate) fn came_to_front(self: &Rc<Self>) {
        if self.client().is_none() {
            return;
        }
        if self.list_due(SIDEBAR, Moment::Front) {
            let ticket = self.list_asking(SIDEBAR);
            self.request(
                |client| client.playlists(),
                move |ctl, result| match result {
                    Ok(playlists) if ctl.list_answered(SIDEBAR, ticket) => ctl.playlists_arrived(playlists),
                    Ok(_) => {}
                    Err(_) => ctl.list_failed(SIDEBAR, ticket),
                },
            );
        }
        if let Some(route) = self.current_route()
            && let Some(key) = own_key(&route)
            && self.list_due(&key, Moment::Front)
        {
            self.recheck_list(route, key);
        }
    }

    /// Asks for the list on screen again, leaving it on screen meanwhile.
    pub(super) fn recheck_list(self: &Rc<Self>, route: Route, key: String) {
        let (Some(client), Some(dir)) = (self.client(), self.pages_dir()) else { return };
        let ticket = self.list_asking(&key);
        let turn = self.turn.get();
        self.api_pool.spawn(move || {
            let answer = crate::pages::load(&client, &route);
            post(move |ctl| {
                if ctl.client().is_none() || ctl.turn.get() != turn {
                    return ctl.list_failed(&key, ticket);
                }
                match answer {
                    Ok(page) => ctl.list_read(&route, &key, ticket, page, &dir),
                    Err(error) => {
                        ctl.list_failed(&key, ticket);
                        if matches!(error, ApiError::Network(_)) && !ctl.settings.borrow().offline {
                            ctl.set_unreachable(true);
                        }
                    }
                }
            });
        });
    }

    /// A background reading of a list is in.
    fn list_read(self: &Rc<Self>, route: &Route, key: &str, ticket: Ticket, mut page: PageData, dir: &Path) {
        if !self.list_answered(key, ticket) {
            return;
        }
        let on_screen = self.current_route().as_ref() == Some(route);
        if on_screen {
            keep_extras(&mut page, &self.page.borrow());
        } else if let Some((_, kept)) = self.cache.borrow().get(key) {
            keep_extras(&mut page, kept);
        }
        self.keep_list(key, &page, dir);
        self.observe_playlist(&page);
        self.source_list_now(key, &page.songs);
        if on_screen {
            self.take_list_in(page);
        }
    }

    /// Keeps a reading of a list taken in: in memory, and on disk.
    pub(super) fn keep_list(&self, key: &str, page: &PageData, dir: &Path) {
        self.remember(key, Instant::now(), page.clone());
        self.store_list(key, page.clone(), dir.join(file_name(key)));
    }

    /// Writes this copy of a list to disk, unless a newer one is handed over before its turn.
    fn store_list(&self, key: &str, page: PageData, file: PathBuf) {
        let number = {
            let mut written = self.own_lists.written.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            let number = written.entry(key.to_string()).or_default();
            *number += 1;
            *number
        };
        let (written, key) = (self.own_lists.written.clone(), key.to_string());
        self.quick_pool.spawn(move || {
            // (One thread writes them, newest first: checking is enough.)
            let newest = written.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).get(&key) == Some(&number);
            if newest {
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

    /// A like or unlike of the song `id` made here, drawn at once in Liked songs: on screen,
    /// and in the copies kept in memory and on disk. `song` is the song liked, to put in.
    pub(crate) fn liked_here(self: &Rc<Self>, id: &str, liked: bool, song: Option<&Song>) {
        let song = song.filter(|song| song.id == id).map(|song| Song {
            starred: Some(chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)),
            ..song.clone()
        });
        if liked && song.is_none() {
            // Nothing to draw it with: the kept copy goes, as before, and is read again.
            return self.invalidate(LIKED);
        }
        if self.current_route() == Some(Route::Liked) && self.page.borrow().liked_songs {
            let mut page = self.page.borrow().clone();
            if edit_liked(&mut page, id, liked, song.as_ref()) {
                self.source_list_now(LIKED, &page.songs);
                self.take_list_in(page);
            }
        }
        let Some(dir) = self.pages_dir() else { return };
        let file = dir.join(file_name(LIKED));
        // Not in memory: a small copy on disk is read now, as opening the page would read it
        // (so an opening straight after cannot read it before this edit). A large one is read
        // away from this thread, and this edit (with any made meanwhile) applied once it is in.
        const SMALL: u64 = 256 * 1024;
        let on_disk = std::fs::metadata(&file).ok().map(|meta| meta.len());
        if !self.cache.borrow().contains_key(LIKED) && on_disk.is_some_and(|len| len <= SMALL) {
            self.cached_page(LIKED);
        }
        let kept = self.cache.borrow_mut().get_mut(LIKED).map(|(_, page)| {
            edit_liked(page, id, liked, song.as_ref());
            page.clone()
        });
        match kept {
            Some(page) => self.store_list(LIKED, page, file),
            // Nothing kept: the next reading has it.
            None if on_disk.is_none() => {}
            None => {
                let mut waiting = self.own_lists.liked_waiting.borrow_mut();
                waiting.push((id.to_string(), liked, song));
                if waiting.len() == 1 {
                    let turn = self.turn.get();
                    self.quick_pool.spawn(move || {
                        let read = read_page(&file);
                        post(move |ctl| {
                            if ctl.turn.get() == turn {
                                ctl.liked_read(read, &file);
                            } else {
                                ctl.own_lists.liked_waiting.borrow_mut().clear();
                            }
                        });
                    });
                }
            }
        }
    }

    /// A large Liked songs is read from disk: the likes made meanwhile go into it, in order.
    fn liked_read(self: &Rc<Self>, read: Option<(Duration, PageData)>, file: &Path) {
        let edits = std::mem::take(&mut *self.own_lists.liked_waiting.borrow_mut());
        // (Opening the page may have put it in memory meanwhile, from the same copy.)
        if !self.cache.borrow().contains_key(LIKED) {
            let Some((age, page)) = read else { return };
            self.remember(LIKED, Instant::now().checked_sub(age).unwrap_or_else(Instant::now), page);
        }
        let page = {
            let mut cache = self.cache.borrow_mut();
            let Some((_, page)) = cache.get_mut(LIKED) else { return };
            for (id, liked, song) in &edits {
                edit_liked(page, id, *liked, song.as_ref());
            }
            page.clone()
        };
        if self.current_route() == Some(Route::Liked) && self.page.borrow().liked_songs {
            self.source_list_now(LIKED, &page.songs);
            self.take_list_in(page.clone());
        }
        self.store_list(LIKED, page, file.to_path_buf());
    }
}

#[cfg(test)]
mod tests;
