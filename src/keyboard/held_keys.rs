//! HELD-KEY (MainWindow): repeated key events for MainWindow's toggle and single-shot shortcuts
//! do nothing (still consumed so they never leak behind an open menu) while fresh presses fire,
//! and shortcuts meant to repeat (list navigation, seek, volume, queue delete) still repeat.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use slint::platform::{Key, WindowEvent};
use slint::private_unstable_api::re_exports::{TextInput, WindowInner};
use slint::{ComponentHandle, ModelRc, VecModel};

use super::tests::Shown;
use crate::ui;

fn press_only(shown: &Shown, modifiers: &[Key], key: impl Into<slint::SharedString>) {
    let key = key.into();
    for &m in modifiers {
        shown.ctl.ui.window().dispatch_event(WindowEvent::KeyPressed { text: m.into() });
    }
    shown.ctl.ui.window().dispatch_event(WindowEvent::KeyPressed { text: key.clone() });
    shown.ctl.ui.window().dispatch_event(WindowEvent::KeyReleased { text: key });
    for &m in modifiers.iter().rev() {
        shown.ctl.ui.window().dispatch_event(WindowEvent::KeyReleased { text: m.into() });
    }
    shown.settle();
}

fn repeat_only(shown: &Shown, modifiers: &[Key], key: impl Into<slint::SharedString>) {
    for &m in modifiers {
        shown.ctl.ui.window().dispatch_event(WindowEvent::KeyPressed { text: m.into() });
    }
    shown.ctl.ui.window().dispatch_event(WindowEvent::KeyPressRepeated { text: key.into() });
    for &m in modifiers.iter().rev() {
        shown.ctl.ui.window().dispatch_event(WindowEvent::KeyReleased { text: m.into() });
    }
    shown.settle();
}

fn hold(shown: &Shown, modifiers: &[Key], key: impl Into<slint::SharedString>) {
    let key = key.into();
    for &m in modifiers {
        shown.ctl.ui.window().dispatch_event(WindowEvent::KeyPressed { text: m.into() });
    }
    shown.ctl.ui.window().dispatch_event(WindowEvent::KeyPressed { text: key.clone() });
    shown.ctl.ui.window().dispatch_event(WindowEvent::KeyPressRepeated { text: key.clone() });
    shown.ctl.ui.window().dispatch_event(WindowEvent::KeyPressRepeated { text: key.clone() });
    shown.ctl.ui.window().dispatch_event(WindowEvent::KeyReleased { text: key });
    for &m in modifiers.iter().rev() {
        shown.ctl.ui.window().dispatch_event(WindowEvent::KeyReleased { text: m.into() });
    }
    shown.settle();
}

fn two_tracks() -> ModelRc<ui::Track> {
    ModelRc::new(VecModel::from(vec![
        ui::Track { id: "t1".into(), title: "One".into(), ..Default::default() },
        ui::Track { id: "t2".into(), title: "Two".into(), ..Default::default() },
    ]))
}

/// Every guarded MainWindow shortcut ignores repeated key events, fires once when held, and fires
/// again on a fresh press — in both `key-pressed` and `capture-key-pressed` (over an open menu).
#[test]
fn main_window_guarded_shortcuts_ignore_repeats_and_keep_fresh_presses() {
    let _loop = crate::controller::test_loop::take();
    let shown = Shown::new("main-held-guarded", 1143.0, 746.0);
    let ui = &shown.ctl.ui;
    let app = ui.global::<ui::App>();
    let player = ui.global::<ui::Player>();
    let view = ui.global::<ui::View>();
    let linked = ui.global::<ui::Linked>();
    let jam = ui.global::<ui::Jam>();
    let menu = ui.global::<ui::Menu>();

    let nexts = Rc::new(Cell::new(0_u32));
    let prevs = Rc::new(Cell::new(0_u32));
    let mutes = Rc::new(Cell::new(0_u32));
    let connect_opened = Rc::new(Cell::new(0_u32));
    let navs = Rc::new(RefCell::new(Vec::<String>::new()));
    let backs = Rc::new(Cell::new(0_u32));
    let refreshes = Rc::new(Cell::new(0_u32));
    let menu_dismisses = Rc::new(Cell::new(0_u32));
    let clears = Rc::new(Cell::new(0_u32));
    let queue_activates = Rc::new(Cell::new(0_u32));
    let page_activates = Rc::new(Cell::new(0_u32));
    let track_menus = Rc::new(Cell::new(0_u32));

    let c = nexts.clone();
    player.on_next(move || c.set(c.get() + 1));
    let c = prevs.clone();
    player.on_previous(move || c.set(c.get() + 1));
    let c = mutes.clone();
    player.on_toggle_mute(move || c.set(c.get() + 1));
    let c = connect_opened.clone();
    linked.on_opened(move || c.set(c.get() + 1));
    let v = navs.clone();
    app.on_navigate(move |route| v.borrow_mut().push(route.to_string()));
    let c = backs.clone();
    app.on_go_back(move || c.set(c.get() + 1));
    let c = refreshes.clone();
    app.on_refresh(move || c.set(c.get() + 1));
    let c = menu_dismisses.clone();
    let weak = ui.as_weak();
    menu.on_dismissed(move || {
        c.set(c.get() + 1);
        if let Some(ui) = weak.upgrade() {
            ui.global::<ui::Menu>().set_open(false);
        }
    });
    let c = clears.clone();
    view.on_clear_selection(move || c.set(c.get() + 1));
    let c = queue_activates.clone();
    player.on_queue_activated(move |_| c.set(c.get() + 1));
    let c = page_activates.clone();
    view.on_activate_selection(move || c.set(c.get() + 1));
    let c = track_menus.clone();
    view.on_track_menu(move |_, _, _| c.set(c.get() + 1));

    linked.set_on(true);
    app.set_queue_open(true);
    player.set_queue(two_tracks());
    app.set_page(ui::Page::Tracklist);
    app.set_route("songs".into());
    view.set_cursor_row(0);
    ui.invoke_keys_to_window();
    shown.settle();

    // 1. Space, Ctrl+Right, Ctrl+Left, and m in key-pressed.
    repeat_only(&shown, &[], " ");
    repeat_only(&shown, &[Key::Control], Key::RightArrow);
    repeat_only(&shown, &[Key::Control], Key::LeftArrow);
    repeat_only(&shown, &[], "m");
    assert_eq!(
        (shown.plays.get(), nexts.get(), prevs.get(), mutes.get()),
        (0, 0, 0, 0),
        "repeated playback shortcuts in MainWindow must do nothing",
    );

    hold(&shown, &[], " ");
    hold(&shown, &[Key::Control], Key::RightArrow);
    hold(&shown, &[Key::Control], Key::LeftArrow);
    hold(&shown, &[], "m");
    assert_eq!(
        (shown.plays.get(), nexts.get(), prevs.get(), mutes.get()),
        (1, 1, 1, 1),
        "held playback shortcuts in MainWindow must fire once",
    );

    press_only(&shown, &[], " ");
    press_only(&shown, &[Key::Control], Key::RightArrow);
    press_only(&shown, &[Key::Control], Key::LeftArrow);
    press_only(&shown, &[], "m");
    assert_eq!((shown.plays.get(), nexts.get(), prevs.get(), mutes.get()), (2, 2, 2, 2));

    // 2. Ctrl+Shift+D (Connect panel).
    assert!(!linked.get_open());
    repeat_only(&shown, &[Key::Control, Key::Shift], "d");
    assert!(!linked.get_open() && connect_opened.get() == 0, "repeated Ctrl+Shift+D must do nothing");
    hold(&shown, &[Key::Control, Key::Shift], "d");
    assert!(linked.get_open() && connect_opened.get() == 1, "held Ctrl+Shift+D must open Connect once");
    press_only(&shown, &[Key::Control, Key::Shift], "d");
    assert!(!linked.get_open(), "fresh Ctrl+Shift+D must close Connect again");

    // 3. Ctrl+, (Settings toggle, both into Settings and back out).
    repeat_only(&shown, &[Key::Control], ",");
    assert!(navs.borrow().is_empty(), "repeated Ctrl+, must do nothing");
    hold(&shown, &[Key::Control], ",");
    assert_eq!(*navs.borrow(), vec!["settings".to_string()], "held Ctrl+, must navigate once");
    press_only(&shown, &[Key::Control], ",");
    assert_eq!(navs.borrow().len(), 2);

    app.set_route("settings".into());
    shown.settle();
    repeat_only(&shown, &[Key::Control], ",");
    assert_eq!(backs.get(), 0, "repeated Ctrl+, on Settings must do nothing");
    hold(&shown, &[Key::Control], ",");
    assert_eq!(backs.get(), 1, "held Ctrl+, on Settings must go back once");
    press_only(&shown, &[Key::Control], ",");
    assert_eq!(backs.get(), 2);
    app.set_route("songs".into());
    shown.settle();

    // 4. Tab and F6 (page / queue focus flip).
    assert!(!app.get_keys_in_queue());
    for (key, label) in [(Key::Tab, "Tab"), (Key::F6, "F6")] {
        repeat_only(&shown, &[], key);
        assert!(!app.get_keys_in_queue(), "repeated {label} must not flip keys-in-queue");
        hold(&shown, &[], key);
        assert!(app.get_keys_in_queue(), "held {label} must flip keys-in-queue once");
        press_only(&shown, &[], key);
        assert!(!app.get_keys_in_queue(), "fresh {label} must flip keys-in-queue back");
    }

    // 5. Return in the queue.
    app.set_keys_in_queue(true);
    player.set_queue_cursor(0);
    shown.settle();
    repeat_only(&shown, &[], Key::Return);
    assert_eq!(queue_activates.get(), 0, "repeated Return in queue must do nothing");
    hold(&shown, &[], Key::Return);
    assert_eq!(queue_activates.get(), 1, "held Return in queue must activate once");
    press_only(&shown, &[], Key::Return);
    assert_eq!(queue_activates.get(), 2);
    app.set_keys_in_queue(false);
    shown.settle();

    // 6. Return on the page.
    repeat_only(&shown, &[], Key::Return);
    assert_eq!(page_activates.get(), 0, "repeated Return on page must do nothing");
    hold(&shown, &[], Key::Return);
    assert_eq!(page_activates.get(), 1, "held Return on page must activate once");
    press_only(&shown, &[], Key::Return);
    assert_eq!(page_activates.get(), 2);

    // 7. Menu and Shift+F10 (song menu).
    repeat_only(&shown, &[], Key::Menu);
    assert_eq!(track_menus.get(), 0, "repeated Menu key must do nothing");
    hold(&shown, &[], Key::Menu);
    assert_eq!(track_menus.get(), 1, "held Menu key must open menu once");
    press_only(&shown, &[], Key::Menu);
    assert_eq!(track_menus.get(), 2);

    repeat_only(&shown, &[Key::Shift], Key::F10);
    assert_eq!(track_menus.get(), 2, "repeated Shift+F10 must do nothing");
    hold(&shown, &[Key::Shift], Key::F10);
    assert_eq!(track_menus.get(), 3, "held Shift+F10 must open menu once");
    press_only(&shown, &[Key::Shift], Key::F10);
    assert_eq!(track_menus.get(), 4);

    // 8. Space, Ctrl+Right and Ctrl+Left in capture-key-pressed (menu open, focus in search box
    // so `keys.has-focus` is false and capture-key-pressed handles them directly).
    app.set_search_focus(app.get_search_focus() + 1);
    shown.settle();
    assert!(
        WindowInner::from_pub(ui.window())
            .focus_item
            .borrow()
            .upgrade()
            .is_some_and(|item| item.downcast::<TextInput>().is_some()),
        "search box must hold focus so capture-key-pressed runs its own branch",
    );
    menu.set_cursor(-1);
    menu.set_open(true);
    shown.settle();

    let before = (shown.plays.get(), nexts.get(), prevs.get());
    repeat_only(&shown, &[], " ");
    repeat_only(&shown, &[Key::Control], Key::RightArrow);
    repeat_only(&shown, &[Key::Control], Key::LeftArrow);
    assert_eq!(
        (shown.plays.get(), nexts.get(), prevs.get()),
        before,
        "repeated player shortcuts over an open menu must do nothing",
    );
    assert_eq!(app.get_search_text().as_str(), "", "repeated Space over an open menu must stay consumed");

    hold(&shown, &[], " ");
    hold(&shown, &[Key::Control], Key::RightArrow);
    hold(&shown, &[Key::Control], Key::LeftArrow);
    assert_eq!(
        (shown.plays.get(), nexts.get(), prevs.get()),
        (before.0 + 1, before.1 + 1, before.2 + 1),
        "held player shortcuts over an open menu must fire once",
    );

    press_only(&shown, &[], " ");
    press_only(&shown, &[Key::Control], Key::RightArrow);
    press_only(&shown, &[Key::Control], Key::LeftArrow);
    assert_eq!(
        (shown.plays.get(), nexts.get(), prevs.get()),
        (before.0 + 2, before.1 + 2, before.2 + 2),
    );

    // 9. F5 and Ctrl+R (refresh).
    menu.set_open(false);
    ui.invoke_keys_to_window();
    shown.settle();
    repeat_only(&shown, &[], Key::F5);
    repeat_only(&shown, &[Key::Control], "r");
    assert_eq!(refreshes.get(), 0, "repeated F5 and Ctrl+R must do nothing");
    hold(&shown, &[], Key::F5);
    assert_eq!(refreshes.get(), 1, "held F5 must refresh once");
    hold(&shown, &[Key::Control], "r");
    assert_eq!(refreshes.get(), 2, "held Ctrl+R must refresh once");
    press_only(&shown, &[], Key::F5);
    press_only(&shown, &[Key::Control], "r");
    assert_eq!(refreshes.get(), 4);

    // 10. Escape in both capture-key-pressed (menu) and key-pressed (Connect, Jam, selection):
    // a held Escape closes one thing, never cascading through the layers behind it.
    menu.set_open(true);
    linked.set_open(true);
    jam.set_offered(true);
    jam.set_open(true);
    view.set_selection_count(2);
    ui.invoke_keys_to_window();
    shown.settle();

    repeat_only(&shown, &[], Key::Escape);
    assert!(
        menu.get_open() && menu_dismisses.get() == 0 && linked.get_open() && jam.get_open() && clears.get() == 0,
        "repeated Escape over an open menu must do nothing",
    );

    hold(&shown, &[], Key::Escape);
    assert!(!menu.get_open() && menu_dismisses.get() == 1, "held Escape must close the menu once");
    assert!(linked.get_open() && jam.get_open() && clears.get() == 0, "repeats after closing menu must not close Connect, Jam or selection");

    repeat_only(&shown, &[], Key::Escape);
    assert!(linked.get_open() && jam.get_open() && clears.get() == 0, "repeated Escape on Connect must do nothing");

    hold(&shown, &[], Key::Escape);
    assert!(!linked.get_open(), "held Escape must close Connect once");
    assert!(jam.get_open() && clears.get() == 0, "repeats after closing Connect must not close Jam or selection");

    hold(&shown, &[], Key::Escape);
    assert!(!jam.get_open(), "held Escape must close Jam once");
    assert_eq!(clears.get(), 0, "repeats after closing Jam must not clear selection");

    repeat_only(&shown, &[], Key::Escape);
    assert_eq!(clears.get(), 0, "repeated Escape on selection must do nothing");
    hold(&shown, &[], Key::Escape);
    assert_eq!(clears.get(), 1, "held Escape must clear selection once");
    press_only(&shown, &[], Key::Escape);
    assert_eq!(clears.get(), 2, "fresh Escape press must work again");
}

/// Guard: shortcuts meant to repeat (arrows in a list, Left/Right seek, Ctrl+Up volume, and Delete
/// in the queue) still fire on repeated key events.
#[test]
fn main_window_repeating_shortcuts_still_repeat() {
    let _loop = crate::controller::test_loop::take();
    let shown = Shown::new("main-held-repeating", 1143.0, 746.0);
    let ui = &shown.ctl.ui;
    let app = ui.global::<ui::App>();
    let player = ui.global::<ui::Player>();
    let view = ui.global::<ui::View>();

    let moves = Rc::new(RefCell::new(Vec::<i32>::new()));
    let seeks = Rc::new(RefCell::new(Vec::<f32>::new()));
    let volumes = Rc::new(RefCell::new(Vec::<f32>::new()));
    let removes = Rc::new(RefCell::new(Vec::<i32>::new()));

    let v = moves.clone();
    view.on_move_selection(move |delta, _| v.borrow_mut().push(delta));
    let v = seeks.clone();
    player.on_seek_by(move |delta| v.borrow_mut().push(delta));
    let v = volumes.clone();
    player.on_change_volume(move |delta| v.borrow_mut().push(delta));
    let v = removes.clone();
    player.on_queue_remove(move |row| v.borrow_mut().push(row));

    app.set_queue_open(true);
    player.set_queue(two_tracks());
    app.set_page(ui::Page::Tracklist);
    app.set_route("songs".into());
    ui.invoke_keys_to_window();
    shown.settle();

    // Down arrow in a list repeats (1 fresh + 2 repeats = 3).
    hold(&shown, &[], Key::DownArrow);
    assert_eq!(*moves.borrow(), vec![1, 1, 1], "held Down arrow in a list must keep repeating");

    // Left / Right seek repeats.
    hold(&shown, &[], Key::RightArrow);
    hold(&shown, &[], Key::LeftArrow);
    assert_eq!(
        *seeks.borrow(),
        vec![5.0, 5.0, 5.0, -5.0, -5.0, -5.0],
        "held Left/Right seek must keep repeating",
    );

    // Ctrl+Up volume repeats.
    hold(&shown, &[Key::Control], Key::UpArrow);
    assert_eq!(volumes.borrow().len(), 3, "held Ctrl+Up volume must keep repeating");
    assert!(volumes.borrow().iter().all(|delta| *delta > 0.0));

    // Delete in the queue repeats.
    app.set_keys_in_queue(true);
    player.set_queue_cursor(0);
    shown.settle();
    hold(&shown, &[], Key::Delete);
    assert_eq!(*removes.borrow(), vec![0, 0, 0], "held Delete in the queue must keep repeating");
}
