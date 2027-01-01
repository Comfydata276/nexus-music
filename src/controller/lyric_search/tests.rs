//! All content is invented. No service, disk cache or real library.
use super::*;
use crate::search::Library;
use nexus_core::nexus::lyrics::Hit;

fn song(id: &str) -> Song {
    Song { id: id.into(), title: format!("Harbour {id}"), artist: "Copper Vale".into(), ..Default::default() }
}

fn library() -> Library {
    Library { stamp: nexus_core::library::Stamp { count: 6, changed_ms: 1 }, songs: ["a", "b", "c", "d", "e", "f"].map(song).to_vec(), ..Default::default() }
}

fn found() -> Matches {
    let hits = ["gone", "e", "b", "f"].map(|id| Hit {
        id: id.into(), line: (id != "f").then(|| "Blue lantern above the gate".into()),
    });
    Matches::resolve(&library(), Answer { hits: hits.into_iter().collect() })
}

#[test]
fn lyric_search_only_runs_on_an_eligible_copy() {
    let mut source = crate::search::Index::new(library());
    assert!(eligible(&source, "blue lantern"));
    assert!(!eligible(&source, "blue"));
    assert!(!eligible(&source, "a b"));
    // Read while music was coming in; or the server counts one that it does not list (O13's S1).
    source.library.stamp = nexus_core::library::Stamp::unsure();
    assert!(eligible(&source, "blue lantern"));
    source.library.stamp.count = 9;
    assert!(eligible(&source, "blue lantern"));
    assert!(!eligible(&crate::search::Index::new(Library::default()), "blue lantern"));
}

#[test]
fn lyric_search_reprojects_after_outside_updates_without_mutating_the_original() {
    let mut original = PageData {
        songs: ["a", "b", "c", "d", "e"].map(song).to_vec(),
        beyond: Some(Default::default()), ..Default::default()
    };
    let hits = found();
    for note in ["Looking for more matches…", "Outside is ready"] {
        original.offers_note = note.into();
        let mut all = pages::search_view(&original, 0);
        hits.project(&original, &mut all, 0);
        assert_eq!(all.songs.iter().map(|s| s.id.as_str()).collect::<String>(), "abcdef");
        assert_eq!(all.lyric_matches["b"], "Blue lantern above the gate");
        assert_eq!(all.lyric_matches["f"], "");
        assert_eq!(all.tracks_route, "filter:1");
        assert_eq!(all.offers_note, note);
        let mut artists = pages::search_view(&original, 2);
        hits.project(&original, &mut artists, 2);
        assert!(artists.songs.is_empty() && artists.lyric_matches.is_empty());
        assert!(original.lyric_matches.is_empty() && original.songs.len() == 5);
        assert!(!serde_json::to_string(&original).unwrap().contains("lantern"));
        assert!(!serde_json::to_string(&all).unwrap().contains("lantern"));
    }
}

#[test]
fn lyric_search_empty_state_and_overflow_follow_the_active_tab() {
    let mut base = PageData { empty: "No local matches".into(), ..Default::default() };
    let hits = Matches::resolve(&library(), Answer {
        hits: ["f", "d", "c", "a", "b"].map(|id| Hit { id: id.into(), line: None }).into_iter().collect(),
    });
    for filter in [0, 1] {
        let mut view = pages::search_view(&base, filter);
        hits.project(&base, &mut view, filter);
        assert_eq!(view.songs.len(), if filter == 0 { 4 } else { 5 });
        assert_eq!(view.tracks_route == "filter:1", filter == 0);
        assert!(view.empty.is_empty());
    }
    base.songs.push(song("d"));
    let mut view = pages::search_view(&base, 1);
    hits.project(&base, &mut view, 1);
    assert_eq!(view.songs.iter().map(|s| s.id.as_str()).collect::<String>(), "dfcab");
}

#[test]
fn lyric_search_preview_keeps_card_positions_and_the_keyboard_target() {
    let _event_loop = test_loop::take();
    let folder = std::env::temp_dir().join(config::temp_for(std::path::Path::new("lyric-popup")));
    let ctl = Controller::test_window(Paths::in_dir(&folder));
    ctl.show_preview(crate::search::Results {
        songs: vec![song("b")],
        albums: vec![CardData { title: "Copper".into(), kind: Kind::Album, ..Default::default() }],
        ..Default::default()
    });
    let search = ctl.ui.global::<ui::Search>();
    search.set_highlight(1);
    let rows = search.get_items();
    found().preview(&ctl, 3);
    assert_eq!(search.get_highlight(), 1);
    assert_eq!(rows.row_count(), 3);
    assert_eq!(ctl.ordinary_suggestions.get(), 2);
    assert!(rows.row_data(0).unwrap().subtitle.starts_with("Lyrics match"));
    assert_eq!(rows.row_data(1).unwrap().title, "Copper");
    assert_eq!(rows.row_data(2).unwrap().title, "Harbour e");
    assert!(matches!(&ctl.suggestions.borrow()[2], Suggestion::Song(s) if s.id == "e"));
    ctl.release_test_window();
    let _ = std::fs::remove_dir_all(folder);
}

fn lookup(words: &str, number: u64) -> Lookup {
    use crate::app_nexus_calls::{AccountId, BackendId, SessionId};
    let who = Context {
        backend: BackendId::from_bytes([9; 16]), account: AccountId::new(2).unwrap(),
        generation: 5, session: SessionId::new(4).unwrap(), restore: 1, life: 1,
        verified: true, offline: false, checking: false,
    };
    Lookup {
        ticket: Arc::new(Ticket { words: words.into(), who, number, cancelled: Arc::new(AtomicBool::new(false)) }),
        matches: None,
        visible: false,
    }
}

#[test]
fn lyric_search_enter_moves_the_live_lookup_and_rejects_a_previous_identical_edit() {
    let state = State::default();
    let first = lookup("blue lantern", 4);
    let late = first.ticket.clone();
    state.preview.replace(Some(first));
    state.preview.replace(Some(lookup("yellow umbrellas", 4)));
    let latest = lookup("blue lantern", 4);
    let ticket = latest.ticket.clone();
    state.preview.replace(Some(latest));
    assert!(late.cancelled.load(Ordering::Acquire));
    assert!(state.carry("blue lantern", |t| t.number == 4));
    assert!(state.preview.borrow().is_none());
    assert!(!ticket.cancelled.load(Ordering::Acquire));
    assert!(state.accept(&late, found()).is_none());
    assert!(state.page.borrow().as_ref().unwrap().matches.is_none());
    assert!(matches!(state.accept(&ticket, found()), Some(Target::Page)));
    assert!(state.page.borrow().as_ref().unwrap().matches.is_some());
    state.page.take();
    assert!(ticket.cancelled.load(Ordering::Acquire));
}

#[test]
fn lyric_search_keeps_a_finished_preview_only_for_the_same_copy_and_words() {
    let state = State::default();
    let latest = lookup("blue lantern", 4);
    let ticket = latest.ticket.clone();
    state.preview.replace(Some(latest));
    assert!(matches!(state.accept(&ticket, found()), Some(Target::Popup)));
    assert!(state.carry("blue lantern", |t| t.number == 4));
    assert!(state.page.borrow().as_ref().unwrap().visible);
    assert!(!state.carry("blue lantern", |t| t.number == 5));
    assert!(ticket.cancelled.load(Ordering::Acquire));
    state.preview.replace(Some(lookup("blue lantern", 5)));
    assert!(!state.carry("blue meadow", |_| true));
    assert!(state.page.borrow().is_none() && state.preview.borrow().is_none());
}

fn in_window(run: impl FnOnce(&Rc<Controller>)) {
    with_loop(|ctl, _| run(ctl));
}

fn with_loop(run: impl FnOnce(&Rc<Controller>, &test_loop::Loop)) {
    let event_loop = test_loop::take();
    let folder = std::env::temp_dir().join(config::temp_for(std::path::Path::new("lyric-window")));
    let ctl = Controller::test_window(Paths::in_dir(&folder));
    ctl.wire();
    ctl.ui.window().set_size(slint::LogicalSize::new(820., 560.));
    ctl.ui.show().unwrap();
    ctl.ui.global::<ui::App>().set_signed_in(true);
    crate::search::set_current(Some(crate::search::Index::new(library())));
    let who = lookup("", 0).ticket.who;
    app_nexus_calls::TEST_LYRICS.set(Some((who, true)));
    run(&ctl, &event_loop);
    ctl.clear_lyrics();
    app_nexus_calls::TEST_LYRICS.set(None);
    crate::search::set_current(None);
    ctl.ui.hide().unwrap();
    ctl.release_test_window();
    let _ = std::fs::remove_dir_all(folder);
}

#[test]
fn lyric_search_cannot_open_a_popup_after_leaving_the_box() {
    in_window(|ctl| {
        let app = ctl.ui.global::<ui::App>();
        let search = ctl.ui.global::<ui::Search>();
        let settle = || for _ in 0..3 {
            slint::platform::update_timers_and_animations();
            ctl.ui.window().take_snapshot().unwrap();
        };
        app.set_search_text("blue lantern".into());
        app.set_search_focus(1);
        settle();
        let begin = || {
            ctl.edit_lyrics("blue lantern");
            ctl.show_preview(crate::search::Results::default());
            ctl.local_preview_ready();
            ctl.lyric_search.preview.borrow().as_ref().unwrap().ticket.clone()
        };
        let ticket = begin();
        ctl.receive_lyrics(&ticket, found());
        assert!(search.get_open(), "an answer while typing should open the empty popup");
        let late = begin();
        app.set_main_focus(1);
        settle();
        ctl.receive_lyrics(&late, found());
        assert!(!search.get_open(), "an answer after focus left reopened the popup");
        assert!(late.cancelled.load(Ordering::Acquire));
        app.set_search_focus(2);
        settle();
        let changed = begin();
        app.set_search_text("other words".into());
        ctl.receive_lyrics(&changed, found());
        assert!(!search.get_open(), "old words must not open the popup");
    });
}

fn no_lookup(ctl: &Rc<Controller>) {
    ctl.edit_lyrics("blue lantern");
    assert!(ctl.lyric_search.preview.borrow().is_none());
    ctl.lyrics_route(&Route::Search("blue lantern".into()));
    assert!(ctl.lyric_search.page.borrow().is_none());
}

#[test]
fn lyric_search_controller_skips_unsupported_server() {
    in_window(|ctl| {
        let who = app_nexus_calls::current().unwrap();
        app_nexus_calls::TEST_LYRICS.set(Some((who, false)));
        no_lookup(ctl);
        app_nexus_calls::TEST_LYRICS.set(Some((who, true)));
        ctl.edit_lyrics("blue lantern");
        assert!(ctl.lyric_search.preview.borrow().is_some());
    });
}

#[test]
fn lyric_search_controller_skips_offline_even_before_session_updates() {
    in_window(|ctl| {
        ctl.settings.borrow_mut().offline = true;
        no_lookup(ctl);
        ctl.settings.borrow_mut().offline = false;
        ctl.lyrics_route(&Route::Search("blue lantern".into()));
        assert!(ctl.lyric_search.page.borrow().is_some());
    });
}

#[test]
fn lyric_search_navigation_retires_the_highlighted_popup_after_a_press() {
    in_window(|ctl| {
        let app = ctl.ui.global::<ui::App>();
        let search = ctl.ui.global::<ui::Search>();
        app.set_search_text("blue lantern".into());
        app.set_search_focus(1);
        for _ in 0..3 {
            slint::platform::update_timers_and_animations();
            ctl.ui.window().take_snapshot().unwrap();
        }
        ctl.edit_lyrics("blue lantern");
        ctl.show_preview(crate::search::Results::default());
        ctl.local_preview_ready();
        let ticket = ctl.lyric_search.preview.borrow().as_ref().unwrap().ticket.clone();
        ctl.receive_lyrics(&ticket, found());
        search.set_highlight(0);
        ctl.leave_lyric_preview();
        assert!(search.get_open() && search.get_highlight() == 0, "press must still allow a row click");
        ctl.navigate(Route::Settings);
        assert!(app.get_search_text().is_empty());
        assert!(!search.get_open(), "the old suggestion is still live over Settings");
        assert_eq!(search.get_highlight(), -1);
    });
}

#[test]
fn lyric_search_refresh_keeps_only_surviving_song_targets() {
    in_window(|ctl| {
        let query = "blue lantern";
        ctl.nav.borrow_mut().history.push(HistoryEntry { route: Route::Search(query.into()), scroll: 0.0 });
        for removed_cursor in [false, true] {
            let mut page = lookup(query, crate::search::numbered().unwrap().0);
            page.matches = Some(found());
            page.visible = true;
            ctl.lyric_search.page.replace(Some(page));
            ctl.apply_page(PageData { songs: ["a", "b", "c", "d"].map(song).to_vec(), ..Default::default() }, 0.0);
            assert_eq!(ctl.tracks_model.row_count(), 6);
            ctl.track_clicked(4, false, false);
            ctl.track_clicked(1, true, false);
            ctl.track_clicked(2, true, true);
            if removed_cursor { ctl.track_clicked(5, true, false); }
            // (The songs found by their lyrics alone have left the library.)
            let left = Library { songs: ["a", "b", "c", "d"].map(song).to_vec(), ..library() };
            crate::search::set_current(Some(crate::search::Index::new(left)));
            ctl.discard_stale_lyrics();
            assert_eq!(ctl.tracks_model.row_count(), 4);
            assert_eq!(*ctl.selection.borrow(), [1, 2].into());
            assert_eq!(ctl.selection_anchor.get(), (!removed_cursor).then_some(1));
            assert_eq!(ctl.selection_cursor.get(), (!removed_cursor).then_some(2));
            assert!(ctl.tracks_model.row_data(2).unwrap().selected);
            ctl.move_selection(1, false);
            assert_eq!(ctl.selection_cursor.get(), Some(if removed_cursor { 0 } else { 3 }));
        }
    });
}

/// Music comes in while the results are on screen: this PC's copy of the library is made again, and
/// what was found by its lyrics stays where it is, with what the new copy has besides.
#[test]
fn lyric_search_a_newer_copy_of_the_library_keeps_the_matches_on_the_page() {
    in_window(|ctl| {
        let query = "blue lantern";
        ctl.nav.borrow_mut().history.push(HistoryEntry { route: Route::Search(query.into()), scroll: 0.0 });
        // (A star after a song found by its lyrics.)
        let rows = || ctl.tracks_model.iter().map(|row| format!("{}{}", row.id, if row.lyric_match { "*" } else { "" })).collect::<Vec<_>>().join(" ");
        let on_page = |matches: Option<Matches>, visible: bool| {
            crate::search::set_current(Some(crate::search::Index::new(library())));
            let mut page = lookup(query, crate::search::numbered().unwrap().0);
            (page.matches, page.visible) = (matches, visible);
            let ticket = page.ticket.clone();
            ctl.lyric_search.page.replace(Some(page));
            ctl.apply_page(PageData { songs: ["a", "b", "c", "d"].map(song).to_vec(), ..Default::default() }, 0.0);
            ticket
        };
        let arrives = |new: &[&str]| {
            let songs = library().songs.into_iter().chain(new.iter().map(|id| song(id))).collect();
            crate::search::set_current(Some(crate::search::Index::new(Library { songs, ..library() })));
            ctl.discard_stale_lyrics();
        };
        let old = on_page(Some(found()), true);
        assert_eq!(rows(), "a b* c d e* f*");
        arrives(&["g"]);
        assert_eq!(rows(), "a b* c d e* f*");
        // The best match is one that the older copies didn't have. (Two that only match by their lyrics are shown.)
        arrives(&["g", "gone"]);
        assert_eq!(rows(), "a b* c d gone* e*");
        assert!(old.cancelled.load(Ordering::Acquire) && ctl.lyric_search.page.borrow().as_ref().unwrap().ticket.current());

        // Answered, and not drawn yet: drawn all the same.
        on_page(Some(found()), false);
        assert_eq!(rows(), "a b c d");
        arrives(&["g"]);
        assert_eq!(rows(), "a b* c d e* f*");

        // Not answered yet: asked again, and that answer is taken.
        let old = on_page(None, false);
        arrives(&["g"]);
        let asked = ctl.lyric_search.page.borrow().as_ref().expect("asked again").ticket.clone();
        assert!(!Arc::ptr_eq(&old, &asked) && asked.current());

        // Offline, or with somebody else signed in, they go as they did.
        for offline in [true, false] {
            on_page(Some(found()), true);
            let who = lookup("", 0).ticket.who;
            if offline {
                ctl.settings.borrow_mut().offline = true;
            } else {
                let other = Context { account: crate::app_nexus_calls::AccountId::new(8).unwrap(), ..who };
                app_nexus_calls::TEST_LYRICS.set(Some((other, true)));
            }
            arrives(&["g"]);
            assert!(ctl.lyric_search.page.borrow().is_none());
            assert_eq!(rows(), "a b c d");
            ctl.settings.borrow_mut().offline = false;
            app_nexus_calls::TEST_LYRICS.set(Some((who, true)));
        }
    });
}

fn shown(ctl: &Rc<Controller>, ordinary: &[&str]) {
    let app = ctl.ui.global::<ui::App>();
    app.set_search_text("blue lan".into());
    app.set_search_focus(1);
    for _ in 0..3 {
        slint::platform::update_timers_and_animations();
        ctl.ui.window().take_snapshot().unwrap();
    }
    ctl.edit_lyrics("blue lan");
    local_rows(ctl, ordinary);
    let ticket = ctl.lyric_search.preview.borrow().as_ref().unwrap().ticket.clone();
    ctl.receive_lyrics(&ticket, found());
    assert!(ctl.ui.global::<ui::Search>().get_open());
}

fn local_rows(ctl: &Controller, ordinary: &[&str]) {
    ctl.show_preview(crate::search::Results {
        songs: ordinary.iter().map(|id| song(id)).collect(), ..Default::default()
    });
    ctl.local_preview_ready();
}

fn edit(ctl: &Controller, words: &str) -> Arc<Ticket> {
    ctl.ui.global::<ui::App>().set_search_text(words.into());
    ctl.edit_lyrics(words);
    ctl.lyric_search.preview.borrow().as_ref().unwrap().ticket.clone()
}

#[test]
fn lyric_search_edit_keeps_the_ordinary_rows_and_highlight() {
    in_window(|ctl| {
        shown(ctl, &["a", "b"]);
        let search = ctl.ui.global::<ui::Search>();
        let rows = search.get_items();
        search.set_highlight(1);
        let ticket = edit(ctl, "blue lant");
        assert!(search.get_open(), "edit closed the mixed popup");
        assert_eq!(rows.row_count(), 2);
        assert_eq!(ctl.suggestions.borrow().len(), 2);
        assert_eq!(rows.row_data(1).unwrap().subtitle, "Song • Copper Vale");
        assert_eq!(search.get_highlight(), 1);
        local_rows(ctl, &["b", "a"]);
        assert_eq!(search.get_items().row_data(1).unwrap().title, "Harbour b");
        assert_eq!(search.get_highlight(), 1);
        ctl.receive_lyrics(&ticket, found());
        assert_eq!(search.get_items().row_count(), 4);
        assert_eq!(search.get_highlight(), 1);
        let latest = edit(ctl, "blue lante");
        local_rows(ctl, &["a", "c"]);
        assert_eq!(search.get_highlight(), -1, "a different song inherited the old target");
        ctl.end_lyric_wait(&latest);
        assert!(search.get_open(), "no lyric hits must leave the ordinary suggestions alone");
    });
}

#[test]
fn lyric_search_line_edit_keeps_the_popup_but_never_an_old_action() {
    in_window(|ctl| {
        shown(ctl, &[]);
        let search = ctl.ui.global::<ui::Search>();
        search.set_highlight(0);
        let old = edit(ctl, "blue lant");
        assert!(search.get_open(), "edit closed the lyric-only popup");
        assert_eq!(search.get_highlight(), -1);
        assert!(ctl.suggestions.borrow().is_empty());
        assert_eq!(search.get_items().row_count(), 0);
        let next = edit(ctl, "blue lante");
        local_rows(ctl, &[]);
        ctl.receive_lyrics(&old, found());
        ctl.end_lyric_wait(&old);
        assert!(search.get_open() && search.get_items().row_count() == 0);
        ctl.receive_lyrics(&next, found());
        ctl.end_lyric_wait(&next);
        assert!(search.get_open() && search.get_items().row_count() > 0);
        let pending = edit(ctl, "blue lanter");
        ctl.leave_lyric_preview();
        ctl.receive_lyrics(&pending, found());
        assert!(!search.get_open());
    });
}

fn waiting(ctl: &Rc<Controller>) -> Arc<Ticket> {
    shown(ctl, &[]);
    let ticket = edit(ctl, "blue lant");
    local_rows(ctl, &[]);
    let search = ctl.ui.global::<ui::Search>();
    assert!(search.get_open() && search.get_items().row_count() == 0);
    ticket
}

#[test]
fn lyric_search_refresh_carries_the_wait_to_the_page() {
    in_window(|ctl| {
        ctl.nav.borrow_mut().history.push(HistoryEntry { route: Route::Search("blue lant".into()), scroll: 0.0 });
        let ticket = waiting(ctl);
        ctl.refresh_page();
        let search = ctl.ui.global::<ui::Search>();
        assert!(!search.get_open(), "refresh left the waiting row over its page");
        ctl.receive_lyrics(&ticket, found());
        ctl.apply_page(PageData::default(), 0.0);
        assert_eq!(ctl.tracks_model.row_data(0).unwrap().id, "e");
        assert!(!search.get_open());
    });
}

#[test]
fn lyric_search_background_refresh_retires_the_waiting_row() {
    in_window(|ctl| {
        ctl.nav.borrow_mut().history.push(HistoryEntry { route: Route::Search("blue lant".into()), scroll: 0.0 });
        let ticket = waiting(ctl);
        ctl.show(ctl.current_route().unwrap(), 0.0, true, None);
        assert!(!ctl.ui.global::<ui::Search>().get_open(), "background refresh left the waiting row open");
        assert!(ctl.lyric_search.page.borrow().as_ref().is_some_and(|l| Arc::ptr_eq(&ticket, &l.ticket)));
    });
}

#[test]
fn lyric_search_ending_the_current_wait_closes_the_empty_popup() {
    in_window(|ctl| {
        let ticket = waiting(ctl);
        ctl.end_lyric_wait(&ticket);
        assert!(!ctl.ui.global::<ui::Search>().get_open(), "the current wait ended without an answer");
    });
}

/// WIN-LYRIC-SEARCH-BUSY: a lookup that came back with no answer (the server was busy, or it was
/// too late) says nothing of the words. Enter asks again, whether it was pressed after that or
/// before; one that is still out is waited for.
/// (No session reaches the lookup's own thread in a test: every lookup ends without an answer.)
#[test]
fn lyric_search_enter_asks_again_after_a_lookup_that_had_no_answer() {
    with_loop(|ctl, event_loop| {
        event_loop.hold_clock();
        let no_answer = || {
            event_loop.pass(QUIET.as_millis() as u64 + 50);
            slint::platform::update_timers_and_animations();
            while !WORKER.idle() { std::thread::sleep(Duration::from_millis(5)); }
            for job in event_loop.jobs.try_iter() { job(); }
        };
        let enter = || {
            ctl.ui.global::<ui::App>().invoke_search("blue lantern".into());
            ctl.lyric_search.page.borrow().as_ref().expect("a lookup for the page").ticket.clone()
        };
        let typed = edit(ctl, "blue lantern");
        no_answer();
        let first = enter();
        assert!(!Arc::ptr_eq(&typed, &first), "the page waits for the lookup that had no answer");
        assert!(Arc::ptr_eq(&first, &enter()), "still out: not asked twice");
        no_answer();
        let second = enter();
        assert!(!Arc::ptr_eq(&first, &second), "Enter on the same words doesn't ask again");
        assert!(second.current());
    });
}

#[test]
fn lyric_search_waiting_overlay_absorbs_the_press_that_dismisses_it() {
    with_loop(|ctl, event_loop| {
        let ticket = waiting(ctl);
        ctl.ui.window().take_snapshot().unwrap();
        let covered = || ctl.ui.invoke_pressed_in(367., 96.) == ui::PressedIn::Elsewhere;
        assert!(covered());
        pressed(true);
        crate::keyboard::press_comes(&ctl.ui, 367., 96.);
        pressed(false);
        assert!(ticket.cancelled.load(Ordering::Acquire));
        assert!(covered(), "the press reached the page behind the waiting row");
        for job in event_loop.jobs.try_iter() { job(); }
        assert!(!ctl.ui.global::<ui::Search>().get_open(), "the press never dismissed the waiting row");
    });
}

#[test]
fn lyric_search_backspacing_to_one_word_keeps_an_ordinary_target_without_a_lookup() {
    in_window(|ctl| {
        shown(ctl, &["a", "b"]);
        let search = ctl.ui.global::<ui::Search>();
        search.set_highlight(1);
        ctl.edit_lyrics("blue");
        assert!(ctl.lyric_search.preview.borrow().is_none());
        local_rows(ctl, &["a", "b"]);
        assert!(search.get_open());
        assert_eq!(search.get_highlight(), 1);
    });
}

/// O13's S2: nobody asked the server offline, so nothing is said of what it has, in the heading
/// (O10's later, seen in OF6's picture) or below it; and once it can be asked again it is, with
/// the page open or opened anew.
#[test]
fn lyrics_nobody_could_ask_for_are_not_said_to_be_missing_and_are_asked_for_again() {
    use crate::subsonic::fake;
    let events = test_loop::take();
    let dir = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-lyrics-offline")));
    let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
    let address = fake::server(|path, _, stream| {
        let has = r#""lyricsList":{"structuredLyrics":[{"synced":false,"line":[{"value":"a made-up marmalade lighthouse"}]}]}"#;
        if path.contains("id=silent") { return fake::gone(stream); }
        // (Any other call: nothing of it.)
        fake::ok(stream, if !path.contains("getLyricsBySongId") { "" } else if path.contains("id=none") { r#""lyricsList":{}"# } else { has });
    });
    let client = crate::subsonic::Client::new(&address, "walker", "made-up");
    ctl.set_test_client(client.clone());
    ctl.nav.borrow_mut().history = vec![HistoryEntry { route: Route::Lyrics, scroll: 0.0 }];
    ctl.nav.borrow_mut().index = 0;
    let plays = |id: &str| {
        let mut pb = ctl.playback.borrow_mut();
        (pb.queue, pb.order, pb.cursor) = (vec![song(id)], vec![0], 0);
    };
    let offline = |on: bool| {
        ctl.settings.borrow_mut().offline = on;
        client.set_offline(on);
    };
    let page = ctl.ui.global::<ui::Lyrics>();
    let says = |what: &str| {
        let end = Instant::now() + Duration::from_secs(10);
        while page.get_status() == "Looking for lyrics…" {
            events.jobs.recv_timeout(end.saturating_duration_since(Instant::now())).unwrap_or_else(|_| panic!("{what}"))();
        }
        let line = page.get_lines().row_data(0).map(|line| line.text.to_string());
        line.unwrap_or_else(|| page.get_note().into())
    };
    let heading = || page.get_status().to_string();
    offline(true);
    plays("one");
    ctl.load_lyrics();
    let below = says("offline");
    assert_eq!((heading().as_str(), below.as_str()), ("No lyrics kept on this PC", "Your server can't be asked about this song while you're offline."));
    // Back online with the page open.
    offline(false);
    ctl.came_online();
    assert_eq!(says("back online"), "a made-up marmalade lighthouse");
    // The same, and the page opened again only later.
    offline(true);
    plays("two");
    ctl.load_lyrics();
    assert_ne!(says("offline, the next song"), "a made-up marmalade lighthouse");
    offline(false);
    ctl.load_lyrics();
    assert_eq!(says("opened again"), "a made-up marmalade lighthouse");
    // Kept from then on, and there offline.
    offline(true);
    plays("one");
    ctl.load_lyrics();
    assert_eq!(says("kept"), "a made-up marmalade lighthouse");
    // The server was asked, and has none.
    offline(false);
    plays("none");
    ctl.load_lyrics();
    assert_eq!(says("none"), "Your music server doesn't have any for it.");
    assert_eq!(heading(), "No lyrics for this song");
    // That it has none is remembered, and still said when it can't be asked.
    plays("one");
    ctl.load_lyrics();
    assert_eq!(says("another between"), "a made-up marmalade lighthouse");
    offline(true);
    plays("none");
    ctl.load_lyrics();
    events.rest(&ctl);
    assert_eq!((heading().as_str(), says("none, remembered").as_str()), ("No lyrics for this song", "Your music server doesn't have any for it."));
    // Online, and it gave no answer about this one: no more is known of it than offline.
    offline(false);
    plays("silent");
    ctl.load_lyrics();
    let below = says("no answer");
    assert_eq!((heading().as_str(), below.as_str()), ("No lyrics kept on this PC", "Your server couldn't be asked about this song just now."));
    events.finish();
    ctl.release_test_window();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A1's W2b: the lyrics were the only thing the server gave no answer about, with the music paused,
/// so nothing said that it can be asked again. The open page asks by itself: less and less often, a
/// few times and no more, and never offline, while the server refuses calls, or with another page open.
#[test]
fn an_open_lyrics_page_asks_again_by_itself_a_few_times() {
    use crate::subsonic::fake;
    use std::sync::atomic::AtomicUsize;
    let events = test_loop::take();
    let dir = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-lyrics-again")));
    let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
    let (down, asked) = (Arc::new(AtomicBool::new(true)), Arc::new(AtomicUsize::new(0)));
    let (is_down, counted) = (down.clone(), asked.clone());
    let address = fake::server(move |path, _, stream| {
        if !path.contains("getLyricsBySongId") { return fake::ok(stream, ""); }
        counted.fetch_add(1, Ordering::SeqCst);
        if is_down.load(Ordering::SeqCst) { return fake::gone(stream); }
        fake::ok(stream, r#""lyricsList":{"structuredLyrics":[{"synced":false,"line":[{"value":"a made-up marmalade lighthouse"}]}]}"#);
    });
    let client = crate::subsonic::Client::new(&address, "walker", "made-up");
    ctl.set_test_client(client.clone());
    let opens = |route: Route| {
        ctl.nav.borrow_mut().history = vec![HistoryEntry { route, scroll: 0.0 }];
        ctl.nav.borrow_mut().index = 0;
    };
    opens(Route::Lyrics);
    let plays = |id: &str| {
        let mut pb = ctl.playback.borrow_mut();
        (pb.queue, pb.order, pb.cursor) = (vec![song(id)], vec![0], 0);
    };
    let page = ctl.ui.global::<ui::Lyrics>();
    let heading = || page.get_status().to_string();
    // So many seconds later: what the page says at once, and how often the server has been asked
    // once its answer is in.
    let after = |seconds: u64| {
        let clock = &ctl.own_lists.shift_ms;
        clock.set(clock.get() + seconds * 1000);
        ctl.tick();
        let at_once = heading();
        events.rest(&ctl);
        (at_once, asked.load(Ordering::SeqCst))
    };
    let away = |times: usize| ("No lyrics kept on this PC".to_string(), times);
    plays("one");
    ctl.load_lyrics();
    events.rest(&ctl);
    assert_eq!((heading(), asked.load(Ordering::SeqCst)), away(1));
    assert_eq!(after(5), away(1), "not at once");
    assert_eq!(after(11), away(2), "asked again, and what it says stays till the answer");
    assert_eq!(after(20), away(2), "the next one waits longer");
    down.store(false, Ordering::SeqCst);
    assert_eq!(after(11), away(3));
    assert_eq!(page.get_lines().row_data(0).map(|line| line.text.to_string()).as_deref(), Some("a made-up marmalade lighthouse"));
    assert_eq!(after(3600).1, 3, "there now: nothing more is asked");
    // It never answers: five more times, and that is all.
    down.store(true, Ordering::SeqCst);
    asked.store(0, Ordering::SeqCst);
    plays("two");
    ctl.load_lyrics();
    events.rest(&ctl);
    for _ in 0..12 { after(600); }
    assert_eq!((heading(), asked.load(Ordering::SeqCst)), away(6));
    // Opened anew it is asked, as ever, and those go again.
    ctl.load_lyrics();
    events.rest(&ctl);
    assert_eq!(after(16).1, 8);
    // In Offline mode, while the server refuses calls and with another page open: nothing.
    ctl.settings.borrow_mut().offline = true;
    assert_eq!(after(600).1, 8, "Offline mode");
    ctl.settings.borrow_mut().offline = false;
    ctl.unreachable.set(true);
    assert_eq!(after(600).1, 8, "out of reach: its return is looked for elsewhere");
    ctl.unreachable.set(false);
    client.as_if_refused(Duration::from_secs(3600));
    assert_eq!(after(600).1, 8, "too many calls");
    client.as_if_refused(Duration::ZERO);
    opens(Route::Home);
    assert_eq!(after(600).1, 8, "another page");
    opens(Route::NowPlaying);
    assert_eq!(after(600).1, 9);
    events.finish();
    ctl.release_test_window();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The server may look elsewhere for a song that has no lyrics, for seconds. However many queues
/// are begun meanwhile, a page is asked for at once; and only the newest queue's lyrics come next.
#[test]
fn lyrics_fetched_ahead_never_hold_up_a_page() {
    use crate::subsonic::fake;
    let events = test_loop::take();
    let dir = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-lyrics-ahead")));
    let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
    let (let_go, held) = std::sync::mpsc::channel::<()>();
    let held = std::sync::Mutex::new(held);
    let (asked, asks) = std::sync::mpsc::channel::<String>();
    let asked = std::sync::Mutex::new(asked);
    let address = fake::server(move |path, _, stream| {
        if path.contains("getLyricsBySongId") {
            let id = path.split(['?', '&']).find_map(|part| part.strip_prefix("id=")).unwrap_or_default().to_string();
            let _ = asked.lock().unwrap().send(id);
            let _ = held.lock().unwrap().recv();
            return fake::ok(stream, r#""lyricsList":{}"#);
        }
        fake::ok(stream, r#""genres":{"genre":[{"value":"Harbour folk","songCount":1,"albumCount":1}]}"#);
    });
    ctl.set_test_client(crate::subsonic::Client::new(&address, "walker", "made-up"));
    let begins = |queue: usize| {
        {
            let mut pb = ctl.playback.borrow_mut();
            (pb.queue, pb.order, pb.cursor) = ((0..2).map(|n| song(&format!("q{queue}s{n}"))).collect(), vec![0, 1], 0);
        }
        ctl.fetch_lyrics_ahead();
    };
    let next = || asks.recv_timeout(Duration::from_secs(10)).expect("asked for");
    begins(0);
    assert_eq!(next(), "q0s0");
    for queue in 1..6 { begins(queue); }
    let drawn = Arc::new(AtomicBool::new(false));
    let seen = drawn.clone();
    ctl.request(|client| client.genres(), move |_, genres| seen.store(genres.is_ok_and(|genres| genres.len() == 1), Ordering::Release));
    let end = Instant::now() + Duration::from_secs(10);
    while !drawn.load(Ordering::Acquire) {
        match events.jobs.recv_timeout(end.saturating_duration_since(Instant::now())) {
            Ok(job) => job(),
            Err(_) => break,
        }
    }
    let in_time = drawn.load(Ordering::Acquire);
    // (Let go before anything is asserted, so that no worker is left waiting.)
    let mut order = Vec::new();
    for _ in 0..2 {
        let_go.send(()).unwrap();
        order.push(next());
    }
    let_go.send(()).unwrap();
    drop(let_go);
    events.rest(&ctl);
    while let Ok(id) = asks.try_recv() { order.push(id); }
    assert!(in_time, "the page waited for the lyrics");
    assert_eq!(order, ["q5s0", "q5s1"]);
    events.finish();
    ctl.release_test_window();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Songs an old prefetch never got to — because another queue took over, or because Offline mode
/// went on — are not lost for the rest of the session: they are asked when their queue comes
/// back or the app goes back online.
#[test]
fn a_superseded_or_offline_lyrics_prefetch_leaves_unasked_songs_to_be_asked_later() {
    use crate::subsonic::fake;
    let events = test_loop::take();
    let dir = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-lyrics-again")));
    let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
    let hold = Arc::new(AtomicBool::new(true));
    let holding = Arc::clone(&hold);
    let (let_go, held) = std::sync::mpsc::channel::<()>();
    let held = std::sync::Mutex::new(held);
    let (asked, asks) = std::sync::mpsc::channel::<String>();
    let asked = std::sync::Mutex::new(asked);
    let address = fake::server(move |path, _, stream| {
        if path.contains("getLyricsBySongId") {
            let id = path.split(['?', '&']).find_map(|part| part.strip_prefix("id=")).unwrap_or_default().to_string();
            let hold = holding.load(Ordering::Acquire);
            let _ = asked.lock().unwrap().send(id);
            if hold {
                let _ = held.lock().unwrap().recv();
            }
            return fake::ok(stream, r#""lyricsList":{}"#);
        }
        fake::ok(stream, "");
    });
    ctl.set_test_client(crate::subsonic::Client::new(&address, "walker", "made-up"));
    let queue = |ids: &[&str]| {
        {
            let mut pb = ctl.playback.borrow_mut();
            pb.queue = ids.iter().map(|id| song(id)).collect();
            pb.order = (0..ids.len()).collect();
            pb.cursor = 0;
        }
        ctl.fetch_lyrics_ahead();
    };
    let next = || asks.recv_timeout(Duration::from_secs(10)).expect("asked for");
    let drain = || {
        let mut got = Vec::new();
        while let Ok(id) = asks.try_recv() { got.push(id); }
        got
    };

    queue(&["q0s0", "q0s1", "q0s2"]);
    assert_eq!(next(), "q0s0");
    queue(&["q1s0", "q1s1"]);
    hold.store(false, Ordering::Release);
    let_go.send(()).unwrap();
    events.rest(&ctl);
    let first_switch = drain();

    queue(&["q0s0", "q0s1", "q0s2"]);
    events.rest(&ctl);
    let back_to_first = drain();

    hold.store(true, Ordering::Release);
    queue(&["q2s0", "q2s1"]);
    assert_eq!(next(), "q2s0");
    ctl.set_offline_mode(true);
    hold.store(false, Ordering::Release);
    let_go.send(()).unwrap();
    events.rest(&ctl);
    let while_offline = drain();
    ctl.set_offline_mode(false);
    ctl.fetch_lyrics_ahead();
    events.rest(&ctl);
    let back_online = drain();

    drop(let_go);
    crate::search::set_current(None);
    events.finish();
    ctl.release_test_window();
    let _ = std::fs::remove_dir_all(&dir);

    assert_eq!(first_switch, ["q1s0", "q1s1"]);
    assert_eq!(back_to_first, ["q0s1", "q0s2"]);
    assert_eq!(while_offline, Vec::<String>::new());
    assert_eq!(back_online, ["q2s1"]);
}

/// Moving on by one in the same queue — even while a song is already in flight — asks every
/// upcoming song once each (none skipped, none asked twice). Jumping further ahead asks the new
/// place next and leaves skipped songs to be asked if the listener goes back.
#[test]
fn moving_on_in_the_same_queue_asks_each_upcoming_song_once() {
    use crate::subsonic::fake;
    let events = test_loop::take();
    let dir = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-lyrics-move")));
    let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
    let hold = Arc::new(AtomicBool::new(true));
    let holding = Arc::clone(&hold);
    let (let_go, held) = std::sync::mpsc::channel::<()>();
    let held = std::sync::Mutex::new(held);
    let (asked, asks) = std::sync::mpsc::channel::<String>();
    let asked = std::sync::Mutex::new(asked);
    let address = fake::server(move |path, _, stream| {
        if path.contains("getLyricsBySongId") {
            let id = path.split(['?', '&']).find_map(|part| part.strip_prefix("id=")).unwrap_or_default().to_string();
            let hold = holding.load(Ordering::Acquire);
            let _ = asked.lock().unwrap().send(id);
            if hold {
                let _ = held.lock().unwrap().recv();
            }
            return fake::ok(stream, r#""lyricsList":{}"#);
        }
        fake::ok(stream, "");
    });
    ctl.set_test_client(crate::subsonic::Client::new(&address, "walker", "made-up"));
    let load = |ids: &[&str], cursor: usize| {
        {
            let mut pb = ctl.playback.borrow_mut();
            pb.queue = ids.iter().map(|id| song(id)).collect();
            pb.order = (0..ids.len()).collect();
            pb.cursor = cursor;
        }
        ctl.fetch_lyrics_ahead();
    };
    let next = || asks.recv_timeout(Duration::from_secs(10)).expect("asked for");
    let drain = || {
        let mut got = Vec::new();
        while let Ok(id) = asks.try_recv() { got.push(id); }
        got
    };

    let songs = ["s0", "s1", "s2", "s3", "s4", "s5", "s6"];
    load(&songs, 0);
    assert_eq!(next(), "s0");
    {
        ctl.playback.borrow_mut().cursor = 1;
        ctl.fetch_lyrics_ahead();
    }
    let_go.send(()).unwrap();
    assert_eq!(next(), "s1");
    {
        ctl.playback.borrow_mut().cursor = 2;
        ctl.fetch_lyrics_ahead();
    }
    hold.store(false, Ordering::Release);
    let_go.send(()).unwrap();
    events.rest(&ctl);
    let mut moved = vec!["s0".to_string(), "s1".to_string()];
    moved.extend(drain());

    let jumped = ["t0", "t1", "t2", "t3", "t4", "t5", "t6"];
    hold.store(true, Ordering::Release);
    load(&jumped, 0);
    assert_eq!(next(), "t0");
    {
        ctl.playback.borrow_mut().cursor = 5;
        ctl.fetch_lyrics_ahead();
    }
    hold.store(false, Ordering::Release);
    let_go.send(()).unwrap();
    events.rest(&ctl);
    let after_jump = drain();
    {
        ctl.playback.borrow_mut().cursor = 1;
        ctl.fetch_lyrics_ahead();
    }
    events.rest(&ctl);
    let after_return = drain();

    drop(let_go);
    events.finish();
    ctl.release_test_window();
    let _ = std::fs::remove_dir_all(&dir);

    assert_eq!(moved, songs);
    assert_eq!(after_jump, ["t5", "t6"]);
    assert_eq!(after_return, ["t1", "t2", "t3", "t4"]);
}

/// A server error for one song counts as asked and moves on to the songs behind it, rather than
/// repeating every 4 s and holding up the rest of the queue.
#[test]
fn a_songs_server_error_does_not_repeat_or_hold_up_the_songs_behind_it() {
    use crate::subsonic::fake;
    let events = test_loop::take();
    let dir = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-lyrics-err")));
    let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
    let asked = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let seen = Arc::clone(&asked);
    let address = fake::server(move |path, _, stream| {
        if path.contains("getLyricsBySongId") {
            let id = path.split(['?', '&']).find_map(|part| part.strip_prefix("id=")).unwrap_or_default().to_string();
            seen.lock().unwrap().push(id.clone());
            if id == "e1" {
                return fake::failed(stream, 70);
            }
            return fake::ok(stream, r#""lyricsList":{}"#);
        }
        fake::ok(stream, "");
    });
    ctl.set_test_client(crate::subsonic::Client::new(&address, "walker", "made-up"));
    {
        let mut pb = ctl.playback.borrow_mut();
        pb.queue = ["e0", "e1", "e2"].into_iter().map(song).collect();
        pb.order = vec![0, 1, 2];
        pb.cursor = 0;
    }
    ctl.fetch_lyrics_ahead();
    events.rest(&ctl);
    ctl.fetch_lyrics_ahead();
    events.rest(&ctl);
    events.finish();
    ctl.release_test_window();
    let _ = std::fs::remove_dir_all(&dir);

    assert_eq!(*asked.lock().unwrap(), ["e0", "e1", "e2"]);
}

/// A rate limit (429) or gateway failure stops lyrics prefetch without marking the song as asked
/// and waits at least 60 s (or the server's wait if longer), rather than repeating on the next
/// tick; a new sign-in clears the wait.
#[test]
fn a_busy_or_gateway_failure_stops_lyrics_prefetch_and_waits() {
    use crate::subsonic::fake;
    use std::io::Write;
    use std::sync::atomic::AtomicU8;
    let events = test_loop::take();
    let dir = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-lyrics-wait")));
    let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
    let mode = Arc::new(AtomicU8::new(0));
    let mode_ref = Arc::clone(&mode);
    let asked = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let seen = Arc::clone(&asked);
    let address = fake::server(move |path, _, stream| {
        if path.contains("getLyricsBySongId") {
            let id = path.split(['?', '&']).find_map(|part| part.strip_prefix("id=")).unwrap_or_default().to_string();
            seen.lock().unwrap().push(id);
            match mode_ref.load(Ordering::Acquire) {
                0 => {
                    let _ = write!(stream, "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 780\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                }
                1 => {
                    let _ = write!(stream, "HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                }
                _ => fake::ok(stream, r#""lyricsList":{}"#),
            }
            return;
        }
        fake::ok(stream, "");
    });
    let queue = |ids: &[&str]| {
        let mut pb = ctl.playback.borrow_mut();
        pb.queue = ids.iter().map(|id| song(id)).collect();
        pb.order = (0..ids.len()).collect();
        pb.cursor = 0;
    };
    let take_asked = || std::mem::take(&mut *asked.lock().unwrap());

    // 429: stopped after one question, not asked again on the next call.
    ctl.set_test_client(crate::subsonic::Client::new(&address, "walker", "made-up"));
    queue(&["r0", "r1"]);
    ctl.fetch_lyrics_ahead();
    events.rest(&ctl);
    ctl.fetch_lyrics_ahead();
    events.rest(&ctl);
    let after_429 = take_asked();

    // 502 (no server Retry-After): still waits 60 s; sign-in reset clears the wait.
    ctl.set_test_client(crate::subsonic::Client::new(&address, "walker", "made-up"));
    ctl.reset_lyrics_ahead();
    mode.store(1, Ordering::Release);
    queue(&["g0", "g1"]);
    ctl.fetch_lyrics_ahead();
    events.rest(&ctl);
    ctl.fetch_lyrics_ahead();
    events.rest(&ctl);
    let after_502 = take_asked();

    mode.store(2, Ordering::Release);
    ctl.reset_lyrics_ahead();
    ctl.fetch_lyrics_ahead();
    events.rest(&ctl);
    let after_reset = take_asked();

    events.finish();
    ctl.release_test_window();
    let _ = std::fs::remove_dir_all(&dir);

    assert_eq!(after_429, ["r0"]);
    assert_eq!(after_502, ["g0"]);
    assert_eq!(after_reset, ["g0", "g1"]);
}

/// Losing the server stops an in-flight lyrics prefetch before its next song, and coming back
/// online asks the remaining unasked songs without repeating the one that finished.
#[test]
fn a_lost_server_stops_lyrics_prefetch_and_coming_back_asks_again() {
    use crate::subsonic::fake;
    let events = test_loop::take();
    let dir = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-lyrics-unreach")));
    let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
    let hold = Arc::new(AtomicBool::new(true));
    let holding = Arc::clone(&hold);
    let (let_go, held) = std::sync::mpsc::channel::<()>();
    let held = std::sync::Mutex::new(held);
    let (asked, asks) = std::sync::mpsc::channel::<String>();
    let asked = std::sync::Mutex::new(asked);
    let address = fake::server(move |path, _, stream| {
        if path.contains("getLyricsBySongId") {
            let id = path.split(['?', '&']).find_map(|part| part.strip_prefix("id=")).unwrap_or_default().to_string();
            let hold = holding.load(Ordering::Acquire);
            let _ = asked.lock().unwrap().send(id);
            if hold {
                let _ = held.lock().unwrap().recv();
            }
            return fake::ok(stream, r#""lyricsList":{}"#);
        }
        fake::ok(stream, "");
    });
    ctl.set_test_client(crate::subsonic::Client::new(&address, "walker", "made-up"));
    {
        let mut pb = ctl.playback.borrow_mut();
        pb.queue = ["u0", "u1", "u2"].into_iter().map(song).collect();
        pb.order = vec![0, 1, 2];
        pb.cursor = 0;
    }
    let next = || asks.recv_timeout(Duration::from_secs(10)).expect("asked for");
    let drain = || {
        let mut got = Vec::new();
        while let Ok(id) = asks.try_recv() { got.push(id); }
        got
    };

    ctl.fetch_lyrics_ahead();
    assert_eq!(next(), "u0");
    ctl.set_unreachable(true);
    hold.store(false, Ordering::Release);
    let_go.send(()).unwrap();
    events.rest(&ctl);
    let while_away = drain();

    ctl.set_unreachable(false);
    ctl.fetch_lyrics_ahead();
    events.rest(&ctl);
    let back_online = drain();

    drop(let_go);
    events.finish();
    ctl.release_test_window();
    let _ = std::fs::remove_dir_all(&dir);

    assert_eq!(while_away, Vec::<String>::new());
    assert_eq!(back_online, ["u1", "u2"]);
}

/// Aurral says "ok", and none, of a song without lyrics; and just the same of one that has left the
/// library, and of one it has but couldn't look up just then. The lyrics kept here stay.
#[test]
fn kept_lyrics_stay_when_the_server_says_there_are_none() {
    use crate::subsonic::fake;
    let events = test_loop::take();
    let dir = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-lyrics-stay")));
    let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
    let line = Arc::new(std::sync::Mutex::new("a made-up marmalade lighthouse"));
    let told = line.clone();
    let address = fake::server(move |path, _, stream| {
        let sets = match *told.lock().unwrap() {
            "" => String::new(),
            line => format!(r#""structuredLyrics":[{{"synced":false,"line":[{{"value":"{line}"}}]}}]"#),
        };
        fake::ok(stream, &if path.contains("getLyricsBySongId") { format!(r#""lyricsList":{{{sets}}}"#) } else { String::new() });
    });
    let server_has = |now: &'static str| *line.lock().unwrap() = now;
    ctl.set_test_client(crate::subsonic::Client::new(&address, "walker", "made-up"));
    let plays = |id: &str| {
        let mut pb = ctl.playback.borrow_mut();
        (pb.queue, pb.order, pb.cursor) = (vec![song(id)], vec![0], 0);
    };
    let page = ctl.ui.global::<ui::Lyrics>();
    // Its lyrics opened, and what stands there once the server has answered.
    let opened = |id: &str| {
        plays(id);
        ctl.load_lyrics();
        events.rest(&ctl);
        page.get_lines().row_data(0).map_or_else(|| page.get_note().to_string(), |line| line.text.to_string())
    };
    let folder = ctl.lyrics_dir().unwrap();
    // Whether there are any, if it is known.
    let kept = |id: &str| crate::lyrics::kept(&folder, id).map(|kept| kept.lyrics.is_some());
    // Fetched ahead, as for a song coming up: again two days later.
    let ahead = |id: &str| {
        for file in std::fs::read_dir(&folder).unwrap().flatten() {
            let file = std::fs::File::options().write(true).open(file.path()).unwrap();
            file.set_modified(std::time::SystemTime::now() - Duration::from_secs(48 * 3600)).unwrap();
        }
        ctl.lyrics_asked.borrow_mut().clear();
        plays(id);
        ctl.fetch_lyrics_ahead();
        events.rest(&ctl);
    };
    // (One of them is in the library.)
    crate::search::set_current(Some(crate::search::Index::new(Library { songs: vec![song("here")], ..Default::default() })));
    for id in ["left", "here"] {
        assert_eq!((opened(id).as_str(), kept(id)), ("a made-up marmalade lighthouse", Some(true)));
    }
    server_has("");
    for id in ["left", "here"] {
        assert_eq!((opened(id).as_str(), kept(id)), ("a made-up marmalade lighthouse", Some(true)));
        ahead(id);
        assert_eq!(kept(id), Some(true));
    }
    // Nothing kept: that there are none is.
    assert_eq!((opened("new").as_str(), kept("new")), ("Your music server doesn't have any for it.", Some(false)));
    // Others come through, there too.
    server_has("a second verse of driftwood");
    for id in ["new", "here"] {
        ctl.lyrics.take();
        assert_eq!((opened(id).as_str(), kept(id)), ("a second verse of driftwood", Some(true)));
    }
    crate::search::set_current(None);
    events.finish();
    ctl.release_test_window();
    let _ = std::fs::remove_dir_all(&dir);
}

/// WIN-CREDITS item 8 (the owner's T06, O10 M1 + repeat-one): changing songs or starting the same
/// song anew from 0.0 s (repeat-one) bumps `Lyrics.top_rev` at once (during an instrumental
/// opening, for untimed lyrics, on manual/remote song changes, and when switching songs while away
/// from Lyrics), while reopening Lyrics for the same song, seeking within it, mid-song reloads, or
/// background lyrics refreshes leave `top_rev` unchanged.
#[test]
fn lyrics_scroll_resets_to_top_on_song_change_and_stays_on_same_song() {
    use crate::subsonic::fake;
    let events = test_loop::take();
    let dir = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-lyrics-scroll-reset")));
    let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
    let address = fake::server(move |path, _, stream| {
        if !path.contains("getLyricsBySongId") {
            return fake::ok(stream, "");
        }
        let body = if path.contains("id=timed-a") {
            r#""lyricsList":{"structuredLyrics":[{"synced":true,"line":[{"start":15000,"value":"First line of A"},{"start":30000,"value":"Second line of A"}]}]}"#
        } else if path.contains("id=timed-b") {
            r#""lyricsList":{"structuredLyrics":[{"synced":true,"line":[{"start":18000,"value":"Opening line of B"},{"start":36000,"value":"Second line of B"}]}]}"#
        } else if path.contains("id=untimed-c") {
            r#""lyricsList":{"structuredLyrics":[{"synced":false,"line":[{"value":"Untimed line one"},{"value":"Untimed line two"}]}]}"#
        } else {
            r#""lyricsList":{"structuredLyrics":[{"synced":false,"line":[{"value":"Fresh song line"}]}]}"#
        };
        fake::ok(stream, body);
    });
    ctl.set_test_client(crate::subsonic::Client::new(&address, "walker", "made-up"));

    let timed_song = |id: &str| Song { duration: 180, ..song(id) };
    let open_route = |route: Route| {
        ctl.nav.borrow_mut().history = vec![HistoryEntry { route, scroll: 0.0 }];
        ctl.nav.borrow_mut().index = 0;
    };
    let switch_to_at = |id: &str, position: f64| {
        {
            let mut pb = ctl.playback.borrow_mut();
            (pb.queue, pb.order, pb.cursor, pb.position) = (vec![timed_song(id)], vec![0], 0, position);
        }
        ctl.track_changed();
        events.rest(&ctl);
    };
    let switch_to = |id: &str| switch_to_at(id, 0.0);

    let page = ctl.ui.global::<ui::Lyrics>();
    open_route(Route::Lyrics);

    // Prime kept lyrics for timed-a, timed-b, and untimed-c (the common prefetched case where
    // Lyrics.lines stays non-empty across a song change).
    for id in ["timed-b", "untimed-c", "timed-a"] {
        switch_to(id);
        assert!(page.get_lines().row_count() >= 2, "lyrics loaded for {id}");
    }

    // 1. Reopening Lyrics for the SAME song must not bump top_rev.
    let rev = page.get_top_rev();
    open_route(Route::Home);
    open_route(Route::Lyrics);
    ctl.load_lyrics();
    events.rest(&ctl);
    assert_eq!(page.get_top_rev(), rev, "reopening lyrics of the same song must not bump top_rev");

    // 2. Seeking within the SAME song must not bump top_rev, while still following timed lines.
    ctl.seek_here(20.0);
    ctl.follow_lyrics(20.0);
    assert_eq!(page.get_top_rev(), rev, "seeking within the same song must not bump top_rev");
    assert_eq!(page.get_active(), 0, "seeking into a timed line marks it active");

    // 2b. Mid-song reload of the same song (e.g. after lost connection) must not bump top_rev.
    switch_to_at("timed-a", 42.0);
    assert_eq!(page.get_top_rev(), rev, "mid-song reload of same song must not bump top_rev");

    // 3. Changing to timed-b (instrumental opening before 18 s) bumps top_rev at once.
    switch_to("timed-b");
    let rev = {
        let now = page.get_top_rev();
        assert!(now > rev, "song change to timed lyrics must bump top_rev immediately");
        now
    };
    assert_eq!(page.get_active(), -1, "no active line yet during instrumental opening");
    ctl.follow_lyrics(5.0);
    assert_eq!(page.get_top_rev(), rev, "top_rev stays steady during instrumental opening");
    assert_eq!(page.get_active(), -1);
    ctl.follow_lyrics(18.5);
    assert_eq!(page.get_active(), 0, "timed lines are still followed once they begin");

    // 4. Changing to untimed-c bumps top_rev at once.
    switch_to("untimed-c");
    let rev = {
        let now = page.get_top_rev();
        assert!(now > rev, "song change to untimed lyrics must bump top_rev immediately");
        now
    };
    assert!(!page.get_timed());
    ctl.follow_lyrics(10.0);
    assert_eq!(page.get_top_rev(), rev);

    // 5. Repeat-one: same song starting anew from 0.0 s (not a seek) bumps top_rev.
    switch_to("untimed-c");
    let rev = {
        let now = page.get_top_rev();
        assert!(now > rev, "repeat-one fresh start of same song must bump top_rev");
        now
    };

    // 6. Changing to a song with no kept lyrics yet bumps top_rev immediately, and the later
    // server answer for that same song does not bump it again.
    switch_to("fresh-d");
    let rev = {
        let now = page.get_top_rev();
        assert!(now > rev, "song change to unkept lyrics must bump top_rev");
        now
    };

    // 7. Changing away and back to the same song while off the Lyrics page bumps top_rev.
    open_route(Route::Home);
    switch_to("timed-a");
    switch_to("fresh-d");
    let rev = {
        let now = page.get_top_rev();
        assert!(now > rev, "song change while away from Lyrics must bump top_rev");
        now
    };
    open_route(Route::Lyrics);
    ctl.load_lyrics();
    events.rest(&ctl);
    assert_eq!(page.get_top_rev(), rev, "reopening after already reset does not double-bump");

    // 8. Clearing playback bumps top_rev.
    {
        let mut pb = ctl.playback.borrow_mut();
        pb.queue.clear();
        pb.order.clear();
        pb.cursor = 0;
    }
    ctl.track_changed();
    events.rest(&ctl);
    assert!(page.get_top_rev() > rev, "emptying playback bumps top_rev");

    events.finish();
    ctl.release_test_window();
    let _ = std::fs::remove_dir_all(&dir);
}

/// LYRICS-LATERS L1: reopening Lyrics (or mounting LyricsPage mid-song) when timed lyrics are
/// already loaded and `Lyrics.active` is already set must scroll the active line into view,
/// without breaking Item 8's top-of-page reset on a song change.
#[test]
fn l1_reopening_lyrics_mid_song_scrolls_active_line_into_view() {
    use slint::private_unstable_api::re_exports::{ComplexText, ItemRc, SimpleText, WindowInner};
    use slint::{ComponentHandle, ModelRc, VecModel};
    use std::time::{Duration, Instant};

    fn line_y(win: &ui::MainWindow, wanted: &str) -> Option<f32> {
        fn visit(item: &ItemRc, wanted: &str) -> Option<f32> {
            let text = item.downcast::<ComplexText>().map(|t| t.as_pin_ref().text().to_string())
                .or_else(|| item.downcast::<SimpleText>().map(|t| t.as_pin_ref().text().to_string()));
            if text.as_deref() == Some(wanted) {
                return Some(item.map_to_window(item.geometry().origin).y);
            }
            let mut child = item.first_child();
            while let Some(at) = child {
                if let Some(y) = visit(&at, wanted) {
                    return Some(y);
                }
                child = at.next_sibling();
            }
            None
        }
        visit(&WindowInner::from_pub(win.window()).window_item_rc()?, wanted)
    }

    let _loop = test_loop::take();
    let win = ui::MainWindow::new().unwrap();
    win.window().set_size(slint::LogicalSize::new(1143.0, 746.0));
    win.show().unwrap();
    let app = win.global::<ui::App>();
    app.set_signed_in(true);

    let rows: Vec<ui::LyricLine> = (0..30)
        .map(|i| ui::LyricLine { text: format!("Lyric line {i}").into(), time: i as f32 * 5.0 })
        .collect();
    let lyrics = win.global::<ui::Lyrics>();
    lyrics.set_lines(ModelRc::new(VecModel::from(rows)));
    lyrics.set_timed(true);
    lyrics.set_active(20);

    let pump_until_in_view = |wanted: &str| -> f32 {
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut last = -1.0_f32;
        while Instant::now() < deadline {
            slint::platform::update_timers_and_animations();
            let _ = win.window().take_snapshot().unwrap();
            if let Some(y) = line_y(&win, wanted) {
                last = y;
                if (0.0..680.0).contains(&y) {
                    return y;
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        last
    };

    // 1. Open Lyrics while line 20 is already active (born active, as on a second opening):
    // layout overflows the window, and the page must scroll line 20 into view.
    app.set_page(ui::Page::Lyrics);
    let _ = win.window().take_snapshot().unwrap();
    let span = line_y(&win, "Lyric line 29").unwrap() - line_y(&win, "Lyric line 0").unwrap();
    assert!(span > 746.0, "lyrics list must overflow the 746 px window (span={span})");
    let y = pump_until_in_view("Lyric line 20");
    assert!((0.0..680.0).contains(&y), "reopened Lyrics mid-song must scroll active line 20 into view (y={y})");

    // 2. Item 8 guard: song change bumps top_rev and resets active to -1 -> back at the top.
    lyrics.set_active(-1);
    lyrics.set_top_rev(lyrics.get_top_rev().wrapping_add(1));
    for _ in 0..4 {
        slint::platform::update_timers_and_animations();
        let _ = win.window().take_snapshot().unwrap();
    }
    let top_y = line_y(&win, "Lyric line 0").unwrap();
    let low_y = line_y(&win, "Lyric line 20").unwrap();
    assert!((0.0..200.0).contains(&top_y), "song change must return line 0 to top (y={top_y})");
    assert!(low_y > 700.0, "song change must move line 20 back below view (y={low_y})");

    // 3. Reopen Lyrics a second time for the same song (Home -> Lyrics with active 20): scrolls back into view.
    app.set_page(ui::Page::Home);
    for _ in 0..2 {
        slint::platform::update_timers_and_animations();
        let _ = win.window().take_snapshot().unwrap();
    }
    lyrics.set_active(20);
    app.set_page(ui::Page::Lyrics);
    let y2 = pump_until_in_view("Lyric line 20");
    assert!((0.0..680.0).contains(&y2), "second reopen of Lyrics mid-song must scroll active line 20 into view (y={y2})");

    win.hide().unwrap();
}

/// WIN-LYRICS-RESIZE: resizing or maximising the window mid-line while timed lyrics are open must
/// bring the lit line back into view without waiting for the next lyric line.
#[test]
fn lyrics_resize_mid_line_keeps_active_line_in_view() {
    use slint::private_unstable_api::re_exports::{ComplexText, ItemRc, SimpleText, WindowInner};
    use slint::{ComponentHandle, ModelRc, VecModel};
    use std::time::{Duration, Instant};

    fn line_y(win: &ui::MainWindow, wanted: &str) -> Option<f32> {
        fn visit(item: &ItemRc, wanted: &str) -> Option<f32> {
            let text = item.downcast::<ComplexText>().map(|t| t.as_pin_ref().text().to_string())
                .or_else(|| item.downcast::<SimpleText>().map(|t| t.as_pin_ref().text().to_string()));
            if text.as_deref() == Some(wanted) {
                return Some(item.map_to_window(item.geometry().origin).y);
            }
            let mut child = item.first_child();
            while let Some(at) = child {
                if let Some(y) = visit(&at, wanted) {
                    return Some(y);
                }
                child = at.next_sibling();
            }
            None
        }
        visit(&WindowInner::from_pub(win.window()).window_item_rc()?, wanted)
    }

    let _loop = test_loop::take();
    let win = ui::MainWindow::new().unwrap();
    win.window().set_size(slint::LogicalSize::new(1143.0, 746.0));
    win.show().unwrap();
    let app = win.global::<ui::App>();
    app.set_signed_in(true);

    let line_text = |i: usize| format!(
        "Lyric line {i} carries enough words across the chorus to wrap onto extra lines when the window narrows"
    );
    let rows: Vec<ui::LyricLine> = (0..30)
        .map(|i| ui::LyricLine { text: line_text(i).into(), time: i as f32 * 5.0 })
        .collect();
    let lyrics = win.global::<ui::Lyrics>();
    lyrics.set_lines(ModelRc::new(VecModel::from(rows)));
    lyrics.set_timed(true);
    lyrics.set_active(20);

    let pump_until_in_view = |wanted: &str, max_y: f32| -> f32 {
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut last = -1.0_f32;
        while Instant::now() < deadline {
            slint::platform::update_timers_and_animations();
            let _ = win.window().take_snapshot().unwrap();
            if let Some(y) = line_y(&win, wanted) {
                last = y;
                if (0.0..max_y).contains(&y) {
                    return y;
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        last
    };

    let target = line_text(20);
    app.set_page(ui::Page::Lyrics);
    let y_wide = pump_until_in_view(&target, 680.0);
    assert!((0.0..680.0).contains(&y_wide), "initial 1143x746 open must scroll active line into view (y={y_wide})");
    let wide_span = line_y(&win, &line_text(29)).unwrap() - line_y(&win, &line_text(0)).unwrap();

    // 1. Narrow and shorten the window mid-line (same active line 20, page stays open):
    // extra line wrapping pushes line 20 below the fold; LyricsPage must scroll it back in view.
    win.window().set_size(slint::LogicalSize::new(820.0, 560.0));
    let _ = win.window().take_snapshot().unwrap();
    let narrow_span = line_y(&win, &line_text(29)).unwrap() - line_y(&win, &line_text(0)).unwrap();
    assert!(narrow_span > wide_span, "narrowing window must wrap lines taller (wide={wide_span}, narrow={narrow_span})");
    let y_narrow = pump_until_in_view(&target, 480.0);
    assert!(
        (0.0..480.0).contains(&y_narrow),
        "resizing to 820x560 mid-line must scroll active line 20 back into view (y={y_narrow})"
    );

    // 2. Widen and heighten back to 1143x746 (as when maximising): active line stays in view.
    win.window().set_size(slint::LogicalSize::new(1143.0, 746.0));
    let y_grown = pump_until_in_view(&target, 680.0);
    assert!(
        (0.0..680.0).contains(&y_grown),
        "resizing back to 1143x746 mid-line must keep active line 20 in view (y={y_grown})"
    );

    win.hide().unwrap();
}

/// WIN-LYRICS-RESIZE (O10 anchor mend): opening Lyrics in a low 820x560 window with long wrapped
/// lines must still scroll the active line into view and keep following subsequent active lines
/// (the anchor must not be taller than the lyrics viewport).
#[test]
fn lyrics_follows_long_active_line_at_820x560() {
    use slint::private_unstable_api::re_exports::{ComplexText, ItemRc, SimpleText, WindowInner};
    use slint::{ComponentHandle, ModelRc, VecModel};
    use std::time::{Duration, Instant};

    fn line_y(win: &ui::MainWindow, wanted: &str) -> Option<f32> {
        fn visit(item: &ItemRc, wanted: &str) -> Option<f32> {
            let text = item.downcast::<ComplexText>().map(|t| t.as_pin_ref().text().to_string())
                .or_else(|| item.downcast::<SimpleText>().map(|t| t.as_pin_ref().text().to_string()));
            if text.as_deref() == Some(wanted) {
                return Some(item.map_to_window(item.geometry().origin).y);
            }
            let mut child = item.first_child();
            while let Some(at) = child {
                if let Some(y) = visit(&at, wanted) {
                    return Some(y);
                }
                child = at.next_sibling();
            }
            None
        }
        visit(&WindowInner::from_pub(win.window()).window_item_rc()?, wanted)
    }

    let _loop = test_loop::take();
    let win = ui::MainWindow::new().unwrap();
    win.window().set_size(slint::LogicalSize::new(820.0, 560.0));
    win.show().unwrap();
    let app = win.global::<ui::App>();
    app.set_signed_in(true);
    app.set_queue_open(false);

    let line_text = |i: usize| format!(
        "Lyric line {i} carries enough words across the chorus to wrap onto extra lines when the window narrows"
    );
    let rows: Vec<ui::LyricLine> = (0..40)
        .map(|i| ui::LyricLine { text: line_text(i).into(), time: i as f32 * 5.0 })
        .collect();
    let lyrics = win.global::<ui::Lyrics>();
    lyrics.set_lines(ModelRc::new(VecModel::from(rows)));
    lyrics.set_timed(true);
    lyrics.set_active(20);

    let pump_until_in_view = |wanted: &str| -> f32 {
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut last = -1.0_f32;
        while Instant::now() < deadline {
            slint::platform::update_timers_and_animations();
            let _ = win.window().take_snapshot().unwrap();
            if let Some(y) = line_y(&win, wanted) {
                last = y;
                if (0.0..480.0).contains(&y) {
                    return y;
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        last
    };

    app.set_page(ui::Page::Lyrics);
    let y20 = pump_until_in_view(&line_text(20));
    assert!((0.0..480.0).contains(&y20), "820x560 Lyrics open must scroll wrapped line 20 into view (y={y20})");

    lyrics.set_active(21);
    let y21 = pump_until_in_view(&line_text(21));
    assert!((0.0..480.0).contains(&y21), "820x560 Lyrics must keep wrapped line 21 in view (y={y21})");

    let before35 = line_y(&win, &line_text(35)).unwrap();
    assert!(before35 > 480.0, "line 35 must start below the 820x560 fold (y={before35})");
    lyrics.set_active(35);
    let y35 = pump_until_in_view(&line_text(35));
    assert!((0.0..480.0).contains(&y35), "820x560 Lyrics must scroll wrapped line 35 into view (y={y35})");

    win.hide().unwrap();
}

/// WIN-LYRICS-RESIZE (O10 anchor mend): in a low 1143x560 Now Playing window (with the queue panel
/// closed so lyrics sit beside the cover), one-row timed lyrics must scroll to the active line on
/// opening and keep following subsequent active lines.
#[test]
fn now_playing_follows_active_line_at_1143x560() {
    use slint::private_unstable_api::re_exports::{ComplexText, ItemRc, SimpleText, WindowInner};
    use slint::{ComponentHandle, ModelRc, VecModel};
    use std::time::{Duration, Instant};

    fn line_y(win: &ui::MainWindow, wanted: &str) -> Option<f32> {
        fn visit(item: &ItemRc, wanted: &str) -> Option<f32> {
            let text = item.downcast::<ComplexText>().map(|t| t.as_pin_ref().text().to_string())
                .or_else(|| item.downcast::<SimpleText>().map(|t| t.as_pin_ref().text().to_string()));
            if text.as_deref() == Some(wanted) {
                return Some(item.map_to_window(item.geometry().origin).y);
            }
            let mut child = item.first_child();
            while let Some(at) = child {
                if let Some(y) = visit(&at, wanted) {
                    return Some(y);
                }
                child = at.next_sibling();
            }
            None
        }
        visit(&WindowInner::from_pub(win.window()).window_item_rc()?, wanted)
    }

    let _loop = test_loop::take();
    let win = ui::MainWindow::new().unwrap();
    win.window().set_size(slint::LogicalSize::new(1143.0, 560.0));
    win.show().unwrap();
    let app = win.global::<ui::App>();
    app.set_signed_in(true);
    app.set_queue_open(false);
    win.global::<ui::Player>().set_has_track(true);

    let line_text = |i: usize| format!("Lyric line {i}");
    let rows: Vec<ui::LyricLine> = (0..40)
        .map(|i| ui::LyricLine { text: line_text(i).into(), time: i as f32 * 5.0 })
        .collect();
    let lyrics = win.global::<ui::Lyrics>();
    lyrics.set_lines(ModelRc::new(VecModel::from(rows)));
    lyrics.set_timed(true);
    lyrics.set_active(20);

    let pump_until_in_view = |wanted: &str| -> f32 {
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut last = -1.0_f32;
        while Instant::now() < deadline {
            slint::platform::update_timers_and_animations();
            let _ = win.window().take_snapshot().unwrap();
            if let Some(y) = line_y(&win, wanted) {
                last = y;
                if (0.0..480.0).contains(&y) {
                    return y;
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        last
    };

    app.set_page(ui::Page::NowPlaying);
    let y20 = pump_until_in_view(&line_text(20));
    assert!((0.0..480.0).contains(&y20), "1143x560 Now Playing open must scroll line 20 into view (y={y20})");

    lyrics.set_active(21);
    let y21 = pump_until_in_view(&line_text(21));
    assert!((0.0..480.0).contains(&y21), "1143x560 Now Playing must keep line 21 in view (y={y21})");

    let before35 = line_y(&win, &line_text(35)).unwrap();
    assert!(before35 > 480.0, "line 35 must start below the 1143x560 Now Playing fold (y={before35})");
    lyrics.set_active(35);
    let y35 = pump_until_in_view(&line_text(35));
    assert!((0.0..480.0).contains(&y35), "1143x560 Now Playing must scroll line 35 into view (y={y35})");

    win.hide().unwrap();
}
