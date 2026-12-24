//! The Requests page as it is drawn and used, and a request from its press to its arrival.

use nexus_core::nexus::asks::{Answer, Call, FoundSong, State};
use slint::Model;
use slint::platform::{Key, WindowEvent};

use super::*;
use crate::asks::scene::{self, ON, song};
use crate::config;
use crate::controller::{HistoryEntry, test_loop};

fn asked(n: u64, state: State) -> Row {
    scene::row(n, What::Song(song(n, &format!("Song {n}"))), state)
}

struct Page {
    ctl: Rc<Controller>,
    dir: PathBuf,
}

impl Page {
    /// A small window with the page open, nothing read yet.
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(config::temp_for(std::path::Path::new(name)));
        let ctl = Controller::test_window(config::Paths::in_dir(&dir));
        let view = ctl.ui.global::<ui::View>();
        view.set_tracks(ctl.tracks_model.clone().into());
        view.on_move_selection(|delta, extend| { crate::controller::with(|ctl| ctl.move_selection(delta, extend)); });
        ctl.ui.window().set_size(slint::LogicalSize::new(820.0, 560.0));
        ctl.ui.show().unwrap();
        ctl.ui.global::<ui::App>().set_signed_in(true);
        let page = Self { ctl, dir };
        page.open(ON);
        page
    }

    fn open(&self, connection: u64) {
        self.ctl.nav.borrow_mut().history = vec![HistoryEntry { route: Route::Requests, scroll: 0.0 }];
        self.ctl.nav.borrow_mut().index = 0;
        let app = self.ctl.ui.global::<ui::App>();
        app.set_route("requests".into());
        app.set_page(Route::Requests.page());
        self.ctl.asking.known.borrow_mut().select(connection);
        self.ctl.open_requests(0.0);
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

    /// The list is read, and says this.
    fn read(&self, rows: Vec<Row>) {
        {
            let mut known = self.ctl.asking.known.borrow_mut();
            let look = known.look(clock()).expect("no look is out");
            assert_eq!(known.took(look, rows, false, clock()), None);
        }
        self.ctl.asked_changed();
        self.settle();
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
        let row = usize::try_from(view.get_cursor_row()).ok().and_then(|row| self.ctl.tracks_model.row_data(row));
        let chosen: Vec<String> = self.ctl.tracks_model.iter().filter(|row| row.selected).map(|row| row.title.into()).collect();
        assert_eq!(view.get_selection_count() as usize, chosen.len());
        (row.map(|row| row.title.into()).unwrap_or_default(), chosen)
    }

    /// The headings, each with its rows.
    fn parts(&self) -> Vec<String> {
        let mut parts: Vec<String> = Vec::new();
        for row in self.ctl.tracks_model.iter() {
            if !row.section.is_empty() { parts.push(format!("{}:", row.section)); }
            let last = parts.last_mut().expect("the first row has a heading");
            last.push_str(&format!(" {}", row.title));
        }
        parts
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

    fn note(&self) -> (String, String) {
        let toast = self.ctl.ui.global::<ui::Toast>();
        if toast.get_visible() { (toast.get_text().into(), toast.get_action().into()) } else { Default::default() }
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        self.ctl.release_test_window();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn one(name: &str) -> (String, Vec<String>) {
    (name.to_owned(), vec![name.to_owned()])
}

/// C99's rule, kept: down the page with the arrow keys, through every kind of update. Nothing
/// scrolls by itself, and the keyboard stays on its request.
#[test]
fn the_keyboard_stays_on_its_request_while_the_rows_change() {
    let _loop = test_loop::take();
    let page = Page::new("nexus-asks-place");
    let rows = |from: u64| (1..=from).rev().map(|n| asked(n, State::Waiting)).collect::<Vec<_>>();
    page.read(rows(20));
    for _ in 0..12 { page.key(Key::DownArrow); }
    assert_eq!(page.on(), one("Song 9"));
    let scroll = page.scroll();
    page.picture("asks-down");
    assert!(scroll < 0.0, "the keyboard had the page scrolled to its row");

    let mut now = rows(20);
    now[11].state = State::Coming;
    page.read(now);
    assert_eq!(page.on(), one("Song 9"), "its own state changed");
    page.read(rows(21));
    assert_eq!(page.on(), one("Song 9"), "a new request went to the top");
    let without = |gone: &dyn Fn(u64) -> bool| rows(21).into_iter().filter(|row| !gone(row.row.0.get())).collect::<Vec<_>>();
    page.read(without(&|n| n == 9));
    assert_eq!(page.on(), one("Song 8"), "its row went: the nearest below");
    page.read(without(&|n| n <= 9));
    assert_eq!(page.on(), one("Song 10"), "nothing below: the nearest above");
    page.read(rows(21));
    assert_eq!(page.scroll(), scroll, "nothing scrolled by itself");

    page.key(Key::DownArrow);
    assert_eq!(page.on(), one("Song 9"), "and it goes on from there");
    page.ctl.move_selection(1, true);
    page.read(rows(22));
    assert_eq!(page.on(), ("Song 8".to_owned(), vec!["Song 9".to_owned(), "Song 8".into()]), "Shift's rows");
    // Another visit starts at the top, with nothing chosen.
    page.leave();
    page.open(ON);
    assert_eq!(page.on(), (String::new(), vec![]));
}

/// A later opening draws what was last known at once; another account's, nothing of it.
#[test]
fn a_later_opening_is_drawn_at_once_and_another_account_sees_nothing_of_it() {
    let _loop = test_loop::take();
    let page = Page::new("nexus-asks-again");
    assert_eq!((page.parts(), page.words().as_str()), (vec![], "Checking requests…"));
    let rows = vec![asked(4, State::Failed), asked(3, State::Coming), asked(2, State::Here), asked(1, State::Asked)];
    page.read(rows.clone());
    page.picture("asks-parts");
    let known = ["Arrived: Song 2", "On their way (2): Song 3 Song 1", "Couldn't get (1): Song 4"];
    assert_eq!(page.parts(), known);
    assert_eq!(page.ctl.ui.global::<ui::App>().get_requests_entry(), "Requests (2)");
    page.leave();
    assert!(page.parts().is_empty());
    page.open(ON);
    assert_eq!((page.parts(), page.words()), (known.map(str::to_owned).to_vec(), String::new()), "opened again");
    page.read(rows);
    assert_eq!(page.parts(), known, "and read again");
    page.leave();
    page.open(ON + 1);
    assert_eq!((page.parts(), page.words().as_str()), (vec![], "Checking requests…"));
    page.read(vec![]);
    assert_eq!((page.parts(), page.words().as_str()), (vec![], "You haven't asked for any music yet. Search for something that isn't in your library."));
}

#[test]
fn each_row_has_the_buttons_of_its_state_and_what_it_says_is_drawn() {
    let _loop = test_loop::take();
    let page = Page::new("nexus-asks-buttons");
    scene::library_songs(&[song(2, "Song 2")]);
    let mut rows: Vec<Row> = (5..=9).rev().map(|n| asked(n, State::Here)).collect();
    rows.extend([asked(4, State::Failed), asked(3, State::Coming), asked(2, State::Here)]);
    page.read(rows);
    let buttons = || page.ctl.tracks_model.iter().map(|row| (row.title.to_string(), row.may_play, row.may_try_now, row.may_take_off)).collect::<Vec<_>>();
    let is = |title: &str, play, again, off| (title.to_owned(), play, again, off);
    // Not all that arrived is listed at first.
    assert!(page.ctl.ui.global::<ui::View>().get_more_arrived());
    assert_eq!(buttons()[4..], [is("Song 3", false, false, true), is("Song 4", false, true, true)]);
    page.ctl.show_arrived();
    page.settle();
    assert!(!page.ctl.ui.global::<ui::View>().get_more_arrived());
    // No Play before this PC's copy has it.
    assert_eq!(buttons()[4..6], [is("Song 5", false, false, false), is("Song 2", true, false, false)]);
    let row = page.ctl.tracks_model.row_data(6).unwrap();
    assert_eq!((row.artist.as_str(), row.standing.as_str(), row.added.as_str()), ("Brindle Hollow", "Downloading", ""));
    crate::search::set_current(None);
}

/// From the plus in a search to the note that it is here: asked for once, taken back and put
/// back, and told once when it has come.
#[test]
fn a_song_is_asked_for_at_once_and_its_arrival_is_told_once() {
    use std::sync::{Arc, Mutex};

    let events = test_loop::take();
    let page = Page::new("nexus-asks-press");
    // The server's one row, and what it was asked.
    let row = Arc::new(Mutex::new(asked(1, State::Asked)));
    let calls = Arc::new(Mutex::new(Vec::new()));
    let _scene = scene::server({
        let (row, calls) = (row.clone(), calls.clone());
        move |call| {
            let mut row = row.lock().unwrap();
            let name = match &call {
                Call::Ask { .. } => "ask",
                Call::Mine { .. } => "mine",
                Call::TakeBack { .. } => "take back",
                Call::Again { .. } => "again",
                other => panic!("{other:?}"),
            };
            calls.lock().unwrap().push(name);
            match call {
                Call::Mine { .. } => return Answer::Mine { rows: vec![row.clone()], more: false },
                Call::TakeBack { .. } => row.state = State::TakenBack,
                Call::Again { .. } => row.state = State::Asked,
                _ => {}
            }
            Answer::Row { row: row.clone() }
        }
    });
    let ctl = &page.ctl;
    ctl.asking_changed();
    page.leave();
    let run = |until: &dyn Fn() -> bool| {
        let end = Instant::now() + Duration::from_secs(10);
        while !until() {
            events.jobs.recv_timeout(end.saturating_duration_since(Instant::now())).expect("nothing came of it")();
        }
    };
    let asked_so_far = || std::mem::take(&mut *calls.lock().unwrap());

    let found = asks::Found { looked: true, songs: vec![FoundSong { song: song(1, "Song 1"), have: false, year: None, picture: None }], ..Default::default() };
    ctl.nav.borrow_mut().history[0].route = Route::Search("Song".into());
    ctl.apply_page(beyond::searched(&PageData::default(), ON, Ok(found), None), 0.0);
    let mark = || ctl.ui.global::<ui::View>().get_offers().row_data(0).unwrap().mark;
    let press = || { let offer = ctl.page.borrow().offers[0].clone(); ctl.press_offer(offer); };
    assert_eq!(mark(), ui::Offered::Free);
    press();
    assert_eq!(mark(), ui::Offered::Asking);
    press();
    run(&|| mark() == ui::Offered::Requested);
    assert_eq!((page.note(), asked_so_far()), (("Asked for “Song 1”.".into(), "Take back".into()), vec!["ask"]), "one press, one request");
    assert!(ctl.note_pressed());
    run(&|| mark() == ui::Offered::Free);
    assert_eq!((page.note(), asked_so_far()), (("Took “Song 1” off the list.".into(), "Undo".into()), vec!["take back"]));
    assert!(ctl.note_pressed());
    run(&|| mark() == ui::Offered::Requested);
    assert_eq!(asked_so_far(), ["again"]);
    assert!(!ctl.note_pressed(), "a note with no button of ours");

    // It comes. Nothing is told, and nothing kept as told, until this PC's copy is looked at.
    row.lock().unwrap().state = State::Here;
    ctl.look_at_requests();
    run(&|| ctl.asking.known.borrow().on_their_way() == 0 && ctl.asking.known.borrow().look_in(clock(), false, false).is_some());
    assert!(!page.note().0.contains("in your library"));
    scene::library_songs(&[song(1, "Song 1")]);
    ctl.library_looked();
    assert_eq!(page.note(), ("“Song 1” is in your library.".into(), "Play".into()));
    ctl.ui.global::<ui::Toast>().set_visible(false);
    asked_so_far();
    ctl.look_at_requests();
    run(&|| *calls.lock().unwrap() == ["mine"] && ctl.asking.known.borrow_mut().look(clock()).is_some());
    ctl.library_looked();
    assert_eq!(page.note(), Default::default(), "told once");
    events.finish();
}

/// An imported list: which playlist waits for which song is on the disk before any is asked
/// for, and is forgotten only where the server turned all of them down.
#[test]
fn the_playlists_that_wait_are_written_down_before_their_songs_are_asked_for() {
    let events = test_loop::take();
    let page = Page::new("nexus-asks-many");
    let ctl = &page.ctl;
    let folder = ctl.requests_folder();
    let written = move || {
        let files = std::fs::read_dir(&folder).into_iter().flatten().flatten().map(|entry| entry.path());
        files.filter(|file| file.file_name().is_some_and(|name| name.to_string_lossy().starts_with("asks-"))).filter_map(|file| std::fs::read_to_string(file).ok()).collect::<String>()
    };
    let (sent, seen) = std::sync::mpsc::channel();
    let at_the_time = written.clone();
    let _scene = scene::server(move |call| match call {
        Call::AskMany { what, .. } => {
            sent.send((what.len(), at_the_time())).unwrap();
            if what.len() == 2 { Answer::Taken { count: 2 } } else { Answer::Refused { reason: asks::Refusal::TooManyOpen } }
        }
        Call::Mine { .. } => Answer::Mine { rows: Vec::new(), more: false },
        other => panic!("{other:?}"),
    });
    ctl.asking_changed();
    page.leave();
    let fill = |n: u64| Fill { what: What::Song(song(n, &format!("Song {n}"))), playlist: "p1".into(), name: "Winter".into(), added: 0, asked: chrono::Utc::now().timestamp() };
    let ask = |fills: Vec<Fill>, note: &str| {
        ctl.request_all(ON, asks::wants(&fills), fills);
        let end = Instant::now() + Duration::from_secs(10);
        while page.note().0 != note || !ctl.asking.known.borrow().ready() || ctl.asking.known.borrow_mut().look(clock()).is_none() {
            events.jobs.recv_timeout(end.saturating_duration_since(Instant::now())).unwrap_or_else(|_| panic!("{:?}", page.note()))();
        }
        // (That look was only to see that none was out.)
        ctl.asking.known.borrow_mut().select(0);
        ctl.asking.known.borrow_mut().select(ON);
        ctl.saver.flush();
    };
    ask(vec![fill(1), fill(2)], "Asked for 2 songs.");
    let (count, file) = seen.recv().unwrap();
    assert!(count == 2 && file.contains("Song 1") && file.contains("Song 2"), "{file}");
    ask(vec![fill(3)], asks::Refusal::TooManyOpen.sentence());
    let (count, file) = seen.recv().unwrap();
    assert!(count == 1 && file.contains("Song 3"), "{file}");
    let file = written();
    assert!(file.contains("Song 1") && file.contains("Song 2") && !file.contains("Song 3"), "{file}");
    events.finish();
}

/// What a song or an album that is not in the library offers on a right-click, by how it
/// stands; and its album's page has the song it was opened for marked, until it is left.
#[test]
fn a_menu_offers_what_can_be_asked_for_and_the_album_opened_shows_the_song() {
    let _loop = test_loop::take();
    let page = Page::new("nexus-asks-menu");
    let ctl = &page.ctl;
    page.read(vec![asked(2, State::Failed), asked(1, State::Coming)]);
    page.leave();
    let song = |n: u64| FoundSong { song: song(n, &format!("Song {n}")), have: false, year: None, picture: None };
    let go = |route: Route, data: PageData| {
        ctl.nav.borrow_mut().history[0].route = route;
        ctl.apply_page(data, 0.0);
    };
    let menu = || ctl.ui.global::<ui::Menu>().get_entries().iter().map(|entry| entry.label.to_string()).collect::<Vec<_>>();
    let of = |row: usize| {
        let offer = ctl.page.borrow().offers[row].clone();
        ctl.open_offer_menu(offer, 0.0, 0.0);
        menu()
    };
    let found = asks::Found { looked: true, songs: vec![song(1), song(2), song(3)], albums: vec![scene::album(9, "Rain")], ..Default::default() };
    go(Route::Search("Song".into()), beyond::searched(&PageData::default(), ON, Ok(found), None));
    let rest = ["Request the whole album", "Open album", "Go to artist"];
    for (row, first) in ["Go to Requests", "Try again", "Request song"].into_iter().enumerate() {
        assert_eq!(of(row), [&[first], &rest[..]].concat());
    }
    ctl.open_outside_card_menu(scene::mbid(9).as_str(), 0.0, 0.0);
    assert_eq!(menu(), ["Request album", "Open album", "Go to artist"]);

    let there = Route::OutsideAlbum(scene::mbid(100).as_str().into());
    let shown = || {
        let album = scene::album(100, "Cartography of Rain");
        go(there.clone(), beyond::album(ON, album, &[song(1), song(2), song(3)], None));
        ctl.ui.global::<ui::View>().get_offers().iter().map(|offer| offer.marked).collect::<Vec<_>>()
    };
    ctl.seek(&there, &What::Song(song(2).song));
    assert_eq!(shown(), [false, true, false]);
    assert_eq!(of(2), ["Request song", "Request the whole album", "Go to artist"], "the page is open already");
    ctl.asked_changed();
    assert_eq!(shown(), [false, true, false], "also when the marks change");
    page.leave();
    assert_eq!(shown(), [false; 3]);

    // One far down a long album is scrolled to, once.
    let long = |to: u64| {
        ctl.seek(&there, &What::Song(song(to).song));
        go(there.clone(), beyond::album(ON, scene::album(100, "Cartography of Rain"), &(1..=20).map(song).collect::<Vec<_>>(), None));
        page.settle();
        std::thread::sleep(Duration::from_millis(80));
        page.settle();
        page.scroll()
    };
    assert_eq!(long(1), 0.0, "in view already");
    let down = long(18);
    page.picture("asks-album-song");
    assert!(down < -300.0, "{down}");
    ctl.ui.global::<ui::View>().set_scroll_y(0.0);
    ctl.asked_changed();
    std::thread::sleep(Duration::from_millis(80));
    page.settle();
    assert_eq!(page.scroll(), 0.0, "the place is the person's after that");

    // The library's own album: the song has the keyboard's place.
    scene::library_songs(&[song(1).song, song(2).song]);
    let own = PageData { songs: crate::search::current().unwrap().library.songs.clone(), ..Default::default() };
    ctl.seek(&Route::Album("own".into()), &What::Song(song(2).song));
    go(Route::Album("own".into()), PageData::default());
    assert_eq!(page.on(), (String::new(), vec![]), "nothing is there yet");
    ctl.apply_page(own.clone(), 0.0);
    assert_eq!(page.on(), one("Song 2"));
    ctl.set_selection([].into());
    ctl.apply_page(own, 0.0);
    assert_eq!(page.on().1, Vec::<String>::new(), "once");
    crate::search::set_current(None);
}
