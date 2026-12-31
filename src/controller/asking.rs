//! Requests in the window: the threads that ask, and the page, the note and the number in the
//! side bar that are drawn. What is known, when to look and what is said is core's
//! (`nexus_core::nexus::asks`); what a page shows of it is in `crate::pages::beyond`.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use nexus_core::nexus::account::RequestId;
use nexus_core::nexus::asks::{self, Button, Due, Fill, Go, Kept, Known, Left, Look, Mark, Note, NOTE_MS, Pressed, Question, Row, RowId, Sampled, State, Suggested, This, Trouble, Went, What};
use nexus_core::chosen::{Chosen, Place};
use slint::{ComponentHandle, Model};

use super::{Controller, Route, post};
use crate::app_nexus_calls::{self as calls, Context};
use crate::asks::{Client, Here};
use crate::pages::{self, Kind, PageData};
use crate::pages::beyond::{self, InVain};
use crate::ui;

/// Said when "+" or "Request all" is pressed on a page drawn under an older Requests connection.
const PAGE_OUT_OF_DATE: &str = "This page was out of date. Try again in a moment.";

/// The clock that core's looks go by: it only goes on.
pub(super) fn clock() -> u64 {
    static START: LazyLock<Instant> = LazyLock::new(Instant::now);
    START.elapsed().as_millis() as u64
}

fn day_ms() -> u64 {
    u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap_or_default()
}

/// What this PC keeps for the account asking.
struct KeptFile {
    file: PathBuf,
    kept: Kept,
    /// The bytes last given to be written.
    written: Vec<u8>,
}

#[derive(Default)]
pub(super) struct Asking {
    pub(super) known: RefCell<Known>,
    /// None: nobody asks, or the file is not to be written over.
    kept: RefCell<Option<KeptFile>>,
    /// What the button of the note on screen does.
    note: RefCell<Option<Button>>,
    place: RefCell<Place>,
    /// All that has arrived is listed, not only the newest.
    all_arrived: Cell<bool>,
    /// The album whose files to check are listed under its row.
    listed: Cell<Option<RowId>>,
    /// The artists suggested to the account asking, and the file they are kept in.
    suggested: RefCell<Suggested>,
    suggested_file: RefCell<Option<PathBuf>>,
    /// Songs are being put into the playlists that waited for them.
    filling: Cell<bool>,
    /// The page last opened for one song, and that song.
    sought: RefCell<Option<(Route, What)>>,
    /// It was scrolled to: after that the place is the person's.
    shown: Cell<bool>,
    /// The page that is drawn: until the one just opened has come, another's.
    pub(super) drawn: RefCell<Option<Route>>,
    /// An album's page is being read again, as more of it is here.
    reading: Cell<bool>,
    /// The album it was last read again for, under which connection, and what was here then.
    read_for: RefCell<Option<(String, u64, (bool, usize))>>,
    /// The missing songs of an import were asked for before the list of requests was read: how
    /// many more looks at it the press waits for. 0: nothing waits.
    import_pressed: Cell<u8>,
    again: Cell<Option<Again>>,
    /// Which file's button was pressed, for each row whose answer is out.
    deciding: RefCell<Vec<(This, HeldPress)>>,
    /// Arrived rows still waiting for this PC's copy of the library to contain them.
    pending_arrivals: RefCell<Vec<Row>>,
    #[cfg(test)]
    pub(super) clock_advance: Cell<u64>,
}

/// The page on screen could not be looked for beyond the library: when it is looked for again by
/// itself (`asks::look_again_ms`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Again {
    /// The opening of the page this counts for. "Try again" is another.
    generation: u64,
    /// The looks that came to nothing, in a row.
    failures: u32,
    /// By [`clock`]. None: not by itself, or a look is out.
    due: Option<u64>,
}

impl Again {
    fn after(generation: u64, failures: u32, why: InVain, now: u64) -> Self {
        Self { generation, failures, due: asks::look_again_ms(why.0, failures).map(|wait| now.saturating_add(wait)) }
    }
}

impl Asking {
    /// A note took the place of the one before, whatever that one's button did.
    pub(super) fn forget_note(&self) {
        self.note.take();
    }

    pub(super) fn page_drawn(&self, route: Option<Route>) {
        self.drawn.replace(route);
    }
}

/// A song of an imported playlist that the library didn't have, and the playlist it was for
/// (no id: it was not made, for want of songs).
pub(super) struct ImportMissing {
    pub song: crate::import::Wanted,
    pub playlist: String,
    pub name: String,
}

/// What was typed is a link to a song or an album: nothing of it is looked for as words, or kept.
pub(super) fn is_link(typed: &str) -> bool {
    asks::link(typed).is_some()
}

/// What was pressed on a row of the Requests page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RowPress {
    Play,
    TakeOff,
    TryNow,
}

/// What was pressed under a row, for one file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum HeldPress {
    Listen,
    Keep,
    Another,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Change {
    TakeBack,
    Again,
    /// A file is the right one (true), or another is to be found; and the song it is held for.
    Decide(This, bool, String),
}

/// One press for several things, as far as it got: said of it when the connection it was made
/// under has ended, and what is known with it.
#[derive(Clone, Copy)]
struct Sent {
    songs: bool,
    total: u32,
    /// In the calls that were answered.
    asked: u32,
    taken: u32,
}

impl Sent {
    fn answered(mut self, count: u32, sent: u32) -> Self {
        self.asked += sent;
        self.taken += count.min(sent);
        self
    }

    /// It ends here, with this answer to the last call (None: that was never sent).
    fn ended(self, answer: Option<(Result<u32, Trouble>, u32)>) -> Went {
        let (now, trouble) = match answer {
            None => (self, Some(Trouble::Stopped)),
            Some((Err(trouble), _)) => (self, Some(trouble)),
            // (Fewer than sent: the most that may be open are open, and no more would be sent.)
            Some((Ok(count), sent)) => {
                let now = self.answered(count, sent);
                (now, (count >= sent && now.asked < now.total).then_some(Trouble::Stopped))
            }
        };
        Went { songs: now.songs, taken: now.taken, total: now.total, trouble }
    }
}

fn artist_page(what: &What) -> Option<Route> {
    let artist = match what {
        What::Song(song) => song.artist_id.as_ref()?,
        What::Album(album) => &album.artist_id,
    };
    Some(Route::OutsideArtist(artist.as_str().into()))
}

impl Controller {
    /// The account that can ask now, and the number of its connection.
    fn asking_as(&self) -> Option<(Context, u64)> {
        crate::requests::current().map(|connection| (connection.context, connection.number))
    }

    fn asking_clock(&self) -> u64 {
        #[cfg(test)]
        {
            clock().saturating_add(self.asking.clock_advance.get())
        }
        #[cfg(not(test))]
        {
            clock()
        }
    }

    /// The account, its server or its right to ask changed: what is known goes with it, and
    /// what this PC keeps of the new one is read.
    pub(super) fn asking_changed(self: &Rc<Self>) {
        let now = self.asking_as();
        self.asking.known.borrow_mut().select(now.map(|(_, number)| number).unwrap_or_default());
        self.asking.filling.set(false);
        self.asking.deciding.borrow_mut().clear();
        self.asking.pending_arrivals.borrow_mut().clear();
        let file = now.map(|(context, _)| crate::asks::kept_file(&self.requests_folder(), context));
        if self.asking.kept.borrow().as_ref().map(|held| &held.file) != file.as_ref() {
            self.asking.kept.replace(file.and_then(|file| {
                let kept = crate::asks::read_kept(&file)?;
                Some(KeptFile { file, written: kept.write(), kept })
            }));
        }
        let file = now.map(|(context, _)| crate::asks::suggested_file(&self.requests_folder(), context));
        if *self.asking.suggested_file.borrow() != file {
            self.asking.suggested.replace(file.as_deref().map(crate::asks::read_suggested).unwrap_or_default());
            self.asking.suggested_file.replace(file);
        }
        self.asked_changed();
        self.redraw_suggested();
    }

    // ---- looking ---------------------------------------------------------------------------------

    /// Called four times a second while the window can be seen.
    pub(super) fn look_when_due(self: &Rc<Self>) {
        let now = self.asking_clock();
        let expired = self.asking.known.borrow_mut().expire_album_waits(now);
        if expired {
            self.asked_changed();
        }
        let telling_expired = self.asking.kept.borrow().as_ref().is_some_and(|held| held.kept.has_expired_telling(now));
        if telling_expired {
            let timed_out = self.keep(|kept, _| kept.telling_expired(now)).flatten();
            if let Some(arrived) = timed_out {
                self.asking.pending_arrivals.borrow_mut().clear();
                self.tell_arrived(&arrived, &[]);
            }
        }
        let in_front = self.current_route() == Some(Route::Requests);
        let waiting = self.asking.kept.borrow().as_ref().is_some_and(|held| held.kept.waiting());
        let due = self.asking.known.borrow().look_in(now, in_front, waiting) == Some(0);
        if due {
            self.look_at_requests();
        }
        self.look_beyond_again(now);
        if self.current_route() == Some(Route::Home) {
            self.suggest_when_due();
        }
    }

    /// A search, a link, or the page of an artist or an album that is not here came to nothing:
    /// it is looked for again when that is due. What is on screen stays until there is an answer.
    fn look_beyond_again(self: &Rc<Self>, now: u64) {
        let route = self.current_route().filter(|route| matches!(route, Route::Search(_) | Route::OutsideArtist(_) | Route::OutsideAlbum(_)));
        let (Some(route), Some(why)) = (route, self.page.borrow().in_vain) else { return self.asking.again.set(None) };
        // The page just opened, or asked for with "Try again", is still coming.
        let coming = *self.asking.drawn.borrow() != Some(route.clone()) || self.ui.global::<ui::View>().get_loading();
        if coming || self.settings.borrow().offline || self.asking_as().is_none() { return; }
        let generation = self.nav.borrow().generation;
        let again = match self.asking.again.get().filter(|again| again.generation == generation) {
            Some(again) => again,
            None => Again::after(generation, 1, why, now),
        };
        let due = again.due.is_some_and(|due| due <= now);
        self.asking.again.set(Some(Again { due: again.due.filter(|_| !due), ..again }));
        if !due { return; }
        // Of a search, all that was found: the page is what its chip shows of it.
        let whole = self.search_whole.borrow().clone();
        let page = whole.unwrap_or_else(|| self.page.borrow().clone());
        self.api_pool.spawn(move || {
            let Some(found) = pages::again(&route, &page, generation) else { return };
            post(move |ctl| ctl.looked_beyond_again(&route, generation, found));
        });
    }

    fn looked_beyond_again(self: &Rc<Self>, route: &Route, generation: u64, found: PageData) {
        let Some(again) = self.asking.again.get().filter(|again| again.generation == generation) else { return };
        if self.nav.borrow().generation != generation { return; }
        let found = if matches!(route, Route::Search(_)) { self.keep_newer_library_finds(found) } else { found };
        // (No page of it at all: requests went off meanwhile, and that says so itself.)
        let why = found.in_vain.or_else(|| found.beyond.is_none().then_some(InVain(None)));
        if let Some(why) = why {
            let next = Again::after(generation, again.failures.saturating_add(1), why, clock());
            self.asking.again.set(Some(next));
            // Said only if it is the last word on it: until then what is on screen is as true.
            if next.due.is_some() || why == InVain(Some(Trouble::Stopped)) { return; }
        } else {
            self.asking.again.set(None);
            self.remember(&route.cache_key(), Instant::now(), found.clone());
        }
        self.apply_if_changed(found);
        self.look_for_search_finds(false);
    }

    // ---- artists somebody might like ---------------------------------------------------------------

    /// Asked for at most once a day (core's rule), while Home is open.
    fn suggest_when_due(self: &Rc<Self>) {
        let Some((context, number)) = self.asking_as() else { return };
        if !self.asking.suggested.borrow_mut().begin(crate::nexus::asks_more(), chrono::Utc::now().timestamp()) { return; }
        self.api_pool.spawn(move || {
            let answer = Client::new(context).suggest();
            post(move |ctl| {
                // (What was suggested to somebody who has gone is not shown to whoever is here.)
                if ctl.asking.known.borrow().connection() != number { return; }
                let now = chrono::Utc::now().timestamp();
                match answer {
                    Ok(artists) => ctl.asking.suggested.borrow_mut().took(artists, now),
                    Err(trouble) => {
                        ctl.asking.suggested.borrow_mut().failed(trouble, now);
                        ctl.refused(context, trouble);
                    }
                }
                if let Some(file) = ctl.asking.suggested_file.borrow().clone() {
                    let bytes = serde_json::to_vec(&*ctl.asking.suggested.borrow()).ok();
                    ctl.saver.write_durable(file, move || bytes);
                }
                ctl.redraw_suggested();
            });
        });
    }

    /// Home is drawn again if it is on screen: something came that is put on it as it is drawn.
    pub(crate) fn redraw_suggested(self: &Rc<Self>) {
        // (Not while Home is still coming, or got no answer: the page kept is another's then.)
        if self.current_route() == Some(Route::Home) && *self.asking.drawn.borrow() == Some(Route::Home) {
            let page = self.page.borrow().clone();
            self.apply_if_changed(page);
        }
    }

    /// Home is drawn again after a library look only if "Made for you" was missing and can now
    /// be added, so an already-complete Home (and "It's been a while") never moves under the
    /// pointer during routine library looks.
    fn redraw_made_for_you(self: &Rc<Self>) {
        if self.current_route() != Some(Route::Home) || *self.asking.drawn.borrow() != Some(Route::Home) {
            return;
        }
        let mut page = self.page.borrow().clone();
        if self.with_made_for_you(&mut page) {
            self.apply_if_changed(page);
        }
    }

    /// Home's "Made for you" row, from this PC's copy of the library if Home does not already
    /// have it (e.g. Home was read before the first library copy arrived). Returns true if added.
    fn with_made_for_you(&self, page: &mut PageData) -> bool {
        if self.current_route() != Some(Route::Home) { return false; }
        let index = crate::search::current();
        pages::with_made_for_you(page, index.as_deref())
    }

    /// "It's been a while" on Home, by what the server last said of each song and by every play known
    /// here since: Recently played, and this PC's own, which is there before the server answers.
    fn with_neglected(&self, page: &mut PageData) {
        if page.often.is_empty() { return; }
        let mut plays = crate::mixes::plays();
        plays.extend(self.history.borrow().iter().map(|played| (played.song.id.clone(), played.at)));
        let index = crate::search::current();
        let songs = index.as_ref().map(|index| index.library.songs.as_slice()).unwrap_or_default();
        pages::been_a_while(page, songs, &plays, chrono::Utc::now().timestamp());
    }

    /// Home is drawn with those of the moment, also when it was kept from before.
    fn with_suggested(&self, page: &mut PageData) {
        if self.current_route() != Some(Route::Home) { return; }
        let offered = self.asking_as().is_some() && crate::nexus::asks_more();
        let index = crate::search::current();
        let have = |id: &str| index.as_ref().is_some_and(|index| index.library.artists.iter().any(|artist| artist.id == id));
        beyond::suggest(page, &self.asking.suggested.borrow().shown(offered, have));
    }

    pub(super) fn look_at_requests(self: &Rc<Self>) {
        let Some((context, number)) = self.asking_as() else { return };
        let now = self.asking_clock();
        let look = {
            let mut known = self.asking.known.borrow_mut();
            known.select(number);
            known.look(now)
        };
        if let Some(look) = look {
            self.read_requests(context, look);
        }
    }

    /// Returning to a search, artist or outside-album page: refreshes request marks if the last
    /// look is stale ([`asks::STALE_MARKS_MS`]).
    pub(super) fn look_requests_if_stale(self: &Rc<Self>) {
        let Some((context, number)) = self.asking_as() else { return };
        let now = self.asking_clock();
        let look = {
            let mut known = self.asking.known.borrow_mut();
            if known.connection() != number { return; }
            known.look_if_stale(now)
        };
        if let Some(look) = look {
            self.read_requests(context, look);
        }
    }

    fn read_requests(self: &Rc<Self>, context: Context, look: Look) {
        self.api_pool.spawn(move || {
            let read = Client::new(context).mine(look.before);
            post(move |ctl| {
                let now = ctl.asking_clock();
                let ended = match read {
                    Ok((rows, more)) => {
                        let (next, had_waits, has_waits) = {
                            let mut known = ctl.asking.known.borrow_mut();
                            let before = known.has_album_waits();
                            let next = known.took(look, rows, more, now);
                            (next, before, known.has_album_waits())
                        };
                        match next {
                            Some(next) => ctl.read_requests(context, next),
                            None => ctl.look_for_arrivals(!had_waits && has_waits),
                        }
                        next.is_none().then_some(None)
                    }
                    Err(trouble) => {
                        ctl.asking.known.borrow_mut().failed(look, trouble, now);
                        ctl.refused(context, trouble);
                        Some(Some(trouble))
                    }
                };
                ctl.asked_changed();
                if let Some(trouble) = ended { ctl.import_looked(trouble); }
            });
        });
    }

    /// Switched off, or never set up: the pages go where the Requests page sends them.
    fn refused(self: &Rc<Self>, context: Context, trouble: Trouble) {
        if crate::asks::turned_away(trouble) {
            crate::requests::switched_off(context);
        }
    }

    // ---- drawing ---------------------------------------------------------------------------------

    /// What is known of the requests changed: everything on screen that shows them follows, and
    /// nothing moves for it.
    fn asked_changed(self: &Rc<Self>) {
        let open = self.asking.known.borrow().on_their_way();
        self.ui.global::<ui::App>().set_requests_entry(asks::entry(open).into());
        if self.current_route() == Some(Route::Requests) {
            return self.draw_requests();
        }
        // The page just opened is still coming, and what is on screen is the one before it.
        if *self.asking.drawn.borrow() != self.current_route() { return; }
        if self.current_route() == Some(Route::Import) {
            let page = PageData { action: self.import_action(), ..self.page.borrow().clone() };
            return self.apply_if_changed(page);
        }
        let whole = self.search_whole.borrow().clone().or_else(|| Some(self.page.borrow().clone())).filter(|page| page.beyond.is_some());
        if let Some(page) = whole {
            self.apply_if_changed(page);
            self.read_album_again();
        }
    }

    /// More of the album whose page is open is here than when that page was read: it is read
    /// again, once for each time more came. (The server's list may say it first, or this PC's
    /// copy of the library.)
    pub(super) fn read_album_again(self: &Rc<Self>) {
        let Some(route) = self.current_route() else { return };
        let Route::OutsideAlbum(id) = &route else { return };
        if self.asking.reading.get() || self.asking.drawn.borrow().as_ref() != Some(&route) { return; }
        let Some(came) = beyond::came_since(&self.page.borrow()) else { return };
        let Some((_, number)) = self.asking_as() else { return };
        let read_for = (id.clone(), number, came);
        if self.asking.read_for.borrow().as_ref() == Some(&read_for) { return; }
        self.asking.reading.set(true);
        let (id, key) = (id.clone(), route.cache_key());
        self.api_pool.spawn(move || {
            let page = pages::outside_album(&id);
            post(move |ctl| {
                ctl.asking.reading.set(false);
                // (No answer: the next look tries again.)
                if page.beyond.is_none() || !page.search_session_current() { return; }
                ctl.asking.read_for.replace(Some(read_for));
                ctl.remember(&key, Instant::now(), page.clone());
                if ctl.current_route() == Some(route.clone()) && *ctl.asking.drawn.borrow() == Some(route) {
                    ctl.apply_if_changed(page);
                    // More may have come meanwhile.
                    ctl.read_album_again();
                }
            });
        });
    }

    /// Every page is drawn with the marks of the moment, also one that was kept.
    pub(super) fn with_marks(&self, page: &mut PageData) {
        beyond::mark(page, &self.asking.known.borrow(), crate::search::current().as_deref());
        let _ = self.with_made_for_you(page);
        self.with_neglected(page);
        self.with_suggested(page);
        // And the song that an album's page was opened for, for as long as it is open.
        let sought = self.asking.sought.borrow();
        let here = sought.as_ref().filter(|(route, _)| self.current_route().as_ref() == Some(route));
        for offer in &mut page.offers {
            offer.marked = here.is_some_and(|(_, sought)| offer.what.as_ref().is_some_and(|what| what.same(sought)));
        }
    }

    /// The page is opened, with what is known at once.
    pub(super) fn open_requests(self: &Rc<Self>, scroll: f32) {
        self.asking.place.take();
        self.asking.all_arrived.set(false);
        self.asking.listed.set(None);
        self.apply_page(self.requests_page(), scroll);
        self.look_at_requests();
    }

    fn requests_page(&self) -> PageData {
        let index = crate::search::current();
        let own = Here::of(index.as_deref());
        let known = self.asking.known.borrow();
        beyond::requests(&known.page_in(day_ms(), self.asking.all_arrived.get(), &own, asks::Here::Pc), known.connection(), index.as_deref(), self.asking.listed.get())
    }

    pub(super) fn draw_requests(self: &Rc<Self>) {
        // (With nobody to ask for, the page says why there is no list.)
        if self.current_route() != Some(Route::Requests) || self.asking.known.borrow().connection() == 0 {
            return;
        }
        let page = self.requests_page();
        let mut place = self.asking.place.take();
        place.before(self.request_rows(), self.rows_chosen());
        if self.ui.global::<ui::View>().get_loading() {
            self.apply_page(page, 0.0);
        } else {
            self.apply_if_changed(page);
        }
        let chosen = place.after(&self.request_rows());
        self.selection_anchor.set(chosen.anchor);
        self.set_selection(chosen.rows);
        self.set_cursor_row(chosen.cursor, false);
        self.asking.place.replace(place);
    }

    fn request_rows(&self) -> Vec<String> {
        self.page.borrow().asked.iter().map(|asked| asked.row.0.to_string()).collect()
    }

    fn rows_chosen(&self) -> Chosen {
        Chosen { cursor: self.selection_cursor.get(), anchor: self.selection_anchor.get(), rows: self.selection.borrow().clone() }
    }

    // ---- pressing --------------------------------------------------------------------------------

    /// The button of a song or an album that a page shows.
    pub(super) fn press_offer(self: &Rc<Self>, offer: pages::OfferData) {
        match offer.mark {
            Mark::Here => self.open_offer(&offer),
            _ => if let Some(what) = offer.what { self.ask_for(what) },
        }
    }

    /// Where a song is shown: the library's own album, or the one it is on. None: it is not
    /// known, or that is the page here.
    fn page_of(&self, offer: &pages::OfferData) -> Option<(Route, Option<PageData>)> {
        let own = offer.own.as_deref().filter(|id| !id.is_empty()).and_then(|id| crate::search::current()?.song(id).cloned());
        if let Some(song) = own.filter(|song| !song.album_id.is_empty()) {
            let hint = pages::hint(Kind::Album, &song.album, &song.artist, &song.cover_art);
            return Some((Route::Album(song.album_id), hint));
        }
        let there = Route::OutsideAlbum(offer.album.clone());
        (!offer.album.is_empty() && self.current_route().as_ref() != Some(&there))
            .then(|| (there, pages::hint(Kind::Request, &offer.album_title, &offer.artist, &offer.cover)))
    }

    /// The song itself was pressed: the album it is on, with the song marked there.
    pub(super) fn open_offer(self: &Rc<Self>, offer: &pages::OfferData) {
        let Some(what) = &offer.what else { return };
        let Some((route, hint)) = self.page_of(offer) else {
            // It is here, and this PC's copy of the library doesn't say where yet.
            if offer.mark == Mark::Here { self.already_here(what, None); }
            return;
        };
        self.opened_for(&route, what);
        self.navigate_with(route, hint);
    }

    /// The page about to be opened is opened for this song.
    fn opened_for(&self, route: &Route, what: &What) {
        let song = matches!(what, What::Song(_)).then(|| (route.clone(), what.clone()));
        self.asking.sought.replace(song);
        self.asking.shown.set(false);
    }

    /// The song that the library's own album was opened for has the keyboard's place there, and
    /// is scrolled to; on an album that is not here it is scrolled to. Once, when its rows are
    /// drawn: after that the place is the person's.
    pub(super) fn mark_song_sought(&self) {
        let own = {
            let sought = self.asking.sought.borrow();
            let Some((route, what)) = sought.as_ref() else { return };
            if self.current_route().as_ref() != Some(route) { None } else {
                if matches!(route, Route::OutsideAlbum(_)) && !self.page.borrow().offers.is_empty() && !self.asking.shown.replace(true) {
                    // (The rows have their places once they were drawn.)
                    let view = self.ui.as_weak();
                    slint::Timer::single_shot(Duration::from_millis(60), move || if let Some(ui) = view.upgrade() {
                        let view = ui.global::<ui::View>();
                        view.set_reveal_tick(view.get_reveal_tick().wrapping_add(1));
                    });
                }
                if !matches!(route, Route::Album(_)) || self.page.borrow().songs.is_empty() { return; }
                self.library_ids(what).pop()
            }
        };
        self.asking.sought.take();
        let Some(own) = own else { return };
        let row = self.tracks_model.iter().position(|track| crate::ids::same(&track.id, &own));
        if let Some(row) = row {
            self.selection_anchor.set(Some(row));
            self.set_selection([row].into());
            self.set_cursor_row(Some(row), true);
        }
    }

    // ---- menus -----------------------------------------------------------------------------------

    /// The menu of a song suggested under Recommended (the library's own song menu) or of a song
    /// that is not in the library.
    pub(super) fn open_offer_menu(self: &Rc<Self>, offer: pages::OfferData, x: f32, y: f32) {
        if !offer.song.is_empty() {
            let found = crate::search::current()
                .and_then(|index| index.song(&offer.song).cloned())
                .or_else(|| {
                    let downloads = self.downloads.borrow();
                    let id = downloads.plays_for(&offer.song, self.is_offline())?;
                    downloads.entry(id).map(|entry| entry.song.clone())
                });
            if let Some(song) = found {
                self.open_song_menu(song, x, y);
            }
            return;
        }
        let Some(what) = offer.what.clone() else { return };
        self.outside_menu(what, offer.mark, self.page_of(&offer).map(|(route, _)| route), "Request song", x, y);
    }

    pub(crate) fn open_outside_card_menu(self: &Rc<Self>, id: &str, x: f32, y: f32) {
        let (what, mark, ask) = {
            let page = self.page.borrow();
            let Some((beyond, album)) = page.beyond.as_ref().and_then(|found| Some((found, found.album(id)?))) else { return };
            (What::Album(album.album.clone()), beyond.mark(id), album.entry())
        };
        let page = self.own_album_of(id).map_or_else(|| Route::OutsideAlbum(id.into()), Route::Album);
        self.outside_menu(what, mark, Some(page), ask, x, y);
    }

    /// `ask`: the entry that asks for it, where it is free to be asked for.
    fn outside_menu(self: &Rc<Self>, what: What, mark: Mark, page: Option<Route>, ask: &str, x: f32, y: f32) {
        let icons = self.ui.global::<ui::Icons>();
        let mut entries = Vec::new();
        match mark {
            Mark::Free => entries.push(self.entry("ask", ask, icons.get_plus())),
            Mark::TryAgain(_) => entries.push(self.entry("ask", "Try again", icons.get_refresh_cw())),
            Mark::Requested(_) | Mark::CannotAsk(_) => entries.push(self.entry("requests", "Go to Requests", icons.get_circle_arrow_down())),
            Mark::Asking | Mark::Here => {}
        }
        // (The library's own album is asked for the rest of from its own menu.)
        let own = matches!(page, Some(Route::Album(_)));
        if !own && let What::Song(song) = &what && self.asking.known.borrow().album_to_ask(song).is_some() {
            entries.push(self.entry("ask-album", "Request the whole album", icons.get_disc_3()));
        }
        if page.is_some() { entries.push(self.entry("open", if own { "Go to album" } else { "Open album" }, icons.get_disc_album())); }
        if artist_page(&what).is_some_and(|there| self.current_route() != Some(there)) {
            entries.push(self.entry("artist", "Go to artist", icons.get_user_round()));
        }
        if let What::Song(song) = &what && mark != Mark::Here {
            entries.extend(self.sample_entry("clip", &Sampled::Clip(song.clone()), self.clips_offered()));
        }
        if entries.is_empty() { return; }
        let (title, connection) = (what.title().to_owned(), self.page.borrow().request_connection);
        self.open_menu(crate::actions::Target::Outside { connection, what: Box::new(what), page }, &title, entries, x, y);
    }

    pub(crate) fn outside_menu_chosen(self: &Rc<Self>, id: &str, connection: u64, what: &What, page: Option<&Route>) {
        // The menu of a page drawn for another account asks for nothing.
        let now = self.asking.known.borrow().connection();
        match id {
            "ask" | "ask-album" if now != connection => {
                if now == 0 {
                    self.toast(crate::requests::status_text());
                } else {
                    self.toast(PAGE_OUT_OF_DATE);
                    self.refresh_page();
                }
            }
            "ask" => self.ask_for(what.clone()),
            "ask-album" => if let What::Song(song) = what {
                let album = self.asking.known.borrow().album_to_ask(song);
                if let Some(album) = album { self.ask_for(album) }
            },
            "clip" => if let What::Song(song) = what { self.press_sample(Sampled::Clip(song.clone())) },
            "stop-sample" => if let What::Song(song) = what { self.leave_sample(&Sampled::Clip(song.clone())) },
            "requests" => self.navigate(Route::Requests),
            "open" => if let Some(route) = page {
                self.opened_for(route, what);
                self.navigate(route.clone());
            },
            "artist" => if let Some(route) = artist_page(what) { self.navigate(route) },
            _ => {}
        }
    }

    /// An album that a page found missing, and that this PC's copy of the library has by now.
    pub(super) fn own_album(&self, card: &ui::Card) -> Option<Route> {
        if card.kind != ui::CardKind::Request { return None; }
        self.own_album_of(&card.id).map(Route::Album)
    }

    fn own_album_of(&self, id: &str) -> Option<String> {
        let page = self.page.borrow();
        let found = page.beyond.as_ref().filter(|found| found.mark(id) == Mark::Here)?.album(id)?;
        found.album.own(&Here::of(crate::search::current().as_deref()))
    }

    pub(crate) fn ask_for_album_card(self: &Rc<Self>, id: &str) {
        if let Some(own) = self.own_album_of(id) { return self.navigate(Route::Album(own)); }
        let (connection, what) = {
            let page = self.page.borrow();
            (
                page.request_connection,
                page.beyond.as_ref().and_then(|found| found.album(id)).filter(|found| !found.have).map(|found| What::Album(found.album.clone())),
            )
        };
        match what {
            Some(what) => {
                let now = self.asking.known.borrow().connection();
                if now == 0 {
                    return self.toast(crate::requests::status_text());
                }
                if connection != now {
                    self.toast(PAGE_OUT_OF_DATE);
                    self.refresh_page();
                    return;
                }
                self.ask_for(what);
            }
            // Its page knows what the page kept from the last time does not.
            None if self.current_route() != Some(Route::OutsideAlbum(id.into())) => self.navigate(Route::OutsideAlbum(id.into())),
            None => {}
        }
    }

    pub(super) fn ask_for_album_shown(self: &Rc<Self>) {
        if let Some(Route::OutsideAlbum(id)) = self.current_route() {
            self.ask_for_album_card(&id);
        }
    }

    /// `row` as shown, which a filter or a sort can put anywhere in the list.
    pub(crate) fn asked_row(&self, row: usize) -> Option<beyond::Asked> {
        let at = self.song_index(row)?;
        self.page.borrow().asked.get(at).cloned()
    }

    pub(crate) fn open_request_row(self: &Rc<Self>, row: usize) {
        if let Some(asked) = self.asked_row(row) { self.press_asked(&asked); }
    }

    /// The row itself was pressed. An album with songs that need a check lists them, or no
    /// longer; its page is in its menu then.
    fn press_asked(self: &Rc<Self>, asked: &beyond::Asked) {
        if !asked.may_list() { return self.open_asked(asked); }
        let listed = self.asking.listed.get() == Some(asked.row);
        self.asking.listed.set((!listed).then_some(asked.row));
        self.draw_requests();
    }

    /// "Show all" of what has arrived.
    pub(super) fn show_arrived(self: &Rc<Self>) {
        self.asking.all_arrived.set(true);
        self.draw_requests();
    }

    pub(super) fn request_row(self: &Rc<Self>, row: i32, press: RowPress) {
        let Some(asked) = usize::try_from(row).ok().and_then(|row| self.asked_row(row)) else { return };
        match press {
            RowPress::Play if asked.may_play => self.play_arrived(&asked.what),
            RowPress::TakeOff if asked.may_take_back => self.take_back(asked.row),
            RowPress::TryNow if asked.may_try_again => self.ask_again(asked.row),
            RowPress::Play | RowPress::TakeOff | RowPress::TryNow => {}
        }
    }

    pub(super) fn held_pressed(self: &Rc<Self>, at: i32, press: HeldPress) {
        let Some(file) = usize::try_from(at).ok().and_then(|at| self.page.borrow().held.get(at).cloned()) else { return };
        self.held_chosen(&file, press);
    }

    fn held_chosen(self: &Rc<Self>, file: &beyond::HeldFile, press: HeldPress) {
        match press {
            HeldPress::Listen => self.press_sample(Sampled::Held(file.this.clone())),
            // (One press of a row at a time: its answer is still out.)
            _ if self.asking.known.borrow().changing(file.this.row) => {}
            HeldPress::Keep | HeldPress::Another => {
                self.leave_sample(&Sampled::Held(file.this.clone()));
                {
                    let mut deciding = self.asking.deciding.borrow_mut();
                    deciding.retain(|(this, _)| this.row != file.this.row);
                    deciding.push((file.this.clone(), press));
                }
                self.change_request(file.this.row, Change::Decide(file.this.clone(), press == HeldPress::Keep, file.title.clone()));
            }
        }
    }

    /// How the two buttons of a file that needs a check stand.
    pub(super) fn deciding(&self, file: &beyond::HeldFile) -> ui::Deciding {
        if file.free { return ui::Deciding::Free; }
        let deciding = self.asking.deciding.borrow();
        match deciding.iter().find(|(this, _)| *this == file.this) {
            Some((_, HeldPress::Another)) => ui::Deciding::Another,
            Some(_) => ui::Deciding::Keep,
            None => ui::Deciding::Waits,
        }
    }

    /// To hear it, or to stop it: which of the two is settled as the menu opens. (It can end by
    /// itself while the menu is open, and "Stop" doesn't start it again.)
    fn sample_entry(&self, hear: &str, what: &Sampled, offered: bool) -> Option<ui::MenuEntry> {
        let icons = self.ui.global::<ui::Icons>();
        match self.sample_mark(what) {
            asks::SampleMark::Quiet => offered.then(|| self.entry(hear, what.button(), icons.get_play_fill())),
            _ => Some(self.entry("stop-sample", "Stop", icons.get_square())),
        }
    }

    /// The entries of a song's row for the file that needs a check.
    pub(crate) fn held_entries(&self, asked: &beyond::Asked, entries: &mut Vec<ui::MenuEntry>) {
        let icons = self.ui.global::<ui::Icons>();
        let Some(file) = asked.song_to_check() else { return };
        entries.extend(self.sample_entry("listen-held", &Sampled::Held(file.this.clone()), self.samples_offered()));
        if !file.free { return; }
        entries.push(self.entry("keep-held", "Keep it", icons.get_check()));
        entries.push(self.entry("another-held", "Find another", icons.get_refresh_cw()));
    }

    pub(crate) fn request_menu_chosen(self: &Rc<Self>, id: &str, connection: u64, asked: &beyond::Asked) {
        // The menu of a page drawn for another account does nothing.
        if self.asking.known.borrow().connection() != connection { return; }
        match id {
            "play-asked" if asked.may_play => self.play_arrived(&asked.what),
            "try-now" => self.ask_again(asked.row),
            "take-off" => self.take_back(asked.row),
            "open-asked" => self.open_asked(asked),
            "listen-held" | "keep-held" | "another-held" => if let Some(file) = asked.song_to_check() {
                let press = match id { "listen-held" => HeldPress::Listen, "keep-held" => HeldPress::Keep, _ => HeldPress::Another };
                self.held_chosen(file, press);
            },
            "stop-sample" => if let Some(file) = asked.song_to_check() { self.leave_sample(&Sampled::Held(file.this.clone())) },
            _ => {}
        }
    }

    /// What arrived opens as the library's own; anything else on the page it can be asked for on.
    /// None: it is a song by its name alone, with no album known (an imported one, say).
    pub(crate) fn page_asked(&self, asked: &beyond::Asked) -> Option<Route> {
        let own = asked.own.as_deref().and_then(|id| match &asked.what {
            What::Album(_) => Some(id.to_owned()),
            What::Song(_) => crate::search::current()?.song(id).map(|song| song.album_id.clone()),
        });
        let outside = match &asked.what {
            What::Album(album) => Some(&album.album_id),
            What::Song(song) => song.album_id.as_ref(),
        };
        own.filter(|id| !id.is_empty()).map(Route::Album).or_else(|| outside.map(|id| Route::OutsideAlbum(id.as_str().into())))
    }

    fn open_asked(self: &Rc<Self>, asked: &beyond::Asked) {
        let here = self.asking.known.borrow().row(asked.row).is_some_and(|row| row.state == State::Here);
        if here && !self.playable(&asked.what) { self.library_wanted_for_missing(); }
        if let Some(route) = self.page_asked(asked) {
            self.opened_for(&route, &asked.what);
            self.navigate(route);
        }
    }

    /// Whether Offline mode is on (not only a server that can't be reached).
    fn offline_mode(&self) -> bool {
        self.settings.borrow().offline
    }

    /// Whether whoever made a call under this connection waits for its answer. It may have
    /// ended meanwhile, and what is known with it: Offline mode went on, or the server went
    /// away. Then the answer is said all the same, and nothing else done with it.
    fn waits_for(&self, context: Context, number: u64) -> bool {
        self.asking.known.borrow().connection() == number || calls::owns(context)
    }

    /// What stopped a call, for whoever made it: let go of without Offline mode, and still
    /// signed in, the server was gone.
    fn heard(&self, context: Context, trouble: Trouble) -> Trouble {
        if trouble == Trouble::Stopped && !self.offline_mode() && calls::owns(context) { Trouble::NoAnswer } else { trouble }
    }

    /// The button beside something that is not in the library.
    pub(crate) fn ask_for(self: &Rc<Self>, what: What) {
        let Some((context, number)) = self.asking_as() else { return self.toast(crate::requests::status_text()) };
        let Ok(id) = calls::new_id() else { return self.note(Note::not_asked(&what, Trouble::NoAnswer, self.offline_mode())) };
        let (go, mark) = {
            let mut known = self.asking.known.borrow_mut();
            known.select(number);
            (known.press(what.clone(), id), known.mark(&what))
        };
        match go {
            Some(Go::Ask(id, what)) => self.send_press(context, number, id, what),
            Some(Go::Again(row)) => self.send_change(context, number, row, Change::Again),
            None if matches!(mark, Mark::Requested(_) | Mark::CannotAsk(_)) => self.navigate(Route::Requests),
            None if mark == Mark::Here => self.already_here(&what, None),
            None => {}
        }
        self.asked_changed();
    }

    fn send_press(self: &Rc<Self>, context: Context, number: u64, id: RequestId, what: What) {
        self.requests_pool.spawn(move || {
            let answer = Client::new(context).ask(id, what.clone());
            post(move |ctl| {
                if !ctl.waits_for(context, number) { return; }
                match answer {
                    Ok(row) => {
                        let outcome = ctl.asking.known.borrow_mut().pressed_row(number, id, row.clone(), ctl.asking_clock());
                        if row.state == State::Here {
                            ctl.already_here(&row.what, Some(&row));
                        } else {
                            ctl.keep_from(number, |kept, _| kept.asked(&row));
                            let note = match outcome {
                                Pressed::Reused => Note::asked_for(&row, true),
                                Pressed::Asked => Note::asked_for(&row, false),
                                Pressed::Ignored | Pressed::Here => Note::asked(&row),
                            };
                            ctl.note(Some(note));
                        }
                    }
                    Err(trouble) => {
                        ctl.asking.known.borrow_mut().not_pressed(number, id, trouble, clock());
                        ctl.refused(context, trouble);
                        ctl.note(Note::not_asked(&what, ctl.heard(context, trouble), ctl.offline_mode()));
                    }
                }
                ctl.asked_changed();
            });
        });
    }

    /// A press met something the library has: said, with where it is.
    fn already_here(self: &Rc<Self>, what: &What, row: Option<&Row>) {
        let index = crate::search::current();
        let own = Here::of(index.as_deref());
        let on = what.own(&own).and_then(|id| index.as_ref()?.song(&id).map(|song| song.album.clone()));
        let playable = self.playable(what) && row.is_none_or(|row| row.short_line(&own, asks::Here::Pc).is_none());
        self.note(Some(Note::already_here(what, on.as_deref(), playable)));
        if !playable { self.library_wanted_for_missing(); }
    }

    pub(crate) fn take_back(self: &Rc<Self>, row: RowId) {
        self.leave_samples_of(row);
        self.change_request(row, Change::TakeBack);
    }

    pub(crate) fn ask_again(self: &Rc<Self>, row: RowId) {
        self.change_request(row, Change::Again);
    }

    fn change_request(self: &Rc<Self>, row: RowId, change: Change) {
        let Some((context, number)) = self.asking_as() else { return self.toast(crate::requests::status_text()) };
        let may = {
            let mut known = self.asking.known.borrow_mut();
            known.select(number);
            known.change(row)
        };
        if may {
            self.send_change(context, number, row, change);
            self.asked_changed();
        }
    }

    fn send_change(self: &Rc<Self>, context: Context, number: u64, row: RowId, change: Change) {
        self.requests_pool.spawn(move || {
            let client = Client::new(context);
            let answer = match &change {
                Change::TakeBack => client.take_back(row),
                Change::Again => client.again(row),
                Change::Decide(this, keep, _) => client.decide(this.clone(), *keep),
            };
            post(move |ctl| {
                if !ctl.waits_for(context, number) { return; }
                ctl.asking.deciding.borrow_mut().retain(|(this, _)| this.row != row);
                ctl.asking.known.borrow_mut().changed(number, row, answer.as_ref().ok().cloned(), clock());
                match answer {
                    Ok(now) => {
                        ctl.keep_from(number, |kept, _| match change {
                            Change::TakeBack => kept.taken_off(&now),
                            Change::Again => kept.asked(&now),
                            Change::Decide(..) => {}
                        });
                        ctl.note(match &change {
                            Change::Decide(_, kept, title) => Some(Note::decided(title, *kept)),
                            _ => Note::changed(&now),
                        });
                    }
                    Err(trouble) => {
                        ctl.refused(context, trouble);
                        ctl.note(Note::not_changed(ctl.heard(context, trouble), ctl.offline_mode()));
                        // It moved on, or it was done and the answer lost: seen by looking.
                        ctl.look_at_requests();
                    }
                }
                ctl.asked_changed();
            });
        });
    }

    /// Asked first: this is many requests for one press.
    pub(super) fn prompt_request_all(self: &Rc<Self>) {
        let (connection, name, wants, skipped) = {
            let page = self.page.borrow();
            let known = self.asking.known.borrow();
            let (wants, skipped) = page.beyond.as_ref()
                .map(|found| (known.to_ask(&found.albums), known.skipped_albums(&found.albums)))
                .unwrap_or_default();
            (page.request_connection, page.title.clone(), wants, skipped)
        };
        let now = self.asking.known.borrow().connection();
        if connection != now {
            if now == 0 {
                self.toast(crate::requests::status_text());
            } else {
                self.toast(PAGE_OUT_OF_DATE);
                self.refresh_page();
            }
            return;
        }
        if !wants.is_empty() {
            self.prompt_many(Question::all_albums(wants.len(), &name).skipping(&skipped), wants, Vec::new());
        }
    }

    /// The songs an import didn't find, each for the playlist it was in: those of them that are
    /// neither on their way nor here by now.
    pub(super) fn prompt_request_missing_songs(self: &Rc<Self>) {
        self.asking.import_pressed.set(0);
        if self.asking_as().is_none() { return self.toast(crate::requests::status_text()); }
        match self.import_left() {
            // (Some may be here without their playlist having them.)
            Left::Songs(wants) if wants.is_empty() => {
                let skipped = self.import_skipped();
                self.wait_for(self.import_to_give());
                self.toast(asks::nothing_left(&skipped));
            }
            // (A playlist also waits for what was asked for elsewhere, or came another way.)
            Left::Songs(wants) => {
                let fills = self.import_to_give();
                let skipped = self.import_skipped();
                self.prompt_many(Question::songs(wants.len(), &fills).skipping(&skipped), wants, fills);
            }
            Left::StillAsking => self.note(Some(Note::still_asking())),
            Left::LookFirst => {
                // (The look that is out may have begun before the last list was taken.)
                self.asking.import_pressed.set(2);
                self.look_at_requests();
            }
        }
    }

    /// A look at the list of requests has ended, with `trouble` or without: a press that waited
    /// for it goes on, on the page it was made on.
    fn import_looked(self: &Rc<Self>, trouble: Option<Trouble>) {
        let waits = self.asking.import_pressed.replace(0);
        if waits == 0 || self.current_route() != Some(Route::Import) { return; }
        match trouble {
            Some(Trouble::Stopped) => {}
            Some(trouble) => self.toast(trouble.sentence()),
            None if matches!(self.import_left(), Left::LookFirst) => {
                self.asking.import_pressed.set(waits - 1);
                self.look_at_requests();
            }
            None => self.prompt_request_missing_songs(),
        }
    }

    /// An import has a report of its own.
    pub(super) fn import_reported(&self, missing: Vec<ImportMissing>) {
        self.asking.import_pressed.set(0);
        self.import_missing.replace(missing);
        self.keep(|kept, _| kept.imported());
    }

    /// Those of an import's missing songs that their playlists are still to have, by core's rule.
    fn import_to_give(&self) -> Vec<Fill> {
        let fills = self.import_wants();
        let kept = self.asking.kept.borrow();
        match kept.as_ref() {
            Some(held) => held.kept.still_to_give(fills),
            None => fills,
        }
    }

    /// These playlists wait for these songs, which is on the disk before anything else is done;
    /// and what of it is here goes into them at once.
    fn wait_for(self: &Rc<Self>, fills: Vec<Fill>) {
        if fills.is_empty() { return; }
        let index = crate::search::current();
        let own = Here::of(index.as_deref());
        let due = self.keep(|kept, known| {
            kept.wait_for(fills);
            kept.due(known, &own)
        });
        if let Some(due) = due.filter(|due| !due.is_empty()) {
            self.saver.transaction(move || post(move |ctl| ctl.fill_playlists(due, Vec::new())));
        }
    }

    fn import_left(&self) -> Left {
        let wants = asks::wants(&self.import_wants());
        self.asking.known.borrow().left_of(&wants, &Here::of(crate::search::current().as_deref()))
    }

    fn import_skipped(&self) -> Vec<String> {
        let wants = asks::wants(&self.import_wants());
        self.asking.known.borrow().skipped_of(&wants, &Here::of(crate::search::current().as_deref()))
    }

    fn prompt_many(self: &Rc<Self>, question: Question, wants: Vec<What>, fills: Vec<Fill>) {
        let Some((_, connection)) = self.asking_as() else { return self.toast(crate::requests::status_text()) };
        *self.prompt.borrow_mut() = Some(crate::actions::PromptAction::RequestAll { connection, wants, fills });
        self.open_prompt(&question.title, &question.detail, question.yes, None, false);
    }

    /// The button of an import's report. Empty: there is none. (Until the list of requests is
    /// read, it counts all of them.)
    pub(super) fn import_action(&self) -> String {
        if crate::requests::current().is_none() { return String::new(); }
        let missing = match self.import_left() {
            Left::Songs(wants) => wants.len(),
            Left::LookFirst | Left::StillAsking => asks::wants(&self.import_wants()).len(),
        };
        if missing > 0 { return format!("Request the {}", super::count(missing as u32, "missing song")); }
        // Nothing is left to ask for, but some came another way and their playlist hasn't got them.
        let index = crate::search::current();
        let own = Here::of(index.as_deref());
        let here = self.import_to_give().iter().filter(|fill| fill.what.own(&own).is_some()).count();
        if here > 0 { format!("Add the {}", super::count(here as u32, "missing song")) } else { String::new() }
    }

    pub(super) fn import_wants(&self) -> Vec<Fill> {
        let asked = chrono::Utc::now().timestamp();
        self.import_missing.borrow().iter()
            .filter_map(|missing| {
                Some(Fill { what: wanted_song(&missing.song)?, playlist: missing.playlist.clone(), name: missing.name.clone(), added: missing.song.added, asked })
            })
            .collect()
    }

    pub(crate) fn request_all(self: &Rc<Self>, connection: u64, wants: Vec<What>, fills: Vec<Fill>) {
        let Some((context, number)) = self.asking_as() else { return self.toast(crate::requests::status_text()) };
        let sent = Sent { songs: matches!(wants.first(), Some(What::Song(_))), total: wants.len() as u32, asked: 0, taken: 0 };
        let what = super::count(sent.total, if sent.songs { "song" } else { "album" });
        // The question was asked under another connection.
        if number != connection {
            return self.toast(format!("Couldn't ask for {what}. Try again."));
        }
        if !self.asking.known.borrow_mut().press_many(wants, || calls::new_id().ok()) {
            let before = self.asking.known.borrow().many_call().is_some();
            return if before { self.note(Some(Note::still_asking())) } else { self.toast(format!("Couldn't ask for {what}. Try again.")) };
        }
        self.toast(format!("Asking for {what}…"));
        self.asked_changed();
        if fills.is_empty() {
            return self.send_many(context, number, fills, sent);
        }
        // Which playlists wait for them is on the disk before any is asked for: if the app is
        // closed in the middle, they still get their songs.
        self.wait_for(fills.clone());
        self.saver.transaction(move || post(move |ctl| ctl.send_many(context, number, fills, sent)));
    }

    /// The next call of what was asked for with one press, until core has no more.
    fn send_many(self: &Rc<Self>, context: Context, number: u64, fills: Vec<Fill>, sent: Sent) {
        let ended = self.asking.known.borrow().connection() != number;
        if ended { return self.many_left(context, sent.ended(None)); }
        let Some((id, what)) = self.asking.known.borrow().many_call() else { return };
        self.requests_pool.spawn(move || {
            let count = what.len() as u32;
            let answer = Client::new(context).ask_many(id, what);
            post(move |ctl| {
                let ended = ctl.asking.known.borrow().connection() != number;
                if ended { return ctl.many_left(context, sent.ended(Some((answer, count)))); }
                let went = ctl.asking.known.borrow_mut().many_answered(number, id, answer, clock());
                match went {
                    None => ctl.send_many(context, number, fills, answer.map_or(sent, |taken| sent.answered(taken, count))),
                    Some(went) => ctl.many_went(context, went, &fills),
                }
            });
        });
    }

    /// The connection ended before all of them were asked for.
    fn many_left(&self, context: Context, mut went: Went) {
        if !calls::owns(context) { return; }
        went.trouble = went.trouble.map(|trouble| self.heard(context, trouble));
        self.note(went.note(self.offline_mode()));
    }

    fn many_went(self: &Rc<Self>, context: Context, went: Went, fills: &[Fill]) {
        self.keep(|kept, known| kept.went(&went, fills, known));
        if let Some(trouble) = went.trouble {
            self.refused(context, trouble);
        }
        self.note(Went { trouble: went.trouble.map(|trouble| self.heard(context, trouble)), ..went }.note(self.offline_mode()));
        self.asked_changed();
        self.look_at_requests();
    }

    // ---- the note ----------------------------------------------------------------------------------

    /// None: nobody waits to hear it.
    fn note(&self, note: Option<Note>) {
        let Some(Note { words, button }) = note else { return };
        let Some(button) = button else { return self.toast_note(words) };
        self.show_toast(words.into(), button.label(), Some(Duration::from_millis(NOTE_MS)), true);
        self.asking.note.replace(Some(button));
    }

    /// The note's button. False: the note on screen is not one of these.
    pub(super) fn note_pressed(self: &Rc<Self>) -> bool {
        let Some(button) = self.asking.note.take() else { return false };
        self.ui.global::<ui::Toast>().set_visible(false);
        match button {
            Button::TakeBack(row) => self.take_back(row),
            Button::Undo(row) => self.ask_again(row),
            Button::Requests => self.navigate(Route::Requests),
            Button::Play(what) => self.play_arrived(&what),
        }
        true
    }

    /// Between "arrived" and the new copy of the library there is nothing to play yet.
    fn playable(&self, what: &What) -> bool {
        let index = crate::search::current();
        let own = Here::of(index.as_deref());
        let (updating, short) = {
            let known = self.asking.known.borrow();
            (known.album_updating_what(what), known.album_short_line(what, &own, asks::Here::Pc).is_some())
        };
        !updating && !short && !self.library_ids(what).is_empty()
    }

    /// The library's songs for what was asked for, as this PC's copy has them.
    fn library_ids(&self, what: &What) -> Vec<String> {
        let Some(index) = crate::search::current() else { return Vec::new() };
        let Some(id) = what.own(&Here::of(Some(&index))) else { return Vec::new() };
        match what {
            What::Song(_) => vec![id],
            What::Album(_) => index.library.songs.iter().filter(|song| song.album_id == id).map(|song| song.id.clone()).collect(),
        }
    }

    pub(crate) fn play_arrived(self: &Rc<Self>, what: &What) {
        let (updating, short) = {
            let index = crate::search::current();
            let own = Here::of(index.as_deref());
            let known = self.asking.known.borrow();
            (known.album_updating_what(what), known.album_short_line(what, &own, asks::Here::Pc))
        };
        if updating {
            self.toast(asks::UPDATING_LIBRARY);
            self.library_wanted_after_arrival();
            return;
        }
        if let Some(short) = short {
            self.toast(short);
            return;
        }
        let ids = self.library_ids(what);
        let Some(index) = crate::search::current().filter(|_| !ids.is_empty()) else { return };
        let mut songs: Vec<crate::subsonic::Song> = ids.iter().filter_map(|id| index.song(id).cloned()).collect();
        songs.sort_by_key(|song| (song.disc_number, song.track));
        // An album was pressed, and no song of it: that album's list, as its card's Play is. It goes
        // by the album's own Shuffle, in a Jam it asks to leave, and offline it begins with the
        // first that is here.
        if let (What::Album(_), Some(song)) = (what, songs.first()) {
            let key = format!("album:{}", song.album_id);
            let list = songs.iter().map(|song| song.id.clone()).collect();
            self.play_from.replace(Some(crate::playback::PlayFrom { key, rows: (0..songs.len()).collect(), list }));
        }
        let (first, asked) = match what {
            What::Song(_) => (0, super::Asked::Song),
            What::Album(_) => (songs.iter().position(|song| !self.cant_play_offline(song)).unwrap_or(0), super::Asked::List),
        };
        self.play_songs(songs, first, what.title(), asked);
    }

    // ---- what arrives ------------------------------------------------------------------------------

    /// Changes what is kept, and writes it if that made a difference.
    fn keep<T>(&self, change: impl FnOnce(&mut Kept, &Known) -> T) -> Option<T> {
        let mut held = self.asking.kept.borrow_mut();
        let held = held.as_mut()?;
        let gives = change(&mut held.kept, &self.asking.known.borrow());
        let bytes = held.kept.write();
        if bytes != held.written {
            held.written = bytes.clone();
            self.saver.write_durable(held.file.clone(), move || Some(bytes));
        }
        Some(gives)
    }

    /// `keep`, for the answer to a call made under this connection: if that has ended, what is
    /// kept now may be another account's.
    fn keep_from(&self, number: u64, change: impl FnOnce(&mut Kept, &Known)) {
        if self.asking.known.borrow().connection() == number {
            self.keep(change);
        }
    }

    /// Whether an arrived request awaiting a library look is still missing from this PC's copy
    /// (so a server time move with the same recording count must read the library, as `wrong`
    /// does for a song that is gone).
    pub(super) fn arrival_missing_from_copy(&self) -> bool {
        let index = crate::search::current();
        let own = Here::of(index.as_deref());
        if self.asking.pending_arrivals.borrow().iter().any(|row| !row.ready_in(&own)) {
            return true;
        }
        let known = self.asking.known.borrow();
        known.has_album_waits() && known.rows().any(|row| known.album_updating(row.row) && !row.ready_in(&own))
    }

    /// The list was read. What has come since the last look is told once the library's new
    /// copy is here.
    fn look_for_arrivals(self: &Rc<Self>, new_album_wait: bool) {
        let now = self.asking_clock();
        let after_gen = self.asking.known.borrow().library_gen();
        let arrived = self.keep(|kept, known| kept.list_read_after(known, after_gen, now)).unwrap_or_default();
        let album_arrived = new_album_wait || arrived.iter().any(|row| matches!(row.what, What::Album(_)));
        if !arrived.is_empty() {
            self.asking.pending_arrivals.replace(arrived.clone());
            self.asking.known.borrow_mut().wait_for_albums(&arrived, now);
        }
        if album_arrived {
            self.library_wanted_after_arrival();
        } else if !arrived.is_empty() {
            self.load_library();
        }
    }

    /// The library was looked at: its copy is as new as when that look began.
    pub(super) fn library_looked(self: &Rc<Self>) {
        let refresh = self.asking.known.borrow_mut().library_started();
        self.library_looked_after(refresh, true);
    }

    pub(super) fn library_looked_after(self: &Rc<Self>, refresh: u64, refreshed: bool) {
        let now = self.asking_clock();
        let index = crate::search::current();
        let own = Here::of(index.as_deref());
        let wants_more = if refreshed {
            self.asking.known.borrow_mut().library_read(refresh, &own, now)
        } else {
            false
        };
        self.asked_changed();
        self.redraw_made_for_you();
        if self.asking_as().is_none() { return; }
        if !refreshed { return; }
        let read = self.keep(|kept, known| {
            let due = kept.due(known, &own);
            let arrived = kept.library_read_after(refresh, &own, chrono::Utc::now().timestamp(), now);
            let next_arrived = if arrived.as_ref().is_some_and(|rows| !rows.is_empty()) {
                kept.list_read_after(known, refresh, now)
            } else {
                Vec::new()
            };
            (due, arrived, next_arrived, kept.telling_album())
        });
        let Some((due, arrived, next_arrived, telling_album)) = read else {
            if wants_more { self.library_wanted_after_arrival(); }
            return;
        };
        if arrived.is_some() {
            self.asking.pending_arrivals.replace(next_arrived.clone());
        }
        let next_album = next_arrived.iter().any(|row| matches!(row.what, What::Album(_)));
        let short_albums: Vec<Row> = next_arrived
            .iter()
            .filter(|row| matches!(row.what, What::Album(_)) && !row.ready_in(&own))
            .cloned()
            .collect();
        if !short_albums.is_empty() {
            self.asking.known.borrow_mut().wait_for_albums(&short_albums, now);
        }
        // A look that began before they came says nothing of them, or an album is still short: one more.
        if wants_more || next_album || (arrived.is_none() && telling_album) {
            self.library_wanted_after_arrival();
        } else if arrived.is_none() || !next_arrived.is_empty() {
            self.load_library();
        }
        if due.is_empty() {
            self.tell_arrived(&arrived.unwrap_or_default(), &[]);
        } else {
            self.fill_playlists(due, arrived.unwrap_or_default());
        }
    }

    /// `filled`: the playlists that got something, by name.
    fn tell_arrived(self: &Rc<Self>, arrived: &[Row], filled: &[String]) {
        let index = crate::search::current();
        let own = Here::of(index.as_deref());
        let playable = matches!(arrived, [one] if one.ready_in(&own) && self.playable(&one.what));
        self.note(Note::arrived(arrived, filled, playable));
    }

    /// Puts the songs playlists were waiting for into them. One that couldn't be saved stays
    /// waited for, and is tried again the next time the library is looked at.
    fn fill_playlists(self: &Rc<Self>, due: Vec<Due>, arrived: Vec<Row>) {
        if self.asking.filling.replace(true) {
            return self.tell_arrived(&arrived, &[]);
        }
        let known: Vec<(String, String)> = self.playlists.borrow().iter().filter(|list| !nexus_core::playlists::read_only(&list.id)).map(|list| (list.id.clone(), list.name.clone())).collect();
        self.request(
            move |client| {
                let mut done = Vec::new();
                for due in due {
                    // A playlist that was never made (none of its songs were found at the
                    // time) is made now.
                    let id = if due.playlist.is_empty() { known.iter().find(|(_, name)| *name == due.name).map(|(id, _)| id.clone()) } else { Some(due.playlist.clone()) };
                    let ids: Vec<String> = due.songs.iter().map(|(song, _)| song.clone()).collect();
                    let put = match id {
                        None => crate::playlists::create(client, &due.name, &ids).map(|made| (made.id, due.songs.clone())),
                        // (A song that is there from another of its albums is there.)
                        Some(id) => client.playlist(&id).and_then(|list| {
                            let now: Vec<String> = list.songs.into_iter().map(|song| song.id).collect();
                            let new: Vec<String> = ids.into_iter().filter(|song| !now.iter().any(|there| crate::ids::same(there, song))).collect();
                            let put = crate::playlists::add(client, &id, Some(now), &new)?;
                            Ok((id, due.songs.iter().filter(|(song, _)| put.contains(song)).cloned().collect()))
                        }),
                    };
                    done.push((due, put));
                }
                Ok(done)
            },
            move |ctl, result| {
                ctl.asking.filling.set(false);
                let now = chrono::Utc::now().timestamp();
                let mut names = Vec::new();
                for (due, put) in result.unwrap_or_default() {
                    let (id, new) = match put {
                        Ok(put) => put,
                        // The playlist is there no more: nothing waits for its songs.
                        Err(error) if !due.playlist.is_empty() && matches!(error, crate::subsonic::ApiError::Server { code: 70, .. }) => (due.playlist.clone(), Vec::new()),
                        Err(_) => continue,
                    };
                    ctl.keep(|kept, _| kept.filled(&due, &id));
                    if new.is_empty() { continue; }
                    names.push(due.name.clone());
                    // Dated as they were on the playlist they came from, where that's known.
                    let dated: Vec<(String, i64)> = new.into_iter().map(|(song, at)| (song, if at > 0 { at } else { now })).collect();
                    ctl.change_added(move |added| {
                        added.record_at(&id, &dated, false, now);
                    });
                }
                if !names.is_empty() {
                    ctl.invalidate("playlist:");
                    ctl.sidebar_changed();
                    ctl.link_playlist_settled(None);
                }
                ctl.tell_arrived(&arrived, &names);
            },
        );
    }
}

/// A song of an imported list, by what the list says of it.
fn wanted_song(wanted: &crate::import::Wanted) -> Option<What> {
    let artist = wanted.artists.first().and_then(|artist| asks::Text::new(artist))?;
    let song = asks::Song::named(asks::Text::new(&wanted.title)?, artist);
    Some(What::Song(asks::Song { album: asks::Text::new(&wanted.album), length_ms: (wanted.seconds > 0).then(|| wanted.seconds.saturating_mul(1000)), ..song }))
}

#[cfg(test)]
mod tests;
