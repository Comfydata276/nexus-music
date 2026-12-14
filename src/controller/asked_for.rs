//! The Requests page's own reads (C98). What is read when, and what is shown of it, is decided
//! in `nexus_core::requests::AskedFor`; here are the threads that read and the page that is drawn.

use std::rc::Rc;
use std::time::Instant;

use nexus_core::nexus::requests::{Refusal, RequestError};
use nexus_core::requests::{Chosen, FIRST_WAIT};

use slint::ComponentHandle;

use super::{Controller, Route, post};
use crate::pages;
use crate::requests::Connection;

impl Controller {
    /// The page is opened, with what is known at once; what it says is read from now on.
    pub(super) fn open_asked_for(self: &Rc<Self>, connection: Option<u64>, scroll: f32) {
        let at_once = self.asked_for.borrow_mut().open(connection);
        self.asked_place.take();
        self.begin_wait();
        let known = connection.filter(|_| at_once).and_then(|number| pages::asked_for_page(number, &self.asked_for.borrow()));
        self.apply_page(known.unwrap_or_else(pages::opening_requests), scroll);
    }

    /// The lists are drawn after [`FIRST_WAIT`] at the latest.
    fn begin_wait(&self) {
        self.asked_wait.start(slint::TimerMode::SingleShot, FIRST_WAIT, || {
            super::with(|ctl| {
                // (Left meanwhile: the next opening has a second of its own.)
                if ctl.current_route() == Some(Route::Requests) && ctl.asked_for.borrow_mut().waited() {
                    ctl.draw_known();
                }
            });
        });
    }

    /// Why there is no list to read (and nothing that was known is, `AskedFor::forget`).
    fn say_in_its_place(self: &Rc<Self>, connection: u64, words: &str) {
        self.asked_wait.stop();
        self.draw_asked_for(pages::asked_for_words(connection, words));
    }

    /// Draws the page from what is known, if it is ready to be drawn.
    fn draw_known(self: &Rc<Self>) {
        let known = self.asked_for.borrow();
        let page = pages::asked_for_page(known.connection(), &known);
        let waits = known.waits();
        drop(known);
        // Read again after it could not be, or under another connection: a wait of its own.
        if waits && !self.asked_wait.running() && self.current_route() == Some(Route::Requests) {
            self.begin_wait();
        }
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
            let history = client.asked_history().map(crate::requests::project_history);
            post(move |ctl| {
                if !connection.still_selected() {
                    return;
                }
                let then = match history {
                    Ok(rows) => ctl.asked_for.borrow_mut().history(number, turn, rows),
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
        page.lidarr(vec![coming(2, Some(40))]);
        let known = page.rows();
        assert_eq!((known.clone(), page.arrived()), (vec!["Album 3 Asked".to_string(), "Album 2 Downloading, 40%".into()], vec!["Album 1".to_string()]));

        page.leave();
        assert!(page.rows().is_empty());
        page.open(Some(ON));
        for step in ["opened", "the history read", "Lidarr's answer"] {
            match step {
                "the history read" => page.history(vec![asked(3), here(2), here(1)]),
                "Lidarr's answer" => page.lidarr(vec![coming(2, Some(40))]),
                _ => {}
            }
            assert_eq!((page.rows(), page.arrived(), page.words()), (known.clone(), vec!["Album 1".to_string()], String::new()), "{step}");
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

    /// C99: the first opening draws "Arrived" when Lidarr has answered, or after a second.
    #[test]
    fn the_first_opening_waits_a_second_at_most_with_arrived() {
        let _loop = crate::controller::test_loop::take();
        let page = Page::new("nexus-c99-first");
        page.history(vec![asked(3), here(2), here(1)]);
        assert_eq!((page.rows(), page.arrived(), page.words().as_str()), (vec![], vec![], "Checking requests…"));
        page.lidarr(vec![coming(2, Some(40))]);
        assert_eq!((page.rows().len(), page.arrived().len(), page.words().as_str()), (2, 1, ""));

        page.leave();
        let began = Instant::now();
        page.open(Some(ON + 1));
        let number = page.ctl.asked_for.borrow_mut().ask(ON + 1);
        let _ = page.ctl.asked_for.borrow_mut().history(ON + 1, number, vec![asked(3), here(2), here(1)]);
        while page.rows().is_empty() && began.elapsed().as_secs() < 5 {
            page.settle();
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let took = began.elapsed().as_millis();
        assert!(took >= 900, "drawn after {took} ms, with no answer of Lidarr's");
        assert_eq!((page.rows().len(), page.arrived().len(), page.words().as_str()), (1, 2, ""));
    }

    /// Left within the first second, before Lidarr has answered, and opened again after it: as
    /// the first opening. The second that began then does not go on without the page.
    #[test]
    fn a_first_opening_left_within_its_second_is_not_over() {
        let _loop = crate::controller::test_loop::take();
        let page = Page::new("nexus-c100-left");
        page.history(vec![asked(3), here(2)]);
        page.leave();
        let began = Instant::now();
        while began.elapsed().as_millis() < 1300 {
            page.settle();
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        page.open(Some(ON));
        assert_eq!((page.rows(), page.arrived(), page.words().as_str()), (vec![], vec![], "Checking requests…"));
        page.lidarr(vec![coming(2, Some(40))]);
        page.history(vec![asked(3), here(2)]);
        assert_eq!((page.rows().len(), page.arrived().len()), (2, 0));
    }

    /// Left within the first second and opened again, and then it cannot be read: that is what
    /// it says, and the second does not put the older list over it.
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
        let began = Instant::now();
        while began.elapsed().as_millis() < 1300 {
            page.settle();
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert_eq!((page.rows(), page.words().as_str()), (vec![], "Can't be read."));
        // Read again later, with Lidarr's answer after it.
        page.history(vec![asked(3), here(2)]);
        page.lidarr(vec![coming(2, Some(40))]);
        assert_eq!((page.rows().len(), page.arrived().len()), (2, 0));
    }

    /// Out of reach with the page open, and back again: nothing is drawn from before it, and
    /// the new list waits for Lidarr as at a first opening, a second at most.
    #[test]
    fn after_an_outage_the_list_waits_for_lidarr_as_at_a_first_opening() {
        let _loop = crate::controller::test_loop::take();
        let page = Page::new("nexus-c100-outage");
        page.history(vec![asked(3), here(2), here(1)]);
        page.lidarr(vec![coming(2, Some(40))]);
        assert_eq!((page.rows().len(), page.arrived().len()), (2, 1));
        page.ctl.asked_for.borrow_mut().forget();
        page.ctl.say_in_its_place(ON, "Can't be reached.");
        // Left and opened again before anything is read.
        page.leave();
        page.open(Some(ON));
        assert_eq!((page.rows(), page.arrived()), (vec![], vec![]), "from before the outage");
        // Or open all along.
        page.ctl.say_in_its_place(ON, "Can't be reached.");
        page.history(vec![asked(3), here(2), here(1)]);
        assert_eq!((page.rows(), page.arrived()), (vec![], vec![]), "with nothing known of Lidarr");
        let began = Instant::now();
        while page.rows().is_empty() && began.elapsed().as_secs() < 5 {
            page.settle();
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(began.elapsed().as_millis() >= 800);
        assert_eq!((page.rows().len(), page.arrived().len()), (1, 2), "and no longer than its second");
    }
}
