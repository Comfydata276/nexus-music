//! Requests in the window: the presses, the looks at how they are doing, and what is said when
//! something arrives. What is known, and when to look, is decided in `crate::asks::known`; what
//! a page shows of it in `crate::pages::beyond`. Here are the threads that ask and the page,
//! the note and the number in the side bar that are drawn.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use nexus_core::nexus::account::RequestId;
use nexus_core::nexus::asks::{self, Arrivals, Refusal, Row, RowId, State, What};
use nexus_core::requests::{Chosen, Place};
use slint::{ComponentHandle, Model};

use super::{Controller, Route, post};
use crate::app_nexus_calls::{self as calls, Context};
use crate::asks::kept::{self, Due, Fill, Kept};
use crate::asks::known::{Go, Known, Look, Mark};
use crate::asks::{Client, Trouble, album_here, song_here};
use crate::pages::beyond::{self, Offered};
use crate::pages::{self, Kind, PageData};
use crate::ui;

/// How long a note with a button stands.
const NOTE: Duration = Duration::from_secs(8);

/// What the button of the note on screen does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum NoteDoes {
    TakeBack(RowId),
    PutBack(RowId),
    Requests,
    Play(What),
}

#[derive(Default)]
pub(super) struct Asking {
    pub(super) known: RefCell<Known>,
    /// What is kept on this PC for the account asking, and its file. None: not read, or not to
    /// be read, and so not written either.
    kept: RefCell<Option<(PathBuf, Kept)>>,
    /// What has arrived and is not told yet, and what is waited for once it is.
    arrived: RefCell<Option<(Arrivals, Vec<Row>)>>,
    note: RefCell<Option<NoteDoes>>,
    place: RefCell<Place>,
    looked: Cell<Option<Instant>>,
    /// Why the page has no list, while it has none.
    trouble: Cell<Option<Trouble>>,
    /// The library is being looked at a second time for the same arrivals.
    again: Cell<bool>,
    /// All that has arrived is listed, not only the newest.
    all_arrived: Cell<bool>,
    /// Songs are being put into the playlists that waited for them.
    filling: Cell<bool>,
    /// The page last opened for one song, and that song.
    sought: RefCell<Option<(Route, What)>>,
}

impl Asking {
    /// A note took the place of the one before, whatever that one's button did.
    pub(super) fn forget_note(&self) {
        self.note.take();
    }
}

/// A song of an imported playlist that the library didn't have, and the playlist it was for
/// (no id: it was not made, for want of songs).
pub(super) struct ImportMissing {
    pub song: crate::import::Wanted,
    pub playlist: String,
    pub name: String,
}

/// What was pressed on a row of the Requests page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RowPress {
    Open,
    Play,
    TakeOff,
    TryNow,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Change {
    TakeBack,
    Again,
}

/// The album a song is on, as something to ask for: only where everything that takes is known.
fn album_of(what: &What) -> Option<What> {
    let What::Song(song) = what else { return None };
    Some(What::Album(asks::Album { album_id: song.album_id.clone()?, artist_id: song.artist_id.clone()?, title: song.album.clone()?, artist: song.artist.clone() }))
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

    /// The account, its server or its right to ask changed: what is known goes with it, and
    /// what this PC keeps of the new one is read.
    pub(super) fn asking_changed(self: &Rc<Self>) {
        let now = self.asking_as();
        self.asking.known.borrow_mut().select(now.map(|(_, number)| number).unwrap_or_default());
        self.asking.looked.set(None);
        self.asking.trouble.set(None);
        self.asking.arrived.take();
        let file = now.map(|(context, _)| kept::file(&self.requests_folder(), context));
        if self.asking.kept.borrow().as_ref().map(|(file, _)| file) != file.as_ref() {
            self.asking.kept.replace(file.and_then(|file| Kept::read(&file).ok().map(|kept| (file, kept))));
        }
        self.asked_changed();
    }

    // ---- looking ---------------------------------------------------------------------------------

    /// Called four times a second while the window can be seen.
    pub(super) fn look_when_due(self: &Rc<Self>) {
        let in_front = self.current_route() == Some(Route::Requests);
        let waiting = self.asking.kept.borrow().as_ref().is_some_and(|(_, kept)| kept.arrivals.waiting() || !kept.fills.is_empty())
            || self.asking.known.borrow().on_their_way() > 0;
        // Once after a sign-in or a start, for the number in the side bar and what came since.
        let due = match self.asking.looked.get() {
            None => true,
            Some(at) => Known::next_look(in_front, waiting).is_some_and(|wait| at.elapsed() >= wait),
        };
        if due {
            self.look_at_requests();
        }
    }

    pub(super) fn look_at_requests(self: &Rc<Self>) {
        let Some((context, number)) = self.asking_as() else { return };
        self.asking.looked.set(Some(Instant::now()));
        let look = {
            let mut known = self.asking.known.borrow_mut();
            known.select(number);
            known.look()
        };
        if let Some(look) = look {
            self.read_requests(context, look);
        }
    }

    fn read_requests(self: &Rc<Self>, context: Context, look: Look) {
        self.api_pool.spawn(move || {
            let read = Client::new(context).mine(look.before);
            post(move |ctl| match read {
                Ok((rows, more)) => {
                    ctl.asking.trouble.set(None);
                    let next = ctl.asking.known.borrow_mut().took(look, rows, more);
                    match next {
                        Some(next) => ctl.read_requests(context, next),
                        None => ctl.look_for_arrivals(),
                    }
                    ctl.asked_changed();
                }
                Err(trouble) => {
                    ctl.asking.known.borrow_mut().failed(look);
                    ctl.asking.trouble.set(Some(trouble));
                    ctl.refused(context, trouble);
                    ctl.asked_changed();
                }
            });
        });
    }

    /// Switched off, or never set up: the pages go where the Requests page sends them.
    fn refused(self: &Rc<Self>, context: Context, trouble: Trouble) {
        if matches!(trouble, Trouble::Refused(Refusal::SwitchedOff | Refusal::NotSetUp)) {
            crate::requests::switched_off(context);
        }
    }

    // ---- drawing ---------------------------------------------------------------------------------

    /// What is known of the requests changed: everything on screen that shows them follows, and
    /// nothing moves for it.
    fn asked_changed(self: &Rc<Self>) {
        let open = self.asking.known.borrow().on_their_way();
        self.ui.global::<ui::App>().set_requests_entry(beyond::entry(open).into());
        if self.current_route() == Some(Route::Requests) {
            return self.draw_requests();
        }
        let whole = self.search_whole.borrow().clone().or_else(|| Some(self.page.borrow().clone())).filter(|page| page.beyond.is_some());
        if let Some(page) = whole {
            self.apply_if_changed(page);
        }
    }

    /// Every page is drawn with the marks of the moment, also one that was kept.
    pub(super) fn with_marks(&self, page: &mut PageData) {
        beyond::mark(page, &self.asking.known.borrow());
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
        let known = self.requests_page();
        self.apply_page(known.unwrap_or_else(pages::opening_requests), scroll);
        self.look_at_requests();
    }

    fn requests_page(&self) -> Option<PageData> {
        let index = crate::search::current();
        let now = u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap_or_default();
        let page = beyond::requests(&self.asking.known.borrow(), now, self.asking.all_arrived.get(), index.as_deref(), Row::line);
        let Some(trouble) = self.asking.trouble.get() else { return page };
        // Rows that were known stay, with the words for why they may be old above them.
        let mut page = page.unwrap_or_else(pages::opening_requests);
        if page.songs.is_empty() { page.empty = trouble.sentence().into(); } else { page.notice = trouble.sentence().into(); }
        Some(page)
    }

    pub(super) fn draw_requests(self: &Rc<Self>) {
        if self.current_route() != Some(Route::Requests) {
            return;
        }
        let Some(page) = self.requests_page() else { return };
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
            Offered::Here => self.open_offer(&offer),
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
        let (Some((route, hint)), Some(what)) = (self.page_of(offer), &offer.what) else { return };
        self.seek(&route, what);
        self.navigate_with(route, hint);
    }

    /// The page about to be opened is opened for this song.
    fn seek(&self, route: &Route, what: &What) {
        let song = matches!(what, What::Song(_)).then(|| (route.clone(), what.clone()));
        self.asking.sought.replace(song);
    }

    /// The song that the library's own album was opened for has the keyboard's place there, and
    /// is scrolled to. Once, when its rows are drawn: after that the place is the person's.
    pub(super) fn mark_song_sought(&self) {
        let own = {
            let sought = self.asking.sought.borrow();
            let Some((route, what)) = sought.as_ref() else { return };
            if self.current_route().as_ref() != Some(route) { None } else {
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

    /// The menu of a song that is not in the library. (One of the library's own, suggested for
    /// a playlist, has none.)
    pub(super) fn open_offer_menu(self: &Rc<Self>, offer: pages::OfferData, x: f32, y: f32) {
        let Some(what) = offer.what.clone() else { return };
        self.outside_menu(what, offer.mark, self.page_of(&offer).map(|(route, _)| route), false, x, y);
    }

    pub(crate) fn open_outside_card_menu(self: &Rc<Self>, id: &str, x: f32, y: f32) {
        let (what, mark, part) = {
            let page = self.page.borrow();
            let Some((beyond, album)) = page.beyond.as_ref().and_then(|found| Some((found, found.album(id)?))) else { return };
            (What::Album(album.album.clone()), beyond.offered(id), beyond::in_part(album))
        };
        self.outside_menu(what, mark, Some(Route::OutsideAlbum(id.into())), part, x, y);
    }

    fn outside_menu(self: &Rc<Self>, what: What, mark: Offered, page: Option<Route>, part: bool, x: f32, y: f32) {
        let icons = self.ui.global::<ui::Icons>();
        let mut entries = Vec::new();
        let song = matches!(what, What::Song(_));
        match mark {
            Offered::Free => entries.push(self.entry("ask", if song { "Request song" } else if part { "Request the rest" } else { "Request album" }, icons.get_plus())),
            Offered::Again => entries.push(self.entry("ask", "Try again", icons.get_refresh_cw())),
            Offered::Requested => entries.push(self.entry("requests", "Go to Requests", icons.get_circle_arrow_down())),
            Offered::Asking | Offered::Here => {}
        }
        // (The library's own album is asked for the rest of from its own menu.)
        let own = matches!(page, Some(Route::Album(_)));
        if !own && let Some(album) = album_of(&what) && Offered::from(self.asking.known.borrow().mark(&album)) == Offered::Free {
            entries.push(self.entry("ask-album", "Request the whole album", icons.get_disc_3()));
        }
        if page.is_some() { entries.push(self.entry("open", if own { "Go to album" } else { "Open album" }, icons.get_disc_album())); }
        if artist_page(&what).is_some_and(|there| self.current_route() != Some(there)) {
            entries.push(self.entry("artist", "Go to artist", icons.get_user_round()));
        }
        if entries.is_empty() { return; }
        let (title, connection) = (what.title().to_owned(), self.page.borrow().request_connection);
        self.open_menu(crate::actions::Target::Outside { connection, what: Box::new(what), page }, &title, entries, x, y);
    }

    pub(crate) fn outside_menu_chosen(self: &Rc<Self>, id: &str, connection: u64, what: &What, page: Option<&Route>) {
        // The menu of a page drawn for another account asks for nothing.
        let asks = self.asking.known.borrow().connection() == connection;
        match id {
            "ask" if asks => self.ask_for(what.clone()),
            "ask-album" if asks => if let Some(album) = album_of(what) { self.ask_for(album) },
            "requests" => self.navigate(Route::Requests),
            "open" => if let Some(route) = page {
                self.seek(route, what);
                self.navigate(route.clone());
            },
            "artist" => if let Some(route) = artist_page(what) { self.navigate(route) },
            _ => {}
        }
    }

    pub(crate) fn ask_for_album_card(self: &Rc<Self>, id: &str) {
        let what = self.page.borrow().beyond.as_ref().and_then(|found| found.album(id)).filter(|found| !found.have).map(|found| What::Album(found.album.clone()));
        match what {
            Some(what) => self.ask_for(what),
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
        if let Some(asked) = self.asked_row(row) { self.open_asked(&asked); }
    }

    /// "Show all" of what has arrived.
    pub(super) fn show_arrived(self: &Rc<Self>) {
        self.asking.all_arrived.set(true);
        self.draw_requests();
    }

    pub(super) fn request_row(self: &Rc<Self>, row: i32, press: RowPress) {
        let Some(asked) = usize::try_from(row).ok().and_then(|row| self.asked_row(row)) else { return };
        match press {
            RowPress::Play => self.play_arrived(&asked.what),
            RowPress::TakeOff if asked.may_take_back => self.take_back(asked.row),
            RowPress::TryNow if asked.may_try_again => self.ask_again(asked.row),
            RowPress::TakeOff | RowPress::TryNow => {}
            RowPress::Open => self.open_asked(&asked),
        }
    }

    pub(crate) fn request_menu_chosen(self: &Rc<Self>, id: &str, connection: u64, asked: &beyond::Asked) {
        // The menu of a page drawn for another account does nothing.
        if self.asking.known.borrow().connection() != connection { return; }
        match id {
            "play-asked" => self.play_arrived(&asked.what),
            "try-now" => self.ask_again(asked.row),
            "take-off" => self.take_back(asked.row),
            "open-asked" => self.open_asked(asked),
            _ => {}
        }
    }

    /// What arrived opens as the library's own; anything else on the page it can be asked for on.
    fn open_asked(self: &Rc<Self>, asked: &beyond::Asked) {
        let own = asked.own.as_deref().and_then(|id| match &asked.what {
            What::Album(_) => Some(id.to_owned()),
            What::Song(_) => crate::search::current()?.song(id).map(|song| song.album_id.clone()),
        });
        let outside = match &asked.what {
            What::Album(album) => Some(&album.album_id),
            What::Song(song) => song.album_id.as_ref(),
        };
        let route = own.filter(|id| !id.is_empty()).map(Route::Album).or_else(|| outside.map(|id| Route::OutsideAlbum(id.as_str().into())));
        if let Some(route) = route {
            self.seek(&route, &asked.what);
            self.navigate(route);
        }
    }

    /// The button beside something that is not in the library.
    pub(crate) fn ask_for(self: &Rc<Self>, what: What) {
        let Some((context, number)) = self.asking_as() else { return self.toast(crate::requests::status_text()) };
        let Ok(id) = calls::new_id() else { return self.toast(could_not_ask(&what)) };
        let (go, mark) = {
            let mut known = self.asking.known.borrow_mut();
            known.select(number);
            (known.press(what.clone(), id), known.mark(&what))
        };
        match go {
            Some(Go::Ask(id, what)) => self.send_press(context, number, id, what),
            Some(Go::Again(row)) => self.send_change(context, number, row, Change::Again),
            None if matches!(mark, Mark::Requested(_)) => self.navigate(Route::Requests),
            None => {}
        }
        self.asked_changed();
    }

    fn send_press(self: &Rc<Self>, context: Context, number: u64, id: RequestId, what: What) {
        self.requests_pool.spawn(move || {
            let answer = Client::new(context).ask(id, what.clone());
            post(move |ctl| {
                match answer {
                    Ok(row) => {
                        let row_id = row.row;
                        if ctl.asking.known.borrow().connection() != number { return; }
                        if ctl.asking.known.borrow_mut().pressed(number, id, row.clone()) {
                            ctl.already_here(&row.what);
                        } else {
                            ctl.wait_for(&row);
                            ctl.note(format!("Asked for “{}”.", what.title()), "Take back", NoteDoes::TakeBack(row_id));
                        }
                    }
                    Err(trouble) => {
                        ctl.asking.known.borrow_mut().not_pressed(number, id, !trouble.may_have_been_taken());
                        ctl.refused(context, trouble);
                        match trouble {
                            Trouble::Stopped => {}
                            Trouble::NoAnswer | Trouble::Busy => ctl.toast_note(could_not_ask(&what)),
                            Trouble::Refused(reason) => ctl.toast_note(reason.sentence()),
                        }
                    }
                }
                ctl.asked_changed();
            });
        });
    }

    /// A press met something the library has: said, with where it is.
    fn already_here(self: &Rc<Self>, what: &What) {
        let on = match what {
            What::Song(song) => crate::search::current().and_then(|index| index.song(&song_here(&index, song)?).map(|song| song.album.clone())).filter(|album| !album.is_empty()),
            What::Album(_) => None,
        };
        let words = match on {
            Some(album) => format!("“{}” is already in your library, on “{album}”.", what.title()),
            None => format!("“{}” is already in your library.", what.title()),
        };
        self.note_with_play(words, what);
    }

    pub(crate) fn take_back(self: &Rc<Self>, row: RowId) {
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
            let answer = match change {
                Change::TakeBack => client.take_back(row),
                Change::Again => client.again(row),
            };
            post(move |ctl| {
                if ctl.asking.known.borrow().connection() != number { return; }
                ctl.asking.known.borrow_mut().changed(number, row, answer.as_ref().ok().cloned());
                match answer {
                    Ok(now) => ctl.changed_request(&now, change),
                    Err(trouble) => {
                        ctl.refused(context, trouble);
                        if trouble != Trouble::Stopped {
                            ctl.toast_note(trouble.sentence());
                        }
                        // It moved on, or it was done and the answer lost: seen by looking.
                        ctl.look_at_requests();
                    }
                }
                ctl.asked_changed();
            });
        });
    }

    fn changed_request(self: &Rc<Self>, row: &Row, change: Change) {
        let title = row.what.title();
        match change {
            // It had come meanwhile: there is nothing to take off.
            _ if row.state == State::Here => self.look_at_requests(),
            Change::TakeBack => {
                self.keep(|kept| kept.forget(&row.what));
                let stays = if matches!(row.what, What::Album(_)) && row.here > 0 { " What's already here stays." } else { "" };
                self.note(format!("Took “{title}” off the list.{stays}"), "Undo", NoteDoes::PutBack(row.row));
            }
            Change::Again => {
                self.wait_for(row);
                self.toast(format!("Looking for “{title}” again."));
            }
        }
    }

    /// Asked first: this is many requests for one press.
    pub(super) fn prompt_request_all(self: &Rc<Self>) {
        let (name, wants) = {
            let page = self.page.borrow();
            let wants = page.beyond.as_ref().map(|found| beyond::to_ask(found, &self.asking.known.borrow())).unwrap_or_default();
            (page.title.clone(), wants)
        };
        let Some((_, number)) = self.asking_as().filter(|_| !wants.is_empty()) else { return };
        let count = super::count(wants.len() as u32, "album");
        *self.prompt.borrow_mut() = Some(crate::actions::PromptAction::RequestAll { connection: number, wants, fills: Vec::new() });
        self.open_prompt(&format!("Request {count} by {name}?"), "Singles and EPs aren't included.", "Request", None, false);
    }

    /// The songs an import didn't find, each for the playlist it was in.
    pub(super) fn prompt_request_missing_songs(self: &Rc<Self>) {
        let Some((_, number)) = self.asking_as() else { return };
        let fills = self.import_wants();
        let mut wants: Vec<What> = Vec::new();
        for fill in &fills {
            if !wants.iter().any(|what| what.same(&fill.what)) {
                wants.push(fill.what.clone());
            }
        }
        let Some(first) = fills.first() else { return };
        let count = super::count(wants.len() as u32, "song");
        let into = if fills.iter().all(|fill| fill.name == first.name) { format!("They go into “{}” as they arrive.", first.name) } else { "They go into their playlists as they arrive.".into() };
        *self.prompt.borrow_mut() = Some(crate::actions::PromptAction::RequestAll { connection: number, wants, fills });
        self.open_prompt(&format!("Request {count}?"), &into, "Request them", None, false);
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
        let Some((context, number)) = self.asking_as().filter(|(_, number)| *number == connection) else { return };
        let total = wants.len();
        let songs = matches!(wants.first(), Some(What::Song(_)));
        self.toast(format!("Asking for {}…", super::count(total as u32, if songs { "song" } else { "album" })));
        self.requests_pool.spawn(move || {
            let client = Client::new(context);
            let mut taken = 0;
            let mut trouble = None;
            for call in asks::in_calls(wants) {
                let sent = call.len();
                let answer = match calls::new_id() {
                    // The same id again if no answer comes: it is the same request.
                    Ok(id) => client.ask_many(id, call.clone()).or_else(|first| if first == Trouble::NoAnswer { client.ask_many(id, call) } else { Err(first) }),
                    Err(_) => Err(Trouble::NoAnswer),
                };
                match answer {
                    Ok(count) => {
                        taken += count as usize;
                        // The most that may be open are open: the rest would be turned down too.
                        if (count as usize) < sent { break; }
                    }
                    Err(reason) => {
                        trouble = Some(reason);
                        break;
                    }
                }
            }
            post(move |ctl| {
                if ctl.asking.known.borrow().connection() != number { return; }
                if taken > 0 {
                    ctl.keep(|kept| kept.wait_for(fills));
                }
                let what = |count: usize| super::count(count as u32, if songs { "song" } else { "album" });
                match trouble {
                    Some(trouble) if taken == 0 => {
                        ctl.refused(context, trouble);
                        ctl.toast_note(trouble.sentence());
                    }
                    _ if taken < total => ctl.note(format!("{taken} were asked for. Ask for the rest when some have arrived."), "Requests", NoteDoes::Requests),
                    _ => ctl.note(format!("Asked for {}.", what(taken)), "Requests", NoteDoes::Requests),
                }
                ctl.look_at_requests();
            });
        });
    }

    // ---- the note ----------------------------------------------------------------------------------

    fn note(&self, words: String, button: &str, does: NoteDoes) {
        self.show_toast(words.into(), button, Some(NOTE), true);
        self.asking.note.replace(Some(does));
    }

    fn note_with_play(&self, words: String, what: &What) {
        // Between "arrived" and the new copy of the library there is nothing to play yet.
        if self.library_ids(what).is_empty() { self.toast_note(words) } else { self.note(words, "Play", NoteDoes::Play(what.clone())) }
    }

    /// The note's button. False: the note on screen is not one of these.
    pub(super) fn note_pressed(self: &Rc<Self>) -> bool {
        let Some(does) = self.asking.note.take() else { return false };
        self.ui.global::<ui::Toast>().set_visible(false);
        match does {
            NoteDoes::TakeBack(row) => self.take_back(row),
            NoteDoes::PutBack(row) => self.ask_again(row),
            NoteDoes::Requests => self.navigate(Route::Requests),
            NoteDoes::Play(what) => self.play_arrived(&what),
        }
        true
    }

    /// The library's songs for what was asked for, as this PC's copy has them.
    fn library_ids(&self, what: &What) -> Vec<String> {
        let Some(index) = crate::search::current() else { return Vec::new() };
        match what {
            What::Song(song) => song_here(&index, song).into_iter().collect(),
            What::Album(album) => {
                let Some(id) = album_here(&index, album) else { return Vec::new() };
                index.library.songs.iter().filter(|song| song.album_id == id).map(|song| song.id.clone()).collect()
            }
        }
    }

    pub(crate) fn play_arrived(self: &Rc<Self>, what: &What) {
        let ids = self.library_ids(what);
        let Some(index) = crate::search::current().filter(|_| !ids.is_empty()) else { return };
        let mut songs: Vec<crate::subsonic::Song> = ids.iter().filter_map(|id| index.song(id).cloned()).collect();
        songs.sort_by_key(|song| (song.disc_number, song.track));
        self.play_songs(songs, 0, what.title(), super::Asked::Song);
    }

    // ---- what arrives ------------------------------------------------------------------------------

    /// Changes what is kept, and writes it if that made a difference.
    fn keep(&self, change: impl FnOnce(&mut Kept)) {
        let mut held = self.asking.kept.borrow_mut();
        let Some((file, kept)) = held.as_mut() else { return };
        let before = kept.clone();
        change(kept);
        if *kept != before {
            let (file, kept) = (file.clone(), kept.clone());
            self.saver.write_durable(file, move || serde_json::to_vec(&kept).ok());
        }
    }

    fn wait_for(&self, row: &Row) {
        self.keep(|kept| {
            kept.arrivals.look([row]);
        });
    }

    /// The list was read. What has come since the last look is told once the library's new
    /// copy is here; until then it is not told, also not to the file, so that closing the app
    /// now does not lose it.
    fn look_for_arrivals(self: &Rc<Self>) {
        if self.asking.arrived.borrow().is_some() {
            return;
        }
        let Some(mut arrivals) = self.asking.kept.borrow().as_ref().map(|(_, kept)| kept.arrivals.clone()) else { return };
        let arrived: Vec<Row> = {
            let known = self.asking.known.borrow();
            let arrived = arrivals.look(known.rows()).into_iter().cloned().collect();
            if known.ready() {
                arrivals.only(&known.rows().cloned().collect::<Vec<_>>());
            }
            arrived
        };
        if arrived.is_empty() {
            return self.keep(|kept| kept.arrivals = arrivals);
        }
        self.asking.arrived.replace(Some((arrivals, arrived)));
        self.load_library();
    }

    /// The library was looked at: its copy is as new as when that look began.
    pub(super) fn library_looked(self: &Rc<Self>) {
        self.draw_requests();
        let arrived = {
            let arrived = self.asking.arrived.borrow();
            arrived.as_ref().map(|(_, rows)| rows.clone()).unwrap_or_default()
        };
        // A look that began before they came says nothing of them: one more.
        if arrived.iter().any(|row| self.library_ids(&row.what).is_empty()) && !self.asking.again.replace(true) {
            return self.load_library();
        }
        self.asking.again.set(false);
        if let Some((arrivals, _)) = self.asking.arrived.take() {
            self.keep(|kept| {
                kept.arrivals = arrivals;
                kept.tidy(chrono::Utc::now().timestamp());
            });
        }
        let due = self.fills_due();
        if due.is_empty() {
            self.tell_arrived(&arrived, &[]);
        } else {
            self.fill_playlists(due, arrived);
        }
    }

    fn fills_due(&self) -> Vec<Due> {
        let Some(index) = crate::search::current().filter(|_| self.asking_as().is_some()) else { return Vec::new() };
        let kept = self.asking.kept.borrow();
        let Some((_, kept)) = kept.as_ref().filter(|(_, kept)| !kept.fills.is_empty()) else { return Vec::new() };
        kept.due(self.asking.known.borrow().rows(), |what| match what {
            What::Song(song) => song_here(&index, song),
            What::Album(_) => None,
        })
    }

    /// `filled`: the playlists that got something, by name.
    fn tell_arrived(self: &Rc<Self>, arrived: &[Row], filled: &[String]) {
        let into = match filled {
            [] => String::new(),
            [one] => format!(" and in “{one}”"),
            several => format!(" and in {} playlists", several.len()),
        };
        match arrived {
            [] => {}
            [one] => self.note_with_play(format!("“{}” is in your library{into}.", one.what.title()), &one.what),
            several => {
                let songs = several.iter().all(|row| matches!(row.what, What::Song(_)));
                let what = if songs { format!("{} songs", several.len()) } else { format!("{} things", several.len()) };
                self.note(format!("{what} you asked for are in your library{into}."), "Requests", NoteDoes::Requests);
            }
        }
    }

    /// Puts the songs playlists were waiting for into them. One that couldn't be saved stays
    /// waited for, and is tried again the next time the library is looked at.
    fn fill_playlists(self: &Rc<Self>, due: Vec<Due>, arrived: Vec<Row>) {
        if self.asking.filling.replace(true) {
            return self.tell_arrived(&arrived, &[]);
        }
        let known: Vec<(String, String)> = self.playlists.borrow().iter().map(|list| (list.id.clone(), list.name.clone())).collect();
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
                    let Ok((id, new)) = put else { continue };
                    ctl.keep(|kept| kept.filled(&due));
                    if new.is_empty() { continue; }
                    names.push(due.name.clone());
                    // Dated as they were on the playlist they came from, where that's known.
                    let dated: Vec<(String, i64)> = new.into_iter().map(|(song, at)| (song, if at > 0 { at } else { now })).collect();
                    ctl.change_added(move |added| {
                        added.record_at(&id, &dated, false, now);
                        false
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

fn could_not_ask(what: &What) -> String {
    format!("Couldn't ask for “{}”. Try again.", what.title())
}

/// A song of an imported list, by what the list says of it.
fn wanted_song(wanted: &crate::import::Wanted) -> Option<What> {
    let artist = wanted.artists.first().and_then(|artist| asks::Text::new(artist))?;
    let song = asks::Song::named(asks::Text::new(&wanted.title)?, artist);
    Some(What::Song(asks::Song { album: asks::Text::new(&wanted.album), length_ms: (wanted.seconds > 0).then(|| wanted.seconds.saturating_mul(1000)), ..song }))
}

#[cfg(test)]
mod tests;
