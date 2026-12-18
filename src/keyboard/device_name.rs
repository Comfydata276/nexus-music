//! Settings, Account, Device name: a name typed in the box is kept however the box is left
//! (W-SMALL, x34 S4). Before, only Enter kept it: Tab, a click elsewhere, leaving Settings or
//! closing the app lost it with no word. Each way now keeps it by Enter's own path, with
//! Enter's checks: a name is trimmed, and an empty one is the computer's own name again.
//! Escape alone throws away what was typed ("never mind").

use slint::{ComponentHandle, SharedString};
use slint::platform::Key;

use super::a_text_field_has_it_at;
use super::tests::Shown;
use crate::{config, ui};

/// The Device name box on Account, at 1143x746 (as `the_shortcuts_work_whatever_had_the_keyboard_and_went`).
const FIELD: (f32, f32) = (1000.0, 293.0);
/// The search box, in the window's top bar: something else that takes the keyboard.
const SEARCH: (f32, f32) = (575.0, 30.0);

/// Account open, the name "Porch" kept by Enter's path (or none chosen, with `None`).
fn account(test: &str, name: Option<&str>) -> Shown {
    let shown = Shown::new(test, 1143.0, 746.0);
    shown.ctl.wire_device_name();
    let (app, settings) = (shown.ctl.ui.global::<ui::App>(), shown.ctl.ui.global::<ui::Settings>());
    if let Some(name) = name {
        settings.invoke_set_device_name(name.into());
    }
    app.set_route("settings".into());
    app.set_page(ui::Page::Settings);
    settings.set_tab(4);
    shown.settle();
    shown
}

/// Into the box, and `keys` typed at its end.
fn type_in(shown: &Shown, keys: Vec<SharedString>) {
    shown.click(FIELD.0, FIELD.1);
    assert!(a_text_field_has_it_at(shown.ctl.ui.window(), FIELD.0, FIELD.1), "the click missed the Device name box (has it moved?)");
    for key in keys {
        shown.key(key);
    }
}

fn lamp() -> Vec<SharedString> {
    [" ", "L", "a", "m", "p"].into_iter().map(SharedString::from).collect()
}

/// "Porch" rubbed out.
fn emptied() -> Vec<SharedString> {
    (0..5).map(|_| Key::Backspace.into()).collect()
}

/// What the settings file says, as the next start reads it.
fn on_disk(shown: &Shown) -> String {
    config::Settings::load(&shown.ctl.paths.settings).device_name
}

fn shown_name(shown: &Shown) -> String {
    shown.ctl.ui.global::<ui::Settings>().get_device_name().to_string()
}

#[test]
fn enter_keeps_the_name_as_before() {
    let _loop = crate::controller::test_loop::take();
    let shown = account("nexus-name-enter", Some("Porch"));
    type_in(&shown, lamp());
    shown.key(Key::Return);
    assert_eq!((on_disk(&shown), shown_name(&shown)), ("Porch Lamp".into(), "Porch Lamp".into()));
}

#[test]
fn tab_keeps_the_name() {
    let _loop = crate::controller::test_loop::take();
    let shown = account("nexus-name-tab", Some("Porch"));
    type_in(&shown, lamp());
    shown.key(Key::Tab);
    assert_eq!((on_disk(&shown), shown_name(&shown)), ("Porch Lamp".into(), "Porch Lamp".into()));
}

#[test]
fn a_click_on_something_else_that_takes_the_keyboard_keeps_the_name() {
    let _loop = crate::controller::test_loop::take();
    let shown = account("nexus-name-click", Some("Porch"));
    type_in(&shown, lamp());
    shown.click(SEARCH.0, SEARCH.1);
    assert!(a_text_field_has_it_at(shown.ctl.ui.window(), SEARCH.0, SEARCH.1), "the click missed the search box");
    assert_eq!((on_disk(&shown), shown_name(&shown)), ("Porch Lamp".into(), "Porch Lamp".into()));
}

/// Escape means "never mind" (the lead's ruling, 19 Dec): what was typed is thrown away, the box
/// shows the kept name again, and nothing is kept then or later (leaving the page, closing).
#[test]
fn escape_throws_the_typed_name_away() {
    let _loop = crate::controller::test_loop::take();
    let shown = account("nexus-name-escape", Some("Porch"));
    type_in(&shown, lamp());
    shown.key(Key::Escape);
    assert!(!a_text_field_has_it_at(shown.ctl.ui.window(), FIELD.0, FIELD.1), "Escape left the keyboard in the box");
    assert_eq!((on_disk(&shown), shown_name(&shown)), ("Porch".into(), "Porch".into()), "kept by Escape");
    // The box shows the kept name again: Enter in it now keeps "Porch", not what was typed.
    shown.click(FIELD.0, FIELD.1);
    shown.key(Key::Return);
    assert_eq!(on_disk(&shown), "Porch", "the box still held what Escape threw away");
    // Nor is it kept later, by leaving Settings or by the close.
    let app = shown.ctl.ui.global::<ui::App>();
    app.set_route("home".into());
    app.set_page(ui::Page::Home);
    shown.settle();
    shown.ctl.keep_typed_device_name();
    assert_eq!((on_disk(&shown), shown_name(&shown)), ("Porch".into(), "Porch".into()), "kept after Escape");
}

/// Escape after Tab has kept a name changes nothing: it throws away only what was not yet kept.
#[test]
fn escape_after_a_kept_name_keeps_it() {
    let _loop = crate::controller::test_loop::take();
    let shown = account("nexus-name-escape-kept", Some("Porch"));
    type_in(&shown, lamp());
    shown.key(Key::Tab);
    shown.click(FIELD.0, FIELD.1);
    shown.key(Key::Escape);
    assert_eq!((on_disk(&shown), shown_name(&shown)), ("Porch Lamp".into(), "Porch Lamp".into()));
}

#[test]
fn another_tab_of_settings_keeps_the_name() {
    let _loop = crate::controller::test_loop::take();
    let shown = account("nexus-name-tab-away", Some("Porch"));
    type_in(&shown, lamp());
    shown.ctl.ui.global::<ui::Settings>().set_tab(0);
    shown.settle();
    assert_eq!(on_disk(&shown), "Porch Lamp");
}

#[test]
fn leaving_settings_keeps_the_name() {
    let _loop = crate::controller::test_loop::take();
    let shown = account("nexus-name-away", Some("Porch"));
    type_in(&shown, lamp());
    let app = shown.ctl.ui.global::<ui::App>();
    app.set_route("home".into());
    app.set_page(ui::Page::Home);
    shown.settle();
    assert_eq!(on_disk(&shown), "Porch Lamp");
}

/// The tester's way: a click on the row's own words (which leaves the caret in the box), then
/// the app closed. What the window's close does first keeps it.
#[test]
fn closing_with_the_name_still_in_the_box_keeps_it() {
    let _loop = crate::controller::test_loop::take();
    let shown = account("nexus-name-close", Some("Porch"));
    type_in(&shown, lamp());
    shown.click(700.0, 293.0);
    assert!(a_text_field_has_it_at(shown.ctl.ui.window(), FIELD.0, FIELD.1), "the box was expected to keep the keyboard");
    assert_eq!(on_disk(&shown), "Porch", "not kept before the close");
    shown.ctl.keep_typed_device_name();
    assert_eq!((on_disk(&shown), shown_name(&shown)), ("Porch Lamp".into(), "Porch Lamp".into()));
}

/// Every way the app or its window closes keeps a name still in the box, before the settings
/// are written: the window's close (to the tray or to quit), the tray's Quit, Windows ending.
#[test]
fn every_close_keeps_the_name_first() {
    let controller = include_str!("../controller.rs");
    let close = &controller[controller.find("self.ui.window().on_close_requested(").unwrap()..];
    let close = &close[..close.find("CloseRequestResponse").unwrap()];
    assert!(close.contains("ctl.keep_typed_device_name();"), "the window's close");
    for (name, saves) in [("pub fn quit(", "self.save_settings();"), ("fn end_windows_session(", "self.save_settings();")] {
        let body = &controller[controller.find(name).unwrap()..];
        let kept = body.find("self.keep_typed_device_name();").unwrap_or(usize::MAX);
        assert!(kept < body.find(saves).unwrap(), "{name}: kept before the settings are written");
    }
}

/// Into the box and out with nothing typed: nothing is chosen that was not.
#[test]
fn a_box_left_untouched_chooses_nothing() {
    let _loop = crate::controller::test_loop::take();
    let shown = account("nexus-name-untouched", None);
    let before = shown_name(&shown);
    type_in(&shown, Vec::new());
    shown.key(Key::Tab);
    shown.ctl.keep_typed_device_name();
    assert_eq!((shown.ctl.settings.borrow().device_name.as_str(), shown_name(&shown)), ("", before));
}

/// An emptied box, left by Tab, is what Enter makes of it: no name chosen, the computer's own
/// shown.
#[test]
fn an_emptied_box_is_what_enter_makes_of_it() {
    let _loop = crate::controller::test_loop::take();
    let by_enter = account("nexus-name-empty-enter", Some("Porch"));
    type_in(&by_enter, emptied());
    by_enter.key(Key::Return);
    let enter = (by_enter.ctl.settings.borrow().device_name.clone(), shown_name(&by_enter));
    drop(by_enter);
    let by_tab = account("nexus-name-empty-tab", Some("Porch"));
    type_in(&by_tab, emptied());
    by_tab.key(Key::Tab);
    assert_eq!(enter.0, "", "Enter: an empty box chooses no name");
    assert_eq!((by_tab.ctl.settings.borrow().device_name.clone(), shown_name(&by_tab)), enter);
}
