//! The Requests page's own reads (C98). What is read when, and what is shown of it, is decided
//! in `nexus_core::requests::AskedFor`; here are the threads that read and the page that is drawn.

use std::rc::Rc;
use std::time::Instant;

use nexus_core::nexus::requests::{Refusal, RequestError};
use nexus_core::requests::Chosen;

use slint::ComponentHandle;

use super::{Controller, Route, post};
use crate::pages;
use crate::requests::Connection;

impl Controller {
    /// The page is opened, with what is known at once; what it says is read from now on.
    pub(super) fn open_asked_for(self: &Rc<Self>, connection: Option<u64>, scroll: f32) {
        let at_once = self.asked_for.borrow_mut().open(connection);
        self.asked_place.take();
        let known = connection.filter(|_| at_once).and_then(|number| pages::asked_for_page(number, &self.asked_for.borrow()));
        self.apply_page(known.unwrap_or_else(pages::opening_requests), scroll);
    }

    /// Why there is no list to read (and nothing that was known is, `AskedFor::forget`).
    fn say_in_its_place(self: &Rc<Self>, connection: u64, words: &str) {
        self.draw_asked_for(pages::asked_for_words(connection, words));
    }

    /// Draws the page from what is known, if it is ready to be drawn.
    fn draw_known(self: &Rc<Self>) {
        let known = self.asked_for.borrow();
        let page = pages::asked_for_page(known.connection(), &known);
        drop(known);
        if let Some(page) = page {
            self.draw_asked_for(page);
        }
    }

    /// Reads what was asked for, and what of it is still to arrive, for the page on screen.
    pub(super) fn read_asked_for(self: &Rc<Self>) {
        let Some(connection) = crate::requests::current() else { return };
        let Some((context, client, number)) = connection.server() else { return };
        if crate::requests::unreachable(context) {
            self.asked_for.borrow_mut().forget();
            return self.say_in_its_place(number, nexus_core::nexus::requests::APP_UNAVAILABLE);
        }
        let turn = self.asked_for.borrow_mut().ask(number);
        let client = client.clone();
        self.api_pool.spawn(move || {
            // Matched here, off the window's thread, against the copy of the moment (its number).
            let history = client.asked_history().map(|read| {
                let library = crate::search::numbered();
                let rows = crate::requests::project_history_in(read.clone(), library.as_ref().map(|(_, index)| index.as_ref()));
                (read, rows, library.map(|(copy, _)| copy))
            });
            post(move |ctl| {
                if !connection.still_selected() {
                    return;
                }
                let then = match history {
                    Ok((read, rows, copy)) => ctl.took_asked_history(number, turn, read, rows, copy),
                    Err(_) if !ctl.asked_for.borrow_mut().failed(number, turn) => return,
                    Err(reason) => {
                        let words = ctl.asked_for_error(&connection, reason);
                        return ctl.say_in_its_place(number, &words);
                    }
                };
                ctl.asked_for_next(connection, then);
            });
        });
    }

    /// The history read under `turn`, matched against the copy of the library numbered `copy`
    /// (none: there was none). Kept as read, to be matched again (S19j); matched again here if
    /// the copy changed meanwhile. Read before this PC has any copy, while one is being made,
    /// nothing is drawn of it until the copy comes: a row drawn now could only jump up to
    /// "Arrived" then.
    fn took_asked_history(
        self: &Rc<Self>,
        number: u64,
        turn: u64,
        read: Vec<nexus_core::nexus::requests::AskedRelease>,
        rows: Vec<nexus_core::asked::Asked>,
        copy: Option<u64>,
    ) -> nexus_core::requests::Then {
        let now = crate::search::numbered();
        let rows = if now.as_ref().map(|(number, _)| *number) == copy {
            rows
        } else {
            crate::requests::project_history_in(read.clone(), now.as_ref().map(|(_, index)| index.as_ref()))
        };
        self.asked_read.replace(Some((number, turn, read)));
        if now.is_some() || !self.library_busy.get() {
            self.asked_for.borrow_mut().history(number, turn, rows)
        } else {
            self.asked_for.borrow_mut().history_unmatched(number, turn, rows)
        }
    }

    /// S19j: this PC's copy of the library came or changed (or could not be made): the history
    /// last read is matched against it at once, nothing read for it, and the page drawn if that
    /// changes what it shows. Also when the page is not on screen, so that it opens right.
    pub(super) fn asked_for_library(self: &Rc<Self>) {
        let Some((number, turn, read)) = self.asked_read.borrow().clone() else { return };
        let rows = crate::requests::project_history_in(read, crate::search::current().as_deref());
        let draw = self.asked_for.borrow_mut().matched(number, turn, rows);
        if draw && self.current_route() == Some(Route::Requests) {
            self.draw_known();
        }
    }

    fn asked_for_next(self: &Rc<Self>, connection: Connection, then: nexus_core::requests::Then) {
        let Some((_, client, number)) = connection.server() else { return };
        if then.draw {
            self.draw_known();
        }
        if !then.read {
            return;
        }
        let client = client.clone();
        self.api_pool.spawn(move || {
            let pending = client.pending_rows();
            post(move |ctl| {
                if !connection.still_selected() {
                    return;
                }
                let answer = pending.map_err(|reason| ctl.asked_for_error(&connection, reason));
                let open = ctl.current_route() == Some(Route::Requests);
                let then = ctl.asked_for.borrow_mut().pending(number, answer, open);
                ctl.asked_for_next(connection, then);
            });
        });
    }

    fn asked_for_error(&self, connection: &Connection, reason: RequestError) -> String {
        if matches!(reason, RequestError::Refused(Refusal::SwitchedOff | Refusal::LidarrNotSetUp))
            && let Some((context, _, _)) = connection.server()
        {
            crate::requests::switched_off(context);
        }
        if reason.temporarily_unreachable() {
            nexus_core::nexus::requests::APP_UNAVAILABLE.into()
        } else {
            reason.to_string()
        }
    }

    fn draw_asked_for(self: &Rc<Self>, page: pages::PageData) {
        if self.current_route() == Some(Route::Requests) {
            self.remember(&Route::Requests.cache_key(), Instant::now(), page.clone());
            let mut place = self.asked_place.take();
            place.before(self.asked_rows(), self.chosen_rows());
            if self.ui.global::<crate::ui::View>().get_loading() {
                self.apply_page(page, 0.0);
            } else {
                self.apply_if_changed(page);
            }
            self.choose_rows(place.after(&self.asked_rows()));
            self.asked_place.replace(place);
        }
    }

    /// The album of each row on screen.
    fn asked_rows(&self) -> Vec<String> {
        self.page.borrow().request_albums.iter().map(|(album, _)| album.clone()).collect()
    }

    fn chosen_rows(&self) -> Chosen {
        Chosen { cursor: self.selection_cursor.get(), anchor: self.selection_anchor.get(), rows: self.selection.borrow().clone() }
    }

    /// Chosen again after an update: nothing scrolls because of it.
    fn choose_rows(&self, chosen: Chosen) {
        self.selection_anchor.set(chosen.anchor);
        self.set_selection(chosen.rows);
        self.set_cursor_row(chosen.cursor, false);
    }
}

#[cfg(test)]
mod tests {
    use nexus_core::asked::Asked;
    use nexus_core::nexus::requests::{LidarrNumber, MusicBrainzId, PendingView};
    use slint::Model;
    use slint::platform::{Key, WindowEvent};

    use super::*;
    use crate::{config, ui};

    const ON: u64 = 7;

    fn album(n: i64) -> String {
        format!("c9900000-0000-4000-a000-{n:012}")
    }

    fn asked(n: i64) -> Asked {
        Asked { album: album(n), title: format!("Album {n}"), artist: "Finch".into(), at: n, ..Default::default() }
    }

    fn here(n: i64) -> Asked {
        Asked { arrived: 5, library_album: format!("lib-{n}"), ..asked(n) }
    }

    fn coming(n: i64, progress: Option<u8>) -> PendingView {
        PendingView {
            id: LidarrNumber::new(n).unwrap(), album: MusicBrainzId::new(&album(n)).unwrap(),
            title: format!("Album {n}"), artist: "Finch".into(), removable: true, progress,
        }
    }

    struct Page { ctl: Rc<Controller>, dir: std::path::PathBuf }

    impl Page {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(config::temp_for(std::path::Path::new(name)));
            let ctl = Controller::test_window(config::Paths::in_dir(&dir));
            let view = ctl.ui.global::<ui::View>();
            view.set_tracks(ctl.tracks_model.clone().into());
            view.on_move_selection(|delta, extend| { super::super::with(|ctl| ctl.move_selection(delta, extend)); });
            ctl.ui.window().set_size(slint::LogicalSize::new(820.0, 560.0));
            ctl.ui.show().unwrap();
            let app = ctl.ui.global::<ui::App>();
            app.set_signed_in(true);
            let page = Self { ctl, dir };
            page.open(Some(ON));
            page
        }

        /// The page opened as the person opens it, up to what is read.
        fn open(&self, connection: Option<u64>) {
            self.ctl.nav.borrow_mut().history = vec![super::super::HistoryEntry { route: Route::Requests, scroll: 0.0 }];
            self.ctl.nav.borrow_mut().index = 0;
            let app = self.ctl.ui.global::<ui::App>();
            app.set_route("requests".into());
            app.set_page(Route::Requests.page());
            self.ctl.open_asked_for(connection, 0.0);
            self.settle();
        }

        fn leave(&self) {
            self.ctl.nav.borrow_mut().history[0].route = Route::Home;
            self.ctl.ui.global::<ui::App>().set_route("home".into());
            self.ctl.apply_page(Default::default(), 0.0);
            self.settle();
        }

        fn settle(&self) {
            for _ in 0..3 {
                slint::platform::update_timers_and_animations();
                self.ctl.ui.window().take_snapshot().unwrap();
            }
        }

        fn draw(&self) {
            self.ctl.draw_known();
            self.settle();
        }

        fn history(&self, rows: Vec<Asked>) {
            let number = self.ctl.asked_for.borrow_mut().ask(ON);
            let _ = self.ctl.asked_for.borrow_mut().history(ON, number, rows);
            self.draw();
        }

        fn lidarr(&self, rows: Vec<PendingView>) {
            let _ = self.ctl.asked_for.borrow_mut().pending(ON, Ok(rows), true);
            self.draw();
        }

        fn key(&self, text: impl Into<slint::SharedString>) {
            let text = text.into();
            self.ctl.ui.window().dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
            self.ctl.ui.window().dispatch_event(WindowEvent::KeyReleased { text });
            self.settle();
        }

        /// The row the keyboard is on, and the rows drawn as chosen.
        fn on(&self) -> (String, Vec<String>) {
            let view = self.ctl.ui.global::<ui::View>();
            let row = self.ctl.tracks_model.row_data(view.get_cursor_row().max(0) as usize).filter(|_| view.get_cursor_row() >= 0);
            let chosen: Vec<String> = self.ctl.tracks_model.iter().filter(|row| row.selected).map(|row| row.title.into()).collect();
            assert_eq!(view.get_selection_count() as usize, chosen.len());
            (row.map(|row| row.title.into()).unwrap_or_default(), chosen)
        }

        fn rows(&self) -> Vec<String> {
            self.ctl.tracks_model.iter().map(|row| format!("{} {}", row.title, row.artist.as_str().replace("Finch • ", ""))).collect()
        }

        fn arrived(&self) -> Vec<String> {
            self.ctl.ui.global::<ui::View>().get_lead().iter().flat_map(|shelf| shelf.cards.iter().map(|card| card.title.into()).collect::<Vec<_>>()).collect()
        }

        fn words(&self) -> String {
            self.ctl.ui.global::<ui::View>().get_empty().into()
        }

        fn picture(&self, name: &str) {
            let Ok(folder) = std::env::var("NEXUS_TEST_SHOTS") else { return };
            let picture = self.ctl.ui.window().take_snapshot().unwrap();
            image::save_buffer(format!("{folder}/{name}.png"), picture.as_bytes(), picture.width(), picture.height(), image::ColorType::Rgba8).unwrap();
        }

        fn scroll(&self) -> f32 {
            self.ctl.ui.global::<ui::View>().get_scroll_y()
        }
    }

    impl Drop for Page {
        fn drop(&mut self) {
            self.ctl.release_test_window();
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// C99: down "Asked for" with the arrow keys, through every kind of update. Nothing scrolls.
    #[test]
    fn the_keyboard_stays_on_its_request_while_the_rows_change() {
        let _loop = crate::controller::test_loop::take();
        let page = Page::new("nexus-c99-place");
        let one = |name: &str| (name.to_string(), vec![name.to_string()]);
        let history = |from: i64| (1..=from).rev().map(asked).collect::<Vec<_>>();
        page.history(history(20));
        page.lidarr(vec![coming(15, Some(3)), coming(20, None)]);
        for _ in 0..12 { page.key(Key::DownArrow); }
        assert_eq!(page.on(), one("Album 9"));
        let scroll = page.scroll();
        page.picture("c99-down");
        assert!(scroll < 0.0, "the keyboard had the page scrolled to its row");

        page.lidarr(vec![coming(15, Some(4)), coming(20, None)]);
        assert_eq!(page.on(), one("Album 9"), "a download moved");
        page.lidarr(vec![coming(15, Some(5)), coming(9, Some(1)), coming(20, None)]);
        assert_eq!(page.on(), one("Album 9"), "its own state changed");
        page.history(history(21));
        assert_eq!(page.on(), one("Album 9"), "a new request went to the top");
        page.ctl.draw_asked_for(pages::asked_for_words(ON, "Can't be reached."));
        page.settle();
        page.draw();
        assert_eq!(page.on(), one("Album 9"), "out of reach for a moment");
        page.history(history(21).into_iter().filter(|row| row.at != 9).collect());
        assert_eq!(page.on(), one("Album 8"), "its row went: the nearest below");
        page.history(history(21).into_iter().filter(|row| row.at > 9).collect());
        assert_eq!(page.on(), one("Album 10"), "nothing below: the nearest above");
        page.history(history(21));
        assert_eq!(page.scroll(), scroll, "nothing scrolled by itself");

        page.key(Key::DownArrow);
        assert_eq!(page.on(), one("Album 9"), "and it goes on from there");
        page.ctl.move_selection(1, true);
        page.history(history(22));
        assert_eq!(page.on(), ("Album 8".to_string(), vec!["Album 9".to_string(), "Album 8".into()]), "Shift's rows");
        // Another visit starts at the top, with nothing chosen.
        page.leave();
        page.open(Some(ON));
        page.draw();
        assert_eq!(page.on(), (String::new(), vec![]));
    }

    /// C99: a later opening draws what was last known at once, and the same rows stay when they
    /// are read again.
    #[test]
    fn a_later_opening_is_drawn_at_once_and_does_not_move() {
        let _loop = crate::controller::test_loop::take();
        let page = Page::new("nexus-c99-again");
        page.history(vec![asked(3), here(2), here(1)]);
        // S19i: Album 2 is in the library, so "Arrived", while Lidarr is still downloading it.
        page.lidarr(vec![coming(2, Some(40)), coming(3, None)]);
        let known = page.rows();
        let arrived = vec!["Album 2".to_string(), "Album 1".into()];
        assert_eq!((known.clone(), page.arrived()), (vec!["Album 3 Being looked for".to_string()], arrived.clone()));

        page.leave();
        assert!(page.rows().is_empty());
        page.open(Some(ON));
        for step in ["opened", "the history read", "Lidarr's answer"] {
            match step {
                "the history read" => page.history(vec![asked(3), here(2), here(1)]),
                "Lidarr's answer" => page.lidarr(vec![coming(2, Some(40)), coming(3, None)]),
                _ => {}
            }
            assert_eq!((page.rows(), page.arrived(), page.words()), (known.clone(), arrived.clone(), String::new()), "{step}");
            // Only an answer of this visit gives a right to take a request off the list.
            let removable = page.ctl.page.borrow().request_ids.iter().any(|id| *id != 0);
            assert_eq!(removable, step == "Lidarr's answer", "{step}");
        }
        // Another account's, or one that cannot be reached: nothing of it.
        for other in [Some(ON + 1), None] {
            page.leave();
            page.open(Some(ON));
            page.leave();
            page.open(other);
            assert_eq!((page.rows(), page.arrived(), page.words().as_str()), (vec![], vec![], "Checking requests…"), "{other:?}");
        }
    }

    /// S19i: the first opening draws "Arrived" with the history, and Lidarr's answer, however
    /// late, moves no card: each is drawn once, in one place. An album downloading again that
    /// is in the library already is no row as well.
    #[test]
    fn s19i_the_first_opening_draws_each_card_once() {
        let _loop = crate::controller::test_loop::take();
        let page = Page::new("nexus-s19i-first");
        let drawn = |page: &Page| (page.arrived(), page.rows());
        page.history(vec![asked(4), here(3), asked(2), here(1)]);
        let first = drawn(&page);
        assert_eq!(first, (vec!["Album 3".to_string(), "Album 1".into()], vec!["Album 4 Asked".to_string(), "Album 2 Asked".into()]));
        page.picture("s19i-first-history");
        // Lidarr: album 3 downloading, album 1 still "missing", album 4 still to be found, 2 in its line.
        page.lidarr(vec![coming(3, Some(40)), coming(1, None), coming(4, None), coming(2, Some(0))]);
        assert_eq!(drawn(&page), (first.0.clone(), vec!["Album 4 Being looked for".to_string(), "Album 2 Downloading, 0%".into()]));
        page.picture("s19i-first-lidarr");
        page.lidarr(vec![coming(3, Some(80)), coming(1, None), coming(4, None), coming(2, Some(30))]);
        assert_eq!(drawn(&page).0, first.0, "a download moved");
    }

    /// Left before Lidarr has answered, and opened again: what is known is drawn at once (there
    /// is no second to wait any longer, S19i), and Lidarr's answer moves nothing of it.
    #[test]
    fn a_first_opening_left_before_lidarr_answered_is_drawn_at_once_again() {
        let _loop = crate::controller::test_loop::take();
        let page = Page::new("nexus-c100-left");
        page.history(vec![asked(3), here(2)]);
        page.leave();
        page.open(Some(ON));
        let known = (vec!["Album 3 Asked".to_string()], vec!["Album 2".to_string()]);
        assert_eq!((page.rows(), page.arrived()), known);
        page.lidarr(vec![coming(2, Some(40))]);
        page.history(vec![asked(3), here(2)]);
        assert_eq!((page.rows(), page.arrived()), known);
    }

    fn release(n: i64) -> nexus_core::nexus::requests::AskedRelease {
        let id = MusicBrainzId::new(&album(n)).unwrap();
        nexus_core::nexus::requests::AskedRelease {
            release: id.clone(), artist_id: id, title: format!("Album {n}"), artist: "Finch".into(), cover: String::new(), asked_ms: n as u64 * 1000,
        }
    }

    /// This PC's copy of the library, with these albums of Finch's.
    fn library(albums: &[i64]) {
        let albums = albums.iter().map(|n| crate::pages::CardData {
            kind: crate::pages::Kind::Album, id: format!("lib-{n}"), title: format!("Album {n}"), subtitle: "Finch".into(), cover: String::new(),
        }).collect();
        crate::search::set_current(Some(crate::search::Index::new(crate::search::Library { albums, ..Default::default() })));
    }

    /// The history read as the app reads it, then what Lidarr says.
    fn read(page: &Page, albums: &[i64], lidarr: Vec<PendingView>) {
        let read: Vec<_> = albums.iter().map(|n| release(*n)).collect();
        let copy = crate::search::numbered().map(|(copy, _)| copy);
        let rows = crate::requests::project_history_in(read.clone(), crate::search::current().as_deref());
        let turn = page.ctl.asked_for.borrow_mut().ask(ON);
        let _ = page.ctl.took_asked_history(ON, turn, read, rows, copy);
        page.draw();
        page.lidarr(lidarr);
    }

    /// S19j: the copy of the library changes with the page open: matched again at once, no
    /// reading. An album that came goes up to "Arrived"; one deleted is a row again.
    #[test]
    fn the_page_follows_the_library_copy_without_reading_again() {
        let _loop = crate::controller::test_loop::take();
        library(&[]);
        let page = Page::new("nexus-s19j-follows");
        read(&page, &[3, 2], vec![coming(2, Some(40))]);
        assert_eq!((page.rows(), page.arrived()), (vec!["Album 3 Asked".to_string(), "Album 2 Downloading, 40%".to_string()], vec![]));
        let asked = page.ctl.asked_for.borrow_mut().ask(ON);
        library(&[2]);
        page.ctl.asked_for_library();
        page.settle();
        assert_eq!((page.rows(), page.arrived()), (vec!["Album 3 Asked".to_string()], vec!["Album 2".to_string()]));
        library(&[]);
        page.ctl.asked_for_library();
        page.settle();
        assert_eq!(page.rows().len(), 2, "deleted: a row again");
        assert_eq!(page.ctl.asked_for.borrow_mut().ask(ON), asked + 1, "nothing was read for it");
        crate::search::set_current(None);
    }

    /// S19j: opened at a start before this PC has its copy of the library: nothing of the
    /// history is drawn as a row that would jump to "Arrived"; it is drawn once the copy comes,
    /// in its place; and drawn as it is if no copy can be made.
    #[test]
    fn opened_before_the_library_copy_it_waits_for_it() {
        let _loop = crate::controller::test_loop::take();
        crate::search::set_current(None);
        let page = Page::new("nexus-s19j-waits");
        page.ctl.library_busy.set(true);
        read(&page, &[3, 2], vec![]);
        assert_eq!((page.rows(), page.arrived()), (vec![], vec![]), "nothing drawn yet");
        page.picture("s19j-waiting");
        library(&[2]);
        page.ctl.library_busy.set(false);
        page.ctl.asked_for_library();
        page.settle();
        assert_eq!((page.rows(), page.arrived()), (vec!["Album 3 Asked".to_string()], vec!["Album 2".to_string()]));
        page.picture("s19j-matched");
        // No copy can be made (the music server out of reach): drawn as it is once that is known.
        crate::search::set_current(None);
        let page = Page::new("nexus-s19j-no-copy");
        page.ctl.library_busy.set(true);
        read(&page, &[4], vec![]);
        assert!(page.rows().is_empty());
        page.ctl.library_busy.set(false);
        page.ctl.asked_for_library();
        page.settle();
        assert_eq!(page.rows(), vec!["Album 4 Asked".to_string()]);
        // Not being made and none (no music server signed in): drawn at once.
        let page = Page::new("nexus-s19j-no-music");
        read(&page, &[5], vec![]);
        assert_eq!(page.rows(), vec!["Album 5 Asked".to_string()]);
    }

    /// Opened again, and then it cannot be read: that is what it says, and nothing puts the
    /// older list over it.
    #[test]
    fn what_could_not_be_read_is_not_covered_by_an_older_list() {
        let _loop = crate::controller::test_loop::take();
        let page = Page::new("nexus-c99-refused");
        page.history(vec![asked(3), here(2)]);
        page.leave();
        page.open(Some(ON));
        let number = page.ctl.asked_for.borrow_mut().ask(ON);
        assert!(page.ctl.asked_for.borrow_mut().failed(ON, number));
        page.ctl.say_in_its_place(ON, "Can't be read.");
        // What is still to arrive, asked for before it: nothing is drawn with it.
        assert!(!page.ctl.asked_for.borrow_mut().pending(ON, Ok(vec![coming(2, Some(40))]), true).draw);
        page.draw();
        page.settle();
        assert_eq!((page.rows(), page.words().as_str()), (vec![], "Can't be read."));
        // Read again later, with Lidarr's answer after it.
        page.history(vec![asked(3), here(2)]);
        page.lidarr(vec![coming(2, Some(40))]);
        // S19i: album 2 is in the library: "Arrived", whatever Lidarr says, and no row.
        assert_eq!((page.rows().len(), page.arrived().len()), (1, 1));
    }

    /// Out of reach with the page open, and back again: nothing is drawn from before it, and
    /// the new list is drawn from what is read after it alone.
    #[test]
    fn after_an_outage_nothing_from_before_it_is_drawn() {
        let _loop = crate::controller::test_loop::take();
        let page = Page::new("nexus-c100-outage");
        page.history(vec![asked(3), here(2), here(1)]);
        page.lidarr(vec![coming(3, Some(40))]);
        assert_eq!((page.rows(), page.arrived().len()), (vec!["Album 3 Downloading, 40%".to_string()], 2));
        page.ctl.asked_for.borrow_mut().forget();
        page.ctl.say_in_its_place(ON, "Can't be reached.");
        // Left and opened again before anything is read.
        page.leave();
        page.open(Some(ON));
        assert_eq!((page.rows(), page.arrived()), (vec![], vec![]), "from before the outage");
        // Or open all along.
        page.ctl.say_in_its_place(ON, "Can't be reached.");
        page.history(vec![asked(3), here(2), here(1)]);
        // Lidarr's 40% from before the outage isn't known any more.
        assert_eq!((page.rows(), page.arrived().len()), (vec!["Album 3 Asked".to_string()], 2));
    }
}
