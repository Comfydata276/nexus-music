use super::*;
use crate::search;
use slint::platform::PointerEventButton::{self, Left, Right};

fn song(id: &str, title: &str) -> Song {
    Song { id: id.into(), title: title.into(), ..Default::default() }
}

fn library() -> Library {
    let card = |id: &str| CardData { id: id.into(), ..Default::default() };
    Library {
        // Deliberately opposite to the ranking.
        songs: vec![song("second", "Hour One"), song("song", "Glass Lantern")],
        artists: vec![card("juniper")], albums: vec![card("glass")], ..Default::default()
    }
}

fn ranks(library: Option<&Library>) -> PageData {
    let mut answer = example(10);
    answer.unique_songs = 4;
    answer.songs = [
        ("gone", "Copper Rain", 4), ("song", "Glass Lantern", 3),
        ("missing", "Tidal Window", 2), ("second", "Hour One", 1),
    ].into_iter().map(|(key, name, plays)| Rank {
        key: key.into(), name: name.into(), plays, heard_ms: plays * 30_000, ..answer.songs[0].clone()
    }).collect();
    let playlist = Playlist { id: "night".into(), name: "Night Drive".into(), ..Default::default() };
    december::project(Some(&answer), ViewState::default(), library, &[playlist])
}

fn ranked_window(check: impl FnOnce(&Shown)) {
    // Drop the shared index even on an assertion failure, before releasing the window loop.
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) { search::set_current(None); }
    }
    run(|win, live| {
        let ctl = &win.ctl;
        ctl.wire();
        painted(ctl, live);
        let library = library();
        ctl.apply_page(ranks(Some(&library)), 0.);
        let _reset = Reset;
        search::set_current(Some(search::Index::new(library)));
        win.settle();
        check(win);
    });
}

fn press(win: &Shown, title: &str, button: PointerEventButton, times: usize) {
    let window = win.ctl.ui.window();
    let view = win.ctl.ui.global::<ui::View>();
    view.set_scroll_y(view.get_scroll_y() + 220. - last_text(win, title).min_y());
    win.settle();
    let at = last_text(win, title).center();
    assert!((200.0..260.0).contains(&at.y), "{title} outside the click area");
    let position = slint::LogicalPosition::new(at.x, at.y);
    window.dispatch_event(WindowEvent::PointerMoved { position });
    for _ in 0..times {
        window.dispatch_event(WindowEvent::PointerPressed { position, button });
        window.dispatch_event(WindowEvent::PointerReleased { position, button });
        slint::platform::update_timers_and_animations();
    }
    win.settle();
}

fn queue(win: &Shown, expected: &[&str], cursor: usize) {
    let pb = win.ctl.playback.borrow();
    let ids: Vec<_> = pb.order.iter().map(|&i| pb.queue[i].id.as_str()).collect();
    assert_eq!(ids, expected);
    assert_eq!(pb.cursor, cursor);
}

#[test]
fn december_double_click_first_plays_the_available_ranking_in_order() {
    ranked_window(|win| {
        press(win, "Glass Lantern", Left, 2);
        queue(win, &["song", "second"], 0);
    });
}

#[test]
fn december_double_click_second_skips_missing_entries_in_the_cursor() {
    ranked_window(|win| {
        press(win, "Hour One", Left, 2);
        queue(win, &["song", "second"], 1);
    });
}

#[test]
fn december_enter_on_a_focused_rank_plays_the_available_ranking() {
    ranked_window(|win| {
        win.ctl.ui.invoke_keys_to_window();
        for _ in 0..4 { win.key(Key::Tab); } // Back, Refresh, Glass Lantern, Hour One
        win.key(Key::Return);
        queue(win, &["song", "second"], 1);
    });
}

#[test]
fn december_enter_on_selection_rechecks_the_other_songs_too() {
    ranked_window(|win| {
        press(win, "Glass Lantern", Left, 1);
        win.key(Key::Return);
        queue(win, &["song", "second"], 0);
        let mut current = library();
        current.songs.retain(|s| s.id == "song");
        search::set_current(Some(search::Index::new(current)));
        win.key(Key::Return);
        queue(win, &["song"], 0);

        // Removing the chosen ID must not start the remaining song instead.
        let mut other = library();
        other.songs.retain(|s| s.id == "second");
        search::set_current(Some(search::Index::new(other)));
        win.key(Key::Return);
        queue(win, &["song"], 0);
    });
}

#[test]
fn december_song_menu_adds_to_the_existing_queue_and_rechecks_the_target() {
    ranked_window(|win| {
        let ctl = &win.ctl;
        ctl.enqueue(vec![song("old", "Keep playing")], false);
        let menu = ctl.ui.global::<ui::Menu>();
        press(win, "Tidal Window", Right, 1);
        assert!(!menu.get_open(), "missing song opened a menu");
        press(win, "Hour One", Right, 1);
        assert!(menu.get_open(), "no menu for the ranked song");
        assert_eq!(menu.get_title(), "Hour One");
        for id in ["play-next", "add-queue", "add-to", "details"] {
            assert!(menu.get_entries().iter().any(|entry| entry.id == id), "missing {id}");
        }
        ctl.act_on_menu("add-queue");
        queue(win, &["old", "second"], 0);

        press(win, "Glass Lantern", Right, 1);
        assert!(menu.get_open());
        let mut current = library();
        current.songs.retain(|s| s.id != "song");
        search::set_current(Some(search::Index::new(current)));
        ctl.act_on_menu("add-queue");
        queue(win, &["old", "second"], 0);
    });
}

#[test]
fn december_tab_focus_has_the_rank_name_role_and_working_default_action() {
    use slint::private_unstable_api::re_exports::{
        AccessibilityAction, AccessibleRole, AccessibleStringProperty, SupportedAccessibilityAction,
    };
    ranked_window(|win| {
        let ui = &win.ctl.ui;
        let view = ui.global::<ui::View>();
        let mut ranks = Vec::new();
        for block in view.get_december().blocks.iter() {
            for (index, row) in block.rows.iter().enumerate() {
                if row.available {
                    ranks.push((block.slot, index as i32, row.name, row.spoken));
                }
            }
        }
        assert_eq!(ranks.iter().map(|r| r.2.as_str()).collect::<Vec<_>>(), [
            "Glass Lantern", "Hour One", "Juniper Static", "Glasswork", "Folk", "Night Drive",
        ]);
        let activated = Rc::new(Cell::new(None));
        let seen = activated.clone();
        view.on_december_activate(move |slot, index| seen.set(Some((slot, index))));
        ui.invoke_keys_to_window();
        win.key(Key::Tab); // Back
        win.key(Key::Tab); // Refresh
        for (slot, index, name, spoken) in ranks {
            win.key(Key::Tab);
            let focus = WindowInner::from_pub(ui.window()).focus_item.borrow().upgrade().expect("Tab lost focus");
            assert!(focus.is_accessible(), "{name} has no accessible focus item");
            assert_eq!(focus.accessible_role(), AccessibleRole::Button, "{name}");
            assert_eq!(focus.accessible_string_property(AccessibleStringProperty::Label), Some(spoken), "{name}");
            assert!(focus.supported_accessibility_actions().contains(SupportedAccessibilityAction::Default), "{name}");
            focus.accessible_action(&AccessibilityAction::Default);
            assert_eq!(activated.take(), Some((slot, index)), "{name} activated a different row");
        }
    });
}

#[test]
fn december_song_columns_stay_aligned_even_when_all_matches_disappear() {
    ranked_window(|win| {
        for (width, height) in [(820., 560.), (1143., 746.)] {
            let ctl = &win.ctl;
            ctl.ui.window().set_size(slint::LogicalSize::new(width, height));
            ctl.ui.global::<ui::App>().set_queue_open(width >= 1100.);
            ctl.apply_page(ranks(Some(&library())), 0.);
            win.settle();
            let x = last_text(win, "Glass Lantern").min_x();
            let right = last_text(win, "3 plays").max_x();
            for all_missing in [false, true] {
                if all_missing {
                    ctl.apply_page(ranks(None), 0.);
                    win.settle();
                }
                for title in ["Copper Rain", "Glass Lantern", "Tidal Window", "Hour One"] {
                    assert_eq!(last_text(win, title).min_x(), x, "{width} {title}, all missing: {all_missing}");
                }
                for count in ["4 plays", "3 plays", "2 plays", "1 play"] {
                    assert_eq!(last_text(win, count).max_x(), right, "{width} {count}, all missing: {all_missing}");
                }
            }
        }
    });
}

/// `key` with `with` held, as the window gets it.
fn held(win: &Shown, with: Key, key: impl Into<slint::SharedString>) {
    let window = win.ctl.ui.window();
    window.dispatch_event(WindowEvent::KeyPressed { text: with.into() });
    win.key(key);
    window.dispatch_event(WindowEvent::KeyReleased { text: with.into() });
}

fn lit(win: &Shown) -> Vec<String> {
    win.ctl.december_songs().unwrap().rows.iter().filter(|row| row.track.selected).map(|row| row.name.into()).collect()
}

#[test]
fn december_menu_keys_open_the_focused_songs_menu() {
    ranked_window(|win| {
        let ctl = &win.ctl;
        let menu = ctl.ui.global::<ui::Menu>();
        ctl.enqueue(vec![song("old", "Keep playing")], false);
        // The one clicked before is not the one the keyboard is on.
        press(win, "Glass Lantern", Left, 1);
        ctl.ui.invoke_keys_to_window();
        for _ in 0..4 { win.key(Key::Tab); } // Back, Refresh, Glass Lantern, Hour One
        for shifted in [false, true] {
            if shifted { held(win, Key::Shift, Key::F10) } else { win.key(Key::Menu) }
            assert!(menu.get_open(), "no menu, Shift+F10: {shifted}");
            assert_eq!(menu.get_title(), "Hour One", "Shift+F10: {shifted}");
            assert_eq!(lit(win), ["Hour One"]);
            // Beside its own song, and in the window.
            let row = last_text(win, "Hour One");
            assert!((row.min_y() - 30.0..row.max_y() + 30.0).contains(&menu.get_y()), "menu at {} for a song at {row:?}", menu.get_y());
            win.key(Key::Escape);
            assert!(!menu.get_open(), "Escape left the menu up");
        }
        // The song still has the keyboard, and the menu adds that song.
        win.key(Key::Menu);
        ctl.act_on_menu("add-queue");
        queue(win, &["old", "second"], 0);
    });
}

#[test]
fn december_menu_keys_do_nothing_off_a_song() {
    ranked_window(|win| {
        let ctl = &win.ctl;
        let menu = ctl.ui.global::<ui::Menu>();
        ctl.ui.invoke_keys_to_window();
        for at in ["the page", "Back", "Refresh"] {
            win.key(Key::Menu);
            held(win, Key::Shift, Key::F10);
            assert!(!menu.get_open(), "a menu from {at}");
            win.key(Key::Tab);
        }
        win.key(Key::Tab); // Hour One
        win.key(Key::Tab); // Juniper Static, an artist
        win.key(Key::Menu);
        assert!(!menu.get_open(), "a menu from an artist");
        for _ in 0..2 { held(win, Key::Shift, Key::Backtab); }
        win.key(Key::Menu);
        assert_eq!(menu.get_title(), "Glass Lantern");
        win.key(Key::Escape);
        // The song goes from the library with the keyboard on it.
        let mut current = library();
        current.songs.retain(|s| s.id != "song");
        ctl.apply_page(ranks(Some(&current)), ctl.ui.global::<ui::View>().get_scroll_y());
        search::set_current(Some(search::Index::new(current)));
        win.settle();
        win.key(Key::Menu);
        held(win, Key::Shift, Key::F10);
        assert!(!menu.get_open(), "a missing song opened a menu");
    });
}

/// What Ctrl+A does on "Your stats" (`stats_select_all_lights_every_song_and_the_menu_takes_them`).
#[test]
fn december_select_all_lights_every_song_and_the_menu_takes_them() {
    ranked_window(|win| {
        let ctl = &win.ctl;
        let menu = ctl.ui.global::<ui::Menu>();
        let view = ctl.ui.global::<ui::View>();
        ctl.ui.invoke_keys_to_window();
        for _ in 0..4 { win.key(Key::Tab); }
        for one_lit in [false, true] {
            if one_lit {
                press(win, "Glass Lantern", Left, 1);
                assert_eq!(lit(win), ["Glass Lantern"]);
            }
            held(win, Key::Control, "a");
            assert_eq!(lit(win), ["Glass Lantern", "Hour One"], "one lit before: {one_lit}");
            assert_eq!(view.get_selection_count(), 2);
            win.key(Key::Menu);
            assert_eq!(menu.get_title(), "2 songs", "one lit before: {one_lit}");
            win.key(Key::Escape);
            assert_eq!(view.get_selection_count(), 2, "the menu's Escape");
            win.key(Key::Escape);
            assert_eq!(view.get_selection_count(), 0);
            assert!(lit(win).is_empty());
        }
    });
}
