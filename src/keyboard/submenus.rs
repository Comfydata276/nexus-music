//! WIN-MENUS item 3: submenus open beside the parent menu on hover, click and keyboard Right,
//! stay inside 820x560 and 1143x746 (flipping left or shifting up when needed), close on moving
//! to another parent row or Left / Escape, and never show a Back panel.

use slint::{ComponentHandle, Model};
use slint::platform::{Key, WindowEvent};
use slint::private_unstable_api::re_exports::{
    AccessibleStringProperty, ItemRc, LogicalRect, WindowInner,
};

use super::tests::Shown;
use crate::controller::Route;
use crate::subsonic::{Credit, Playlist, Song};
use crate::ui;

fn find_rect(item: &ItemRc, label: &str) -> Option<LogicalRect> {
    if !item.is_visible() {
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
        if let Some(found) = find_rect(&at, label) {
            return Some(found);
        }
        child = at.next_sibling();
    }
    None
}

fn label_rect(shown: &Shown, label: &str) -> Option<LogicalRect> {
    shown.settle();
    let root = WindowInner::from_pub(shown.ctl.ui.window()).window_item_rc().unwrap();
    find_rect(&root, label)
}

fn move_to(shown: &Shown, x: f32, y: f32) {
    shown
        .ctl
        .ui
        .window()
        .dispatch_event(WindowEvent::PointerMoved { position: slint::LogicalPosition::new(x, y) });
    shown.settle();
}

fn multi_artist_song() -> Song {
    Song {
        id: "song:recording:one".into(),
        title: "Shade".into(),
        artist: "Birch & Acacia".into(),
        artists: vec![
            Credit { id: "birch".into(), name: "Birch".into(), ..Default::default() },
            Credit { id: "acacia".into(), name: "Acacia".into(), ..Default::default() },
        ],
        album: "Rain".into(),
        album_id: "alb1".into(),
        size: 700,
        duration: 240,
        ..Default::default()
    }
}

/// Hovering "Add to playlist" in an open song menu opens its submenu beside the parent at
/// 820x560 while keeping the parent visible and showing no Back row.
#[test]
fn hovering_a_submenu_row_opens_submenu_beside_parent_at_820x560() {
    let _loop = crate::controller::test_loop::take();
    let shown = Shown::new("submenu-hover-820", 820.0, 560.0);
    shown.ctl.wire_actions();
    shown.ctl.playlists.borrow_mut().push(Playlist {
        id: "pl1".into(),
        name: "Road".into(),
        ..Default::default()
    });
    shown.ctl.open_song_menu(multi_artist_song(), 140.0, 120.0);
    shown.settle();

    let add_row = label_rect(&shown, "Add to playlist").expect("Add to playlist row missing");
    move_to(&shown, add_row.center().x, add_row.center().y);

    let new_pl = label_rect(&shown, "New playlist")
        .expect("hovering Add to playlist did not open submenu with New playlist");
    let road = label_rect(&shown, "Road")
        .expect("hovering Add to playlist did not list playlist Road");
    assert!(label_rect(&shown, "Add to playlist").is_some(), "parent row must stay visible");
    assert!(label_rect(&shown, "Back").is_none(), "Back row must never appear");
    assert!(
        new_pl.origin.x >= add_row.origin.x + add_row.size.width - 10.0,
        "submenu must sit to the right of parent when room allows: parent={add_row:?} sub={new_pl:?}",
    );
    for rect in [new_pl, road] {
        assert!(
            rect.origin.x >= 0.0
                && rect.origin.x + rect.size.width <= 820.0
                && rect.origin.y >= 0.0
                && rect.origin.y + rect.size.height <= 560.0,
            "submenu row fell outside 820x560: {rect:?}",
        );
    }
}

/// Near the right and bottom edges at 820x560 and 1143x746, submenus flip to the left of the
/// parent and shift up inside the window; hovering a non-submenu parent row closes the submenu;
/// clicking a submenu row keeps both panels open and clicking a performer navigates.
#[test]
fn submenu_flips_left_shifts_up_and_closes_on_hovering_another_row() {
    let clock = crate::controller::test_loop::take();
    clock.hold_clock();
    for (width, height, open_x, open_y) in [(820.0_f32, 560.0_f32, 640.0_f32, 420.0_f32), (1143.0, 746.0, 980.0, 600.0)] {
        let shown = Shown::new(&format!("submenu-flip-{}", width as u32), width, height);
        shown.ctl.wire_actions();
        shown.ctl.playlists.borrow_mut().push(Playlist {
            id: "pl1".into(),
            name: "Road".into(),
            ..Default::default()
        });
        shown.ctl.open_song_menu(multi_artist_song(), open_x, open_y);
        shown.settle();

        let go_artist = label_rect(&shown, "Go to artist").expect("Go to artist row missing");
        move_to(&shown, go_artist.center().x, go_artist.center().y);

        let birch = label_rect(&shown, "Birch").expect("Birch missing from Go to artist submenu");
        let acacia = label_rect(&shown, "Acacia").expect("Acacia missing from Go to artist submenu");
        assert!(
            birch.origin.x + birch.size.width <= go_artist.origin.x + 12.0,
            "{width}x{height}: submenu did not flip left of parent: parent={go_artist:?} sub={birch:?}",
        );
        for rect in [birch, acacia] {
            assert!(
                rect.origin.x >= 0.0
                    && rect.origin.x + rect.size.width <= width
                    && rect.origin.y >= 0.0
                    && rect.origin.y + rect.size.height <= height,
                "{width}x{height}: submenu row outside window: {rect:?}",
            );
        }

        // Hovering another (non-submenu) row of the parent closes the submenu after the grace.
        let add_queue = label_rect(&shown, "Add to queue").expect("Add to queue row missing");
        move_to(&shown, add_queue.center().x, add_queue.center().y);
        let menu = shown.ctl.ui.global::<ui::Menu>();
        assert!(menu.get_open(), "parent menu must stay open");
        assert!(menu.get_sub_open(), "submenu must stay open during the crossing grace");
        clock.pass(280);
        shown.settle();
        assert!(menu.get_open(), "parent menu must stay open");
        assert!(!menu.get_sub_open(), "resting on a non-submenu parent row must close the submenu after grace");
        assert!(label_rect(&shown, "Birch").is_none());

        // Clicking a submenu row opens it beside the parent (no Back panel) and clicking a
        // performer navigates and closes both panels.
        shown.click(go_artist.center().x, go_artist.center().y);
        assert!(menu.get_open() && menu.get_sub_open());
        assert!(label_rect(&shown, "Go to artist").is_some());
        assert!(label_rect(&shown, "Back").is_none());
        let acacia = label_rect(&shown, "Acacia").expect("Acacia missing after clicking Go to artist");
        shown.click(acacia.center().x, acacia.center().y);
        assert_eq!(shown.ctl.current_route(), Some(Route::Artist("acacia".into())));
        assert!(!menu.get_open() && !menu.get_sub_open());
    }
}

/// Keyboard navigation in submenus: Right/Return opens the submenu, Down/Up walk inside it, Left
/// or a single Escape closes only the submenu (held Escape still closes one layer per press), and
/// a second Escape closes the parent menu.
#[test]
fn submenu_keyboard_right_left_arrows_return_and_escape_work_without_repeat() {
    let _loop = crate::controller::test_loop::take();
    let shown = Shown::new("submenu-keys", 1143.0, 746.0);
    shown.ctl.wire_actions();
    shown.ctl.playlists.borrow_mut().push(Playlist {
        id: "pl1".into(),
        name: "Road".into(),
        ..Default::default()
    });
    shown.ctl.open_song_menu(multi_artist_song(), 200.0, 120.0);
    shown.ctl.ui.invoke_keys_to_window();
    shown.settle();

    let menu = shown.ctl.ui.global::<ui::Menu>();
    shown.key(Key::DownArrow);
    assert_eq!(menu.get_cursor(), 0, "first Down must land on Add to playlist");
    assert!(menu.get_cursor_submenu());

    // Right opens Add to playlist submenu with focus on New playlist (0); Down skips separator to Road (2).
    shown.key(Key::RightArrow);
    assert!(menu.get_sub_open() && menu.get_sub_owner() == "add-to" && menu.get_sub_cursor() == 0);
    shown.key(Key::DownArrow);
    assert_eq!(menu.get_sub_cursor(), 2);
    assert_eq!(menu.get_sub_entries().row_data(2).unwrap().id.as_str(), "pl:pl1");

    // Left closes only the submenu, leaving the parent open on Add to playlist.
    shown.key(Key::LeftArrow);
    assert!(menu.get_open() && !menu.get_sub_open() && menu.get_cursor() == 0);

    // Held Escape closes only the submenu (repeats do not close the parent); a second fresh Escape
    // closes the parent.
    shown.key(Key::RightArrow);
    assert!(menu.get_sub_open());
    shown.ctl.ui.window().dispatch_event(WindowEvent::KeyPressed { text: Key::Escape.into() });
    shown.ctl.ui.window().dispatch_event(WindowEvent::KeyPressRepeated { text: Key::Escape.into() });
    shown.ctl.ui.window().dispatch_event(WindowEvent::KeyPressRepeated { text: Key::Escape.into() });
    shown.ctl.ui.window().dispatch_event(WindowEvent::KeyReleased { text: Key::Escape.into() });
    shown.settle();
    assert!(menu.get_open() && !menu.get_sub_open(), "held Escape must close only the submenu");
    shown.key(Key::Escape);
    assert!(!menu.get_open(), "second Escape must close the parent menu");

    // Return opens Go to artist submenu and Return on Acacia navigates to Acacia.
    shown.ctl.open_song_menu(multi_artist_song(), 200.0, 120.0);
    shown.ctl.ui.invoke_keys_to_window();
    shown.settle();
    for _ in 0..10 {
        shown.key(Key::DownArrow);
        let at = usize::try_from(menu.get_cursor()).unwrap();
        if menu.get_entries().row_data(at).unwrap().id == "go-artist" {
            break;
        }
    }
    assert!(menu.get_cursor_submenu());
    shown.key(Key::Return);
    assert!(menu.get_sub_open() && menu.get_sub_owner() == "go-artist" && menu.get_sub_cursor() == 0);
    shown.key(Key::DownArrow);
    assert_eq!(menu.get_sub_cursor(), 1);
    shown.key(Key::Return);
    assert_eq!(shown.ctl.current_route(), Some(Route::Artist("acacia".into())));
    assert!(!menu.get_open() && !menu.get_sub_open());
}

/// WIN-MENUS M1: wheel scrolling in a long playlist submenu at 820x560 must move the list and
/// keep the submenu open past the 220 ms grace even when the pointer stays still.
#[test]
fn scrolling_a_long_playlist_submenu_keeps_it_open() {
    let _loop = crate::controller::test_loop::take();
    let shown = Shown::new("submenu-scroll-m1", 820.0, 560.0);
    shown.ctl.wire_actions();
    for i in 1..=30 {
        shown.ctl.playlists.borrow_mut().push(Playlist {
            id: format!("pl{i}"),
            name: format!("List {i}"),
            ..Default::default()
        });
    }
    shown.ctl.open_song_menu(multi_artist_song(), 140.0, 120.0);
    shown.settle();

    let add_row = label_rect(&shown, "Add to playlist").expect("Add to playlist row missing");
    move_to(&shown, add_row.center().x, add_row.center().y);

    let target = label_rect(&shown, "List 5").expect("List 5 missing in playlist submenu");
    let before_y = target.origin.y;
    move_to(&shown, target.center().x, target.center().y);

    shown.ctl.ui.window().dispatch_event(WindowEvent::PointerScrolled {
        position: slint::LogicalPosition::new(target.center().x, target.center().y),
        delta_x: 0.0,
        delta_y: -60.0,
    });
    shown.settle();
    std::thread::sleep(std::time::Duration::from_millis(280));
    shown.settle();

    let menu = shown.ctl.ui.global::<ui::Menu>();
    assert!(
        menu.get_open() && menu.get_sub_open(),
        "wheel scrolling in a long playlist submenu must keep it open",
    );
    let after = label_rect(&shown, "List 5").expect("List 5 missing after scrolling");
    assert!(
        after.origin.y < before_y - 20.0,
        "playlist submenu must have scrolled: before={before_y}, after={}",
        after.origin.y,
    );
}

/// WIN-MENUS M2: a diagonal move across a sibling parent row ("Add to Liked songs") into the
/// submenu keeps it open; returning to the owner row keeps it open; resting on another submenu
/// row switches after the grace; leaving a brushed sibling row to empty space keeps the open
/// submenu with its owner, while resting on another row, Escape, or clicking outside closes it.
#[test]
fn diagonal_move_across_sibling_parent_row_keeps_submenu_open_and_resting_switches_or_closes() {
    let clock = crate::controller::test_loop::take();
    let shown = Shown::new("submenu-diagonal-m2", 1143.0, 746.0);
    shown.ctl.wire_actions();
    for i in 1..=5 {
        shown.ctl.playlists.borrow_mut().push(Playlist {
            id: format!("pl{i}"),
            name: format!("List {i}"),
            ..Default::default()
        });
    }
    shown.ctl.open_song_menu(multi_artist_song(), 140.0, 120.0);
    shown.settle();

    let add_row = label_rect(&shown, "Add to playlist").expect("Add to playlist row missing");
    let like_row = label_rect(&shown, "Add to Liked songs").expect("Add to Liked songs row missing");
    let go_artist = label_rect(&shown, "Go to artist").expect("Go to artist row missing");
    clock.hold_clock();
    move_to(&shown, add_row.center().x, add_row.center().y);
    let list2 = label_rect(&shown, "List 2").expect("List 2 missing in Add to playlist submenu");

    // Diagonal cross: owner -> sibling plain row -> third submenu row without pausing.
    move_to(&shown, like_row.center().x, like_row.center().y);
    move_to(&shown, list2.center().x, list2.center().y);
    clock.pass(280);
    shown.settle();

    let menu = shown.ctl.ui.global::<ui::Menu>();
    assert!(
        menu.get_open() && menu.get_sub_open() && menu.get_sub_owner() == "add-to",
        "diagonal move across Add to Liked songs into the submenu must keep it open",
    );

    // Moving back onto the owner row keeps the submenu open past the grace.
    move_to(&shown, add_row.center().x, add_row.center().y);
    clock.pass(280);
    shown.settle();
    assert!(
        menu.get_open() && menu.get_sub_open() && menu.get_sub_owner() == "add-to",
        "returning from the submenu onto its owner row must keep it open",
    );

    // Crossing onto another submenu row waits for the grace, then switches when resting there.
    move_to(&shown, go_artist.center().x, go_artist.center().y);
    assert_eq!(menu.get_sub_owner().as_str(), "add-to", "crossing another submenu row must not switch at once");
    clock.pass(280);
    shown.settle();
    assert!(
        menu.get_open() && menu.get_sub_open() && menu.get_sub_owner() == "go-artist",
        "resting on Go to artist must switch to its submenu after the grace",
    );
    assert!(label_rect(&shown, "Birch").is_some());

    // Brushing a sibling submenu row and leaving into empty space keeps the current submenu open
    // with its owner (neither switching nor closing); resting on another row closes it, and
    // Escape or clicking outside closes it.
    move_to(&shown, add_row.center().x, add_row.center().y);
    move_to(&shown, 10.0, 10.0);
    clock.pass(280);
    shown.settle();
    assert!(
        menu.get_open() && menu.get_sub_open() && menu.get_sub_owner() == "go-artist",
        "brushing a sibling submenu row and leaving to empty space must keep the open submenu with its owner",
    );

    // Resting on another row closes the submenu while keeping the parent open.
    move_to(&shown, like_row.center().x, like_row.center().y);
    clock.pass(280);
    shown.settle();
    assert!(menu.get_open() && !menu.get_sub_open(), "resting on another row must close the submenu");

    // Escape closes the submenu, and clicking outside closes both panels.
    move_to(&shown, go_artist.center().x, go_artist.center().y);
    assert!(menu.get_sub_open());
    shown.ctl.ui.invoke_keys_to_window();
    shown.settle();
    shown.key(Key::Escape);
    assert!(menu.get_open() && !menu.get_sub_open(), "Escape must close the submenu");
    move_to(&shown, add_row.center().x, add_row.center().y);
    assert!(menu.get_sub_open());
    shown.click(10.0, 10.0);
    assert!(!menu.get_open() && !menu.get_sub_open(), "clicking outside must close both panels");
}

/// WIN-MENUS M2 (round 2): a slower diagonal stroke across two sibling parent rows (270 ms total,
/// 135 ms per row) restarts the 220 ms grace timer on each row crossed so the submenu is still
/// open when the pointer arrives, while resting on a sibling row closes it after 220 ms.
#[test]
fn slow_diagonal_stroke_across_two_sibling_rows_restarts_grace_and_keeps_submenu_open() {
    let clock = crate::controller::test_loop::take();
    let shown = Shown::new("submenu-slow-diagonal-m2", 1143.0, 746.0);
    shown.ctl.wire_actions();
    for i in 1..=5 {
        shown.ctl.playlists.borrow_mut().push(Playlist {
            id: format!("pl{i}"),
            name: format!("List {i}"),
            ..Default::default()
        });
    }
    shown.ctl.open_song_menu(multi_artist_song(), 140.0, 120.0);
    shown.settle();

    let add_row = label_rect(&shown, "Add to playlist").expect("Add to playlist row missing");
    let like_row = label_rect(&shown, "Add to Liked songs").expect("Add to Liked songs row missing");
    let queue_row = label_rect(&shown, "Add to queue").expect("Add to queue row missing");
    clock.hold_clock();

    move_to(&shown, add_row.center().x, add_row.center().y);
    let list2 = label_rect(&shown, "List 2").expect("List 2 missing in Add to playlist submenu");

    move_to(&shown, like_row.center().x, like_row.center().y);
    clock.pass(135);
    shown.settle();
    move_to(&shown, queue_row.center().x, queue_row.center().y);
    clock.pass(135);
    shown.settle();

    // 270 ms have passed since leaving "Add to playlist", so without `restart()` the 220 ms grace
    // has already expired here; with `restart()` only 135 ms have passed since entering "Add to queue".
    let menu = shown.ctl.ui.global::<ui::Menu>();
    assert!(
        menu.get_open() && menu.get_sub_open() && menu.get_sub_owner() == "add-to",
        "submenu must still be open 270 ms across two sibling rows (135 ms each)",
    );

    move_to(&shown, list2.center().x, list2.center().y);
    clock.pass(280);
    shown.settle();
    assert!(
        menu.get_open() && menu.get_sub_open() && menu.get_sub_owner() == "add-to",
        "slow diagonal stroke across two sibling rows must restart the grace and keep submenu open",
    );

    // Control: resting on a sibling row stays open at 200 ms and closes once past 220 ms.
    move_to(&shown, queue_row.center().x, queue_row.center().y);
    clock.pass(200);
    shown.settle();
    assert!(menu.get_open() && menu.get_sub_open(), "submenu must stay open at 200 ms on a sibling row");
    clock.pass(40);
    shown.settle();
    assert!(menu.get_open() && !menu.get_sub_open(), "resting past 220 ms on a sibling row must close the submenu");
}

/// WIN-MENUS WM-3c: moving up from "Add to playlist" across the menu's title and the page above
/// into an upward-opening playlist submenu must keep the submenu open past 220 ms, while resting
/// on another menu row ("Add to queue") still closes it.
#[test]
fn moving_up_over_title_and_page_to_an_upward_submenu_keeps_it_open() {
    let clock = crate::controller::test_loop::take();
    let shown = Shown::new("submenu-up-wm3c", 1143.0, 746.0);
    shown.ctl.wire_actions();
    for i in 1..=30 {
        shown.ctl.playlists.borrow_mut().push(Playlist {
            id: format!("pl{i}"),
            name: format!("List {i}"),
            ..Default::default()
        });
    }
    shown.ctl.open_song_menu(multi_artist_song(), 380.0, 394.0);
    shown.settle();

    let add_row = label_rect(&shown, "Add to playlist").expect("Add to playlist row missing");
    let queue_row = label_rect(&shown, "Add to queue").expect("Add to queue row missing");
    let title_y = add_row.origin.y - 17.0;
    let above_menu_y = (add_row.origin.y - 60.0).max(20.0);
    clock.hold_clock();

    move_to(&shown, add_row.center().x, add_row.center().y);
    let upper_playlist = label_rect(&shown, "List 2").expect("List 2 missing in Add to playlist submenu");
    assert!(
        upper_playlist.origin.y < add_row.origin.y,
        "expected submenu to open upwards above Add to playlist: add={add_row:?} list2={upper_playlist:?}",
    );

    // Move up onto the menu's title, wait 150 ms, then onto the page above the menu and left of
    // the submenu, wait 150 ms (300 ms total > 220 ms): submenu must stay open.
    move_to(&shown, add_row.center().x, title_y);
    clock.pass(150);
    shown.settle();
    move_to(&shown, add_row.center().x, above_menu_y);
    clock.pass(150);
    shown.settle();

    let menu = shown.ctl.ui.global::<ui::Menu>();
    assert!(
        menu.get_open() && menu.get_sub_open() && menu.get_sub_owner() == "add-to",
        "moving up across the menu title and page into an upward submenu must keep it open",
    );

    move_to(&shown, upper_playlist.center().x, upper_playlist.center().y);
    clock.pass(280);
    shown.settle();
    assert!(
        menu.get_open() && menu.get_sub_open() && menu.get_sub_owner() == "add-to",
        "arriving on a playlist above Add to playlist must keep the submenu open",
    );

    // Control: resting on another row of the parent menu still closes the submenu.
    move_to(&shown, queue_row.center().x, queue_row.center().y);
    clock.pass(280);
    shown.settle();
    assert!(menu.get_open() && !menu.get_sub_open(), "resting on Add to queue must still close the submenu");
}

/// WIN-MENUS WM-ALBUM-UP: on an album menu, passing up from "Add to playlist" briefly over "Play"
/// (< 220 ms) and then across the menu title and page above into an upward-opening playlist list
/// stops the close timer on leaving "Play" and keeps the list open; resting on "Play" for 220 ms
/// still closes it. Checked at both 1143x746 and 820x560.
#[test]
fn album_menu_passing_up_over_play_to_upward_submenu_keeps_it_open() {
    let clock = crate::controller::test_loop::take();
    clock.hold_clock();
    for (width, height, open_x, open_y) in [(1143.0_f32, 746.0_f32, 380.0_f32, 520.0_f32), (820.0, 560.0, 220.0, 340.0)] {
        let shown = Shown::new(&format!("submenu-album-up-{}", width as u32), width, height);
        shown.ctl.wire_actions();
        for i in 1..=30 {
            shown.ctl.playlists.borrow_mut().push(Playlist {
                id: format!("pl{i}"),
                name: format!("List {i}"),
                ..Default::default()
            });
        }
        shown.ctl.open_card_menu(
            &ui::Card { kind: ui::CardKind::Album, id: "alb1".into(), title: "Rain".into(), ..Default::default() },
            open_x,
            open_y,
        );
        shown.settle();

        let menu = shown.ctl.ui.global::<ui::Menu>();
        assert_eq!(menu.get_entries().row_data(0).unwrap().id.as_str(), "play");
        let add_row = label_rect(&shown, "Add to playlist").expect("Add to playlist row missing in album menu");
        // (The bar at the bottom has a "Play" of its own, and it comes first in the window.)
        let mut play_row = add_row;
        play_row.origin.y -= add_row.size.height;
        let title_y = play_row.origin.y - 17.0;
        let above_menu_y = (play_row.origin.y - 60.0).max(20.0);

        move_to(&shown, add_row.center().x, add_row.center().y);
        let upper_playlist = label_rect(&shown, "List 2").expect("List 2 missing in Add to playlist submenu");
        assert!(
            upper_playlist.origin.y < add_row.origin.y,
            "{width}x{height}: expected submenu to open upwards above Add to playlist: add={add_row:?} list2={upper_playlist:?}",
        );

        // Brief pass-over across "Play" (80 ms < 220 ms), then onto the menu title (150 ms) and
        // the page above the menu and left of the list (150 ms): 380 ms total > 220 ms, but
        // leaving "Play" stops the close timer so the submenu stays open with its owner.
        move_to(&shown, play_row.center().x, play_row.center().y);
        clock.pass(80);
        shown.settle();
        move_to(&shown, add_row.center().x, title_y);
        clock.pass(150);
        shown.settle();
        move_to(&shown, add_row.center().x, above_menu_y);
        clock.pass(150);
        shown.settle();

        assert!(
            menu.get_open() && menu.get_sub_open() && menu.get_sub_owner() == "add-to",
            "{width}x{height}: passing over Play onto title and page must keep the upward submenu open",
        );

        move_to(&shown, upper_playlist.center().x, upper_playlist.center().y);
        clock.pass(280);
        shown.settle();
        assert!(
            menu.get_open() && menu.get_sub_open() && menu.get_sub_owner() == "add-to",
            "{width}x{height}: arriving on a playlist above Add to playlist must keep the submenu open",
        );

        // Leaving the submenu itself onto empty page space keeps it open with its owner, and
        // moving back into the list keeps it open too.
        move_to(&shown, 10.0, 10.0);
        clock.pass(280);
        shown.settle();
        assert!(
            menu.get_open() && menu.get_sub_open() && menu.get_sub_owner() == "add-to",
            "{width}x{height}: leaving the submenu onto the page must keep it open with its owner",
        );
        move_to(&shown, upper_playlist.center().x, upper_playlist.center().y);
        clock.pass(280);
        shown.settle();
        assert!(
            menu.get_open() && menu.get_sub_open() && menu.get_sub_owner() == "add-to",
            "{width}x{height}: returning to the submenu from empty page space must keep it open",
        );

        // Control: resting on "Play" past 220 ms closes the submenu while keeping the menu open.
        move_to(&shown, play_row.center().x, play_row.center().y);
        clock.pass(280);
        shown.settle();
        assert!(
            menu.get_open() && !menu.get_sub_open(),
            "{width}x{height}: resting on Play must close the submenu",
        );
    }
}
