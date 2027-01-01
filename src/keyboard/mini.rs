//! MINI-NARROW: the Mini player button is reachable in PlayerBar from the minimum window width
//! (820 px) up with no overlap or clipping, and MiniPlayer takes its own keyboard shortcuts
//! (`Space`, `Ctrl+Right`, `Ctrl+Left`) on open without stealing keys from the main window.

use std::cell::Cell;
use std::rc::Rc;

use slint::ComponentHandle;
use slint::platform::{Key, PointerEventButton, WindowEvent};
use slint::private_unstable_api::re_exports::{
    AccessibleStringProperty, ComplexText, Item, ItemRc, LogicalRect, Orientation, SimpleText,
    WindowInner,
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

fn mini_text_of(item: &ItemRc) -> Option<String> {
    item.downcast::<ComplexText>()
        .map(|text| text.as_pin_ref().text().to_string())
        .or_else(|| item.downcast::<SimpleText>().map(|text| text.as_pin_ref().text().to_string()))
}

fn mini_in_window(item: &ItemRc) -> LogicalRect {
    let rect = item.geometry();
    LogicalRect::new(item.map_to_window(rect.origin), rect.size)
}

fn find_mini_text(item: &ItemRc, words: &str, out: &mut Vec<ItemRc>) {
    if !item.is_visible() {
        return;
    }
    if mini_text_of(item).as_deref() == Some(words) {
        out.push(item.clone());
    }
    let mut child = item.first_child();
    while let Some(at) = child {
        find_mini_text(&at, words, out);
        child = at.next_sibling();
    }
}

fn mini_text_items(mini: &ui::MiniPlayer, words: &str) -> Vec<ItemRc> {
    let root = WindowInner::from_pub(mini.window()).window_item_rc().unwrap();
    let mut found = Vec::new();
    find_mini_text(&root, words, &mut found);
    found
}

fn mini_label_rect(mini: &ui::MiniPlayer, label: &str) -> LogicalRect {
    let root = WindowInner::from_pub(mini.window()).window_item_rc().unwrap();
    find_bar_rect(&root, label, -1.0).unwrap_or_else(|| panic!("mini button {label:?} missing"))
}

fn assert_mini_text_unclipped(mini: &ui::MiniPlayer, item: &ItemRc, at: &str) {
    let rect = item.geometry();
    let adapter = WindowInner::from_pub(mini.window()).window_adapter();
    let (wide, tall) = if let Some(text) = item.downcast::<ComplexText>() {
        let text = text.as_pin_ref();
        (
            text.layout_info(Orientation::Horizontal, rect.size.height, &adapter, item),
            text.layout_info(Orientation::Vertical, rect.size.width, &adapter, item),
        )
    } else if let Some(text) = item.downcast::<SimpleText>() {
        let text = text.as_pin_ref();
        (
            text.layout_info(Orientation::Horizontal, rect.size.height, &adapter, item),
            text.layout_info(Orientation::Vertical, rect.size.width, &adapter, item),
        )
    } else {
        panic!("{at}: expected text item");
    };
    assert!(
        wide.preferred <= rect.size.width + 0.5,
        "{at}: line width {} cannot fit preferred width {} without clipping",
        rect.size.width,
        wide.preferred,
    );
    assert!(
        rect.size.height + 0.5 >= tall.preferred.max(tall.min),
        "{at}: line height {} cannot fit preferred height {} without clipping",
        rect.size.height,
        tall.preferred.max(tall.min),
    );
}

fn assert_same_rect(a: LogicalRect, b: LogicalRect, what: &str) {
    assert!(
        (a.origin.x - b.origin.x).abs() <= 0.5
            && (a.origin.y - b.origin.y).abs() <= 0.5
            && (a.size.width - b.size.width).abs() <= 0.5
            && (a.size.height - b.size.height).abs() <= 0.5,
        "{what} jumped from {a:?} to {b:?}",
    );
}

/// WIN-MINI-WORDS (Option A): while the big window shows the offline or server-away playback
/// toast, the mini player's existing `mini-line` (artist line) shows the short approved status
/// without clipping or layout jump at both 380x124 and 320x124, reverts to the artist when the
/// toast hides, and yields to existing `mini-line` uses and link `press-notice`.
#[test]
fn mini_player_shows_short_playback_notice_on_artist_line_without_clipping_or_jump() {
    const OFFLINE_BIG: &str = "That isn't downloaded, so it can't play while you're offline";
    const OFFLINE_MINI: &str = "Not downloaded (offline)";
    const WAIT_BIG: &str = "Lost the connection to the server. The music will carry on when it's back.";
    const WAIT_MINI: &str = "Waiting for server\u{2026}";

    let _loop = crate::controller::test_loop::take();
    let song = |id: &str, title: &str| crate::subsonic::Song {
        id: id.into(),
        title: title.into(),
        artist: "Slow Signal".into(),
        duration: 200,
        ..Default::default()
    };

    for (width, height) in [(380.0_f32, 124.0_f32), (320.0, 124.0)] {
        let size = format!("{}x{}", width as u32, height as u32);
        let shown = Shown::new(&format!("mini-words-{}", width as u32), 1143.0, 746.0);
        let ctl = &shown.ctl;
        ctl.set_test_client(crate::subsonic::Client::new("http://127.0.0.1:9", "walker", "made-up"));
        ctl.settings.borrow_mut().cache_limit_mb = 0;
        let here = song("here1", "Hour One");
        let away = song("away", "Hour Two");
        ctl.downloads.borrow_mut().add(crate::downloads::Entry {
            song: here.clone(),
            file: "here1.flac".into(),
            bytes: 5,
            at: 1,
        });

        let mini = ui::MiniPlayer::new().unwrap();
        mini.window().set_size(slint::LogicalSize::new(width, height));
        mini.show().unwrap();
        *ctl.mini.borrow_mut() = Some(mini);

        ctl.play_songs(vec![here.clone(), away.clone()], 0, "", crate::jam_guest::aims::Asked::List);
        ctl.sync_mini();
        {
            let mini = ctl.mini.borrow();
            settle_mini(mini.as_ref().unwrap());
        }

        // Baseline geometry at this width with the artist shown on `mini-line`.
        let (title_rect, line_rect, prev_rect, play_rect, next_rect, expand_rect) = {
            let mini = ctl.mini.borrow();
            let mini = mini.as_ref().unwrap();
            let title = mini_text_items(mini, "Hour One");
            let artist = mini_text_items(mini, "Slow Signal");
            assert_eq!(title.len(), 1, "{size}: title visible");
            assert_eq!(artist.len(), 1, "{size}: artist visible");
            (
                mini_in_window(&title[0]),
                mini_in_window(&artist[0]),
                mini_label_rect(mini, "Previous"),
                mini_label_rect(mini, "Pause"),
                mini_label_rect(mini, "Next"),
                mini_label_rect(mini, "Back to the full window"),
            )
        };

        // 1. Offline mode, nothing playable left: big window keeps its sentence, mini-line shows
        //    "Not downloaded (offline)" with no clipping and 0 px layout jump, then reverts.
        ctl.settings.borrow_mut().offline = true;
        ctl.sync_offline();
        ctl.next_track_here();
        assert_eq!(ctl.ui.global::<ui::Toast>().get_text().as_str(), OFFLINE_BIG);
        {
            let mini = ctl.mini.borrow();
            let mini = mini.as_ref().unwrap();
            settle_mini(mini);
            let notice = mini_text_items(mini, OFFLINE_MINI);
            assert_eq!(notice.len(), 1, "{size}: mini-line must show {OFFLINE_MINI:?}");
            assert!(mini_text_items(mini, "Slow Signal").is_empty(), "{size}: artist replaced while notice active");
            assert_mini_text_unclipped(mini, &notice[0], &format!("{size} offline notice"));
            assert_same_rect(title_rect, mini_in_window(&mini_text_items(mini, "Hour One")[0]), &format!("{size} title"));
            assert_same_rect(line_rect, mini_in_window(&notice[0]), &format!("{size} mini-line"));
            assert_same_rect(prev_rect, mini_label_rect(mini, "Previous"), &format!("{size} Previous"));
            assert_same_rect(play_rect, mini_label_rect(mini, "Play"), &format!("{size} Play"));
            assert_same_rect(next_rect, mini_label_rect(mini, "Next"), &format!("{size} Next"));
            assert_same_rect(expand_rect, mini_label_rect(mini, "Back to the full window"), &format!("{size} Expand"));
        }

        // Toast ends: mini-line reverts to the artist with no jump.
        ctl.ui.global::<ui::Toast>().set_visible(false);
        ctl.sync_mini_link();
        {
            let mini = ctl.mini.borrow();
            let mini = mini.as_ref().unwrap();
            settle_mini(mini);
            assert!(mini_text_items(mini, OFFLINE_MINI).is_empty(), "{size}: offline notice must clear");
            let artist = mini_text_items(mini, "Slow Signal");
            assert_eq!(artist.len(), 1, "{size}: artist must return after toast ends");
            assert_same_rect(line_rect, mini_in_window(&artist[0]), &format!("{size} mini-line after revert"));
        }

        // 2. Server unreachable, nothing playable left: big window keeps its sentence, mini-line
        //    shows "Waiting for server…" with no clipping and 0 px layout jump, then reverts.
        ctl.settings.borrow_mut().offline = false;
        ctl.unreachable.set(false);
        ctl.reconnect_timer.stop();
        ctl.play_songs(vec![here.clone(), away.clone()], 0, "", crate::jam_guest::aims::Asked::List);
        ctl.sync_mini();
        ctl.set_unreachable(true);
        ctl.next_track_here();
        assert_eq!(ctl.ui.global::<ui::Toast>().get_text().as_str(), WAIT_BIG);
        {
            let mini = ctl.mini.borrow();
            let mini = mini.as_ref().unwrap();
            settle_mini(mini);
            let notice = mini_text_items(mini, WAIT_MINI);
            assert_eq!(notice.len(), 1, "{size}: mini-line must show {WAIT_MINI:?}");
            assert!(mini_text_items(mini, "Slow Signal").is_empty(), "{size}: artist replaced while waiting notice active");
            assert_mini_text_unclipped(mini, &notice[0], &format!("{size} waiting notice"));
            assert_same_rect(line_rect, mini_in_window(&notice[0]), &format!("{size} mini-line waiting"));
            assert_same_rect(prev_rect, mini_label_rect(mini, "Previous"), &format!("{size} Previous waiting"));
            assert_same_rect(play_rect, mini_label_rect(mini, "Pause"), &format!("{size} Pause waiting"));
            assert_same_rect(next_rect, mini_label_rect(mini, "Next"), &format!("{size} Next waiting"));
            assert_same_rect(expand_rect, mini_label_rect(mini, "Back to the full window"), &format!("{size} Expand waiting"));
        }

        ctl.ui.global::<ui::Toast>().set_visible(false);
        ctl.sync_mini_link();
        {
            let mini = ctl.mini.borrow();
            let mini = mini.as_ref().unwrap();
            settle_mini(mini);
            assert!(mini_text_items(mini, WAIT_MINI).is_empty(), "{size}: waiting notice must clear");
            assert_eq!(mini_text_items(mini, "Slow Signal").len(), 1, "{size}: artist must return");
        }

        // 3. Precedence: existing `mini-line` uses (`held-reason`, `transport-waiting`,
        //    `device-line`) win over playback-notice, and a link `press-notice` stays untouched
        //    while clearing playback-notice.
        ctl.unreachable.set(false);
        ctl.reconnect_timer.stop();
        ctl.play_songs(vec![here.clone(), away.clone()], 0, "", crate::jam_guest::aims::Asked::List);
        ctl.sync_mini();
        ctl.settings.borrow_mut().offline = true;
        ctl.sync_offline();
        ctl.next_track_here();
        {
            let mini = ctl.mini.borrow();
            let mini = mini.as_ref().unwrap();
            settle_mini(mini);
            assert_eq!(mini_text_items(mini, OFFLINE_MINI).len(), 1);

            mini.set_held_reason("Held by phone".into());
            settle_mini(mini);
            assert_eq!(mini_text_items(mini, "Held by phone").len(), 1, "{size}: held-reason must win");
            assert!(mini_text_items(mini, OFFLINE_MINI).is_empty());
            mini.set_held_reason("".into());

            mini.set_transport_waiting("Starting\u{2026}".into());
            settle_mini(mini);
            assert_eq!(mini_text_items(mini, "Starting\u{2026}").len(), 1, "{size}: transport-waiting must win");
            assert!(mini_text_items(mini, OFFLINE_MINI).is_empty());
            mini.set_transport_waiting("".into());

            mini.set_device_line("Phone \u{00b7} Playing".into());
            settle_mini(mini);
            assert!(mini_text_items(mini, OFFLINE_MINI).is_empty(), "{size}: device-line must win");
            mini.set_device_line("".into());
        }

        ctl.toast_link_outcome("Playing on Pocket.", false);
        {
            let mini = ctl.mini.borrow();
            let mini = mini.as_ref().unwrap();
            settle_mini(mini);
            assert_eq!(mini_text_items(mini, "Playing on Pocket.").len(), 1, "{size}: link press-notice stays untouched");
            assert!(mini_text_items(mini, OFFLINE_MINI).is_empty(), "{size}: link outcome clears playback notice");
            assert_eq!(mini_text_items(mini, "Slow Signal").len(), 1, "{size}: artist back under link press-notice");
            let _ = mini.hide();
        }

        ctl.unreachable.set(false);
        ctl.reconnect_timer.stop();
        *ctl.mini.borrow_mut() = None;
    }
}

/// WIN-PAUSED-NO-RECONNECTING (PR-1, PR-2): when a song paused after Next is reconnecting,
/// PlayerBar must not show "Reconnecting…" under the paused song; pressing Play while retries
/// are still running brings "Reconnecting…" back immediately.
#[test]
fn paused_song_hides_reconnecting_until_play_returns() {
    use crate::audio::engine::Event;
    use crate::diagnostics::FaultShape;
    use crate::jam_guest::aims::Asked;
    use crate::subsonic::Song;

    let events = crate::controller::test_loop::take();
    events.hold_clock();
    let (width, height) = (1143.0_f32, 746.0_f32);
    let shown = Shown::new("paused-no-reconnecting", width, height);
    shown.ctl.engine.silence_for_test();
    let address = crate::subsonic::fake::server(|_, _, stream| crate::subsonic::fake::ok(stream, ""));
    shown.ctl.set_test_client(crate::subsonic::Client::new(&address, "walker", "made-up"));

    let song = |id: &str| Song {
        id: id.into(),
        title: id.into(),
        artist: "Slow Signal".into(),
        duration: 240,
        ..Default::default()
    };
    shown.ctl.play_songs(["here1", "away", "here2"].map(song).to_vec(), 0, "", Asked::List);
    shown.ctl.next_track_here();
    shown.ctl.ui.global::<ui::Player>().set_format("FLAC · 44.1 kHz · 16-bit".into());

    let tok = shown.ctl.playback.borrow().current_token;
    shown.ctl.on_engine_event(Event::Failed {
        token: tok,
        message: "The connection to the server went quiet.".into(),
        unsupported: false,
        network: true,
        silent: false,
        shape: FaultShape::Connection,
    });

    let bar_top = height - 84.5;
    assert!(shown.ctl.ui.global::<ui::Player>().get_reconnecting());
    assert!(
        bar_rect(&shown, "Reconnecting…", bar_top).is_some(),
        "while playing and reconnecting, PlayerBar shows Reconnecting…"
    );

    // PR-1: Pause hides "Reconnecting…" while tries continue in the background.
    shown.ctl.set_playing_here(false);
    assert!(shown.ctl.ui.global::<ui::Player>().get_reconnecting(), "tries keep running while paused");
    assert!(
        bar_rect(&shown, "Reconnecting…", bar_top).is_none(),
        "PR-1: Reconnecting… must not show under a paused song"
    );
    assert!(
        bar_rect(&shown, "Audio format: FLAC · 44.1 kHz · 16-bit", bar_top).is_some(),
        "PR-1: paused song shows its format line instead"
    );

    // PR-2: Pressing Play while still reconnecting brings "Reconnecting…" back at once.
    shown.ctl.set_playing_here(true);
    assert!(
        bar_rect(&shown, "Reconnecting…", bar_top).is_some(),
        "PR-2: pressing Play while still reconnecting restores Reconnecting…"
    );

    shown.ctl.retry_timer.stop();
}

/// MINI-RECONNECTING: while the song that plays has been cut off and is asked for again, the mini
/// player says "Reconnecting…" where the artist stands, as the big window's bar does and as
/// "Waiting for server…" is shown there. It stays through a try, gives way to "Waiting for
/// server…", isn't there while paused, and the artist is back once the song goes on.
#[test]
fn mini_player_says_reconnecting_on_the_artist_line_until_the_song_goes_on() {
    use crate::audio::engine::Event;
    use crate::diagnostics::FaultShape;
    use crate::jam_guest::aims::Asked;
    use crate::subsonic::Song;

    const RECONNECTING: &str = "Reconnecting\u{2026}";
    const WAIT_BIG: &str = "Lost the connection to the server. The music will carry on when it's back.";
    const WAIT_MINI: &str = "Waiting for server\u{2026}";

    let events = crate::controller::test_loop::take();
    events.hold_clock();
    for (width, height) in [(380.0_f32, 124.0_f32), (320.0, 124.0)] {
        let size = format!("{}x{}", width as u32, height as u32);
        let shown = Shown::new(&format!("mini-reconnecting-{}", width as u32), 1143.0, 746.0);
        let ctl = &shown.ctl;
        ctl.engine.silence_for_test();
        let address = crate::subsonic::fake::server(|_, _, stream| crate::subsonic::fake::ok(stream, ""));
        ctl.set_test_client(crate::subsonic::Client::new(&address, "walker", "made-up"));

        let mini = ui::MiniPlayer::new().unwrap();
        mini.window().set_size(slint::LogicalSize::new(width, height));
        mini.show().unwrap();
        *ctl.mini.borrow_mut() = Some(mini);

        let song = Song {
            id: "away".into(),
            title: "Hour One".into(),
            artist: "Slow Signal".into(),
            duration: 240,
            ..Default::default()
        };
        ctl.play_songs(vec![song], 0, "", Asked::List);
        ctl.sync_mini();

        // Where the line that says `words` is, and that it stands there alone.
        let line = |words: &str, other: &[&str], when: &str| {
            let mini = ctl.mini.borrow();
            let mini = mini.as_ref().unwrap();
            settle_mini(mini);
            let found = mini_text_items(mini, words);
            assert_eq!(found.len(), 1, "{size}, {when}: the mini player must say {words:?}");
            for other in other {
                assert!(mini_text_items(mini, other).is_empty(), "{size}, {when}: it must not say {other:?}");
            }
            assert_mini_text_unclipped(mini, &found[0], &format!("{size}, {when}"));
            mini_in_window(&found[0])
        };
        let artist = line("Slow Signal", &[RECONNECTING], "playing");

        // Cut off: at once, with no step of the clock between.
        let cut_off = ctl.playback.borrow().current_token;
        ctl.on_engine_event(Event::Failed {
            token: cut_off,
            message: "The connection to the server went quiet.".into(),
            unsupported: false,
            network: true,
            silent: false,
            shape: FaultShape::Connection,
        });
        assert!(bar_rect(&shown, RECONNECTING, 746.0 - 84.5).is_some(), "{size}: the big window's bar says it");
        let said = line(RECONNECTING, &["Slow Signal"], "cut off");
        assert_same_rect(artist, said, &format!("{size} mini-line"));

        // A try opens the song anew: the line stays, and the artist isn't shown for a moment.
        ctl.retry_current_now();
        let asked_again = ctl.playback.borrow().current_token;
        assert_ne!(asked_again, cut_off, "{size}: the song is asked for again");
        line(RECONNECTING, &["Slow Signal"], "asked for again");

        // "Waiting for server…" has the line for as long as the big window says its sentence.
        ctl.toast(WAIT_BIG);
        line(WAIT_MINI, &["Slow Signal", RECONNECTING], "waiting for the server");
        ctl.ui.global::<ui::Toast>().set_visible(false);
        ctl.sync_mini();
        line(RECONNECTING, &["Slow Signal", WAIT_MINI], "after the sentence");

        // Paused, nothing is waited for: the artist, as the bar shows its format line then.
        ctl.set_playing_here(false);
        ctl.sync_mini();
        line("Slow Signal", &[RECONNECTING], "paused");
        ctl.set_playing_here(true);
        ctl.sync_mini();
        line(RECONNECTING, &["Slow Signal"], "playing again");

        // The song goes on.
        let token = ctl.playback.borrow().current_token;
        ctl.on_engine_event(Event::Started(token));
        ctl.sync_mini();
        let back = line("Slow Signal", &[RECONNECTING], "the song goes on");
        assert_same_rect(artist, back, &format!("{size} artist back"));

        ctl.retry_timer.stop();
        ctl.reconnect_timer.stop();
        if let Some(mini) = ctl.mini.borrow_mut().take() {
            let _ = mini.hide();
        }
    }
}
