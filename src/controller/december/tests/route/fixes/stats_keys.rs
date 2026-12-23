use super::*;

fn stats(width: f32, height: f32, songs: usize) -> (Shown, String) {
    let win = Shown::new("stats-keys", width, height);
    let ctl = &win.ctl;
    ctl.open_stats_fixture(0);
    let plays = win.plays.clone();
    ctl.ui.global::<ui::View>().on_activate_selection(move || plays.set(plays.get() + 1));
    ctl.ui.global::<ui::App>().set_queue_open(width >= 1100.);
    ctl.ui.global::<ui::View>().on_move_selection(|delta, extend| {
        crate::controller::with(|ctl| ctl.move_selection(delta, extend));
    });
    let mut page = crate::pages::stats_page(0, None, "", None, &[]);
    page.stats = (1..=6).map(|i| (format!("Figure {i}"), "minutes listened".into())).collect();
    let shelf = |name: &str| crate::pages::ShelfData {
        title: name.into(), cards: vec![CardData { title: "Lantern".into(), ..Default::default() }],
        ..Default::default()
    };
    page.lead = vec![shelf("Top artists")];
    page.tracks_title = "Top songs".into();
    page.songs = (0..songs).map(|i| Song { id: i.to_string(), title: format!("Song {i}"), ..Default::default() }).collect();
    page.shelves = vec![shelf("Top albums")];
    let about = "How we count the songs you played. ".repeat(140);
    page.about = about.clone();
    ctl.apply_page(page, 0.);
    win.settle();
    ctl.ui.invoke_keys_to_window();
    (win, about)
}

fn read_page(width: f32, height: f32) {
    let _loop = test_loop::take();
    let (win, about) = stats(width, height, 3);
    let view = win.ctl.ui.global::<ui::View>();
    for _ in 0..3 { win.key(Key::DownArrow); }
    assert_eq!(view.get_cursor_row(), 2);
    let bottom = height - 84.;
    assert!(last_text(&win, &about).max_y() > bottom);
    let before = view.get_scroll_y();
    win.key(Key::DownArrow);
    assert_eq!(view.get_cursor_row(), 2);
    assert_eq!(view.get_scroll_y(), before - 40., "Down stopped at the last song at {width}");
    win.key(Key::End);
    let end = view.get_scroll_y();
    assert!(last_text(&win, &about).max_y() <= bottom);
    win.key(Key::DownArrow);
    assert_eq!(view.get_scroll_y(), end);
    for _ in 0..100 {
        if view.get_after_songs() + view.get_scroll_y() > 8. { break; }
        win.key(Key::UpArrow);
        assert_eq!(view.get_cursor_row(), 2);
        assert_eq!(view.get_selection_count(), 1);
    }
    win.key(Key::UpArrow);
    assert_eq!(view.get_cursor_row(), 1);
    win.key(Key::Home);
    assert_eq!(view.get_cursor_row(), 0);
    win.key(Key::Home);
    win.key(Key::UpArrow);
    assert_eq!(view.get_scroll_y(), 0.);
    assert!(last_text(&win, "Figure 1").min_y() >= view.get_search_top());
    if last_text(&win, "Song 0").min_y() > bottom + 40. {
        win.key(Key::PageDown);
        assert!(view.get_scroll_y() < 0.);
        assert_eq!(view.get_cursor_row(), 0);
    }
    assert_eq!(win.plays.get(), 0);
}

#[test]
fn stats_keys_reach_about_below_the_songs_and_return_to_the_figures() {
    read_page(820., 560.);
}

#[test]
fn stats_keys_reach_about_and_return_with_the_queue_beside() {
    read_page(1143., 746.);
}

#[test]
fn stats_keys_respect_queue_focus_then_scroll_without_songs() {
    let _loop = test_loop::take();
    let (win, _) = stats(1143., 746., 0);
    let app = win.ctl.ui.global::<ui::App>();
    let player = win.ctl.ui.global::<ui::Player>();
    let view = win.ctl.ui.global::<ui::View>();
    player.set_queue(slint::ModelRc::new(slint::VecModel::from(vec![ui::Track::default(); 3])));
    player.set_queue_cursor(0);
    win.key(Key::F6);
    assert!(app.get_keys_in_queue());
    for (key, row) in [(Key::DownArrow, 1), (Key::UpArrow, 0), (Key::End, 0), (Key::Home, 0),
        (Key::PageDown, 0), (Key::PageUp, 0)] {
        win.key(key);
        assert_eq!(player.get_queue_cursor(), row);
        assert_eq!(view.get_scroll_y(), 0.);
    }
    win.key(Key::F6);
    win.key(Key::PageDown);
    assert!(!app.get_keys_in_queue() && view.get_scroll_y() < 0.);
    win.key(Key::PageUp);
    assert_eq!(view.get_scroll_y(), 0.);
    assert_eq!(view.get_cursor_row(), -1);
    assert_eq!(win.plays.get(), 0);
}

// Cross the entire list without moving the selection. When only the other
// end is visible, resume there, not twenty-three rows away.
fn cross(from_bottom: bool) {
    let _loop = test_loop::take();
    let (win, _) = stats(820., 560., 25);
    let view = win.ctl.ui.global::<ui::View>();
    let (start, end, toward, away, old, near) = if from_bottom {
        (Key::UpArrow, Key::End, Key::DownArrow, Key::Home, 24, 0)
    } else {
        (Key::DownArrow, Key::Home, Key::UpArrow, Key::End, 0, 24)
    };
    win.key(start);
    win.key(end);
    win.key(away);
    let hidden = || if from_bottom {
        view.get_stats_songs_top() + view.get_scroll_y() >= view.get_stack_height()
    } else {
        view.get_stats_songs_bottom() + view.get_scroll_y() <= 0.
    };
    assert!(hidden());
    for _ in 0..100 {
        if !hidden() { break; }
        win.key(toward);
        assert_eq!(view.get_cursor_row(), old);
    }
    assert!(!hidden());
    win.key(toward);
    assert_eq!(view.get_cursor_row(), near);
    let title = last_text(&win, &format!("Song {near}"));
    assert!(title.min_y() >= view.get_search_top() && title.max_y() <= 476.);
    assert_eq!(win.plays.get(), 0);
}

#[test]
fn stats_keys_home_from_about_resumes_at_the_first_row() { cross(true); }

#[test]
fn stats_keys_end_from_figures_resumes_at_the_last_row() { cross(false); }

fn return_to_song(first: bool) {
    let _loop = test_loop::take();
    let (win, _) = stats(820., 560., 25);
    let view = win.ctl.ui.global::<ui::View>();
    let (pick, leave, cross, row) = if first {
        (Key::DownArrow, Key::Home, Key::End, 0)
    } else {
        (Key::UpArrow, Key::End, Key::Home, 24)
    };
    win.key(pick);
    for edge in [leave, cross] {
        // Return revealed the selection. Leave the list again before crossing it.
        if edge == cross { win.key(leave); }
        win.key(edge);
        if edge == cross {
            // The opposite song is on screen. The selected one is still hidden.
            view.set_scroll_y(if first {
                view.get_stack_height() - view.get_stats_songs_bottom()
            } else { -view.get_stats_songs_top() });
            win.settle();
        }
        assert_eq!(view.get_cursor_row(), row);
        let name = format!("Song {row}");
        let before = last_text(&win, &name);
        assert!(before.max_y() <= view.get_search_top() || before.min_y() >= 476.);
        let count = win.plays.get();
        win.key(Key::Return);
        assert_eq!(win.plays.get(), count, "activated unseen song {row}");
        assert_eq!(view.get_cursor_row(), row);
        let after = last_text(&win, &name);
        assert!(after.min_y() >= view.get_search_top() && after.max_y() <= 476.);
        win.key(Key::Return);
        assert_eq!(win.plays.get(), count + 1, "visible song should activate once");
    }
}

#[test]
fn stats_keys_return_reveals_the_hidden_first_song_before_playing() { return_to_song(true); }

#[test]
fn stats_keys_return_reveals_the_hidden_last_song_before_playing() { return_to_song(false); }

// Reproduce a 96 px wheel scroll without moving the cursor. Middle songs
// still belong to the selection even when the selected row has disappeared.
fn hidden_middle(keys: &[Key], row: i32, wheel: f32, arrow: Key, expected: i32) {
    let _loop = test_loop::take();
    let (win, _) = stats(820., 560., 25);
    let view = win.ctl.ui.global::<ui::View>();
    for &key in keys { win.key(key); }
    assert_eq!(view.get_cursor_row(), row);
    view.set_scroll_y(view.get_scroll_y() + wheel);
    win.settle();
    let title = last_text(&win, &format!("Song {row}"));
    assert!(title.max_y() <= view.get_search_top() || title.min_y() >= 476.);
    win.key(arrow);
    assert_eq!(view.get_cursor_row(), expected);
    let selected = last_text(&win, &format!("Song {expected}"));
    assert!(selected.min_y() >= view.get_search_top() && selected.max_y() <= 476.);
    assert_eq!(win.plays.get(), 0);
}

#[test]
fn stats_keys_down_after_wheeling_song_21_out_selects_22() {
    hidden_middle(&[Key::DownArrow, Key::PageDown, Key::PageDown], 20, 96., Key::DownArrow, 21);
}

#[test]
fn stats_keys_up_after_wheeling_song_15_out_selects_14() {
    hidden_middle(&[Key::UpArrow, Key::PageUp], 14, -96., Key::UpArrow, 13);
}

/// The keys December's songs are to match: Ctrl+A with no song chosen, then with one.
#[test]
fn stats_select_all_lights_every_song_and_the_menu_takes_them() {
    let _loop = test_loop::take();
    let (win, _) = stats(1143., 746., 3);
    let ctl = &win.ctl;
    ctl.wire();
    let (view, menu) = (ctl.ui.global::<ui::View>(), ctl.ui.global::<ui::Menu>());
    let window = ctl.ui.window();
    let held = |with: Key, key: slint::SharedString| {
        window.dispatch_event(WindowEvent::KeyPressed { text: with.into() });
        win.key(key);
        window.dispatch_event(WindowEvent::KeyReleased { text: with.into() });
    };
    let lit = || view.get_tracks().iter().filter(|t| t.selected).map(|t| t.title.to_string()).collect::<Vec<_>>();
    let all = ["Song 0", "Song 1", "Song 2"];
    held(Key::Control, "a".into());
    assert_eq!(lit(), all);
    assert_eq!((view.get_selection_count(), view.get_cursor_row()), (3, -1));
    // No song has the keyboard: no menu.
    win.key(Key::Menu);
    assert!(!menu.get_open());
    win.key(Key::Escape);
    assert_eq!((view.get_selection_count(), view.get_cursor_row()), (0, -1));

    for _ in 0..2 { win.key(Key::DownArrow); }
    assert_eq!(lit(), ["Song 1"]);
    held(Key::Control, "a".into());
    assert_eq!(lit(), all);
    assert_eq!((view.get_selection_count(), view.get_cursor_row()), (3, 1));
    for shifted in [false, true] {
        if shifted { held(Key::Shift, Key::F10.into()) } else { win.key(Key::Menu) }
        assert_eq!(menu.get_title(), "3 songs");
        win.key(Key::Escape);
        assert!(!menu.get_open());
        assert_eq!(view.get_selection_count(), 3, "the menu's Escape");
    }
    win.key(Key::Escape);
    assert_eq!((view.get_selection_count(), view.get_cursor_row()), (0, -1));
}
