//! The Requests page's own reads (C98). What is read when, and what is shown of it, is decided
//! in `nexus_core::requests::AskedFor`; here are the threads that read and the page that is drawn.

use std::rc::Rc;
use std::time::Instant;

use nexus_core::nexus::requests::{Refusal, RequestError};
use nexus_core::requests::FIRST_WAIT;

use slint::ComponentHandle;

use super::{Controller, Route, post};
use crate::pages;
use crate::requests::Connection;

impl Controller {
    /// The page is opened, with what is known at once; what it says is read from now on.
    pub(super) fn open_asked_for(self: &Rc<Self>, connection: Option<u64>, scroll: f32) {
        let at_once = self.asked_for.borrow_mut().open(connection);
        self.asked_wait.start(slint::TimerMode::SingleShot, FIRST_WAIT, || {
            super::with(|ctl| {
                if ctl.asked_for.borrow_mut().waited() {
                    ctl.draw_known();
                }
            });
        });
        let known = connection.filter(|_| at_once).and_then(|number| pages::asked_for_page(number, &self.asked_for.borrow()));
        self.apply_page(known.unwrap_or_else(pages::opening_requests), scroll);
    }

    /// Why there is no list to read. The first opening's wait ends with it: no older list is
    /// drawn over it.
    fn say_in_its_place(self: &Rc<Self>, connection: u64, words: &str) {
        self.asked_wait.stop();
        self.asked_for.borrow_mut().waited();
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
            let history = client.asked_history().map(crate::requests::project_history);
            post(move |ctl| {
                if !connection.still_selected() {
                    return;
                }
                let then = match history {
                    Ok(rows) => ctl.asked_for.borrow_mut().history(number, turn, rows),
                    Err(_) if !ctl.asked_for.borrow().failed(number, turn) => return,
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
            if self.ui.global::<crate::ui::View>().get_loading() {
                self.apply_page(page, 0.0);
            } else {
                self.apply_if_changed(page);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use nexus_core::asked::Asked;
    use nexus_core::nexus::requests::{LidarrNumber, MusicBrainzId, PendingView};
    use slint::Model;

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

        fn rows(&self) -> Vec<String> {
            self.ctl.tracks_model.iter().map(|row| format!("{} {}", row.title, row.artist.as_str().replace("Finch • ", ""))).collect()
        }

        fn arrived(&self) -> Vec<String> {
            self.ctl.ui.global::<ui::View>().get_lead().iter().flat_map(|shelf| shelf.cards.iter().map(|card| card.title.into()).collect::<Vec<_>>()).collect()
        }

        fn words(&self) -> String {
            self.ctl.ui.global::<ui::View>().get_empty().into()
        }

    }

    impl Drop for Page {
        fn drop(&mut self) {
            self.ctl.release_test_window();
            let _ = std::fs::remove_dir_all(&self.dir);
        }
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

    /// Left within the first second and opened again, and then it cannot be read: that is what
    /// it says, and the second does not put the older list over it.
    #[test]
    fn what_could_not_be_read_is_not_covered_by_an_older_list() {
        let _loop = crate::controller::test_loop::take();
        let page = Page::new("nexus-c99-refused");
        page.history(vec![asked(3), here(2)]);
        page.leave();
        page.open(Some(ON));
        page.ctl.say_in_its_place(ON, "Can't be read.");
        let began = Instant::now();
        while began.elapsed().as_millis() < 1300 {
            page.settle();
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert_eq!((page.rows(), page.words().as_str()), (vec![], "Can't be read."));
        // Read again later: drawn at once, without another wait.
        page.history(vec![asked(3), here(2)]);
        assert_eq!((page.rows().len(), page.arrived().len()), (1, 1));
    }
}
