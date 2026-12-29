//! MINI-NARROW: the Mini player button is reachable in PlayerBar from the minimum window width
//! (820 px) up with no overlap or clipping, and MiniPlayer takes its own keyboard shortcuts
//! (`Space`, `Ctrl+Right`, `Ctrl+Left`) on open without stealing keys from the main window.

use std::cell::Cell;
use std::rc::Rc;

use slint::ComponentHandle;
use slint::platform::{Key, PointerEventButton, WindowEvent};
use slint::private_unstable_api::re_exports::{
    AccessibleStringProperty, ItemRc, LogicalRect, WindowInner,
};

use super::tests::Shown;
use crate::ui;

fn find_bar_rect(item: &ItemRc, label: &str, bar_top: f32) -> Option<LogicalRect> {
    if !item.is_visible() {
        return None;
    }
    if item
        .accessible_string_property(AccessibleStringProperty::Label)
        .is_some_and(|name| name == label)
        && item.geometry().size.width > 0.0
    {
        let own = item.geometry();
        let placed = LogicalRect::new(item.map_to_window(own.origin), own.size);
        if placed.origin.y >= bar_top {
            return Some(placed);
        }
    }
    let mut child = item.first_child();
    while let Some(at) = child {
        if let Some(found) = find_bar_rect(&at, label, bar_top) {
            return Some(found);
        }
        child = at.next_sibling();
    }
    None
}

fn bar_rect(shown: &Shown, label: &str, bar_top: f32) -> Option<LogicalRect> {
    shown.settle();
    let root = WindowInner::from_pub(shown.ctl.ui.window()).window_item_rc().unwrap();
    find_bar_rect(&root, label, bar_top)
}

fn settle_mini(mini: &ui::MiniPlayer) {
    for _ in 0..4 {
        slint::platform::update_timers_and_animations();
        mini.window().take_snapshot().unwrap();
    }
}

fn mini_key(mini: &ui::MiniPlayer, text: impl Into<slint::SharedString>) {
    let text = text.into();
    mini.window().dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    mini.window().dispatch_event(WindowEvent::KeyReleased { text });
    settle_mini(mini);
}

fn mini_ctrl_key(mini: &ui::MiniPlayer, key: Key) {
    mini.window().dispatch_event(WindowEvent::KeyPressed { text: Key::Control.into() });
    mini_key(mini, key);
    mini.window().dispatch_event(WindowEvent::KeyReleased { text: Key::Control.into() });
    settle_mini(mini);
}

fn mini_repeat_key(mini: &ui::MiniPlayer, text: impl Into<slint::SharedString>) {
    mini.window().dispatch_event(WindowEvent::KeyPressRepeated { text: text.into() });
    settle_mini(mini);
}

fn mini_ctrl_repeat_key(mini: &ui::MiniPlayer, key: Key) {
    mini.window().dispatch_event(WindowEvent::KeyPressed { text: Key::Control.into() });
    mini_repeat_key(mini, key);
    mini.window().dispatch_event(WindowEvent::KeyReleased { text: Key::Control.into() });
    settle_mini(mini);
}

/// The Mini player button is present, clickable and clear of every neighbour in PlayerBar at
/// 820x560 (minimum width), 943x600 (old threshold) and 1143x746, with Connect and Volume shown.
#[test]
fn mini_player_button_is_reachable_and_clear_in_player_bar_from_820_up() {
    let _loop = crate::controller::test_loop::take();
    for (width, height) in [(820.0_f32, 560.0_f32), (943.0, 600.0), (1143.0, 746.0)] {
        let shown = Shown::new(&format!("mini-bar-{}", width as u32), width, height);
        let ui = &shown.ctl.ui;
        let player = ui.global::<ui::Player>();
        let linked = ui.global::<ui::Linked>();
        linked.set_on(true);
        linked.set_can_set_volume(true);
        linked.set_song_shown(true);
        linked.set_like_known(true);
        player.set_has_track(true);
        player.set_duration(240.0);
        player.set_position(30.0);
        player.set_format("FLAC · 44.1 kHz · 16-bit".into());
        player.set_track(ui::Track {
            title: "Hour One".into(),
            artist: "Slow Signal".into(),
            album_id: "a1".into(),
            artist_id: "r1".into(),
            ..Default::default()
        });
        let opened = Rc::new(Cell::new(0_u32));
        let hit = opened.clone();
        player.on_open_mini(move || hit.set(hit.get() + 1));

        let bar_top = height - 84.5;
        let require = |label: &str| {
            bar_rect(&shown, label, bar_top)
                .unwrap_or_else(|| panic!("{width}x{height}: PlayerBar control {label:?} missing"))
        };

        let art = require("Open Now Playing");
        let heart = require("Add to Liked songs");
        let transport: Vec<(&str, LogicalRect)> = ["Shuffle", "Previous", "Play", "Next", "Repeat"]
            .into_iter()
            .map(|label| (label, require(label)))
            .collect();
        let seek = require("Seek");
        let right: Vec<(&str, LogicalRect)> =
            ["Sleep timer", "Lyrics", "Mini player", "Queue", "Connect", "Mute", "Volume"]
                .into_iter()
                .map(|label| (label, require(label)))
                .collect();

        // Every control stays inside the window and inside PlayerBar's vertical span.
        for (label, rect) in std::iter::once(("Open Now Playing", art))
            .chain(std::iter::once(("Add to Liked songs", heart)))
            .chain(transport.iter().copied())
            .chain(std::iter::once(("Seek", seek)))
            .chain(right.iter().copied())
        {
            assert!(
                rect.origin.x >= 0.0 && rect.origin.x + rect.size.width <= width,
                "{width}x{height}: {label:?} clipped horizontally: {rect:?}",
            );
            assert!(
                rect.origin.y >= bar_top && rect.origin.y + rect.size.height <= height + 0.5,
                "{width}x{height}: {label:?} clipped vertically: {rect:?}",
            );
        }

        // Left, center (including the 44 px clocks flanking Seek), and right never overlap.
        let heart_right = heart.origin.x + heart.size.width;
        let seek_left = seek.origin.x;
        let seek_right = seek.origin.x + seek.size.width;
        let sleep_left = right[0].1.origin.x;
        assert!(
            heart_right <= seek_left - 52.0,
            "{width}x{height}: heart right ({heart_right}) overlaps position clock before Seek ({seek_left})",
        );
        assert!(
            heart_right <= transport[0].1.origin.x,
            "{width}x{height}: heart right ({heart_right}) overlaps Shuffle ({})",
            transport[0].1.origin.x,
        );
        assert!(
            seek_right + 52.0 <= sleep_left,
            "{width}x{height}: duration clock after Seek ({}) overlaps Sleep timer ({sleep_left})",
            seek_right + 52.0,
        );
        let repeat_right = transport.last().unwrap().1.origin.x + transport.last().unwrap().1.size.width;
        assert!(
            repeat_right <= sleep_left,
            "{width}x{height}: Repeat ({repeat_right}) overlaps Sleep timer ({sleep_left})",
        );

        // Transport buttons and right-hand controls each stand strictly left-to-right with no overlap.
        for pair in transport.windows(2) {
            let a_right = pair[0].1.origin.x + pair[0].1.size.width;
            let b_left = pair[1].1.origin.x;
            assert!(a_right <= b_left, "{width}x{height}: {:?} ({a_right}) overlaps {:?} ({b_left})", pair[0].0, pair[1].0);
        }
        for pair in right.windows(2) {
            let a_right = pair[0].1.origin.x + pair[0].1.size.width;
            let b_left = pair[1].1.origin.x;
            assert!(a_right <= b_left, "{width}x{height}: {:?} ({a_right}) overlaps {:?} ({b_left})", pair[0].0, pair[1].0);
        }

        // Transport stays horizontally centred at (width - 4) / 2 at every width (so Play and Next
        // never shift sideways as the window narrows).
        let play_center = transport[2].1.center().x;
        let expected_center = (width - 4.0) / 2.0;
        assert!(
            (play_center - expected_center).abs() <= 1.0,
            "{width}x{height}: Play center ({play_center}) drifted from bar center ({expected_center})",
        );

        // Clicking the Mini player button opens the mini player.
        let mini_btn = right.iter().find(|(label, _)| *label == "Mini player").unwrap().1.center();
        shown.click(mini_btn.x, mini_btn.y);
        assert_eq!(opened.get(), 1, "{width}x{height}: clicking Mini player did not invoke open-mini");
    }
}

/// MiniPlayer takes Space, Ctrl+Right and Ctrl+Left as soon as it opens (and after a button click
/// or hide/show), without swallowing typing in the main window while open.
#[test]
fn mini_player_shortcuts_work_on_open_without_stealing_main_window_typing() {
    let _loop = crate::controller::test_loop::take();
    let shown = Shown::new("mini-keys", 1143.0, 746.0);
    let app = shown.ctl.ui.global::<ui::App>();

    let mini = ui::MiniPlayer::new().unwrap();
    let (toggles, nexts, prevs) = (Rc::new(Cell::new(0_u32)), Rc::new(Cell::new(0_u32)), Rc::new(Cell::new(0_u32)));
    let c = toggles.clone();
    mini.on_toggle(move || c.set(c.get() + 1));
    let c = nexts.clone();
    mini.on_next(move || c.set(c.get() + 1));
    let c = prevs.clone();
    mini.on_previous(move || c.set(c.get() + 1));
    mini.set_has_track(true);
    mini.set_song("Hour One".into());
    mini.set_artist("Slow Signal".into());
    mini.window().set_size(slint::LogicalSize::new(380.0, 124.0));
    mini.show().unwrap();
    settle_mini(&mini);

    // Space, Ctrl+Right and Ctrl+Left work immediately on open.
    mini_key(&mini, " ");
    assert_eq!(toggles.get(), 1, "Space in MiniPlayer did not fire toggle");
    mini_ctrl_key(&mini, Key::RightArrow);
    assert_eq!(nexts.get(), 1, "Ctrl+Right in MiniPlayer did not fire next");
    mini_ctrl_key(&mini, Key::LeftArrow);
    assert_eq!(prevs.get(), 1, "Ctrl+Left in MiniPlayer did not fire previous");

    // Clicking a button inside MiniPlayer (Play/Pause at 247, 96) does not take focus from `keys`.
    let play_at = slint::LogicalPosition::new(247.0, 96.0);
    mini.window().dispatch_event(WindowEvent::PointerPressed { position: play_at, button: PointerEventButton::Left });
    mini.window().dispatch_event(WindowEvent::PointerReleased { position: play_at, button: PointerEventButton::Left });
    settle_mini(&mini);
    mini_key(&mini, " ");
    assert_eq!(toggles.get(), 2, "Space in MiniPlayer stopped working after a button click");

    // Hiding and showing MiniPlayer again keeps its keyboard shortcuts working.
    mini.hide().unwrap();
    mini.show().unwrap();
    settle_mini(&mini);
    mini_key(&mini, " ");
    assert_eq!(toggles.get(), 3, "Space in MiniPlayer stopped working after hide and show");

    // While MiniPlayer is open, typing in the main window's search box still reaches search and
    // is not swallowed by MiniPlayer or MainWindow's Space shortcut.
    app.set_search_focus(app.get_search_focus() + 1);
    shown.settle();
    for key in ["a", " ", "b"] {
        shown.key(key);
    }
    assert_eq!(app.get_search_text().as_str(), "a b");
    assert_eq!(shown.plays.get(), 0);
    assert_eq!(toggles.get(), 3);

    let _ = mini.hide();
}

/// HELD-KEY: repeated key events for Space, Ctrl+Right and Ctrl+Left in MiniPlayer do nothing,
/// while fresh presses still fire toggle, next and previous.
#[test]
fn mini_player_ignores_repeated_shortcut_keys_and_keeps_fresh_presses() {
    let _loop = crate::controller::test_loop::take();
    let mini = ui::MiniPlayer::new().unwrap();
    let (toggles, nexts, prevs) = (Rc::new(Cell::new(0_u32)), Rc::new(Cell::new(0_u32)), Rc::new(Cell::new(0_u32)));
    let c = toggles.clone();
    mini.on_toggle(move || c.set(c.get() + 1));
    let c = nexts.clone();
    mini.on_next(move || c.set(c.get() + 1));
    let c = prevs.clone();
    mini.on_previous(move || c.set(c.get() + 1));
    mini.set_has_track(true);
    mini.set_song("Hour One".into());
    mini.set_artist("Slow Signal".into());
    mini.window().set_size(slint::LogicalSize::new(380.0, 124.0));
    mini.show().unwrap();
    settle_mini(&mini);

    // Repeated key events alone must do nothing.
    mini_repeat_key(&mini, " ");
    mini_ctrl_repeat_key(&mini, Key::RightArrow);
    mini_ctrl_repeat_key(&mini, Key::LeftArrow);
    assert_eq!(
        (toggles.get(), nexts.get(), prevs.get()),
        (0, 0, 0),
        "repeated shortcut keys in MiniPlayer must do nothing",
    );

    // A held key (fresh press followed by repeats and release) fires once.
    mini.window().dispatch_event(WindowEvent::KeyPressed { text: " ".into() });
    mini.window().dispatch_event(WindowEvent::KeyPressRepeated { text: " ".into() });
    mini.window().dispatch_event(WindowEvent::KeyPressRepeated { text: " ".into() });
    mini.window().dispatch_event(WindowEvent::KeyReleased { text: " ".into() });
    settle_mini(&mini);
    assert_eq!(toggles.get(), 1, "held Space in MiniPlayer must toggle once");

    for (key, count, label) in [
        (Key::RightArrow, &nexts, "Ctrl+Right"),
        (Key::LeftArrow, &prevs, "Ctrl+Left"),
    ] {
        mini.window().dispatch_event(WindowEvent::KeyPressed { text: Key::Control.into() });
        mini.window().dispatch_event(WindowEvent::KeyPressed { text: key.into() });
        mini.window().dispatch_event(WindowEvent::KeyPressRepeated { text: key.into() });
        mini.window().dispatch_event(WindowEvent::KeyPressRepeated { text: key.into() });
        mini.window().dispatch_event(WindowEvent::KeyReleased { text: key.into() });
        mini.window().dispatch_event(WindowEvent::KeyReleased { text: Key::Control.into() });
        settle_mini(&mini);
        assert_eq!(count.get(), 1, "held {label} in MiniPlayer must fire once");
    }

    // Fresh presses after release still work.
    mini_key(&mini, " ");
    mini_ctrl_key(&mini, Key::RightArrow);
    mini_ctrl_key(&mini, Key::LeftArrow);
    assert_eq!((toggles.get(), nexts.get(), prevs.get()), (2, 2, 2));

    let _ = mini.hide();
}
