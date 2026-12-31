//! The Requests page as it is drawn and used, and a request from its press to its arrival.

use nexus_core::nexus::asks::{Answer, Beside, Call, FoundSong, State};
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

    /// In the smallest window, and in a laptop's.
    fn picture(&self, name: &str) {
        let Ok(folder) = std::env::var("NEXUS_TEST_SHOTS") else { return };
        let window = self.ctl.ui.window();
        let small = slint::LogicalSize::new(820.0, 560.0);
        for (size, name) in [(slint::LogicalSize::new(1143.0, 746.0), format!("{name}-1143")), (small, name.to_owned())] {
            window.set_size(size);
            self.settle();
            let picture = window.take_snapshot().unwrap();
            image::save_buffer(format!("{folder}/{name}.png"), picture.as_bytes(), picture.width(), picture.height(), image::ColorType::Rgba8).unwrap();
        }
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
    assert_eq!((page.parts(), page.words().as_str()), (vec![], "No requests to show. Search for something that isn't in your library."));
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

/// Offline mode goes on, or the server goes away, while a press is out: whoever made it hears
/// what became of it, once, and what is known now is not touched. Signed out, nobody waits.
#[test]
fn a_press_the_connection_ended_under_is_answered_all_the_same() {
    const OFFLINE: &str = "Turn off Offline mode to use Requests.";
    let events = test_loop::take();
    let page = Page::new("nexus-asks-ended");
    let ctl = &page.ctl;
    page.leave();
    let songs = |of: std::ops::Range<u64>| of.map(|n| What::Song(song(n, &format!("Song {n}")))).collect::<Vec<_>>();
    #[derive(Clone, Copy, PartialEq, Debug)]
    enum Press { One, TakeBack, Many }
    for (press, offline, signed_in, wanted) in [
        (Press::One, true, true, OFFLINE),
        (Press::One, false, true, "Couldn't ask for “Song 1”. Try again."),
        (Press::One, false, false, ""),
        (Press::TakeBack, true, true, OFFLINE),
        (Press::TakeBack, false, true, Trouble::NoAnswer.sentence()),
        (Press::TakeBack, false, false, ""),
        (Press::Many, true, true, OFFLINE),
        (Press::Many, false, true, "Couldn't ask for 4 songs. Try again."),
        (Press::Many, false, false, ""),
    ] {
        let case = format!("{press:?}, offline {offline}, signed in {signed_in}");
        // The call is held until the connection has ended.
        let (came, held) = std::sync::mpsc::channel();
        let (go, gone) = std::sync::mpsc::channel::<()>();
        let gone = std::sync::Mutex::new(gone);
        let _scene = scene::server(move |call| {
            let answer = match call {
                Call::Ask { .. } => Answer::Row { row: asked(1, State::Asked) },
                Call::TakeBack { .. } => Answer::Row { row: asked(1, State::TakenBack) },
                Call::AskMany { what, .. } => Answer::Taken { count: what.len() as u32 },
                Call::Mine { .. } => return Answer::Mine { rows: Vec::new(), more: false },
                other => panic!("{other:?}"),
            };
            came.send(()).unwrap();
            gone.lock().unwrap().recv().unwrap();
            answer
        });
        ctl.asking.known.borrow_mut().select(0);
        ctl.asking_changed();
        ctl.ui.global::<ui::Toast>().set_visible(false);
        match press {
            Press::One => ctl.ask_for(songs(1..2).remove(0)),
            Press::TakeBack => {
                page.read(vec![asked(1, State::Asked)]);
                ctl.take_back(RowId(1.try_into().unwrap()));
            }
            Press::Many => ctl.request_all(ON, songs(1..5), Vec::new()),
        }
        held.recv_timeout(Duration::from_secs(10)).expect("the call was not sent");
        // (What "Asking for 4 songs…" said is taken off, to see what is said after it.)
        ctl.ui.global::<ui::Toast>().set_visible(false);
        ctl.settings.borrow_mut().offline = offline;
        scene::end(signed_in);
        ctl.asking_changed();
        assert_eq!(ctl.asking.known.borrow().connection(), 0);
        go.send(()).unwrap();
        let end = Instant::now() + Duration::from_secs(if wanted.is_empty() { 1 } else { 10 });
        while page.note().0.is_empty() {
            let Ok(job) = events.jobs.recv_timeout(end.saturating_duration_since(Instant::now())) else { break };
            job();
        }
        assert_eq!(page.note(), (wanted.to_owned(), String::new()), "{case}");
        assert_eq!((ctl.asking.known.borrow().connection(), ctl.asking.known.borrow().rows().count()), (0, 0), "{case}: nothing is known without a connection");
        ctl.settings.borrow_mut().offline = false;
    }
    events.finish();
}

/// The connection ends after a list's question was answered and before the first of it is sent
/// (which playlists wait is written down first): nothing is sent, and the press is answered.
#[test]
fn a_list_whose_connection_ended_before_it_was_sent_is_answered() {
    let events = test_loop::take();
    let page = Page::new("nexus-asks-unsent");
    let ctl = &page.ctl;
    let _scene = scene::server(|call| match call {
        Call::Mine { .. } => Answer::Mine { rows: Vec::new(), more: false },
        other => panic!("{other:?}"),
    });
    ctl.asking_changed();
    page.leave();
    let fills: Vec<Fill> = (1..3).map(|n| Fill { what: What::Song(song(n, &format!("Song {n}"))), playlist: "p1".into(), name: "Winter".into(), added: 0, asked: 0 }).collect();
    ctl.request_all(ON, asks::wants(&fills), fills);
    ctl.ui.global::<ui::Toast>().set_visible(false);
    scene::end(true);
    ctl.asking_changed();
    let end = Instant::now() + Duration::from_secs(10);
    while page.note().0.is_empty() {
        events.jobs.recv_timeout(end.saturating_duration_since(Instant::now())).expect("the press was not answered")();
    }
    assert_eq!(page.note().0, "Couldn't ask for 2 songs. Try again.");
    events.finish();
}

/// How far one press for several things had got when its connection ended.
#[test]
fn what_was_asked_for_before_the_connection_ended_is_counted() {
    let sent = Sent { songs: false, total: 9, asked: 0, taken: 0 };
    let said = |went: Went, offline: bool| went.note(offline).map(|note| note.words).unwrap_or_default();
    assert_eq!(said(sent.ended(None), true), "Turn off Offline mode to use Requests.");
    // All were sent, and the answer came: they are asked for, whatever ended since.
    assert_eq!(said(sent.ended(Some((Ok(9), 9))), true), "Asked for 9 albums.");
    let most = sent.answered(5, 5);
    for ended in [None, Some((Err(Trouble::Stopped), 4)), Some((Err(Trouble::NoAnswer), 4))] {
        assert_eq!(said(most.ended(ended), true), "5 were asked for. Couldn't ask for the rest. Try again.");
    }
    assert_eq!(said(sent.ended(Some((Ok(5), 5))), false), "5 were asked for. Couldn't ask for the rest. Try again.");
    // The most that may be open are open: nothing more would have been sent.
    assert_eq!(said(sent.ended(Some((Ok(3), 5))), false), "3 were asked for. Ask for the rest when some have arrived.");
}

/// "Request all" pressed again while the first is being sent, and pressed after its question's
/// connection ended.
#[test]
fn a_second_request_for_all_says_why_it_waits() {
    let events = test_loop::take();
    let page = Page::new("nexus-asks-second");
    let ctl = &page.ctl;
    let (go, gone) = std::sync::mpsc::channel::<()>();
    let gone = std::sync::Mutex::new(gone);
    let _scene = scene::server(move |call| match call {
        Call::AskMany { what, .. } => {
            gone.lock().unwrap().recv().unwrap();
            Answer::Taken { count: what.len() as u32 }
        }
        Call::Mine { .. } => Answer::Mine { rows: Vec::new(), more: false },
        other => panic!("{other:?}"),
    });
    ctl.asking_changed();
    page.leave();
    let songs = |of: std::ops::Range<u64>| of.map(|n| What::Song(song(n, &format!("Song {n}")))).collect::<Vec<_>>();
    ctl.request_all(ON, songs(1..3), Vec::new());
    assert_eq!(page.note().0, "Asking for 2 songs…");
    ctl.request_all(ON, songs(5..8), Vec::new());
    assert_eq!(page.note().0, "Still asking for the ones before. Try again in a moment.");
    go.send(()).unwrap();
    let end = Instant::now() + Duration::from_secs(10);
    while page.note().0 != "Asked for 2 songs." {
        events.jobs.recv_timeout(end.saturating_duration_since(Instant::now())).unwrap_or_else(|_| panic!("{:?}", page.note()))();
    }
    ctl.request_all(ON + 1, songs(5..8), Vec::new());
    assert_eq!(page.note().0, "Couldn't ask for 3 songs. Try again.");
    scene::end(true);
    ctl.request_all(ON, songs(5..8), Vec::new());
    assert_eq!(page.note().0, crate::requests::status_text());
    assert!(!page.note().0.is_empty());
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
    // Songs of it are here: of how many is not known, or it is.
    let some = asks::FoundAlbum { here: Some(2), ..scene::album(10, "Fog") };
    let part = asks::FoundAlbum { here: Some(2), of: Some(9), ..scene::album(11, "Dew") };
    let found = asks::Found { looked: true, songs: vec![song(1), song(2), song(3)], albums: vec![scene::album(9, "Rain"), some, part], ..Default::default() };
    go(Route::Search("Song".into()), beyond::searched(&PageData::default(), ON, Ok(found), None));
    let rest = ["Request the whole album", "Open album", "Go to artist"];
    for (row, first) in ["Go to Requests", "Try again", "Request song"].into_iter().enumerate() {
        assert_eq!(of(row), [&[first], &rest[..]].concat());
    }
    ctl.open_outside_card_menu(scene::mbid(9).as_str(), 0.0, 0.0);
    assert_eq!(menu(), ["Request album", "Open album", "Go to artist"]);
    for (n, first) in [(10, "Request any missing songs"), (11, "Request the rest")] {
        ctl.open_outside_card_menu(scene::mbid(n).as_str(), 0.0, 0.0);
        assert_eq!(menu(), [first, "Open album", "Go to artist"]);
    }
    let whole = |state: State| {
        {
            let mut known = ctl.asking.known.borrow_mut();
            known.select(0);
            known.select(ON);
            let look = known.look(clock()).unwrap();
            known.took(look, vec![scene::row(4, What::Album(scene::album(100, "Cartography of Rain").album), state)], false, clock());
        }
        ctl.asked_changed();
    };
    whole(State::Failed);
    assert_eq!(of(2), ["Request song", "Request the whole album", "Open album", "Go to artist"], "it failed before: it can be asked for again");
    whole(State::Coming);
    assert_eq!(of(2), ["Go to Requests", "Open album", "Go to artist"], "a song of an album that is on its way is on its way");
    ctl.asking.known.borrow_mut().select(0);
    page.open(ON);
    page.read(vec![asked(2, State::Failed), asked(1, State::Coming)]);
    page.leave();
    go(Route::Search("Song".into()), PageData::default());

    let there = Route::OutsideAlbum(scene::mbid(100).as_str().into());
    let shown = || {
        let album = scene::album(100, "Cartography of Rain");
        go(there.clone(), beyond::album(ON, album, &[song(1), song(2), song(3)], None));
        ctl.ui.global::<ui::View>().get_offers().iter().map(|offer| offer.marked).collect::<Vec<_>>()
    };
    ctl.opened_for(&there, &What::Song(song(2).song));
    assert_eq!(shown(), [false, true, false]);
    assert_eq!(of(2), ["Request song", "Request the whole album", "Go to artist"], "the page is open already");
    ctl.asked_changed();
    assert_eq!(shown(), [false, true, false], "also when the marks change");
    page.leave();
    assert_eq!(shown(), [false; 3]);

    // One far down a long album is scrolled to, once.
    let long = |to: u64| {
        ctl.opened_for(&there, &What::Song(song(to).song));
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
    ctl.opened_for(&Route::Album("own".into()), &What::Song(song(2).song));
    go(Route::Album("own".into()), PageData::default());
    assert_eq!(page.on(), (String::new(), vec![]), "nothing is there yet");
    ctl.apply_page(own.clone(), 0.0);
    assert_eq!(page.on(), one("Song 2"));
    ctl.set_selection([].into());
    ctl.apply_page(own, 0.0);
    assert_eq!(page.on().1, Vec::<String>::new(), "once");
    crate::search::set_current(None);
}

/// "Play" on an album that arrived names no song of it: with no server it begins with the first
/// that is on this PC. One song that arrived is that song, or none.
#[test]
fn an_arrived_album_plays_from_its_first_song_that_is_here() {
    let _events = test_loop::take();
    let page = Page::new("nexus-asks-play-offline");
    let ctl = &page.ctl;
    ctl.set_test_client(crate::subsonic::Client::new("http://127.0.0.1:9", "walker", "made-up"));
    let own = format!("album:release-group:{}", scene::mbid(100).as_str());
    let songs = [1, 2, 3].map(|n| crate::subsonic::Song {
        id: format!("song:recording:{}", scene::mbid(n).as_str()), title: format!("Song {n}"), album_id: own.clone(), track: n as u32, ..Default::default()
    });
    let albums = vec![crate::pages::CardData { kind: Kind::Album, id: own, title: "Cartography of Rain".into(), ..Default::default() }];
    crate::search::set_current(Some(crate::search::Index::new(crate::search::Library { songs: songs.to_vec(), albums, ..Default::default() })));
    for song in &songs[1..] {
        ctl.downloads.borrow_mut().add(crate::downloads::Entry { song: song.clone(), file: format!("{}.flac", song.title), bytes: 5, at: 1 });
    }
    ctl.settings.borrow_mut().offline = true;
    let titles = || ctl.playback.borrow().queue.iter().map(|song| song.title.clone()).collect::<Vec<_>>();
    let current = || ctl.playback.borrow().current().map(|song| song.title.clone());
    ctl.play_arrived(&What::Album(scene::album(100, "Cartography of Rain").album));
    assert_eq!((titles(), current()), (vec!["Song 2".to_owned(), "Song 3".into()], Some("Song 2".into())));
    ctl.play_arrived(&What::Song(song(1, "Song 1")));
    assert_eq!((page.note().0.as_str(), current()), ("That isn't downloaded, so it can't play while you're offline", Some("Song 2".into())));
    crate::search::set_current(None);
}

/// It is that album's list, as its card's Play is: by the album's own Shuffle, never by the one
/// that was last on. Nobody has shuffled a new album: it begins with its first song.
#[test]
fn an_arrived_album_plays_by_its_own_shuffle() {
    let _events = test_loop::take();
    let page = Page::new("nexus-asks-play-shuffle");
    let ctl = &page.ctl;
    ctl.set_test_client(crate::subsonic::Client::new("http://127.0.0.1:9", "walker", "made-up"));
    let own = format!("album:release-group:{}", scene::mbid(100).as_str());
    let songs = [3, 1, 4, 2].map(|n| crate::subsonic::Song {
        id: format!("song:recording:{}", scene::mbid(n).as_str()), title: format!("Song {n}"), album_id: own.clone(), track: n as u32, ..Default::default()
    });
    let albums = vec![crate::pages::CardData { kind: Kind::Album, id: own.clone(), title: "Cartography of Rain".into(), ..Default::default() }];
    crate::search::set_current(Some(crate::search::Index::new(crate::search::Library { songs: songs.to_vec(), albums, ..Default::default() })));
    let key = format!("album:{own}");
    let plays = || {
        let pb = ctl.playback.borrow();
        (pb.order.iter().skip(pb.cursor).map(|&at| pb.queue[at].title.clone()).collect::<Vec<_>>(), pb.shuffle, pb.source.clone())
    };
    let whole = ["Song 1", "Song 2", "Song 3", "Song 4"].map(String::from).to_vec();
    let album = What::Album(scene::album(100, "Cartography of Rain").album);

    ctl.playback.borrow_mut().shuffle = true;
    ctl.play_arrived(&album);
    assert_eq!(plays(), (whole.clone(), false, key.clone()), "the Shuffle of what played before");
    assert!(ctl.is_playing_from(&key), "its own page shows Pause");

    ctl.settings.borrow_mut().lists.insert(key.clone(), config::ListPrefs { shuffle: true, ..Default::default() });
    ctl.playback.borrow_mut().shuffle = false;
    ctl.play_arrived(&album);
    let (mut titles, shuffled, from) = plays();
    titles.sort();
    assert_eq!((titles, shuffled, from), (whole, true, key));
    crate::search::set_current(None);
}

/// A server with one album of two songs, which it has or has not, and what it was asked.
fn album_server() -> (scene::Scene, std::sync::Arc<std::sync::Mutex<(State, bool, Vec<&'static str>)>>) {
    let state = std::sync::Arc::new(std::sync::Mutex::new((State::Coming, false, Vec::new())));
    let kept = state.clone();
    let scene = scene::server(move |call| {
        let mut state = kept.lock().unwrap();
        let whole = scene::album(100, "Cartography of Rain");
        match call {
            Call::Mine { .. } => Answer::Mine { rows: vec![scene::row(1, What::Album(whole.album), state.0)], more: false },
            Call::Album { .. } => {
                state.2.push("album");
                let have = state.1;
                let songs = [1, 2].map(|n| FoundSong { song: song(n, &format!("Song {n}")), have, year: None, picture: None }).to_vec();
                Answer::Album { album: asks::FoundAlbum { have, ..whole }, songs }
            }
            other => panic!("{other:?}"),
        }
    });
    (scene, state)
}

/// An album arrives while its page is open: the page says so, and its songs open. Here the
/// server's list says it before this PC has its new copy of the library.
#[test]
fn an_open_album_is_read_again_when_the_list_says_it_came() {
    an_open_album_arrives(true);
}

/// And here this PC's copy has it before the list says so.
#[test]
fn an_open_album_is_read_again_when_the_library_has_it() {
    an_open_album_arrives(false);
}

fn an_open_album_arrives(list_first: bool) {
    let events = test_loop::take();
    let page = Page::new("nexus-asks-arrives");
    let ctl = &page.ctl;
    let (_scene, server) = album_server();
    ctl.asking_changed();
    page.leave();
    let there = Route::OutsideAlbum(scene::mbid(100).as_str().into());
    ctl.nav.borrow_mut().history[0].route = there.clone();
    ctl.apply_page(pages::outside_album(scene::mbid(100).as_str()), 0.0);
    let run = |what: &str, until: &dyn Fn() -> bool| {
        let end = Instant::now() + Duration::from_secs(10);
        while !until() {
            events.jobs.recv_timeout(end.saturating_duration_since(Instant::now())).unwrap_or_else(|_| panic!("{what}: {:?}", ctl.page.borrow().meta))();
        }
    };
    let line = || ctl.page.borrow().meta.clone();
    let asked = || server.lock().unwrap().2.len();
    let list = || {
        ctl.look_at_requests();
        run("the list", &|| ctl.asking.known.borrow().on_their_way() == 0);
    };
    ctl.look_at_requests();
    run("on its way", &|| ctl.asking.known.borrow().on_their_way() == 1 && ctl.page.borrow().action == "Requested");
    assert_eq!((line().as_str(), asked()), ("1998 • Not in your library", 1));
    // It is all here now.
    { let mut server = server.lock().unwrap(); (server.0, server.1) = (State::Here, true); }
    if list_first {
        list();
        assert_eq!(line(), "1998 • In your library", "at once");
        run("read again", &|| ctl.page.borrow().beyond.as_ref().unwrap().albums[0].have);
        // Until this PC's copy has it, a press says that it is here.
        let offer = ctl.page.borrow().offers[0].clone();
        ctl.press_offer(offer);
        assert!(page.note().0.contains("in your library"), "{:?}", page.note());
        assert_eq!(ctl.current_route(), Some(there.clone()));
        scene::library_songs(&[song(1, "Song 1"), song(2, "Song 2")]);
        ctl.library_looked();
    } else {
        scene::library_songs(&[song(1, "Song 1"), song(2, "Song 2")]);
        ctl.library_looked();
        run("read again", &|| ctl.page.borrow().beyond.as_ref().unwrap().albums[0].have);
        assert_eq!(line(), "1998 • In your library");
        list();
    }
    ctl.asked_changed();
    ctl.library_looked();
    assert_eq!((line().as_str(), asked(), ctl.asking.reading.get()), ("1998 • In your library", 2, false), "read again once, {list_first}");
    assert!(ctl.page.borrow().offers.iter().all(|offer| offer.mark == Mark::Here));
    let offer = ctl.page.borrow().offers[1].clone();
    assert_eq!(ctl.page_of(&offer).map(|(route, _)| route), Some(Route::Album("own".into())), "a song of it opens in the library's own album");
    events.finish();
}

/// "Request album", then at once the artist's name: the answer comes while the next page is
/// still being read, and the album's page is not drawn over it.
#[test]
fn an_answer_does_not_draw_the_page_left_over_the_one_being_opened() {
    let _events = test_loop::take();
    let page = Page::new("nexus-asks-late");
    let ctl = &page.ctl;
    page.read(Vec::new());
    page.leave();
    ctl.nav.borrow_mut().history[0].route = Route::OutsideAlbum(scene::mbid(100).as_str().into());
    ctl.apply_page(beyond::album(ON, scene::album(100, "Cartography of Rain"), &[], None), 0.0);
    let view = ctl.ui.global::<ui::View>();
    assert_eq!(view.get_action(), "Request album");
    // The next page is on its way.
    ctl.nav.borrow_mut().history[0].route = Route::OutsideArtist(scene::mbid(1).as_str().into());
    view.set_loading(true);
    let rows = vec![scene::row(4, What::Album(scene::album(100, "Cartography of Rain").album), State::Coming)];
    let look = { let mut known = ctl.asking.known.borrow_mut(); known.select(0); known.select(ON); known.look(clock()).unwrap() };
    ctl.asking.known.borrow_mut().took(look, rows, false, clock());
    ctl.asked_changed();
    assert!(view.get_loading() && view.get_action() == "Request album", "nothing was drawn");
    // The page itself comes with the marks of the moment.
    ctl.apply_page(beyond::artist(ON, &scene::artist(1, "Brindle Hollow"), vec![scene::album(100, "Cartography of Rain")], Beside::default(), None), 0.0);
    assert!(!view.get_loading());
    assert!(ctl.page.borrow().tail[0].cards[0].subtitle.ends_with("Requested"));
}

/// The songs an import didn't find are asked for once each. A list longer than the server
/// takes at once is finished by pressing again; and a press before the list of requests was
/// read waits for it.
#[test]
fn an_import_asks_for_its_missing_songs_once() {
    use std::sync::{Arc, Mutex};
    let events = test_loop::take();
    let page = Page::new("nexus-asks-import");
    let ctl = &page.ctl;
    // What the server took, and how many it takes.
    let server = Arc::new(Mutex::new((Vec::<What>::new(), 2_usize)));
    let _scene = scene::server({
        let server = server.clone();
        move |call| {
            let mut server = server.lock().unwrap();
            match call {
                Call::AskMany { what, .. } => {
                    let room = server.1.saturating_sub(server.0.len()).min(what.len());
                    server.0.extend(what[..room].iter().cloned());
                    Answer::Taken { count: room as u32 }
                }
                Call::Mine { .. } => {
                    let rows = server.0.iter().enumerate().rev().map(|(n, what)| scene::row(n as u64 + 1, what.clone(), State::Asked)).collect();
                    Answer::Mine { rows, more: false }
                }
                other => panic!("{other:?}"),
            }
        }
    });
    ctl.asking_changed();
    page.leave();
    let missing = |title: &str, artist: &str| ImportMissing {
        song: crate::import::Wanted { title: title.into(), artists: vec![artist.into()], ..Default::default() }, playlist: "p1".into(), name: "Winter".into(),
    };
    // (One with no artist can't be asked for, and is not in the count.)
    *ctl.import_missing.borrow_mut() = vec![missing("Fog", "Brindle Hollow"), missing("Dew", "Brindle Hollow"), missing("Tide", "Brindle Hollow"), missing("Nobody's", "")];
    ctl.nav.borrow_mut().history[0].route = Route::Import;
    ctl.show(Route::Import, 0.0, true, None);
    let view = ctl.ui.global::<ui::View>();
    let run = |what: &str, until: &dyn Fn() -> bool| {
        let end = Instant::now() + Duration::from_secs(10);
        while !until() {
            events.jobs.recv_timeout(end.saturating_duration_since(Instant::now())).unwrap_or_else(|_| panic!("{what}: {:?} {:?}", view.get_action(), page.note()))();
        }
    };
    let asked_about = || ctl.prompt.borrow().as_ref().map(|prompt| match prompt {
        crate::actions::PromptAction::RequestAll { wants, fills, .. } => (wants.len(), fills.len()),
        _ => panic!("another question"),
    });
    let yes = || {
        let Some(crate::actions::PromptAction::RequestAll { connection, wants, fills }) = ctl.prompt.borrow_mut().take() else { panic!("nothing was asked") };
        ctl.request_all(connection, wants, fills);
    };
    assert_eq!(view.get_action(), "Request the 3 missing songs");
    // Nothing of the list was read yet: the press waits for it.
    ctl.page_action();
    assert_eq!(asked_about(), None);
    run("the question", &|| asked_about().is_some());
    assert_eq!(asked_about(), Some((3, 3)));
    yes();
    run("two are taken", &|| view.get_action() == "Request the 1 missing song");
    assert_eq!(server.lock().unwrap().0.len(), 2);
    server.lock().unwrap().1 = 9;
    ctl.page_action();
    assert_eq!(asked_about(), Some((1, 3)), "only the one that is left, and its playlist waits for all three");
    yes();
    run("all are taken", &|| view.get_action().is_empty());
    assert_eq!(server.lock().unwrap().0.len(), 3);
    ctl.show(Route::Import, 0.0, true, None);
    assert_eq!(view.get_action(), "", "nor when the report is opened again");
    ctl.page_action();
    assert_eq!((asked_about(), page.note().0.as_str()), (None, asks::NOTHING_LEFT));
    events.finish();
}

/// Songs an import missed that came another way since: their playlist gets them at the press,
/// also where nothing is left to ask for; and not again once it was given them.
#[test]
fn an_import_gives_its_playlist_what_came_another_way() {
    use std::sync::{Arc, Mutex};
    let events = test_loop::take();
    let page = Page::new("nexus-asks-import-here");
    let ctl = &page.ctl;
    // The playlist as the music server has it.
    let list = Arc::new(Mutex::new(vec!["song:recording:old".to_owned()]));
    let music = crate::subsonic::fake::server({
        let list = list.clone();
        move |target, _, stream| {
            let mut list = list.lock().unwrap();
            if target.starts_with("/rest/updatePlaylist") {
                let added = target.split('&').filter_map(|part| part.strip_prefix("songIdToAdd="));
                list.extend(added.map(|id| id.replace("%3A", ":")));
            }
            let entries: Vec<String> = list.iter().map(|id| format!(r#"{{"id":"{id}","title":"T"}}"#)).collect();
            crate::subsonic::fake::ok(stream, &format!(r#""playlist":{{"id":"p1","name":"Winter","songCount":{},"entry":[{}]}}"#, list.len(), entries.join(",")));
        }
    });
    ctl.set_test_client(crate::subsonic::Client::new(&music, "fixture", "fixture"));
    let _scene = scene::server(|call| match call {
        Call::Mine { .. } => Answer::Mine { rows: Vec::new(), more: false },
        other => panic!("{other:?}"),
    });
    ctl.asking_changed();
    page.leave();
    let missing = |title: &str| ImportMissing {
        song: crate::import::Wanted { title: title.into(), artists: vec!["Brindle Hollow".into()], ..Default::default() }, playlist: "p1".into(), name: "Winter".into(),
    };
    ctl.import_reported(vec![missing("Song 1"), missing("Song 2")]);
    ctl.nav.borrow_mut().history[0].route = Route::Import;
    let view = ctl.ui.global::<ui::View>();
    let run = |what: &str, until: &dyn Fn() -> bool| {
        let end = Instant::now() + Duration::from_secs(10);
        while !until() {
            events.jobs.recv_timeout(end.saturating_duration_since(Instant::now())).unwrap_or_else(|_| panic!("{what}: {:?} {:?}", view.get_action(), page.note()))();
        }
    };
    ctl.look_at_requests();
    run("the list is read", &|| matches!(ctl.import_left(), Left::Songs(_)));
    // Both are here by now, and nothing was asked for.
    scene::library_songs(&[song(1, "Song 1"), song(2, "Song 2")]);
    ctl.show(Route::Import, 0.0, true, None);
    assert_eq!(view.get_action(), "Add the 2 missing songs");
    ctl.page_action();
    assert_eq!(page.note().0, asks::NOTHING_LEFT);
    run("they are put in", &|| ctl.import_to_give().is_empty());
    let own = |n: u64| format!("song:recording:{}", scene::mbid(n).as_str());
    assert_eq!(*list.lock().unwrap(), ["song:recording:old".to_owned(), own(1), own(2)]);
    ctl.asked_changed();
    assert_eq!(view.get_action(), "", "the playlist was given them");
    // The person takes one out; another press puts nothing back. A new import may.
    list.lock().unwrap().pop();
    ctl.page_action();
    assert!(ctl.import_to_give().is_empty() && !ctl.asking.filling.get());
    ctl.import_reported(vec![missing("Song 2")]);
    ctl.show(Route::Import, 0.0, true, None);
    assert_eq!(view.get_action(), "Add the 1 missing song");
    events.finish();
}

/// A song asked for from an import has no album known: "Open album" is not offered for it.
#[test]
fn open_album_is_offered_where_there_is_one() {
    let _events = test_loop::take();
    let page = Page::new("nexus-asks-no-album");
    let ctl = &page.ctl;
    let named = asks::Song::named(scene::text("Fog"), scene::text("Brindle Hollow"));
    page.read(vec![scene::row(2, What::Song(named), State::Asked), asked(1, State::Asked)]);
    let opens: Vec<Option<Route>> = (0..2).map(|row| ctl.page_asked(&ctl.asked_row(row).unwrap())).collect();
    assert_eq!(opens, [None, Some(Route::OutsideAlbum(scene::mbid(100).as_str().into()))]);
}

/// A page that got no answer offers "Try again", and the press reads it.
#[test]
fn a_page_with_no_answer_offers_to_try_again() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let events = test_loop::take();
    let page = Page::new("nexus-asks-no-answer");
    let ctl = &page.ctl;
    let away = std::sync::Arc::new(AtomicBool::new(true));
    let gone = away.clone();
    let _scene = scene::server(move |call| match call {
        Call::Album { .. } if gone.load(Ordering::Relaxed) => Answer::Refused { reason: asks::Refusal::Unreachable },
        Call::Album { .. } => Answer::Album { album: scene::album(100, "Cartography of Rain"), songs: Vec::new() },
        Call::Mine { .. } => Answer::Mine { rows: Vec::new(), more: false },
        other => panic!("{other:?}"),
    });
    ctl.asking_changed();
    page.leave();
    ctl.set_test_client(crate::subsonic::Client::new("http://127.0.0.1:1", "fixture", "fixture"));
    let there = Route::OutsideAlbum(scene::mbid(100).as_str().into());
    ctl.nav.borrow_mut().history[0].route = there.clone();
    let view = ctl.ui.global::<ui::View>();
    let run = |action: &str| {
        let end = Instant::now() + Duration::from_secs(10);
        while view.get_action() != action {
            events.jobs.recv_timeout(end.saturating_duration_since(Instant::now())).unwrap_or_else(|_| panic!("{:?}", view.get_action()))();
        }
    };
    ctl.show(there, 0.0, true, None);
    run("Try again");
    assert_eq!(view.get_empty(), asks::Refusal::Unreachable.sentence());
    away.store(false, Ordering::Relaxed);
    ctl.page_action();
    run("Request album");
    events.finish();
}

/// A link was pasted, or an album opened, while the server was away: it is looked for again by
/// itself, at longer and longer times, and meanwhile what is on screen stays.
#[test]
fn what_could_not_be_looked_for_comes_by_itself() {
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    let events = test_loop::take();
    let page = Page::new("nexus-asks-again");
    let ctl = &page.ctl;
    let away = std::sync::Arc::new(AtomicBool::new(true));
    let calls = std::sync::Arc::new(AtomicU32::new(0));
    let (gone, count) = (away.clone(), calls.clone());
    let _scene = scene::server(move |call| {
        if matches!(call, Call::Mine { .. }) { return Answer::Mine { rows: Vec::new(), more: false }; }
        count.fetch_add(1, Ordering::Relaxed);
        match call {
            _ if gone.load(Ordering::Relaxed) => Answer::Refused { reason: asks::Refusal::Unreachable },
            Call::Album { .. } => Answer::Album { album: scene::album(100, "Cartography of Rain"), songs: Vec::new() },
            Call::Find { .. } => Answer::Found { looked: true, songs: Vec::new(), albums: vec![scene::album(100, "Cartography of Rain")], artists: Vec::new() },
            other => panic!("{other:?}"),
        }
    });
    ctl.asking_changed();
    page.leave();
    ctl.set_test_client(crate::subsonic::Client::new("http://127.0.0.1:1", "fixture", "fixture"));
    let view = ctl.ui.global::<ui::View>();
    let run = |what: &str, until: &dyn Fn() -> bool| {
        let end = Instant::now() + Duration::from_secs(10);
        while !until() {
            events.jobs.recv_timeout(end.saturating_duration_since(Instant::now())).unwrap_or_else(|_| panic!("{what}: {:?}", ctl.asking.again.get()))();
        }
    };
    let failures = || ctl.asking.again.get().map(|again| again.failures);
    let link = "https://open.spotify.com/track/4uLU6hMCjMI75M1A2tKUQC";
    for there in [Route::OutsideAlbum(scene::mbid(100).as_str().into()), Route::Search(link.into())] {
        away.store(true, Ordering::Relaxed);
        calls.store(0, Ordering::Relaxed);
        let calls = || calls.load(Ordering::Relaxed);
        ctl.nav.borrow_mut().history[0].route = there.clone();
        ctl.show(there.clone(), 0.0, false, None);
        run("the first look", &|| ctl.page.borrow().in_vain.is_some());
        let said = ctl.page.borrow().clone();
        assert!(said.offers_retry);
        let now = clock();
        // Nothing before its time.
        ctl.look_beyond_again(now);
        ctl.look_beyond_again(now + 4_999);
        assert_eq!((failures(), calls()), (Some(1), 1), "{there:?}");
        // One look when it is due, however often it is asked meanwhile.
        ctl.look_beyond_again(now + 5_000);
        ctl.look_beyond_again(now + 5_250);
        run("the second look", &|| failures() == Some(2));
        assert_eq!((calls(), &*ctl.page.borrow()), (2, &said), "what is on screen stays");
        let due = ctl.asking.again.get().unwrap().due.unwrap();
        assert!((10_000..12_000).contains(&due.saturating_sub(now)), "twice as long: {due} after {now}");
        // Offline, nobody looks.
        ctl.settings.borrow_mut().offline = true;
        ctl.look_beyond_again(due);
        ctl.settings.borrow_mut().offline = false;
        assert_eq!(calls(), 2);
        // The server is back.
        away.store(false, Ordering::Relaxed);
        ctl.look_beyond_again(due);
        run("it comes", &|| ctl.page.borrow().in_vain.is_none());
        let shown = ctl.page.borrow().clone();
        assert!(!shown.offers_retry && shown.beyond.as_ref().is_some_and(|beyond| beyond.done && beyond.albums.len() == 1), "{there:?}");
        assert!(!view.get_offers_retry() && !view.get_loading());
        ctl.look_beyond_again(due + 60_000);
        assert_eq!((calls(), ctl.asking.again.get()), (3, None), "found: no more looks");
        assert!(ctl.cached_page(&there.cache_key()).is_some_and(|(_, kept)| !kept.offers_retry), "and it is kept");
    }
    events.finish();
}

/// LW4: while a search still looks beyond the library, a song it found gets another id. The answer
/// is put under what the library had before: the search ends with the new id all the same, with
/// what was found beyond the library under it, and that is what is kept.
#[test]
fn a_search_that_still_looks_beyond_the_library_ends_with_a_song_s_new_id() {
    let events = test_loop::take();
    let page = Page::new("nexus-asks-new-id");
    let ctl = &page.ctl;
    let (answer, wait) = std::sync::mpsc::channel::<()>();
    let wait = std::sync::Mutex::new(wait);
    let _scene = scene::server(move |call| match call {
        Call::Find { .. } => {
            let _ = wait.lock().unwrap().recv_timeout(Duration::from_secs(10));
            Answer::Found { looked: true, songs: Vec::new(), albums: vec![scene::album(100, "Cartography of Rain")], artists: Vec::new() }
        }
        Call::Mine { .. } => Answer::Mine { rows: Vec::new(), more: false },
        other => panic!("{other:?}"),
    });
    ctl.asking_changed();
    page.leave();
    ctl.set_test_client(crate::subsonic::Client::new("http://127.0.0.1:1", "fixture", "fixture"));
    let run = |what: &str, until: &dyn Fn() -> bool| {
        let end = Instant::now() + Duration::from_secs(10);
        while !until() {
            events.jobs.recv_timeout(end.saturating_duration_since(Instant::now())).unwrap_or_else(|_| panic!("{what}"))();
        }
    };
    let holds = |id: &str| {
        let song = crate::subsonic::Song { id: id.into(), title: "Low tide".into(), artist: "Salt".into(), ..Default::default() };
        crate::search::set_current(Some(crate::search::Index::new(crate::search::Library { songs: vec![song], ..Default::default() })));
    };
    let found = || ctl.page.borrow().songs.iter().map(|song| song.id.clone()).collect::<Vec<_>>();
    let there = Route::Search("low tide".into());
    holds("song:name:low-tide");
    ctl.nav.borrow_mut().history[0].route = there.clone();
    ctl.show(there.clone(), 0.0, false, None);
    run("looking", &|| ctl.page.borrow().beyond.as_ref().is_some_and(|beyond| !beyond.done) && found() == ["song:name:low-tide"]);
    holds("song:recording:low");
    answer.send(()).unwrap();
    run("its answer", &|| ctl.page.borrow().beyond.as_ref().is_some_and(|beyond| beyond.done));
    run("the new id", &|| found() == ["song:recording:low"]);
    assert_eq!(ctl.page.borrow().tail.iter().map(|shelf| shelf.cards.len()).collect::<Vec<_>>(), [1], "what isn't in the library stays under it");
    assert!(ctl.cached_page(&there.cache_key()).is_some_and(|(_, kept)| kept.songs[0].id == "song:recording:low"), "and it is kept");
    crate::search::set_current(None);
    events.finish();
}

/// "Try again" begins from the beginning, an answer to a page that was left is nothing, and
/// where the answer would be the same nobody looks again.
#[test]
fn a_look_by_itself_belongs_to_one_opening_of_a_page() {
    let events = test_loop::take();
    let page = Page::new("nexus-asks-again-one");
    let ctl = &page.ctl;
    let last = std::sync::Arc::new(std::sync::Mutex::new(asks::Refusal::Unreachable));
    let refusal = last.clone();
    let _scene = scene::server(move |call| match call {
        Call::Find { .. } => Answer::Refused { reason: *refusal.lock().unwrap() },
        Call::Mine { .. } => Answer::Mine { rows: Vec::new(), more: false },
        other => panic!("{other:?}"),
    });
    ctl.asking_changed();
    page.leave();
    ctl.set_test_client(crate::subsonic::Client::new("http://127.0.0.1:1", "fixture", "fixture"));
    let run = |what: &str, until: &dyn Fn() -> bool| {
        let end = Instant::now() + Duration::from_secs(10);
        while !until() {
            events.jobs.recv_timeout(end.saturating_duration_since(Instant::now())).unwrap_or_else(|_| panic!("{what}: {:?}", ctl.asking.again.get()))();
        }
    };
    let there = Route::Search("https://open.spotify.com/track/4uLU6hMCjMI75M1A2tKUQC".into());
    ctl.nav.borrow_mut().history[0].route = there.clone();
    let open = |force: bool| {
        ctl.show(there.clone(), 0.0, force, None);
        run("looking", &|| ctl.page.borrow().beyond.as_ref().is_some_and(|beyond| !beyond.done));
        ctl.look_beyond_again(clock());
        assert_eq!(ctl.asking.again.get(), None, "it is on its way");
        run("its answer", &|| ctl.page.borrow().in_vain.is_some());
        ctl.look_beyond_again(clock());
        ctl.asking.again.get().unwrap()
    };
    let first = open(false);
    ctl.look_beyond_again(clock() + 5_000);
    run("again", &|| ctl.asking.again.get().unwrap().failures == 2);
    let second = open(true);
    assert_eq!((first.failures, second.failures), (1, 1));
    assert_ne!(first.generation, second.generation);
    // An answer that comes late, to the opening before.
    let late = PageData { title: "Late".into(), beyond: Some(Default::default()), ..Default::default() };
    ctl.looked_beyond_again(&there, first.generation, late);
    assert_eq!((ctl.asking.again.get(), ctl.page.borrow().title.as_str() == "Late"), (Some(second), false));
    // There is nothing at that link: that is said, and it is the last look.
    *last.lock().unwrap() = asks::Refusal::LinkNotFound;
    ctl.look_beyond_again(clock() + 5_000);
    run("the last word", &|| ctl.page.borrow().offers_note == asks::Refusal::LinkNotFound.sentence());
    assert_eq!(ctl.asking.again.get().unwrap().due, None);
    // Another page: nothing is counted for it.
    page.leave();
    ctl.look_beyond_again(clock());
    assert_eq!(ctl.asking.again.get(), None);
    events.finish();
}

/// A pasted link is never looked for in the library: with nobody to ask, the search says why.
#[test]
fn a_link_with_nobody_to_ask_says_why() {
    let _events = test_loop::take();
    let nobody = crate::subsonic::Client::new("http://127.0.0.1:1", "fixture", "fixture");
    let link = "https://open.spotify.com/track/4uLU6hMCjMI75M1A2tKUQC";
    assert!(nexus_core::nexus::asks::link(link).is_some());
    let page = pages::load(&nobody, &Route::Search(link.into())).unwrap();
    assert_eq!((page.empty.as_str(), page.beyond.is_none()), (crate::requests::status_text(), true));
    let _scene = scene::server(|call| panic!("{call:?}"));
    let page = pages::load(&nobody, &Route::Search(link.into())).unwrap();
    assert!(page.empty.is_empty() && page.beyond.is_some_and(|beyond| !beyond.done));
}

/// A file that may not be the right one: listened to, kept or thrown away from its row; an
/// album's are listed when its row is pressed.
#[test]
fn a_file_that_needs_a_check_is_decided_on_from_its_row() {
    use nexus_core::nexus::asks::{Doubt, Held, HeldId, Refusal};
    use std::sync::{Arc, Mutex};

    let events = test_loop::take();
    let page = Page::new("nexus-asks-held");
    let ctl = &page.ctl;
    let held = |n: u64, title: &str| Held { held: HeldId::new(&format!("job-{n}")).unwrap(), found_ms: n, title: scene::text(title), doubts: vec![Doubt::Shorter] };
    let checks = |n: u64, what: What, files: Vec<Held>| Row { held: files, may_decide: true, ..scene::row(n, what, State::Check) };
    let album = What::Album(scene::album(100, "Cartography of Rain").album);
    let rows = vec![checks(2, album, vec![held(1, "Isobar"), held(2, "Slow Rain")]), checks(1, What::Song(song(8, "Fog")), vec![held(3, "Fog")])];
    let calls = Arc::new(Mutex::new(Vec::new()));
    let _scene = scene::server({
        let (rows, calls) = (rows.clone(), calls.clone());
        move |call| {
            let said = match &call {
                Call::Keep { this } => format!("keep {} of {}", this.held.as_str(), this.row.0),
                Call::Another { this } => format!("another {} of {}", this.held.as_str(), this.row.0),
                Call::Listen { this } => format!("listen {} of {}", this.held.as_str(), this.row.0),
                Call::Mine { .. } => return Answer::Mine { rows: rows.clone(), more: false },
                other => panic!("{other:?}"),
            };
            calls.lock().unwrap().push(said);
            match call {
                Call::Listen { .. } => Answer::Refused { reason: Refusal::NotNow },
                Call::Keep { this } | Call::Another { this } => {
                    let row = rows.iter().find(|row| row.row == this.row).unwrap();
                    Answer::Row { row: Row { state: State::Coming, held: Vec::new(), may_decide: false, ..row.clone() } }
                }
                _ => unreachable!(),
            }
        }
    });
    ctl.asking.known.borrow_mut().select(0);
    ctl.asking_changed();
    page.read(rows);
    let run = |until: &dyn Fn() -> bool| {
        let end = Instant::now() + Duration::from_secs(10);
        while !until() {
            events.jobs.recv_timeout(end.saturating_duration_since(Instant::now())).expect("nothing came of it")();
        }
        page.settle();
    };
    let view = ctl.ui.global::<ui::View>();
    let files = || view.get_held().iter().map(|file| file.title.to_string()).collect::<Vec<_>>();
    let at = |title: &str| ctl.tracks_model.iter().position(|row| row.title == title).unwrap() as i32;
    ctl.sampling_tick();
    assert!(view.get_samples_offered());
    let row = |title: &str| { let row = ctl.tracks_model.row_data(at(title) as usize).unwrap(); (row.may_list, row.held_count) };
    assert_eq!((files(), row("Fog"), row("Cartography of Rain")), (vec!["Fog".to_owned()], (false, 1), (true, 0)));
    page.picture("asks-check");
    let press = |title: &str| { ctl.play_page_track(at(title) as usize); page.settle(); };
    press("Cartography of Rain");
    assert_eq!((files().len(), row("Cartography of Rain")), (3, (true, 2)));
    assert_eq!(ctl.current_route(), Some(Route::Requests));
    page.picture("asks-check-album");
    press("Cartography of Rain");
    assert_eq!((files(), row("Cartography of Rain")), (vec!["Fog".to_owned()], (true, 0)), "pressed again");
    press("Cartography of Rain");

    // "Listen": the server says that it has moved on, and the button is as before.
    let of = |title: &str| files().iter().position(|file| file == title).unwrap() as i32;
    let mark = |title: &str| view.get_held().row_data(of(title) as usize).unwrap().mark;
    ctl.held_pressed(of("Isobar"), HeldPress::Listen);
    assert_eq!((mark("Isobar"), mark("Fog")), (1, 0));
    run(&|| mark("Isobar") == 0);
    assert_eq!(page.note().0, Refusal::NotNow.sentence());

    ctl.held_pressed(of("Slow Rain"), HeldPress::Keep);
    run(&|| page.note().0 == "Kept “Slow Rain”.");
    ctl.held_pressed(of("Fog"), HeldPress::Another);
    run(&|| page.note().0 == "Looking for another “Fog”.");
    assert_eq!(*calls.lock().unwrap(), ["listen job-1 of 2", "keep job-2 of 2", "another job-3 of 1"]);
    assert_eq!(files(), Vec::<String>::new(), "their rows are on their way again");
    events.finish();
}

/// "Keep it" on one of an album's files, with a slow answer: the list stays where it is, the
/// button says that it is asking, and the other file goes on being heard.
#[test]
fn an_album_s_files_stay_listed_while_one_of_them_is_decided_on() {
    use nexus_core::nexus::asks::{Doubt, Held, HeldId, SampleMark};
    use std::sync::{Arc, Mutex, mpsc};

    let events = test_loop::take();
    let page = Page::new("nexus-asks-held-slow");
    let ctl = &page.ctl;
    let held = |n: u64, title: &str| Held { held: HeldId::new(&format!("job-{n}")).unwrap(), found_ms: n, title: scene::text(title), doubts: vec![Doubt::Shorter] };
    let row = |files: Vec<Held>| Row { held: files, may_decide: true, ..scene::row(2, What::Album(scene::album(100, "Cartography of Rain").album), State::Check) };
    let whole = row(vec![held(1, "Isobar"), held(2, "Slow Rain")]);
    let keeps = Arc::new(Mutex::new(0));
    let (answer, waits) = mpsc::channel::<()>();
    let (hear, heard) = mpsc::channel::<()>();
    let (waits, heard) = (Mutex::new(waits), Mutex::new(heard));
    let _scene = scene::server({
        let (keeps, whole, left) = (keeps.clone(), whole.clone(), row(vec![held(2, "Slow Rain")]));
        move |call| match call {
            Call::Keep { .. } => {
                *keeps.lock().unwrap() += 1;
                let _ = waits.lock().unwrap().recv_timeout(Duration::from_secs(20));
                Answer::Row { row: left.clone() }
            }
            Call::Listen { .. } => {
                let _ = heard.lock().unwrap().recv_timeout(Duration::from_secs(20));
                Answer::Refused { reason: asks::Refusal::NotNow }
            }
            Call::Mine { .. } => Answer::Mine { rows: vec![whole.clone()], more: false },
            other => panic!("{other:?}"),
        }
    });
    page.read(vec![whole]);
    ctl.play_page_track(0);
    let view = ctl.ui.global::<ui::View>();
    let shown = || view.get_held().iter().map(|file| (file.title.to_string(), file.deciding)).collect::<Vec<_>>();
    let file = |title: &str, deciding| (title.to_owned(), deciding);
    assert_eq!(shown(), [file("Isobar", ui::Deciding::Free), file("Slow Rain", ui::Deciding::Free)]);

    // One is asked for to be heard, and the other is kept.
    let other = Sampled::Held(ctl.page.borrow().held[1].this.clone());
    ctl.held_pressed(1, HeldPress::Listen);
    ctl.held_pressed(0, HeldPress::Keep);
    ctl.sampling_tick();
    page.settle();
    assert_eq!(shown(), [file("Isobar", ui::Deciding::Keep), file("Slow Rain", ui::Deciding::Waits)]);
    assert_eq!(ctl.sample_mark(&other), SampleMark::Asking, "it is still on the page, with its Stop");
    page.picture("asks-check-asking");
    // Pressed again, and the album's row: nothing is asked twice, and the list goes and comes.
    ctl.held_pressed(0, HeldPress::Keep);
    ctl.held_pressed(1, HeldPress::Another);
    ctl.play_page_track(0);
    assert_eq!((shown(), ctl.current_route()), (vec![], Some(Route::Requests)));
    ctl.play_page_track(0);
    assert_eq!(shown().len(), 2);

    answer.send(()).unwrap();
    let end = Instant::now() + Duration::from_secs(10);
    while page.note().0 != "Kept “Isobar”." {
        events.jobs.recv_timeout(end.saturating_duration_since(Instant::now())).unwrap_or_else(|_| panic!("{:?}", page.note()))();
    }
    assert_eq!((shown(), *keeps.lock().unwrap()), (vec![file("Slow Rain", ui::Deciding::Free)], 1));
    drop(hear);
    while ctl.sample_mark(&other) != SampleMark::Quiet {
        events.jobs.recv_timeout(end.saturating_duration_since(Instant::now())).expect("no answer")();
    }
    events.finish();
}

/// The menu of a song's row goes on being of the file it was opened for, though the list is read
/// again under it: "Keep it" is never pressed for another song's.
#[test]
fn a_menu_decides_on_the_file_it_was_opened_for() {
    use nexus_core::nexus::asks::{Held, HeldId};
    use std::sync::{Arc, Mutex};

    let _loop = test_loop::take();
    let page = Page::new("nexus-asks-held-menu");
    let ctl = &page.ctl;
    let checks = |n: u64, title: &str| {
        let held = Held { held: HeldId::new(&format!("job-{n}")).unwrap(), found_ms: n, title: scene::text(title), doubts: Vec::new() };
        Row { held: vec![held], may_decide: true, ..scene::row(n, What::Song(song(n, title)), State::Check) }
    };
    let kept = Arc::new(Mutex::new(Vec::new()));
    let _scene = scene::server({
        let kept = kept.clone();
        move |call| match call {
            Call::Keep { this } => {
                kept.lock().unwrap().push(this.held.as_str().to_owned());
                Answer::Row { row: scene::row(this.row.0.get(), What::Song(song(1, "Fog")), State::Coming) }
            }
            Call::Listen { .. } => Answer::Refused { reason: asks::Refusal::NotNow },
            Call::Mine { .. } => Answer::Mine { rows: Vec::new(), more: false },
            other => panic!("{other:?}"),
        }
    });
    page.read(vec![checks(1, "Fog")]);
    let menu = ctl.asked_row(0).unwrap();
    let entries = || { let mut entries = Vec::new(); ctl.held_entries(&menu, &mut entries); entries };
    let labels = || entries().iter().map(|entry| entry.label.to_string()).collect::<Vec<_>>();
    assert_eq!(labels(), ["Listen", "Keep it", "Find another"]);

    // "Stop" in a menu only ever stops: also when it was over before the press.
    let file = Sampled::Held(menu.song_to_check().unwrap().this.clone());
    ctl.request_menu_chosen(&entries()[0].id, ON, &menu);
    assert_eq!((ctl.sample_mark(&file), labels()[0].as_str()), (asks::SampleMark::Asking, "Stop"));
    let stop = entries()[0].id.clone();
    for _ in 0..2 {
        ctl.request_menu_chosen(&stop, ON, &menu);
        assert_eq!(ctl.sample_mark(&file), asks::SampleMark::Quiet);
    }
    let clip = song(3, "Isobar");
    let choose = |id: &str| ctl.outside_menu_chosen(id, ON, &What::Song(clip.clone()), None);
    choose("stop-sample");
    assert_eq!(ctl.sample_mark(&Sampled::Clip(clip.clone())), asks::SampleMark::Quiet);

    page.read(vec![checks(2, "Dew"), checks(1, "Fog")]);
    assert_eq!(ctl.asked_row(0).unwrap().what.title(), "Dew", "another is in its place now");
    ctl.request_menu_chosen("keep-held", ON, &menu);
    let end = Instant::now() + Duration::from_secs(10);
    while kept.lock().unwrap().is_empty() && Instant::now() < end { std::thread::sleep(Duration::from_millis(5)); }
    assert_eq!(*kept.lock().unwrap(), ["job-1"]);
}

/// An artist's page with all that the server has beside the albums, and the menu of a song that
/// can be heard there.
#[test]
fn an_artist_s_popular_songs_can_be_heard_from_their_menu() {
    let _loop = test_loop::take();
    let page = Page::new("nexus-asks-popular");
    let ctl = &page.ctl;
    page.read(Vec::new());
    page.leave();
    let _scene = scene::server(|call| panic!("{call:?}"));
    scene::has_more();
    let beside = Beside {
        popular: (1..=8).map(|n| FoundSong { song: song(n, &format!("Song {n}")), have: false, year: None, picture: None }).collect(),
        similar: vec![scene::artist(5, "Saffron Pylon"), scene::artist(6, "Vesna Karrow")],
        story: asks::Story::new("Three siblings from the coast.\nThey met at sea."),
    };
    ctl.nav.borrow_mut().history[0].route = Route::OutsideArtist(scene::mbid(1).as_str().into());
    ctl.apply_page(beyond::artist(ON, &scene::artist(1, "Brindle Hollow"), vec![scene::album(100, "Cartography of Rain")], beside, None), 0.0);
    ctl.sampling_tick();
    page.settle();
    page.picture("asks-artist");
    let offer = ctl.page.borrow().offers[0].clone();
    ctl.open_offer_menu(offer, 500.0, 300.0);
    let menu: Vec<String> = ctl.ui.global::<ui::Menu>().get_entries().iter().map(|entry| entry.label.to_string()).collect();
    assert!(menu.contains(&"Play 30 seconds".to_owned()), "{menu:?}");
    page.settle();
    page.picture("asks-artist-menu");
}

/// Artists somebody might like, on Home: asked for when it is open, once, and gone with the
/// account.
#[test]
fn home_asks_once_for_the_artists_somebody_might_like() {
    use nexus_core::nexus::asks::{FoundArtist, SUGGESTED_TITLE, Suggestion};
    use std::sync::atomic::{AtomicU32, Ordering};

    let events = test_loop::take();
    let page = Page::new("nexus-asks-suggested");
    let ctl = &page.ctl;
    static ASKED: AtomicU32 = AtomicU32::new(0);
    let _scene = scene::server(|call| match call {
        Call::Suggest => {
            ASKED.fetch_add(1, Ordering::SeqCst);
            let artist = FoundArtist { artist_id: scene::mbid(5), name: scene::text("Saffron Pylon"), about: None, picture: None };
            Answer::Suggested { artists: vec![Suggestion { artist, because: vec![scene::text("Juniper Static")] }] }
        }
        Call::Mine { .. } => Answer::Mine { rows: Vec::new(), more: false },
        other => panic!("{other:?}"),
    });
    ctl.asking.known.borrow_mut().select(0);
    ctl.asking_changed();
    page.leave();
    let shelves = || ctl.ui.global::<ui::View>().get_shelves().iter().map(|shelf| shelf.title.to_string()).collect::<Vec<_>>();
    ctl.look_when_due();
    assert_eq!((ASKED.load(Ordering::SeqCst), shelves()), (0, vec![]), "a server that says nothing of it is not asked");
    scene::has_more();
    ctl.look_when_due();
    let end = Instant::now() + Duration::from_secs(10);
    while shelves().is_empty() {
        events.jobs.recv_timeout(end.saturating_duration_since(Instant::now())).expect("nothing came of it")();
    }
    page.settle();
    page.picture("asks-suggested");
    assert_eq!(shelves(), [SUGGESTED_TITLE]);
    ctl.look_when_due();
    assert_eq!(ASKED.load(Ordering::SeqCst), 1);

    // Home was opened from another page and is still coming, or got no answer.
    ctl.nav.borrow_mut().history[0].route = Route::OutsideArtist(scene::mbid(1).as_str().into());
    ctl.apply_page(beyond::artist(ON, &scene::artist(1, "Brindle Hollow"), Vec::new(), Beside::default(), None), 0.0);
    ctl.nav.borrow_mut().history[0].route = Route::Home;
    ctl.asks_more_changed();
    assert_eq!(shelves(), Vec::<String>::new(), "the page that was left gets no shelf");
    page.leave();
    assert_eq!(shelves(), [SUGGESTED_TITLE]);
    scene::end(false);
    ctl.asking_changed();
    assert_eq!(shelves(), Vec::<String>::new(), "another account's are not shown");
    events.finish();
}

/// A made-up account signed in at `ctl`.
fn somebody(ctl: &Controller) -> crate::sync::shared::Entry {
    use nexus_core::nexus::{account::{AccountId, DeviceId}, proto::BackendId};
    let scope = nexus_core::nexus::write::Scope {
        backend: BackendId::from_bytes([1; 16]), account: AccountId::new(1).unwrap(), device: DeviceId::new(2).unwrap(), restore: 1,
    };
    crate::sync::shared::Entry::inspect(&ctl.paths.settings, scope, 1)
}

/// An album played today went on standing under "It's been a while", on the same Home as under
/// "Recently played", for as long as this PC's copy of the library was: up to a day.
#[test]
fn an_album_played_since_is_not_a_while_ago() {
    let _loop = test_loop::take();
    let page = Page::new("nexus-been-a-while");
    let ctl = &page.ctl;
    page.leave();
    let now = chrono::Utc::now().timestamp();
    let long_ago = chrono::DateTime::from_timestamp(now - 60 * 24 * 3600, 0).unwrap().to_rfc3339();
    let titles = ["Long Hours", "Tides", "Paper Lanterns", "Cartography of Rain"];
    let song = |title: &str| crate::subsonic::Song { id: format!("song:recording:{title}"), album_id: title.into(), played: long_ago.clone(), ..Default::default() };
    crate::search::set_current(Some(crate::search::Index::new(crate::search::Library { songs: titles.map(song).to_vec(), ..Default::default() })));
    let often: Vec<_> = titles.iter().map(|title| pages::CardData { id: (*title).into(), title: (*title).into(), subtitle: "Slow Signal".into(), ..Default::default() }).collect();
    let home = PageData {
        title: "Good evening".into(), often: often.clone(),
        shelves: vec![pages::ShelfData { title: "Most played".into(), route: "albums:4".into(), cards: often, ..Default::default() }], ..Default::default()
    };
    let shelves = || ctl.ui.global::<ui::View>().get_shelves().iter().map(|shelf| shelf.title.to_string()).collect::<Vec<_>>();
    let played = |title: &str| crate::config::Played { song: song(title), at: now };

    ctl.apply_page(home.clone(), 0.0);
    page.settle();
    page.picture("been-a-while");
    assert_eq!(shelves(), ["Most played", "It's been a while"]);
    // At a start Recently played comes from the server when Home is on screen: another device's play,
    // which this PC's own list never has. (Somebody is signed in: only then is the server's list used.)
    ctl.install_shared_profile(Some((somebody(ctl), Err(std::io::Error::other("no choices are needed here")))));
    ctl.took_recent((1, std::sync::Arc::new(vec![played("Tides")])));
    assert!(ctl.history.borrow().is_empty());
    assert_eq!(shelves(), ["Most played"]);
    // A later answer moves nothing under the pointer.
    ctl.took_recent((2, Default::default()));
    assert_eq!(shelves(), ["Most played"]);
    // Home as it was kept is shown again by the plays of now.
    ctl.apply_page(home.clone(), 0.0);
    assert_eq!(shelves(), ["Most played", "It's been a while"]);
    // This PC's own play, which the server's list needn't have yet.
    ctl.history.replace(vec![played("Long Hours")]);
    // Staying on Home over a library look must not take an album or the row out under the pointer.
    let refresh = ctl.asking.known.borrow_mut().library_started();
    ctl.library_looked_after(refresh, true);
    assert_eq!(shelves(), ["Most played", "It's been a while"]);
    // Nor when Home already has "Made for you" and the copy has played songs for mixes.
    let mut with_mixes = titles.map(song).to_vec();
    with_mixes.extend((1..=10).map(|n| crate::subsonic::Song {
        id: format!("song:recording:played-{n}"), title: format!("Played {n}"), play_count: 5, ..Default::default()
    }));
    crate::search::set_current(Some(crate::search::Index::new(crate::search::Library { songs: with_mixes, ..Default::default() })));
    ctl.history.replace(Vec::new());
    ctl.apply_page(home.clone(), 0.0);
    assert_eq!(shelves(), ["Made for you", "Most played", "It's been a while"]);
    ctl.history.replace(vec![played("Long Hours")]);
    let refresh = ctl.asking.known.borrow_mut().library_started();
    ctl.library_looked_after(refresh, true);
    assert_eq!(shelves(), ["Made for you", "Most played", "It's been a while"]);
    // Opening Home anew reflects this PC's own play.
    ctl.apply_page(home, 0.0);
    assert_eq!(shelves(), ["Made for you", "Most played"]);

    ctl.discard_shared_recent();
    ctl.history.replace(Vec::new());
    ctl.sync_history();
    crate::search::set_current(None);
}

/// A1's V17: Offline mode off while the server was away, and the server back 20 s later. Whether
/// Requests are there was asked once, and then not for five minutes: a search showed the library
/// only. (Five seconds of this are core's first wait.)
#[test]
fn whether_requests_are_there_is_asked_again_soon_after_no_answer() {
    use std::sync::atomic::{AtomicU32, Ordering};
    let events = test_loop::take();
    let page = Page::new("nexus-asks-status-again");
    let ctl = &page.ctl;
    page.leave();
    let asked = std::sync::Arc::new(AtomicU32::new(0));
    let count = asked.clone();
    // Away at the first, there from the second on.
    let _scene = scene::server(move |call| match call {
        Call::Status if count.fetch_add(1, Ordering::SeqCst) == 0 => Answer::Refused { reason: asks::Refusal::Unreachable },
        Call::Status => Answer::Status { on: true, reachable: true },
        Call::Mine { .. } => Answer::Mine { rows: Vec::new(), more: false },
        _ => Answer::Refused { reason: asks::Refusal::Busy },
    });
    crate::app_nexus_calls::TEST_LYRICS.set(Some((scene::who(), false)));
    assert!(ctl.requests_window_visible());
    crate::requests::refresh();
    // The window's own tick, for as long as `until` is not so.
    let ticks = |least: Duration, most: Duration, until: &dyn Fn() -> bool| {
        let began = Instant::now();
        while began.elapsed() < least || (!until() && began.elapsed() < most) {
            if let Ok(job) = events.jobs.recv_timeout(Duration::from_millis(50)) { job(); }
            ctl.tick_requests();
        }
        began.elapsed()
    };
    let took = ticks(Duration::ZERO, Duration::from_secs(12), &|| asked.load(Ordering::SeqCst) > 1);
    let times = asked.load(Ordering::SeqCst);
    // An answer ends it.
    ticks(Duration::from_secs(1), Duration::from_secs(1), &|| true);
    let after = asked.load(Ordering::SeqCst);
    crate::app_nexus_calls::TEST_LYRICS.set(None);
    crate::requests::refresh();
    assert_eq!((times, after), (2, 2), "asked again once, {took:?} after the first");
    assert!(took >= Duration::from_secs(4), "and not at once: {took:?}");
    events.finish();
}

/// Navidrome made every playlist a picture of its covers; Aurral has one only of a playlist that
/// was given one there, and the others stood in the side bar with the plain sign.
#[test]
fn playlists_have_a_picture_of_their_first_covers() {
    use crate::subsonic::{Playlist, fake};
    let events = test_loop::take();
    let page = Page::new("nexus-playlist-pictures");
    let ctl = &page.ctl;
    page.leave();
    let colour = |id: &str| match id {
        "red" => Some([190, 60, 50]),
        "green" => Some([60, 140, 90]),
        "blue" => Some([50, 90, 170]),
        "sand" => Some([210, 180, 120]),
        "art-playlist" => Some([120, 40, 140]),
        _ => None,
    };
    // A flow put in another order on another device, with as many songs of the same length.
    let moved = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let read = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let (now_moved, seen) = (moved.clone(), read.clone());
    let songs = |id: &str| match id {
        "shared:winter" => &["red", "red", "green", "blue", "sand", "red"][..],
        "flow:new" => &["green", "sand"][..],
        "shared:one" => &["blue", "blue"][..],
        _ => &[][..],
    };
    let entries = move |id: &str| songs(id).iter().enumerate()
        .map(|(n, cover)| format!(r#"{{"id":"song:{n}","title":"Song {n}","artist":"Slow Signal","album":"Tides","duration":200,"size":1,"coverArt":"{cover}"}}"#)).collect::<Vec<_>>();
    let music = fake::server(move |target, _, stream| {
        let id = target.split(['?', '&']).find_map(|part| part.strip_prefix("id=")).unwrap_or_default().replace("%3A", ":");
        if target.starts_with("/rest/getPlaylist?") {
            let (mut entries, mut changed) = (entries(&id), "first");
            if id == "flow:new" && now_moved.load(std::sync::atomic::Ordering::SeqCst) {
                entries.reverse();
                changed = "second";
            }
            seen.lock().unwrap().push(id.clone());
            return fake::ok(stream, &format!(r#""playlist":{{"id":"{id}","name":"Winter","coverArt":"{id}","changed":"{changed}","songCount":{},"entry":[{}]}}"#, entries.len(), entries.join(",")));
        }
        match colour(&id) {
            Some(colour) if target.starts_with("/rest/getCoverArt") => fake::picture(stream, colour),
            _ => fake::failed(stream, 70),
        }
    });
    ctl.set_test_client(crate::subsonic::Client::new(&music, "fixture", "fixture"));
    ctl.ui.global::<ui::Covers>().on_get(|id, edge, old, _| crate::controller::with(|ctl| ctl.covers.get(ctl, &id, edge, old)).unwrap_or_default());
    let list = |given: &str| [("shared:winter", "Winter", "shared:winter"), ("flow:new", "New for you", "flow:new"), ("shared:one", "One album", "shared:one"), ("shared:none", "Nothing yet", "shared:none"), ("shared:given", "Given one", given)]
        .map(|(id, name, cover)| Playlist { id: id.into(), name: name.into(), cover_art: cover.into(), song_count: songs(id).len() as u32, changed: "first".into(), ..Default::default() }).to_vec();
    ctl.playlists_arrived(list("art-playlist"));
    // The colours in the four places, or nothing for the plain sign.
    let shown = |id: &str| {
        let picture = ctl.covers.get(ctl, id, 64, 48).to_rgba8()?;
        let (width, height) = (picture.width(), picture.height());
        Some([(1, 1), (3, 1), (1, 3), (3, 3)].map(|(x, y)| {
            let pixel = picture.as_slice()[(y * height / 4 * width + x * width / 4) as usize];
            [pixel.r, pixel.g, pixel.b]
        }))
    };
    let expected = |covers: [&str; 4]| Some(covers.map(|cover| colour(cover).unwrap()));
    let run = |what: &str, until: &dyn Fn() -> bool| {
        let end = Instant::now() + Duration::from_secs(10);
        while !until() {
            events.jobs.recv_timeout(end.saturating_duration_since(Instant::now())).unwrap_or_else(|_| panic!("{what}"))();
        }
    };
    let winter = expected(["red", "green", "blue", "sand"]);
    run("the pictures are drawn", &|| {
        shown("shared:winter") == winter && shown("flow:new") == expected(["green", "sand", "sand", "green"])
            && shown("shared:one") == expected(["blue"; 4]) && shown("art-playlist") == expected(["art-playlist"; 4])
    });
    assert_eq!(shown("shared:none"), None);

    // On its page, and in the side bar beside it.
    ctl.navigate(Route::Playlist("shared:winter".into()));
    let view = ctl.ui.global::<ui::View>();
    run("its page is read", &|| !view.get_loading() && view.get_title() == "Winter" && ctl.kept_list("playlist:shared:winter").is_some());
    for _ in 0..4 {
        page.settle();
        while let Ok(job) = events.jobs.recv_timeout(Duration::from_millis(150)) { job(); }
    }
    page.picture("playlist-pictures");

    // Another order, as the next list of playlists tells: only that one is read again.
    let before = read.lock().unwrap().iter().filter(|id| *id == "shared:one").count();
    moved.store(true, std::sync::atomic::Ordering::SeqCst);
    let mut listed = list("art-playlist");
    listed[1].changed = "second".into();
    ctl.playlists_arrived(listed.clone());
    run("another order made elsewhere", &|| shown("flow:new") == expected(["sand", "green", "green", "sand"]) && shown("shared:one").is_some());
    let reads = read.lock().unwrap().iter().filter(|id| *id == "flow:new").count();
    ctl.playlists_arrived(listed);
    while let Ok(job) = events.jobs.recv_timeout(Duration::from_millis(150)) { job(); shown("flow:new"); shown("shared:one"); }
    let of = |wanted: &str| read.lock().unwrap().iter().filter(|id| *id == wanted).count();
    assert_eq!((of("flow:new"), of("shared:one")), (reads, before), "and none again that is as it was");

    // The songs that had the first cover are taken out here: it is drawn again, without a gap.
    let red = [0, 1, 5].map(|n| (format!("song:{n}"), 0)).to_vec();
    ctl.playlist_edited_here("shared:winter", crate::controller::own_lists::ListEdit::Remove(red));
    assert_eq!(shown("shared:winter"), winter);
    let without = expected(["green", "blue", "sand", "green"]);
    run("it is drawn again", &|| { let now = shown("shared:winter"); assert!(now.is_some()); now == without });
    // And the last ones: the plain sign.
    ctl.playlist_edited_here("shared:winter", crate::controller::own_lists::ListEdit::Remove([2, 3, 4].map(|n| (format!("song:{n}"), 0)).to_vec()));
    run("nothing is left to draw", &|| shown("shared:winter").is_none());
    events.finish();
}

/// All albums, scrolled through from the first to the last while the pictures are slow to come: only
/// what is on screen at the end is fetched, and one that was scrolled past when it is seen again.
#[test]
fn pictures_scrolled_past_are_not_fetched() {
    use std::cell::RefCell;
    use std::collections::HashSet;
    use std::sync::{Arc, Mutex};
    use crate::subsonic::fake;
    let events = test_loop::take();
    let page = Page::new("nexus-pictures-past");
    let ctl = &page.ctl;
    page.leave();
    // What was asked for, and how many answers may be given yet.
    let state = Arc::new(Mutex::new((Vec::<String>::new(), 0_usize)));
    let served = state.clone();
    let music = fake::server(move |target, _, stream| {
        if !target.starts_with("/rest/getCoverArt") { return fake::ok(stream, ""); }
        let id = target.split(['?', '&']).find_map(|part| part.strip_prefix("id=")).unwrap_or_default().to_string();
        served.lock().unwrap().0.push(id);
        let end = Instant::now() + Duration::from_secs(60);
        loop {
            let mut state = served.lock().unwrap();
            if state.1 > 0 { state.1 -= 1; break; }
            drop(state);
            if Instant::now() > end { return; }
            std::thread::sleep(Duration::from_millis(2));
        }
        fake::picture(stream, [90, 120, 60]);
    });
    ctl.set_test_client(crate::subsonic::Client::new(&music, "fixture", "fixture"));
    let drawn = Rc::new(RefCell::new(HashSet::<String>::new()));
    let drawing = drawn.clone();
    let covers = ctl.ui.global::<ui::Covers>();
    covers.on_get(move |id, edge, old, _| {
        if id.starts_with("al-") { drawing.borrow_mut().insert(id.to_string()); }
        crate::controller::with(|ctl| ctl.covers.get(ctl, &id, edge, old)).unwrap_or_default()
    });
    let on_screen = || {
        drawn.borrow_mut().clear();
        covers.set_rev(covers.get_rev().wrapping_add(1));
        page.settle();
        drawn.borrow().clone()
    };
    let asked = || state.lock().unwrap().0.iter().cloned().collect::<HashSet<_>>();

    let rows: Vec<_> = (0..120).map(|row| ui::CardRow {
        cards: slint::ModelRc::new(slint::VecModel::from((0..3).map(|n| ui::Card { cover: format!("al-{}", row * 3 + n).into(), title: "Album".into(), ..Default::default() }).collect::<Vec<_>>())),
    }).collect();
    let view = ctl.ui.global::<ui::View>();
    view.set_empty("".into());
    view.set_grid(slint::ModelRc::new(slint::VecModel::from(rows)));
    ctl.ui.global::<ui::App>().set_page(ui::Page::Grid);
    page.settle();
    drawn.borrow_mut().clear();
    for step in 0..40 {
        view.set_scroll_y(-300.0 * step as f32);
        page.settle();
    }
    let passed = drawn.borrow().clone();
    let last = on_screen();
    assert!(!last.is_empty() && passed.len() > last.len() + 60, "{} were on screen, {} still are", passed.len(), last.len());

    // They come one by one, and the window is drawn between them.
    let end = Instant::now() + Duration::from_secs(20);
    while !last.is_subset(&asked()) {
        assert!(Instant::now() < end, "what is on screen didn't come");
        state.lock().unwrap().1 += 1;
        if let Ok(job) = events.jobs.recv_timeout(Duration::from_secs(1)) { job(); }
        std::thread::sleep(Duration::from_millis(45));
        page.settle();
    }
    state.lock().unwrap().1 = usize::MAX / 2;
    events.rest(ctl);
    // (The first six were under way before anything was scrolled past.)
    let now = asked();
    assert!(now.len() <= last.len() + 12, "{} were fetched for {} on screen", now.len(), last.len());

    // Seen again: fetched then.
    view.set_scroll_y(-3_000.0);
    let again = on_screen();
    assert!(again.iter().any(|id| !now.contains(id)));
    events.rest(ctl);
    page.settle();
    assert!(again.is_subset(&asked()), "seen again, and not fetched");
    events.finish();
}

/// Failed NotAllowed and Unclear albums are excluded from the artist prompt and named as skipped,
/// and their context menu leads to Requests instead of offering Try again.
#[test]
fn artist_batch_skips_non_retryable_albums_and_names_them() {
    let _loop = test_loop::take();
    let page = Page::new("nexus-asks-s3-skipped");
    let ctl = &page.ctl;
    let _scene = scene::server(|call| match call {
        Call::Mine { .. } => Answer::Mine { rows: Vec::new(), more: false },
        other => panic!("{other:?}"),
    });
    let unclear_album = scene::album(101, "Lanterns");
    let retryable_album = scene::album(102, "Marsh Bell");
    let fresh_album = scene::album(103, "Tides");
    let rows = vec![
        Row { why: Some(asks::Why::NotFound), ..scene::row(2, What::Album(retryable_album.album.clone()), State::Failed) }.with_buttons(),
        Row { why: Some(asks::Why::Unclear), ..scene::row(1, What::Album(unclear_album.album.clone()), State::Failed) }.with_buttons(),
    ];
    page.read(rows);
    page.leave();

    let artist = Route::OutsideArtist(scene::mbid(1).as_str().into());
    ctl.nav.borrow_mut().history[0].route = artist;
    ctl.apply_page(beyond::artist(ON, &scene::artist(1, "Brindle Hollow"), vec![unclear_album, retryable_album, fresh_album], Beside::default(), None), 0.0);
    assert_eq!(ctl.ui.global::<ui::View>().get_action(), "Request all 2 albums");

    ctl.open_outside_card_menu(scene::mbid(101).as_str(), 0.0, 0.0);
    let menu: Vec<String> = ctl.ui.global::<ui::Menu>().get_entries().iter().map(|entry| entry.label.to_string()).collect();
    assert_eq!(menu, ["Go to Requests", "Open album"]);

    ctl.prompt_request_all();
    let prompt = ctl.ui.global::<ui::Prompt>();
    assert_eq!(prompt.get_title(), "Request 2 albums by Brindle Hollow?");
    assert_eq!(prompt.get_message(), "Singles and EPs aren't included. Skipped (can't be tried again): “Lanterns”.");
    let Some(crate::actions::PromptAction::RequestAll { wants, .. }) = ctl.prompt.borrow_mut().take() else { panic!("expected RequestAll prompt") };
    assert_eq!(wants.iter().map(What::title).collect::<Vec<_>>(), ["Marsh Bell", "Tides"]);
}

/// A partial local album holds Play and shows "Updating your library" as soon as the server
/// says complete, until a post-arrival library refresh sees all expected tracks. When the
/// automatic refresh bound expires while still short, it shows "4 of 12 songs on this PC" and
/// keeps withholding album Play until a later library update brings the remaining tracks.
#[test]
fn a_partial_album_holds_play_until_post_arrival_refresh() {
    let _loop = test_loop::take();
    let page = Page::new("nexus-asks-s4-hold");
    let ctl = &page.ctl;
    let album_id = |n: u64| format!("album:release-group:{}", scene::mbid(n).as_str());
    let set_albums = |items: &[(u64, &str, u32)]| {
        let mut songs = Vec::new();
        let mut albums = Vec::new();
        for &(id_num, title, count) in items {
            let own = album_id(id_num);
            albums.push(crate::pages::CardData { kind: Kind::Album, id: own.clone(), title: title.into(), ..Default::default() });
            for n in 1..=count {
                songs.push(crate::subsonic::Song {
                    id: format!("song:recording:{}", scene::mbid(id_num * 100 + n as u64).as_str()),
                    title: format!("{title} {n}"),
                    album_id: own.clone(),
                    track: n,
                    ..Default::default()
                });
            }
        }
        crate::search::set_current(Some(crate::search::Index::new(crate::search::Library { songs, albums, ..Default::default() })));
    };
    let menu = || {
        ctl.open_track_menu(0, 0.0, 0.0);
        ctl.ui.global::<ui::Menu>().get_entries().iter().map(|entry| entry.label.to_string()).collect::<Vec<_>>()
    };

    // Case 1: 12 of 12 on the FIRST post-arrival refresh releases immediately, while a pre-arrival
    // refresh and an incomplete/scanning refresh do not.
    set_albums(&[(100, "Cartography of Rain", 4), (101, "Marsh Bell", 4), (102, "Tides", 4)]);
    let what = What::Album(scene::album(100, "Cartography of Rain").album);
    page.read(vec![Row { here: 4, of: 12, ..scene::row(1, what.clone(), State::Coming) }]);
    page.read(vec![Row { here: 12, of: 12, ..scene::row(1, what.clone(), State::Here) }]);

    let row = ctl.tracks_model.row_data(0).unwrap();
    assert_eq!(row.standing.as_str(), "Updating your library");
    assert!(!row.may_play, "must not offer Play for the old 4-song subset");
    assert_eq!(menu(), ["Go to album"], "menu withholds Play while updating but keeps Go to album");
    ctl.play_arrived(&what);
    assert!(ctl.playback.borrow().queue.is_empty(), "must not queue the old subset while updating");
    assert_eq!(page.note().0, "Updating your library");

    // Pre-arrival refresh and an incomplete/scanning refresh do not release Play.
    ctl.library_looked_after(0, true);
    let incomplete = ctl.asking.known.borrow_mut().library_started();
    ctl.library_looked_after(incomplete, false);
    let row = ctl.tracks_model.row_data(0).unwrap();
    assert_eq!((row.standing.as_str(), row.may_play), ("Updating your library", false));

    // First completed post-arrival refresh with all 12 songs releases Play immediately.
    set_albums(&[(100, "Cartography of Rain", 12), (101, "Marsh Bell", 4), (102, "Tides", 4)]);
    ctl.library_looked();
    let row = ctl.tracks_model.row_data(0).unwrap();
    assert_eq!((row.standing.as_str(), row.may_play), ("In your library", true));
    assert_eq!(menu(), ["Play", "Go to album"]);
    ctl.play_arrived(&what);
    assert_eq!(ctl.playback.borrow().queue.len(), 12);

    // Case 2: two unchanged post-arrival checks with 4 of 12 end automatic checking, say
    // "4 of 12 songs on this PC", and REFUSE to offer or run album Play until 12 arrive later.
    ctl.playback.borrow_mut().queue.clear();
    let short_what = What::Album(scene::album(101, "Marsh Bell").album);
    let short_row = Row { here: 12, of: 12, ..scene::row(2, short_what.clone(), State::Here) };
    page.read(vec![Row { here: 4, of: 12, ..scene::row(2, short_what.clone(), State::Coming) }]);
    page.read(vec![short_row.clone()]);
    ctl.library_looked();
    let row = ctl.tracks_model.row_data(0).unwrap();
    assert_eq!((row.standing.as_str(), row.may_play), ("Updating your library", false));

    // Second post-arrival check still sees 4 of 12: must NOT release Play for the old 4 songs.
    ctl.library_looked();
    let row = ctl.tracks_model.row_data(0).unwrap();
    assert_eq!((row.standing.as_str(), row.may_play), ("4 of 12 songs on this PC", false));
    assert_eq!(menu(), ["Go to album"], "short album withholds Play in menu too");
    ctl.request_row(0, RowPress::Play);
    assert!(ctl.playback.borrow().queue.is_empty(), "row Play must not queue short subset");
    ctl.play_arrived(&short_what);
    assert!(ctl.playback.borrow().queue.is_empty(), "direct Play must not queue short subset");
    assert_eq!(page.note().0, "4 of 12 songs on this PC");
    ctl.tell_arrived(&[short_row], &[]);
    assert_eq!(page.note().1, "", "arrival toast must not offer Play while short");

    // A later ordinary library update brings all 12 songs: Play unlocks automatically.
    set_albums(&[(100, "Cartography of Rain", 12), (101, "Marsh Bell", 12), (102, "Tides", 4)]);
    ctl.library_looked();
    let row = ctl.tracks_model.row_data(0).unwrap();
    assert_eq!((row.standing.as_str(), row.may_play), ("In your library", true));
    assert_eq!(menu(), ["Play", "Go to album"]);
    ctl.play_arrived(&short_what);
    assert_eq!(ctl.playback.borrow().queue.len(), 12);

    // Case 3: timeout bound (ALBUM_WAIT_MS) with album 102 seeded at 4 of 12 must NOT release Play.
    ctl.playback.borrow_mut().queue.clear();
    let stalled_what = What::Album(scene::album(102, "Tides").album);
    let stalled_row = Row { here: 12, of: 12, ..scene::row(3, stalled_what.clone(), State::Here) };
    page.read(vec![Row { here: 4, of: 12, ..scene::row(3, stalled_what.clone(), State::Coming) }]);
    page.read(vec![stalled_row.clone()]);
    assert_eq!(ctl.tracks_model.row_data(0).unwrap().standing.as_str(), "Updating your library");
    ctl.asking.clock_advance.set(asks::ALBUM_WAIT_MS + 1);
    ctl.look_when_due();
    let row = ctl.tracks_model.row_data(0).unwrap();
    assert_eq!((row.standing.as_str(), row.may_play), ("4 of 12 songs on this PC", false));
    assert_eq!(menu(), ["Go to album"], "timed-out short album withholds Play in menu");
    ctl.play_arrived(&stalled_what);
    assert!(ctl.playback.borrow().queue.is_empty(), "timed-out short album must not queue old subset");
    assert_eq!(page.note().0, "4 of 12 songs on this PC");
    ctl.tell_arrived(&[stalled_row], &[]);
    assert_eq!(page.note().1, "", "timed-out arrival toast must not offer Play while short");
    crate::search::set_current(None);
}

/// Song-only arrivals preserve the five-minute spacing of full library reads (unlike album
/// arrivals), and idle look_when_due ticks do not serialize kept playlist entries when nothing
/// has expired.
#[test]
fn song_only_arrivals_preserve_library_spacing_and_idle_ticks_do_not_reserialize_kept() {
    let _loop = test_loop::take();
    let page = Page::new("nexus-asks-s4-spacing");
    let ctl = &page.ctl;
    let _scene = scene::server(|call| match call {
        Call::Mine { .. } => Answer::Mine { rows: Vec::new(), more: false },
        other => panic!("{other:?}"),
    });
    ctl.asking_changed();
    page.read(vec![asked(1, State::Coming)]);
    ctl.look_for_arrivals(false);
    page.leave();

    // A recent post-sign-in library read sets the five-minute spacing window (the first read
    // after sign-in only marks `looked = true`; the next change read starts `APART_MS`).
    let mut reads = crate::search::Reads::default();
    reads.looked(0, true);
    reads.looked(1_000, true);
    ctl.library_reads.set(reads);
    assert!(ctl.library_reads.get().wait(2_000).is_some(), "spacing active before arrival");

    // Song-only arrival must NOT bypass the five-minute spacing.
    page.read(vec![asked(1, State::Here)]);
    ctl.look_for_arrivals(false);
    assert!(ctl.library_reads.get().wait(2_000).is_some(), "song-only arrival must keep five-minute spacing");
    // Pre-arrival library completion while waiting to tell a song also keeps the spacing.
    ctl.library_looked_after(0, true);
    assert!(ctl.library_reads.get().wait(2_000).is_some(), "song-only retry must keep five-minute spacing");

    // Idle look_when_due tick with no expired telling must NOT call keep() / reserialize kept.
    ctl.asking.kept.borrow_mut().as_mut().unwrap().written = b"sentinel".to_vec();
    ctl.look_when_due();
    assert_eq!(
        ctl.asking.kept.borrow().as_ref().unwrap().written.as_slice(),
        b"sentinel",
        "idle look_when_due tick must not reserialize kept"
    );

    // Past ALBUM_WAIT_MS while the five-minute deferral is still running, a song-only arrival
    // must NOT expire early with a play-less "is in your library" toast.
    ctl.asking.clock_advance.set(asks::ALBUM_WAIT_MS + 1);
    ctl.look_when_due();
    assert_eq!(
        page.note(),
        (String::new(), String::new()),
        "song-only arrival must stay silent during five-minute deferral past 60 s"
    );
    assert_eq!(
        ctl.asking.kept.borrow().as_ref().unwrap().written.as_slice(),
        b"sentinel",
        "song-only deferral past 60 s must not consume kept telling"
    );

    // Once the deferred library read finally completes with Song 1 indexed locally, the song is
    // announced once with its Play button.
    let arrived_song = crate::subsonic::Song {
        id: format!("song:recording:{}", scene::mbid(1).as_str()),
        title: "Song 1".into(),
        artist: "Saffron Pylon".into(),
        ..Default::default()
    };
    crate::search::set_current(Some(crate::search::Index::new(crate::search::Library {
        songs: vec![arrived_song],
        ..Default::default()
    })));
    ctl.library_looked();
    assert_eq!(
        page.note(),
        ("“Song 1” is in your library.".into(), "Play".into()),
        "song is announced once with Play when the deferred library copy lands"
    );
    assert_ne!(
        ctl.asking.kept.borrow().as_ref().unwrap().written.as_slice(),
        b"sentinel",
        "deferred song announcement updates kept"
    );
    ctl.asking.clock_advance.set(0);
    crate::search::set_current(None);

    // An album arrival DOES clear the five-minute spacing, and its stalled wait STILL expires at
    // ALBUM_WAIT_MS (album path unchanged).
    let album = What::Album(scene::album(100, "Cartography of Rain").album);
    page.read(vec![Row { here: 4, of: 12, ..scene::row(2, album.clone(), State::Coming) }]);
    ctl.look_for_arrivals(false);
    page.read(vec![Row { here: 12, of: 12, ..scene::row(2, album, State::Here) }]);
    ctl.look_for_arrivals(false);
    assert!(ctl.library_reads.get().wait(2_000).is_none(), "album arrival clears spacing");
    ctl.asking.kept.borrow_mut().as_mut().unwrap().written = b"album-sentinel".to_vec();
    ctl.asking.clock_advance.set(asks::ALBUM_WAIT_MS + 1);
    ctl.look_when_due();
    assert_ne!(
        ctl.asking.kept.borrow().as_ref().unwrap().written.as_slice(),
        b"album-sentinel",
        "album wait still expires at ALBUM_WAIT_MS"
    );
}

/// Spacing active: a song arrives (pending, silent), then an album arrives on the next Mine read.
/// The album clears the five-minute wait at once, the song is told once with Play when that read
/// lands, the album is told once with Play when all of its tracks arrive, and neither is told
/// twice or lost.
#[test]
fn album_arriving_while_song_is_deferred_clears_spacing_and_tells_both_once() {
    use std::sync::{Arc, Mutex};

    let events = test_loop::take();
    let page = Page::new("nexus-asks-s4-song-then-album");
    let ctl = &page.ctl;
    let rows = Arc::new(Mutex::new(Vec::<Row>::new()));
    let _scene = scene::server({
        let rows = rows.clone();
        move |call| match call {
            Call::Mine { .. } => Answer::Mine { rows: rows.lock().unwrap().clone(), more: false },
            other => panic!("{other:?}"),
        }
    });
    ctl.asking_changed();
    page.leave();

    let album_what = What::Album(scene::album(100, "Cartography of Rain").album);
    let album_id = format!("album:release-group:{}", scene::mbid(100).as_str());
    let set_library = |has_song: bool, album_tracks: u32| {
        let mut songs = Vec::new();
        if has_song {
            songs.push(crate::subsonic::Song {
                id: format!("song:recording:{}", scene::mbid(1).as_str()),
                title: "Song 1".into(),
                artist: "Brindle Hollow".into(),
                ..Default::default()
            });
        }
        for n in 1..=album_tracks {
            songs.push(crate::subsonic::Song {
                id: format!("song:recording:{}", scene::mbid(1000 + n as u64).as_str()),
                title: format!("Track {n}"),
                album_id: album_id.clone(),
                track: n,
                ..Default::default()
            });
        }
        let albums = vec![crate::pages::CardData { kind: Kind::Album, id: album_id.clone(), title: "Cartography of Rain".into(), ..Default::default() }];
        crate::search::set_current(Some(crate::search::Index::new(crate::search::Library { songs, albums, ..Default::default() })));
    };
    let mine = |next_rows: Vec<Row>| {
        *rows.lock().unwrap() = next_rows;
        ctl.look_at_requests();
        let end = Instant::now() + Duration::from_secs(5);
        while ctl.asking.known.borrow().look_in(ctl.asking_clock(), true, true).is_none() {
            events.jobs.recv_timeout(end.saturating_duration_since(Instant::now())).expect("mine did not finish")();
        }
    };
    let clear_note = || {
        ctl.asking.forget_note();
        ctl.ui.global::<ui::Toast>().set_visible(false);
    };

    // Initial state: 4 of 12 tracks locally, both Song 1 and Album 2 open, 5-min spacing active.
    set_library(false, 4);
    mine(vec![
        Row { here: 4, of: 12, ..scene::row(2, album_what.clone(), State::Coming) },
        asked(1, State::Coming),
    ]);
    let mut reads = crate::search::Reads::default();
    reads.looked(0, true);
    reads.looked(1_000, true);
    ctl.library_reads.set(reads);
    assert!(ctl.library_reads.get().wait(2_000).is_some(), "spacing active before arrivals");

    // 1. Song 1 arrives while five-minute spacing is active: stays pending, silent, spacing kept.
    mine(vec![
        Row { here: 4, of: 12, ..scene::row(2, album_what.clone(), State::Coming) },
        asked(1, State::Here),
    ]);
    assert!(ctl.library_reads.get().wait(2_000).is_some(), "song-only arrival keeps spacing");
    assert_eq!(page.note(), (String::new(), String::new()), "song-only arrival stays silent while deferred");

    // 2. Thirty seconds later, Album 2 arrives on the next Mine read: clears spacing at once.
    ctl.asking.clock_advance.set(30_000);
    mine(vec![
        Row { here: 12, of: 12, ..scene::row(2, album_what.clone(), State::Here) },
        asked(1, State::Here),
    ]);
    assert!(ctl.library_reads.get().wait(2_000).is_none(), "album arrival clears five-minute spacing at once");
    assert_eq!(page.note(), (String::new(), String::new()), "neither told before the library read lands");

    // 3. That library read lands with Song 1 indexed and Album 2 still at 4 of 12:
    //    Song 1 is told once with Play; Album 2 stays held and is not told yet.
    set_library(true, 4);
    ctl.library_looked();
    assert_eq!(page.note(), ("“Song 1” is in your library.".into(), "Play".into()), "song told once with Play");
    assert!(ctl.asking.known.borrow().album_updating_what(&album_what), "short album still held");
    clear_note();

    // 4. Follow-up library read lands with all 12 tracks of Album 2:
    //    Album 2 is told once with Play without waiting for another Mine read.
    set_library(true, 12);
    ctl.library_looked();
    assert_eq!(page.note(), ("“Cartography of Rain” is in your library.".into(), "Play".into()), "album told once with Play when whole");
    assert!(!ctl.asking.known.borrow().album_updating_what(&album_what));
    clear_note();

    // 5. Subsequent library and Mine reads tell neither Song 1 nor Album 2 a second time.
    ctl.library_looked();
    assert_eq!(page.note(), (String::new(), String::new()), "neither told twice on library read");
    mine(vec![
        Row { here: 12, of: 12, ..scene::row(2, album_what, State::Here) },
        asked(1, State::Here),
    ]);
    ctl.library_looked();
    assert_eq!(page.note(), (String::new(), String::new()), "neither told twice after another Mine");

    crate::search::set_current(None);
    events.finish();
}

/// A quiet second device (zero open rows, zero prior presses) refreshes stale marks when
/// returning to a cached search page or bringing an artist page back to the front.
#[test]
fn a_quiet_device_refreshes_marks_on_return() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    let events = test_loop::take();
    let page = Page::new("nexus-asks-s5-quiet");
    let ctl = &page.ctl;
    let rows = Arc::new(Mutex::new(Vec::<Row>::new()));
    let mines = Arc::new(AtomicUsize::new(0));
    let _scene = scene::server({
        let rows = rows.clone();
        let mines = mines.clone();
        move |call| match call {
            Call::Mine { .. } => {
                mines.fetch_add(1, Ordering::SeqCst);
                Answer::Mine { rows: rows.lock().unwrap().clone(), more: false }
            }
            other => panic!("{other:?}"),
        }
    });
    ctl.asking_changed();
    page.read(Vec::new());
    page.leave();
    let run = |what: &str, until: &dyn Fn() -> bool| {
        let end = Instant::now() + Duration::from_secs(5);
        while !until() {
            events.jobs.recv_timeout(end.saturating_duration_since(Instant::now())).unwrap_or_else(|_| panic!("{what}: {:?}", page.note()))();
        }
    };

    // Cached Search shows Song 2 as Free before another device requests it; fresh return does not call Mine.
    let found = asks::Found { looked: true, songs: vec![FoundSong { song: song(2, "Song 2"), have: false, year: None, picture: None }], ..Default::default() };
    let search_route = Route::Search("Song".into());
    ctl.remember(&search_route.cache_key(), Instant::now(), beyond::searched(&PageData::default(), ON, Ok(found), None));
    ctl.nav.borrow_mut().history[0].route = search_route.clone();
    ctl.show(search_route.clone(), 0.0, false, None);
    let mark = || ctl.ui.global::<ui::View>().get_offers().row_data(0).unwrap().mark;
    assert_eq!(mark(), ui::Offered::Free);
    assert_eq!(mines.load(Ordering::SeqCst), 0, "fresh return must not issue Mine");
    page.leave();

    // Another device requests Song 2 while this device is quiet; returning after STALE_MARKS_MS
    // issues one Mine and flips the mark from Free to Requested.
    *rows.lock().unwrap() = vec![asked(2, State::Waiting)];
    ctl.asking.clock_advance.set(asks::STALE_MARKS_MS + 1);
    ctl.nav.borrow_mut().history[0].route = search_route.clone();
    ctl.show(search_route.clone(), 0.0, false, None);
    run("stale search marks refreshed on return", &|| mark() == ui::Offered::Requested);
    assert_eq!(mines.load(Ordering::SeqCst), 1);

    // Returning again within STALE_MARKS_MS does not issue another Mine.
    page.leave();
    ctl.nav.borrow_mut().history[0].route = search_route.clone();
    ctl.show(search_route, 0.0, false, None);
    assert_eq!(mines.load(Ordering::SeqCst), 1);

    // Coming back to the front on an artist page after STALE_MARKS_MS issues one Mine and refreshes marks.
    let album = scene::album(101, "Lanterns");
    let artist_route = Route::OutsideArtist(scene::mbid(1).as_str().into());
    ctl.nav.borrow_mut().history[0].route = artist_route;
    ctl.apply_page(beyond::artist(ON, &scene::artist(1, "Brindle Hollow"), vec![album.clone()], Beside::default(), None), 0.0);
    assert_eq!(ctl.page.borrow().tail[0].cards[0].subtitle, "1998");
    *rows.lock().unwrap() = vec![scene::row(3, What::Album(album.album), State::Waiting), asked(2, State::Waiting)];
    ctl.asking.clock_advance.set(2 * asks::STALE_MARKS_MS + 2);
    ctl.came_to_front();
    run("stale artist marks refreshed on front", &|| ctl.page.borrow().tail[0].cards[0].subtitle == "1998 • Requested");
    assert_eq!(mines.load(Ordering::SeqCst), 2);
    events.finish();
}

/// Pressing an item that another device already requested reuses the open row and shows
/// "Already requested on this account." with Requests instead of offering immediate Take back.
#[test]
fn a_reused_open_row_offers_requests_instead_of_take_back() {
    let events = test_loop::take();
    let page = Page::new("nexus-asks-s5-reused");
    let ctl = &page.ctl;
    let _scene = scene::server(|call| match call {
        Call::Mine { .. } => Answer::Mine { rows: Vec::new(), more: false },
        Call::Ask { .. } => Answer::Row { row: asked(1, State::Waiting) },
        other => panic!("{other:?}"),
    });
    ctl.asking_changed();
    page.read(Vec::new());
    page.leave();
    let run = |what: &str, until: &dyn Fn() -> bool| {
        let end = Instant::now() + Duration::from_secs(5);
        while !until() {
            events.jobs.recv_timeout(end.saturating_duration_since(Instant::now())).unwrap_or_else(|_| panic!("{what}: {:?}", page.note()))();
        }
    };

    ctl.ask_for(What::Song(song(1, "Song 1")));
    run("reused press answered", &|| !page.note().0.is_empty());
    assert_eq!(page.note(), ("Already requested on this account.".into(), "Requests".into()));
    events.finish();
}

/// OL3: Home read before this PC's copy of the library arrives gets "Made for you" first, once,
/// when a copy with plays is in place; a kept Home that already has it gets no second.
#[test]
fn home_read_before_library_copy_gets_made_for_you_first_once() {
    let _loop = test_loop::take();
    crate::search::set_current(None);
    let page = Page::new("nexus-home-made-for-you");
    let ctl = &page.ctl;
    let shelves = || ctl.ui.global::<ui::View>().get_shelves().iter().map(|shelf| shelf.title.to_string()).collect::<Vec<_>>();
    let card = |kind: Kind, id: &str, title: &str| pages::CardData { kind, id: id.into(), title: title.into(), ..Default::default() };
    let shelf = |title: &str, cards: Vec<pages::CardData>| pages::ShelfData { title: title.into(), cards, ..Default::default() };

    // Home is opened and drawn before the library copy arrives: no "Made for you" yet.
    let home_without = || PageData {
        title: "Good evening".into(),
        shelves: vec![
            shelf("Recently added", vec![card(Kind::Album, "a1", "Drift")]),
            shelf("Recently played", vec![card(Kind::Album, "a2", "Tides")]),
        ],
        ..Default::default()
    };
    ctl.nav.borrow_mut().history[0].route = Route::Home;
    ctl.ui.global::<ui::App>().set_route("home".into());
    ctl.apply_page(home_without(), 0.0);
    assert_eq!(shelves(), ["Recently added", "Recently played"]);

    // First start: the library copy arrives with enough played songs to build "Made for you".
    let songs: Vec<crate::subsonic::Song> = (1..=12)
        .map(|n| crate::subsonic::Song {
            id: format!("song:recording:{}", scene::mbid(n).as_str()),
            title: format!("Song {n}"),
            artist: "Saffron Pylon".into(),
            play_count: 5,
            ..Default::default()
        })
        .collect();
    crate::search::set_current(Some(crate::search::Index::new(crate::search::Library { songs, ..Default::default() })));
    // The app calls `library_looked_after(library_gen, current)` even with Requests off and
    // even when `current` is false (copy not known to be whole).
    let refresh = ctl.asking.known.borrow_mut().library_started();
    ctl.library_looked_after(refresh, false);
    assert_eq!(shelves(), ["Made for you", "Recently added", "Recently played"], "Made for you appears first once the library copy arrives");
    // Drawing again does not duplicate it.
    ctl.redraw_suggested();
    let refresh = ctl.asking.known.borrow_mut().library_started();
    ctl.library_looked_after(refresh, true);
    assert_eq!(shelves(), ["Made for you", "Recently added", "Recently played"], "Made for you appears only once");

    // Reopening a cached Home that was saved before the copy arrived also gets "Made for you" first.
    ctl.apply_page(home_without(), 0.0);
    assert_eq!(shelves(), ["Made for you", "Recently added", "Recently played"]);

    // Guard: a kept Home that already has "Made for you" gets no second one and keeps its cards.
    let kept_home = PageData {
        title: "Good evening".into(),
        shelves: vec![
            shelf("Made for you", vec![card(Kind::Mix, "rule:7", "Evenings")]),
            shelf("Recently played", vec![card(Kind::Album, "a2", "Tides")]),
        ],
        ..Default::default()
    };
    ctl.apply_page(kept_home, 0.0);
    ctl.library_looked();
    ctl.redraw_suggested();
    assert_eq!(shelves(), ["Made for you", "Recently played"], "kept Home gets no second Made for you");
    let made_cards: Vec<String> = ctl.page.borrow().shelves[0].cards.iter().map(|card| card.title.clone()).collect();
    assert_eq!(made_cards, ["Evenings"], "existing Made for you cards stay untouched");

    // Guard: non-Home pages never get a "Made for you" shelf inserted.
    ctl.nav.borrow_mut().history[0].route = Route::Search(String::new());
    ctl.apply_page(PageData { title: "Search".into(), shelves: vec![shelf("Browse by genre", vec![card(Kind::Genre, "Rock", "Rock")])], ..Default::default() }, 0.0);
    assert_eq!(shelves(), ["Browse by genre"]);

    crate::search::set_current(None);
}

/// BA5: when a press reply is lost and a repeat of the same request ID returns `State::Here`
/// (with `of: 12`) before `Mine` runs, while this PC's copy still holds only 4 of 12 tracks,
/// "already in your library" must NOT offer Play for the old 4-song subset.
#[test]
fn repeated_press_returning_here_withholds_play_while_local_album_is_short() {
    use std::sync::{Arc, Mutex};

    let events = test_loop::take();
    let page = Page::new("nexus-asks-ba5");
    let ctl = &page.ctl;
    let album_id = |n: u64| format!("album:release-group:{}", scene::mbid(n).as_str());
    let set_albums = |items: &[(u64, &str, u32)]| {
        let mut songs = Vec::new();
        let mut albums = Vec::new();
        for &(id_num, title, count) in items {
            let own = album_id(id_num);
            albums.push(crate::pages::CardData { kind: Kind::Album, id: own.clone(), title: title.into(), ..Default::default() });
            for n in 1..=count {
                songs.push(crate::subsonic::Song {
                    id: format!("song:recording:{}", scene::mbid(id_num * 100 + n as u64).as_str()),
                    title: format!("{title} {n}"),
                    album_id: own.clone(),
                    track: n,
                    ..Default::default()
                });
            }
        }
        crate::search::set_current(Some(crate::search::Index::new(crate::search::Library { songs, albums, ..Default::default() })));
    };

    let short_album = What::Album(scene::album(100, "Cartography of Rain").album);
    let full_album = What::Album(scene::album(101, "Marsh Bell").album);
    set_albums(&[(100, "Cartography of Rain", 4), (101, "Marsh Bell", 12)]);

    let seen_ids: Arc<Mutex<Vec<RequestId>>> = Arc::new(Mutex::new(Vec::new()));
    let ids = seen_ids.clone();
    let short_for_server = short_album.clone();
    let full_for_server = full_album.clone();
    let _scene = scene::server(move |call| match call {
        Call::Mine { .. } => Answer::Mine { rows: Vec::new(), more: false },
        Call::Ask { request_id, what } if what.same(&short_for_server) => {
            let mut seen = ids.lock().unwrap();
            seen.push(request_id);
            if seen.len() == 1 {
                // First reply is lost while the server still takes the request.
                scene::end(true);
                return Answer::Row { row: Row { here: 4, of: 12, ..scene::row(1, short_for_server.clone(), State::Coming) } };
            }
            // Repeated press with the same request ID after arrival, before Mine has seen it.
            Answer::Row { row: Row { here: 12, of: 12, ..scene::row(1, short_for_server.clone(), State::Here) } }
        }
        Call::Ask { what, .. } if what.same(&full_for_server) => {
            Answer::Row { row: Row { here: 12, of: 12, ..scene::row(2, full_for_server.clone(), State::Here) } }
        }
        other => panic!("{other:?}"),
    });
    ctl.asking_changed();
    page.read(Vec::new());
    page.leave();

    let run = |what: &str, until: &dyn Fn() -> bool| {
        let end = Instant::now() + Duration::from_secs(5);
        while !until() {
            events.jobs.recv_timeout(end.saturating_duration_since(Instant::now())).unwrap_or_else(|_| panic!("{what}: {:?}", page.note()))();
        }
    };

    // 1. First press loses its reply.
    ctl.ask_for(short_album.clone());
    run("first press failed", &|| !page.note().0.is_empty());
    assert_eq!(page.note().0, "Couldn't ask for “Cartography of Rain”. Try again.");

    // 2. Same connection resumes and the person repeats the press; server returns Here (of: 12)
    //    while local library still has 4 of 12 songs. Must NOT offer Play.
    scene::resume(ON);
    ctl.toast("");
    ctl.ask_for(short_album.clone());
    run("repeated press answered Here", &|| !page.note().0.is_empty());
    {
        let seen = seen_ids.lock().unwrap();
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0], seen[1], "repeated press reused the same request ID");
    }
    assert_eq!(page.note(), ("“Cartography of Rain” is already in your library.".into(), String::new()), "must not offer Play while 4 of 12");

    // Pressing again before Mine (Mark::Here path) also withholds Play while still 4 of 12.
    ctl.toast("");
    ctl.ask_for(short_album.clone());
    assert_eq!(page.note(), ("“Cartography of Rain” is already in your library.".into(), String::new()), "subsequent Mark::Here press must still withhold Play while short");
    ctl.play_arrived(&short_album);
    assert!(ctl.playback.borrow().queue.is_empty(), "direct Play must not queue the 4-song subset");
    assert_eq!(page.note().0, "4 of 12 songs on this PC");

    // 3. Control: an album that already has 12 of 12 locally DOES offer Play.
    ctl.toast("");
    ctl.ask_for(full_album.clone());
    run("full album answered Here", &|| !page.note().0.is_empty());
    assert_eq!(page.note(), ("“Marsh Bell” is already in your library.".into(), "Play".into()));

    // 4. Once the local copy updates to all 12 songs of the first album, Play is offered.
    set_albums(&[(100, "Cartography of Rain", 12), (101, "Marsh Bell", 12)]);
    ctl.toast("");
    ctl.ask_for(short_album.clone());
    assert_eq!(page.note(), ("“Cartography of Rain” is already in your library.".into(), "Play".into()));

    events.finish();
    crate::search::set_current(None);
}

/// REQ-HEART-WIN (RH-1): a song is already in this PC's copy of the library, a heart moves the
/// server's `lastModified` with the same recording count, and the request then arrives as Here.
/// The post-arrival library look must count as refreshed for arrivals and announce the song.
#[test]
fn heart_moving_server_time_does_not_hold_back_arrived_song_toast() {
    use nexus_core::library::Stamp;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    let events = test_loop::take();
    let page = Page::new("nexus-asks-req-heart-song");
    let ctl = &page.ctl;
    let changed = Arc::new(AtomicU64::new(1_000));
    let served_changed = changed.clone();
    let address = crate::subsonic::fake::server(move |target, _, stream| {
        if target.starts_with("/rest/getScanStatus") {
            crate::subsonic::fake::ok(stream, r#""scanStatus":{"scanning":false,"count":1}"#);
        } else if target.starts_with("/rest/getIndexes") {
            let ms = served_changed.load(Ordering::Relaxed);
            crate::subsonic::fake::ok(stream, &format!(r#""indexes":{{"ignoredArticles":"The","lastModified":{ms}}}"#));
        } else {
            crate::subsonic::fake::ok(stream, "");
        }
    });
    ctl.set_test_client(crate::subsonic::Client::new(&address, "walker", "made-up"));
    let _scene = scene::server(|call| match call {
        Call::Mine { .. } => Answer::Mine { rows: Vec::new(), more: false },
        other => panic!("{other:?}"),
    });
    ctl.asking_changed();

    let asked_song = song(1, "Song 1");
    let local_song = crate::subsonic::Song {
        id: format!("song:recording:{}", asked_song.recording_id.as_ref().unwrap().as_str()),
        title: "Song 1".into(),
        artist: "Brindle Hollow".into(),
        album: "Cartography of Rain".into(),
        album_id: "own".into(),
        size: 1,
        ..Default::default()
    };
    crate::search::set_current(Some(crate::search::Index::new(crate::search::Library {
        songs: vec![local_song],
        stamp: Stamp { count: 1, changed_ms: 1_000 },
        fetched: chrono::Utc::now().timestamp(),
        ..Default::default()
    })));

    page.read(vec![asked(1, State::Coming)]);
    ctl.look_for_arrivals(false);
    page.leave();

    // A heart moves the server's lastModified while the recording count stays 1.
    changed.store(2_000, Ordering::Relaxed);

    // The song arrives as Here; the look must announce it at once instead of stalling on Unsure.
    page.read(vec![asked(1, State::Here)]);
    ctl.look_for_arrivals(false);
    events.rest(ctl);
    page.settle();

    assert_eq!(
        page.note(),
        ("“Song 1” is in your library.".into(), "Play".into()),
        "heart moving server time must not hold back the arrival sentence"
    );

    events.finish();
    crate::search::set_current(None);
}

/// REQ-HEART-WIN (RH-2): an album's songs are already in this PC's copy of the library, a heart
/// moves the server's `lastModified` with the same recording count, and the request arrives as
/// Here. Play must not be held behind "Updating your library" for 60 s; while the server is
/// actively scanning, Play still stays held until the scan finishes.
#[test]
fn heart_moving_server_time_does_not_hold_back_arrived_album_play() {
    use nexus_core::library::Stamp;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    let events = test_loop::take();
    let page = Page::new("nexus-asks-req-heart-album");
    let ctl = &page.ctl;
    let changed = Arc::new(AtomicU64::new(1_000));
    let scanning = Arc::new(AtomicBool::new(false));
    let (served_changed, served_scanning) = (changed.clone(), scanning.clone());
    let address = crate::subsonic::fake::server(move |target, _, stream| {
        if target.starts_with("/rest/getScanStatus") {
            let scan = served_scanning.load(Ordering::Relaxed);
            crate::subsonic::fake::ok(stream, &format!(r#""scanStatus":{{"scanning":{scan},"count":6}}"#));
        } else if target.starts_with("/rest/getIndexes") {
            let ms = served_changed.load(Ordering::Relaxed);
            crate::subsonic::fake::ok(stream, &format!(r#""indexes":{{"ignoredArticles":"The","lastModified":{ms}}}"#));
        } else {
            crate::subsonic::fake::ok(stream, "");
        }
    });
    ctl.set_test_client(crate::subsonic::Client::new(&address, "walker", "made-up"));
    let _scene = scene::server(|call| match call {
        Call::Mine { .. } => Answer::Mine { rows: Vec::new(), more: false },
        other => panic!("{other:?}"),
    });
    ctl.asking_changed();

    let album_id = |n: u64| format!("album:release-group:{}", scene::mbid(n).as_str());
    let mut songs = Vec::new();
    let mut albums = Vec::new();
    for &(id_num, title) in &[(100u64, "Cartography of Rain"), (101u64, "Marsh Bell")] {
        let own = album_id(id_num);
        albums.push(crate::pages::CardData { kind: Kind::Album, id: own.clone(), title: title.into(), ..Default::default() });
        for n in 1..=3u32 {
            songs.push(crate::subsonic::Song {
                id: format!("song:recording:{}", scene::mbid(id_num * 100 + n as u64).as_str()),
                title: format!("{title} {n}"),
                album_id: own.clone(),
                track: n,
                ..Default::default()
            });
        }
    }
    crate::search::set_current(Some(crate::search::Index::new(crate::search::Library {
        songs,
        albums,
        stamp: Stamp { count: 6, changed_ms: 1_000 },
        fetched: chrono::Utc::now().timestamp(),
        ..Default::default()
    })));

    // Album 100: all 3 songs are in the copy, heart moves server time to 2_000 (count still 6).
    let what = What::Album(scene::album(100, "Cartography of Rain").album);
    page.read(vec![Row { here: 0, of: 3, ..scene::row(1, what.clone(), State::Coming) }]);
    ctl.look_for_arrivals(false);
    changed.store(2_000, Ordering::Relaxed);
    page.read(vec![Row { here: 3, of: 3, ..scene::row(1, what.clone(), State::Here) }]);
    ctl.look_for_arrivals(false);
    events.rest(ctl);
    page.settle();

    let row = ctl.tracks_model.row_data(0).unwrap();
    assert_eq!(
        (row.standing.as_str(), row.may_play),
        ("In your library", true),
        "album Play must not be held behind Updating your library when only server time moved"
    );
    assert!(ctl.playable(&what));
    assert_eq!(page.note(), ("“Cartography of Rain” is in your library.".into(), "Play".into()));

    // Guard: while the server is scanning, Play still stays held until scanning ends.
    ctl.toast("");
    let what2 = What::Album(scene::album(101, "Marsh Bell").album);
    page.read(vec![Row { here: 0, of: 3, ..scene::row(2, what2.clone(), State::Coming) }]);
    ctl.look_for_arrivals(false);
    scanning.store(true, Ordering::Relaxed);
    changed.store(3_000, Ordering::Relaxed);
    page.read(vec![Row { here: 3, of: 3, ..scene::row(2, what2.clone(), State::Here) }]);
    ctl.look_for_arrivals(false);
    events.rest(ctl);
    page.settle();

    let row = ctl.tracks_model.row_data(0).unwrap();
    assert_eq!((row.standing.as_str(), row.may_play), ("Updating your library", false), "scanning must still hold Play");
    assert_eq!(page.note(), (String::new(), String::new()));

    // Once scanning finishes (still with moved server time and same count), the next look unlocks Play.
    scanning.store(false, Ordering::Relaxed);
    ctl.load_library();
    events.rest(ctl);
    page.settle();

    let row = ctl.tracks_model.row_data(0).unwrap();
    assert_eq!((row.standing.as_str(), row.may_play), ("In your library", true));
    assert_eq!(page.note(), ("“Marsh Bell” is in your library.".into(), "Play".into()));

    events.finish();
    crate::search::set_current(None);
}

/// ARRIVAL-READ: a requested song arrives while the server swapped one song for another (same
/// recording count, moved `lastModified`), so this PC's copy lacks it. The arrival look reads the
/// library once and offers Play immediately instead of leaving the song without Play until the
/// hour; pressing an unplayable arrived row does the same.
#[test]
fn swapped_song_arrival_reads_library_once_and_offers_play() {
    use nexus_core::library::Stamp;
    use std::sync::{Arc, Mutex};
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

    let events = test_loop::take();
    let page = Page::new("nexus-asks-arrival-read-swap");
    let ctl = &page.ctl;
    let make_song = |n: u64, title: &str| crate::subsonic::Song {
        id: format!("song:recording:{}", scene::mbid(n).as_str()),
        title: title.into(),
        artist: "Brindle Hollow".into(),
        album: "Cartography of Rain".into(),
        album_id: "own".into(),
        size: 1,
        ..Default::default()
    };

    let old_song = make_song(99, "Old Song");
    let changed = Arc::new(AtomicU64::new(1_000));
    let reads = Arc::new(AtomicUsize::new(0));
    let server_songs = Arc::new(Mutex::new(vec![old_song.clone()]));
    let (served_changed, served_reads, served_songs) = (changed.clone(), reads.clone(), server_songs.clone());
    let address = crate::subsonic::fake::server(move |target, _, stream| {
        if target.starts_with("/rest/getScanStatus") {
            let count = served_songs.lock().unwrap().len();
            crate::subsonic::fake::ok(stream, &format!(r#""scanStatus":{{"scanning":false,"count":{count}}}"#));
        } else if target.starts_with("/rest/getIndexes") {
            let ms = served_changed.load(Ordering::Relaxed);
            crate::subsonic::fake::ok(stream, &format!(r#""indexes":{{"ignoredArticles":"The","lastModified":{ms}}}"#));
        } else if target.starts_with("/rest/search3") {
            let first = target.contains("&songOffset=0");
            if first {
                served_reads.fetch_add(1, Ordering::Relaxed);
            }
            let list = if first { served_songs.lock().unwrap().clone() } else { Vec::new() };
            crate::subsonic::fake::ok(
                stream,
                &format!(r#""searchResult3":{{"song":{}}}"#, serde_json::to_string(&list).unwrap()),
            );
        } else {
            crate::subsonic::fake::ok(stream, "");
        }
    });
    ctl.set_test_client(crate::subsonic::Client::new(&address, "walker", "made-up"));
    let _scene = scene::server(|call| match call {
        Call::Mine { .. } => Answer::Mine { rows: Vec::new(), more: false },
        other => panic!("{other:?}"),
    });
    ctl.asking_changed();

    crate::search::set_current(Some(crate::search::Index::new(crate::search::Library {
        songs: vec![old_song],
        stamp: Stamp { count: 1, changed_ms: 1_000 },
        fetched: chrono::Utc::now().timestamp(),
        ..Default::default()
    })));

    page.read(vec![asked(1, State::Coming)]);
    ctl.look_for_arrivals(false);
    page.leave();

    // Server swaps Old Song for Song 1: same recording count (1), moved lastModified.
    *server_songs.lock().unwrap() = vec![make_song(1, "Song 1")];
    changed.store(2_000, Ordering::Relaxed);

    page.read(vec![asked(1, State::Here)]);
    ctl.look_for_arrivals(false);
    events.rest(ctl);
    page.settle();

    assert_eq!(reads.load(Ordering::Relaxed), 1, "missing arrival with moved time must read the library once");
    assert_eq!(
        page.note(),
        ("“Song 1” is in your library.".into(), "Play".into()),
        "Play must be offered after one read, not left out until the hour",
    );

    // Pressing an arrived row that this PC's copy still lacks (same count, moved time) also reads
    // the library at once and makes it playable.
    ctl.nav.borrow_mut().history[0].route = Route::Requests;
    ctl.ui.global::<ui::App>().set_route("requests".into());
    ctl.ui.global::<ui::App>().set_page(Route::Requests.page());
    let mut s10 = song(10, "Song 10");
    s10.album_id = None;
    let row10 = scene::row(10, What::Song(s10), State::Here);
    *server_songs.lock().unwrap() = vec![make_song(10, "Song 10")];
    changed.store(3_000, Ordering::Relaxed);
    page.read(vec![row10.clone(), asked(1, State::Here)]);
    assert_eq!(ctl.asked_row(0).unwrap().row, row10.row);
    assert!(!ctl.playable(&row10.what));

    ctl.open_request_row(0);
    events.rest(ctl);
    page.settle();

    assert_eq!(reads.load(Ordering::Relaxed), 2, "pressing an unplayable arrived row must read the library");
    assert!(ctl.playable(&row10.what), "pressed arrived row must become playable after the read");

    events.finish();
    crate::search::set_current(None);
}

/// ARRIVAL-READ guards: when the copy already has what arrived, no extra read happens; the
/// five-minute spacing of ordinary reads is kept; and `scanning` still comes first.
#[test]
fn arrival_read_guards_keep_copy_hit_spacing_and_scanning_first() {
    use nexus_core::library::Stamp;
    use std::sync::{Arc, Mutex};
    use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

    let events = test_loop::take();
    let page = Page::new("nexus-asks-arrival-read-guards");
    let ctl = &page.ctl;
    let make_song = |n: u64, title: &str| crate::subsonic::Song {
        id: format!("song:recording:{}", scene::mbid(n).as_str()),
        title: title.into(),
        artist: "Brindle Hollow".into(),
        album: "Cartography of Rain".into(),
        album_id: "own".into(),
        size: 1,
        ..Default::default()
    };

    let initial = vec![make_song(2, "Song 2"), make_song(98, "Old A"), make_song(99, "Old B")];
    let changed = Arc::new(AtomicU64::new(1_000));
    let scanning = Arc::new(AtomicBool::new(false));
    let reads = Arc::new(AtomicUsize::new(0));
    let server_songs = Arc::new(Mutex::new(initial.clone()));
    let (served_changed, served_scanning, served_reads, served_songs) =
        (changed.clone(), scanning.clone(), reads.clone(), server_songs.clone());
    let address = crate::subsonic::fake::server(move |target, _, stream| {
        if target.starts_with("/rest/getScanStatus") {
            let count = served_songs.lock().unwrap().len();
            let scan = served_scanning.load(Ordering::Relaxed);
            crate::subsonic::fake::ok(stream, &format!(r#""scanStatus":{{"scanning":{scan},"count":{count}}}"#));
        } else if target.starts_with("/rest/getIndexes") {
            let ms = served_changed.load(Ordering::Relaxed);
            crate::subsonic::fake::ok(stream, &format!(r#""indexes":{{"ignoredArticles":"The","lastModified":{ms}}}"#));
        } else if target.starts_with("/rest/search3") {
            let first = target.contains("&songOffset=0");
            if first {
                served_reads.fetch_add(1, Ordering::Relaxed);
            }
            let list = if first { served_songs.lock().unwrap().clone() } else { Vec::new() };
            crate::subsonic::fake::ok(
                stream,
                &format!(r#""searchResult3":{{"song":{}}}"#, serde_json::to_string(&list).unwrap()),
            );
        } else {
            crate::subsonic::fake::ok(stream, "");
        }
    });
    ctl.set_test_client(crate::subsonic::Client::new(&address, "walker", "made-up"));
    let _scene = scene::server(|call| match call {
        Call::Mine { .. } => Answer::Mine { rows: Vec::new(), more: false },
        other => panic!("{other:?}"),
    });
    ctl.asking_changed();

    crate::search::set_current(Some(crate::search::Index::new(crate::search::Library {
        songs: initial,
        stamp: Stamp { count: 3, changed_ms: 1_000 },
        fetched: chrono::Utc::now().timestamp(),
        ..Default::default()
    })));

    // 1. Copy already has Song 2: moved time with same count announces Play with ZERO library reads.
    page.read(vec![asked(2, State::Coming)]);
    ctl.look_for_arrivals(false);
    page.leave();
    changed.store(2_000, Ordering::Relaxed);
    page.read(vec![asked(2, State::Here)]);
    ctl.look_for_arrivals(false);
    events.rest(ctl);
    page.settle();

    assert_eq!(reads.load(Ordering::Relaxed), 0, "copy already has Song 2: must not trigger a read");
    assert_eq!(page.note(), ("“Song 2” is in your library.".into(), "Play".into()));

    // 2. Five-minute spacing of ordinary reads is preserved when Song 3 arrives missing from copy.
    ctl.toast("");
    *server_songs.lock().unwrap() = vec![make_song(2, "Song 2"), make_song(3, "Song 3"), make_song(99, "Old B")];
    changed.store(3_000, Ordering::Relaxed);
    let mut spacing = crate::search::Reads::default();
    let now = super::clock();
    spacing.looked(now.saturating_sub(1_000), false);
    spacing.looked(now, true);
    assert!(spacing.wait(now).is_some());
    ctl.library_reads.set(spacing);

    page.read(vec![asked(3, State::Coming), asked(2, State::Here)]);
    ctl.look_for_arrivals(false);
    page.read(vec![asked(3, State::Here), asked(2, State::Here)]);
    ctl.look_for_arrivals(false);
    events.rest(ctl);
    page.settle();

    assert_eq!(reads.load(Ordering::Relaxed), 0, "ordinary arrival must respect five-minute spacing");
    assert!(ctl.library_later.running(), "deferred read must be scheduled for after the five-minute gap");
    ctl.library_later.stop();
    assert_eq!(page.note(), (String::new(), String::new()), "must wait for the deferred read");

    // Once the five-minute spacing has passed, the read runs once and offers Play.
    ctl.load_library_at(super::clock() + 5 * 60 * 1_000 + 1);
    events.rest(ctl);
    page.settle();

    assert_eq!(reads.load(Ordering::Relaxed), 1, "deferred read must fetch once spacing ends");
    assert_eq!(page.note(), ("“Song 3” is in your library.".into(), "Play".into()));

    // 3. Scanning still comes first, even when an arrival is missing from the copy.
    ctl.toast("");
    ctl.library_reads.set(crate::search::Reads::default());
    *server_songs.lock().unwrap() = vec![make_song(2, "Song 2"), make_song(3, "Song 3"), make_song(4, "Song 4")];
    changed.store(4_000, Ordering::Relaxed);
    scanning.store(true, Ordering::Relaxed);

    page.read(vec![asked(4, State::Coming), asked(3, State::Here), asked(2, State::Here)]);
    ctl.look_for_arrivals(false);
    page.read(vec![asked(4, State::Here), asked(3, State::Here), asked(2, State::Here)]);
    ctl.look_for_arrivals(false);
    events.rest(ctl);
    page.settle();

    assert_eq!(reads.load(Ordering::Relaxed), 1, "scanning must not read the library");
    assert_eq!(page.note(), (String::new(), String::new()), "scanning must keep Play held");

    // Once scanning finishes, the pending arrival triggers one read and offers Play.
    scanning.store(false, Ordering::Relaxed);
    ctl.load_library();
    events.rest(ctl);
    page.settle();

    assert_eq!(reads.load(Ordering::Relaxed), 2, "post-scan look must fetch the missing arrival once");
    assert_eq!(page.note(), ("“Song 4” is in your library.".into(), "Play".into()));

    events.finish();
    crate::search::set_current(None);
}

/// ARRIVAL-READ bound (holding test): when an arrived song never appears in this PC's copy (e.g.
/// stored under another id on the server), the library is read once, the song is told without
/// Play, and two presses on the row after it read nothing more.
#[test]
fn an_arrival_that_never_comes_into_the_copy_reads_once_and_presses_read_no_more() {
    use nexus_core::library::Stamp;
    use std::sync::{Arc, Mutex};
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

    let events = test_loop::take();
    let page = Page::new("nexus-asks-arrival-read-bound");
    let ctl = &page.ctl;
    let make_song = |n: u64, title: &str| crate::subsonic::Song {
        id: format!("song:recording:{}", scene::mbid(n).as_str()),
        title: title.into(),
        artist: "Brindle Hollow".into(),
        album: "Cartography of Rain".into(),
        album_id: "own".into(),
        size: 1,
        ..Default::default()
    };

    let old_song = make_song(99, "Old Song");
    let changed = Arc::new(AtomicU64::new(1_000));
    let reads = Arc::new(AtomicUsize::new(0));
    let server_songs = Arc::new(Mutex::new(vec![old_song.clone()]));
    let (served_changed, served_reads, served_songs) = (changed.clone(), reads.clone(), server_songs.clone());
    let address = crate::subsonic::fake::server(move |target, _, stream| {
        if target.starts_with("/rest/getScanStatus") {
            let count = served_songs.lock().unwrap().len();
            crate::subsonic::fake::ok(stream, &format!(r#""scanStatus":{{"scanning":false,"count":{count}}}"#));
        } else if target.starts_with("/rest/getIndexes") {
            let ms = served_changed.load(Ordering::Relaxed);
            crate::subsonic::fake::ok(stream, &format!(r#""indexes":{{"ignoredArticles":"The","lastModified":{ms}}}"#));
        } else if target.starts_with("/rest/search3") {
            let first = target.contains("&songOffset=0");
            if first {
                served_reads.fetch_add(1, Ordering::Relaxed);
            }
            let list = if first { served_songs.lock().unwrap().clone() } else { Vec::new() };
            crate::subsonic::fake::ok(
                stream,
                &format!(r#""searchResult3":{{"song":{}}}"#, serde_json::to_string(&list).unwrap()),
            );
        } else {
            crate::subsonic::fake::ok(stream, "");
        }
    });
    ctl.set_test_client(crate::subsonic::Client::new(&address, "walker", "made-up"));
    let _scene = scene::server(|call| match call {
        Call::Mine { .. } => Answer::Mine { rows: Vec::new(), more: false },
        other => panic!("{other:?}"),
    });
    ctl.asking_changed();

    crate::search::set_current(Some(crate::search::Index::new(crate::search::Library {
        songs: vec![old_song],
        stamp: Stamp { count: 1, changed_ms: 1_000 },
        fetched: chrono::Utc::now().timestamp(),
        ..Default::default()
    })));

    let mut s1 = song(1, "Song 1");
    s1.album_id = None;
    let row_coming = scene::row(1, What::Song(s1.clone()), State::Coming);
    let row_here = scene::row(1, What::Song(s1), State::Here);

    page.read(vec![row_coming]);
    ctl.look_for_arrivals(false);
    page.leave();

    // Server updates lastModified with same count, but the song is under another id and title so
    // it never matches Song 1 in this PC's copy.
    *server_songs.lock().unwrap() = vec![make_song(88, "Another Song")];
    changed.store(2_000, Ordering::Relaxed);

    page.read(vec![row_here.clone()]);
    ctl.look_for_arrivals(false);
    events.rest(ctl);
    page.settle();

    assert_eq!(reads.load(Ordering::Relaxed), 1, "an arrival never in the copy must read the library once");
    assert_eq!(
        page.note(),
        ("“Song 1” is in your library.".into(), String::new()),
        "an arrival never in the copy must be told without Play",
    );

    // Two presses on the arrived row after the read must read nothing more.
    ctl.nav.borrow_mut().history[0].route = Route::Requests;
    ctl.ui.global::<ui::App>().set_route("requests".into());
    ctl.ui.global::<ui::App>().set_page(Route::Requests.page());
    ctl.draw_requests();
    page.settle();
    assert_eq!(ctl.asked_row(0).unwrap().row, row_here.row);
    assert!(!ctl.playable(&row_here.what));

    for _ in 0..2 {
        ctl.open_request_row(0);
        events.rest(ctl);
        page.settle();
    }

    assert_eq!(reads.load(Ordering::Relaxed), 1, "two presses after the read must read nothing more");
    assert!(!ctl.playable(&row_here.what));

    events.finish();
    crate::search::set_current(None);
}

/// WIN-RECOMMENDED-MENU (T4): right-clicking the title, artist name, or album name of a library
/// song under Recommended opens the full song menu (fitting inside both 1143x746 and 820x560,
/// with Add to queue working, and also finding downloaded songs when no library copy is loaded),
/// while a song from outside the library keeps its own outside menu.
#[test]
fn recommended_library_song_opens_song_menu_and_queues_while_outside_keeps_outside_menu() {
    use std::cell::RefCell;
    use slint::ComponentHandle;
    use slint::platform::PointerEventButton;
    use slint::private_unstable_api::re_exports::{
        AccessibleStringProperty, ItemRc, LogicalRect, WindowInner,
    };
    use crate::pages::{OfferData, playlist_page};
    use crate::subsonic::{Credit, Playlist, Song};

    fn find_rect(item: &ItemRc, label: &str, in_sight: bool) -> Option<LogicalRect> {
        if in_sight && !item.is_visible() {
            return None;
        }
        if item
            .accessible_string_property(AccessibleStringProperty::Label)
            .is_some_and(|name| name == label)
            && item.geometry().size.width > 0.0
            && item.geometry().size.height > 0.0
        {
            let own = item.geometry();
            return Some(LogicalRect::new(item.map_to_window(own.origin), own.size));
        }
        let mut child = item.first_child();
        while let Some(at) = child {
            if let Some(found) = find_rect(&at, label, in_sight) {
                return Some(found);
            }
            child = at.next_sibling();
        }
        None
    }

    let _loop = test_loop::take();
    let page = Page::new("nexus-recommended-menu");
    let ctl = &page.ctl;
    page.leave();

    let suggested = Song {
        id: "s-fern".into(),
        title: "Fern Song".into(),
        artist: "Fern".into(),
        artist_id: "ar-fern".into(),
        artists: vec![Credit { id: "ar-fern".into(), name: "Fern".into(), ..Default::default() }],
        album: "Meadow".into(),
        album_id: "al-meadow".into(),
        size: 700,
        duration: 200,
        ..Default::default()
    };
    let downloaded_only = Song {
        id: "s-moss".into(),
        title: "Moss Song".into(),
        artist: "Moss".into(),
        artist_id: "ar-moss".into(),
        artists: vec![Credit { id: "ar-moss".into(), name: "Moss".into(), ..Default::default() }],
        album: "Heath".into(),
        album_id: "al-heath".into(),
        size: 700,
        duration: 180,
        ..Default::default()
    };
    crate::search::set_current(Some(crate::search::Index::new(crate::search::Library {
        songs: vec![suggested.clone()],
        ..Default::default()
    })));
    ctl.downloads.borrow_mut().add(crate::downloads::Entry {
        song: downloaded_only.clone(),
        file: "s-moss.flac".into(),
        bytes: 700,
        at: 1,
    });

    let navigated = Rc::new(RefCell::new(Vec::<String>::new()));
    let view = ctl.ui.global::<ui::View>();
    let app = ctl.ui.global::<ui::App>();
    let seen = navigated.clone();
    view.on_card_activated(move |card| seen.borrow_mut().push(card.id.to_string()));
    let ctl_weak = Rc::downgrade(ctl);
    view.on_offer_menu(move |index, x, y| {
        if let Some(ctl) = ctl_weak.upgrade() {
            let Some(offer) = ctl.page.borrow().offers.get(index as usize).cloned() else { return };
            ctl.open_offer_menu(offer, x, y);
        }
    });

    let mut data = playlist_page(Playlist {
        id: "p".into(),
        name: "Pier Hall".into(),
        song_count: 1,
        songs: vec![Song {
            id: "s-1".into(),
            title: "Pier One".into(),
            artist: "Alder".into(),
            artist_id: "ar-alder".into(),
            size: 700,
            duration: 200,
            ..Default::default()
        }],
        ..Default::default()
    });
    data.offers_heading = "Recommended".into();
    data.offers_note = "Based on what's in this playlist.".into();
    data.offers = vec![OfferData {
        title: "Fern Song".into(),
        artist: "Fern".into(),
        artist_id: "ar-fern".into(),
        artist_name: "Fern".into(),
        about: "Meadow".into(),
        album: "al-meadow".into(),
        album_title: "Meadow".into(),
        song: "s-fern".into(),
        ..Default::default()
    }];

    app.set_queue_open(false);
    app.set_queue_over(false);
    ctl.nav.borrow_mut().history[0].route = Route::Playlist("p".into());
    ctl.apply_page(data, 0.0);
    app.set_route("playlist/p".into());
    app.set_page(ui::Page::Tracklist);
    view.set_loading(false);
    page.settle();

    let menu_labels = || -> Vec<String> {
        let menu = ctl.ui.global::<ui::Menu>();
        assert!(menu.get_open(), "expected context menu to be open");
        menu.get_entries().iter().map(|entry| entry.label.to_string()).collect()
    };
    let close_menu = || {
        ctl.ui.global::<ui::Menu>().set_open(false);
        page.settle();
    };
    let label_rect = |label: &str| -> Option<LogicalRect> {
        page.settle();
        let root = WindowInner::from_pub(ctl.ui.window()).window_item_rc().unwrap();
        find_rect(&root, label, true)
    };
    let right_click = |x: f32, y: f32| {
        let (position, button) = (slint::LogicalPosition::new(x, y), PointerEventButton::Right);
        ctl.ui.window().dispatch_event(WindowEvent::PointerPressed { position, button });
        ctl.ui.window().dispatch_event(WindowEvent::PointerReleased { position, button });
        page.settle();
    };

    // Baseline: the existing song menu as opened for this song in Songs.
    ctl.open_song_menu(suggested.clone(), 100.0, 100.0);
    let expected_menu = menu_labels();
    assert!(expected_menu.contains(&"Add to queue".to_owned()), "{expected_menu:?}");
    assert!(!expected_menu.iter().any(|l| l == "Play next" || l == "Rate"), "{expected_menu:?}");
    close_menu();

    // T4-1 & T4-2: right-clicking title, artist name, and album name at 1143x746 and 820x560.
    for (width, height) in [(1143.0_f32, 746.0_f32), (820.0, 560.0)] {
        ctl.ui.window().set_size(slint::LogicalSize::new(width, height));
        page.settle();
        let root = WindowInner::from_pub(ctl.ui.window()).window_item_rc().unwrap();
        let at = find_rect(&root, "Fern Song, Fern, Meadow", false).expect("OfferRow missing");
        view.set_scroll_y((view.get_scroll_y() + height / 2.0 - at.center().y).min(0.0));
        page.settle();

        let row_rect = label_rect("Fern Song, Fern, Meadow").expect("OfferRow not visible");
        let artist_rect = label_rect("Fern").expect("OfferRow artist link missing");
        let album_rect = label_rect("Meadow").expect("OfferRow album link missing");

        for (where_clicked, x, y) in [
            ("title", artist_rect.origin.x + 6.0, row_rect.origin.y + 12.0),
            ("artist", artist_rect.origin.x + 6.0, artist_rect.center().y),
            ("album", album_rect.origin.x + 6.0, album_rect.center().y),
        ] {
            right_click(x, y);
            assert_eq!(
                menu_labels(),
                expected_menu,
                "{width}x{height}: right-click on Recommended {where_clicked} must open the song menu"
            );
            let add_q = label_rect("Add to queue").expect("Add to queue entry not visible");
            assert!(
                add_q.origin.x >= 0.0
                    && add_q.origin.x + add_q.size.width <= width
                    && add_q.origin.y >= 0.0
                    && add_q.origin.y + add_q.size.height <= height,
                "{width}x{height}: menu entry fell outside window on {where_clicked}: {add_q:?}"
            );
            assert!(navigated.borrow().is_empty(), "{width}x{height}: right-click on {where_clicked} must not navigate");
            close_menu();
        }
    }

    // T4-3: Add to queue from the Recommended song menu puts the song in the queue.
    let artist_rect = label_rect("Fern").expect("OfferRow artist link missing");
    right_click(artist_rect.origin.x + 6.0, artist_rect.center().y);
    assert!(ctl.ui.global::<ui::Menu>().get_open());
    ctl.act_on_menu("add-queue");
    let queued: Vec<String> = ctl.playback.borrow().queue.iter().map(|s| s.id.clone()).collect();
    assert_eq!(queued, vec!["s-fern".to_owned()], "Add to queue from Recommended menu must queue the song");

    // Downloaded-only fallback when no library copy is loaded yet (matches play_suggestion).
    crate::search::set_current(None);
    ctl.open_offer_menu(
        OfferData {
            title: "Moss Song".into(),
            artist: "Moss".into(),
            artist_id: "ar-moss".into(),
            artist_name: "Moss".into(),
            about: "Heath".into(),
            album: "al-heath".into(),
            album_title: "Heath".into(),
            song: "s-moss".into(),
            ..Default::default()
        },
        100.0,
        100.0,
    );
    let moss_menu = menu_labels();
    assert!(moss_menu.contains(&"Add to queue".to_owned()), "downloaded-only Recommended song must open song menu: {moss_menu:?}");
    close_menu();

    // Guard: a song from outside the library keeps its existing outside menu.
    ctl.open_offer_menu(
        OfferData {
            title: "Outside Tune".into(),
            what: Some(What::Song(song(7, "Outside Tune"))),
            mark: Mark::Free,
            ..Default::default()
        },
        100.0,
        100.0,
    );
    let outside_menu = menu_labels();
    assert!(outside_menu.contains(&"Request song".to_owned()), "outside song keeps its menu: {outside_menu:?}");
    assert!(!outside_menu.contains(&"Add to queue".to_owned()), "outside song must not get library menu: {outside_menu:?}");
    close_menu();
}
