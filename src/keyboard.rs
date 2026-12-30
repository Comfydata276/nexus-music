//! Where a key goes (C99, C100, C101).
//!
//! Slint gives the keyboard to nothing when the element that had it is removed (a form put
//! away, a notice answered, another tab of Settings) and tells nobody; from then on every key
//! was lost until a click. So a key pressed while nothing has the keyboard first gives it to
//! the window's own shortcuts. And while a notice, a sheet or a question is over the window, a
//! key is for that: whatever behind it has come by the keyboard meanwhile loses it again. One
//! rule, here, for whatever had it: no page needs its own.
//!
//! The arrows, Return and Delete are for one of two lists, the page's or the queue's: the one
//! that was pressed last (`core::queue_keys` says which). A press is asked about here, before
//! the window has it, as a key is; a row of the queue then takes the keyboard itself.

use std::cell::RefCell;

use nexus_core::queue_keys::{Keys, Named, Pressed};
use slint::ComponentHandle;
use slint::private_unstable_api::re_exports::{FocusReason, ItemRc, ItemTreeRc, ItemWeak, WindowInner, WindowKind};

use crate::ui;

// (Slint says none of this in its public part. The window's generated code is built on this
// same module, of this same version.)

/// A key is about to come to the window.
pub fn key_comes(ui: &ui::MainWindow) {
    let window = WindowInner::from_pub(ui.window());
    // (The name a button shows under the pointer is in that list too, and takes no keys.)
    let on_top = window.active_popups().iter().rev()
        .find(|popup| !matches!(popup.window_kind, WindowKind::ToolTip))
        .map(|popup| popup.component.clone());
    let Some(on_top) = on_top else {
        if nothing_has_it(ui.window()) { ui.invoke_keys_to_window(); }
        return;
    };
    if window.focus_item.borrow().upgrade().is_some_and(|item| is_in(item.item_tree(), &on_top)) {
        return;
    }
    // The first in it that takes keys: the box itself, on none of its buttons. (Not by
    // `focus_next_item`: that begins in the last of the list, whatever it is.)
    window.set_focus_item(&ItemRc::new_root(on_top), true, FocusReason::Programmatic);
}

/// The mouse is about to be pressed in the window, there.
pub fn press_comes(ui: &ui::MainWindow, x: f32, y: f32) {
    // A press on a chip, Play or empty space need not take Slint text focus.
    if ui.get_lyric_focus() && !ui.invoke_in_search_box(x, y) {
        ui.global::<ui::Search>().invoke_left_box();
    }
    let pressed = match ui.invoke_pressed_in(x, y) {
        ui::PressedIn::Queue => Pressed::Queue,
        ui::PressedIn::Page => Pressed::Page,
        ui::PressedIn::Elsewhere => Pressed::Elsewhere,
    };
    keys_after(ui, pressed);
    // Out of the search box, or whatever field had it, as a click on a song of the page does.
    if pressed == Pressed::Queue {
        let app = ui.global::<ui::App>();
        app.set_main_focus(app.get_main_focus().wrapping_add(1));
    }
}

/// Another page is opened, with the mouse or by a key: the keys are for it.
pub fn page_opened(ui: &ui::MainWindow) {
    keys_after(ui, Pressed::Page);
}

fn keys_after(ui: &ui::MainWindow, pressed: Pressed) {
    keys_become(ui, |keys| keys.after(pressed));
}

fn keys_become(ui: &ui::MainWindow, rule: impl FnOnce(Keys) -> Keys) {
    let (app, player) = (ui.global::<ui::App>(), ui.global::<ui::Player>());
    let keys = rule(Keys { in_queue: app.get_keys_in_queue(), row: usize::try_from(player.get_queue_cursor()).ok() });
    app.set_keys_in_queue(keys.in_queue);
    player.set_queue_cursor(keys.row.map_or(-1, |row| row as i32));
}

/// The key, by the name core's rules know it by.
fn named(text: &str) -> Named {
    use slint::platform::Key;
    let is = |key: Key| slint::SharedString::from(key).as_str() == text;
    match () {
        _ if is(Key::Escape) => Named::Escape,
        _ if text == " " => Named::Space,
        _ if is(Key::LeftArrow) => Named::Left,
        _ if is(Key::RightArrow) => Named::Right,
        _ if is(Key::UpArrow) => Named::Up,
        _ if is(Key::DownArrow) => Named::Down,
        _ if is(Key::PageUp) => Named::PageUp,
        _ if is(Key::PageDown) => Named::PageDown,
        _ if is(Key::Home) => Named::Home,
        _ if is(Key::End) => Named::End,
        _ => Named::Other,
    }
}

/// Whether `part` is in `whole`: itself, or made in it by a condition or a list.
fn is_in(part: &ItemTreeRc, whole: &ItemTreeRc) -> bool {
    let mut at = part.clone();
    loop {
        if ItemTreeRc::ptr_eq(&at, whole) { return true; }
        let mut parent = ItemWeak::default();
        ItemTreeRc::borrow_pin(&at).as_ref().parent_node(&mut parent);
        let Some(parent) = parent.upgrade() else { return false };
        at = parent.item_tree().clone();
    }
}

/// Whether what had the keyboard is gone.
fn nothing_has_it(window: &slint::Window) -> bool {
    WindowInner::from_pub(window).focus_item.borrow().upgrade().is_none()
}

/// For the tests that click a field by its place: the keyboard is in a text field, not a
/// button, and it is the one at that place (its line within a field's height of the click).
#[cfg(test)]
pub(crate) fn a_text_field_has_it_at(window: &slint::Window, x: f32, y: f32) -> bool {
    use slint::private_unstable_api::re_exports::TextInput;
    let Some(item) = WindowInner::from_pub(window).focus_item.borrow().upgrade() else { return false };
    if item.downcast::<TextInput>().is_none() {
        return false;
    }
    let rect = item.geometry();
    let at = item.map_to_window(rect.origin);
    let middle = at.y + rect.size.height / 2.0;
    (at.x..=at.x + rect.size.width).contains(&x) && (middle - y).abs() <= 21.0
}

/// For the tests: the top and bottom in the window of the button that has the keyboard, if one has.
#[cfg(test)]
pub(crate) fn button_with_the_keyboard(window: &slint::Window) -> Option<(f32, f32)> {
    use slint::private_unstable_api::re_exports::TextInput;
    let item = WindowInner::from_pub(window).focus_item.borrow().upgrade()?;
    if item.downcast::<TextInput>().is_some() {
        return None;
    }
    let rect = item.geometry();
    let top = item.map_to_window(rect.origin).y;
    Some((top, top + rect.size.height))
}

thread_local! {
    /// What had the keyboard when the sign-in form came over the window.
    static BEFORE_FORM: RefCell<ItemWeak> = RefCell::default();
}

/// The sign-in form, opened from Settings and put away again by the person. And the rules of
/// C102: a key that moves with nothing in the queue for it, a key with a menu open, and the
/// keys that scroll a notice.
pub fn install(ui: &ui::MainWindow) {
    let app = ui.global::<ui::App>();
    let window = ui.as_weak();
    app.on_move_comes(move |queue_has_rows, queue_held, page_has_list| {
        let Some(ui) = window.upgrade() else { return };
        use nexus_core::queue_keys::QueueForMoves;
        let queue = if queue_has_rows { QueueForMoves::Rows } else if queue_held { QueueForMoves::Held } else { QueueForMoves::Nothing };
        keys_become(&ui, |keys| keys.before_a_move(queue, page_has_list));
    });
    app.on_key_past_menu(|text, control, alt| nexus_core::queue_keys::past_a_menu(named(&text), control, alt));
    app.on_notice_scrolled(|text, top, shown, whole| nexus_core::queue_keys::notice_scrolled(named(&text), top, shown, whole));
    let window = ui.as_weak();
    app.on_open_sign_in(move || {
        let Some(ui) = window.upgrade() else { return };
        BEFORE_FORM.set(WindowInner::from_pub(ui.window()).focus_item.borrow().clone());
        ui.global::<ui::App>().set_show_sign_in(true);
    });
    let window = ui.as_weak();
    app.on_leave_sign_in(move || {
        let Some(ui) = window.upgrade() else { return };
        let app = ui.global::<ui::App>();
        app.set_show_sign_in(false);
        app.invoke_form_closed();
        if let Some(item) = BEFORE_FORM.take().upgrade() {
            WindowInner::from_pub(ui.window()).set_focus_item(&item, true, FocusReason::Programmatic);
        }
    });
}


#[cfg(test)]
mod notices;

#[cfg(test)]
mod recap_choice;

#[cfg(test)]
mod queue;

#[cfg(test)]
mod device_name;

#[cfg(test)]
mod page_notice;

#[cfg(test)]
mod names;

#[cfg(test)]
mod mini;

#[cfg(test)]
mod outside_rows;

#[cfg(test)]
mod held_keys;

#[cfg(test)]
mod submenus;

#[cfg(test)]
mod artist_links;

#[cfg(test)]
mod recommended_offline;

#[cfg(test)]
pub(crate) fn test_choice(recording: Option<nexus_core::nexus::events::recap::Recording>) -> nexus_core::nexus::client::RecapChoiceView {
    recap_choice::view(recording)
}

#[cfg(test)]
pub(crate) mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use slint::platform::{Key, PointerEventButton, WindowEvent};

    use super::*;
    use crate::config;
    use crate::controller::Controller;

    pub(crate) struct Shown { pub(crate) ctl: Rc<Controller>, dir: std::path::PathBuf, pub(crate) plays: Rc<Cell<u32>> }

    impl Shown {
        pub(crate) fn new(name: &str, width: f32, height: f32) -> Self {
            let dir = std::env::temp_dir().join(config::temp_for(std::path::Path::new(name)));
            let ctl = Controller::test_window(config::Paths::in_dir(&dir));
            let plays = Rc::new(Cell::new(0));
            let count = plays.clone();
            ctl.ui.global::<ui::Player>().on_toggle(move || count.set(count.get() + 1));
            let listening = ctl.ui.as_weak();
            ctl.ui.global::<ui::Listening>().on_dismiss(move || listening.unwrap().global::<ui::Listening>().set_page("".into()));
            let recap = ctl.ui.as_weak();
            ctl.ui.global::<ui::App>().on_recap_later(move || recap.unwrap().global::<ui::App>().set_recap_open(false));
            install(&ctl.ui);
            ctl.ui.window().set_size(slint::LogicalSize::new(width, height));
            ctl.ui.show().unwrap();
            ctl.ui.global::<ui::App>().set_signed_in(true);
            let shown = Self { ctl, dir, plays };
            shown.settle();
            shown
        }

        pub(crate) fn settle(&self) {
            for _ in 0..4 {
                slint::platform::update_timers_and_animations();
                self.ctl.ui.window().take_snapshot().unwrap();
            }
        }

        /// A key as the window gets it: the rule first, then the key itself.
        pub(crate) fn key(&self, text: impl Into<slint::SharedString>) {
            let text = text.into();
            key_comes(&self.ctl.ui);
            self.ctl.ui.window().dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
            self.ctl.ui.window().dispatch_event(WindowEvent::KeyReleased { text });
            self.settle();
        }

        pub(crate) fn click(&self, x: f32, y: f32) {
            let (position, button) = (slint::LogicalPosition::new(x, y), PointerEventButton::Left);
            self.ctl.ui.window().dispatch_event(WindowEvent::PointerPressed { position, button });
            self.ctl.ui.window().dispatch_event(WindowEvent::PointerReleased { position, button });
            self.settle();
        }

        pub(crate) fn picture(&self, name: &str) {
            let Ok(folder) = std::env::var("NEXUS_TEST_SHOTS") else { return };
            self.settle();
            let picture = self.ctl.ui.window().take_snapshot().unwrap();
            image::save_buffer(format!("{folder}/{name}.png"), picture.as_bytes(), picture.width(), picture.height(), image::ColorType::Rgba8).unwrap();
        }

        fn lost(&self) -> bool {
            nothing_has_it(self.ctl.ui.window())
        }

        /// The first key after `what` does what it does in the window, and so does the search's.
        fn shortcuts_work(&self, what: &str) {
            self.settle();
            assert!(self.lost(), "{what}: something still had the keyboard, so this shows nothing");
            self.shortcuts_are_there(what);
        }

        fn shortcuts_are_there(&self, what: &str) {
            let (app, before) = (self.ctl.ui.global::<ui::App>(), self.plays.get());
            self.key(" ");
            assert_eq!(self.plays.get(), before + 1, "{what}: the first key was lost");
            let searched = app.get_search_focus();
            self.ctl.ui.window().dispatch_event(WindowEvent::KeyPressed { text: Key::Control.into() });
            self.key("f");
            self.ctl.ui.window().dispatch_event(WindowEvent::KeyReleased { text: Key::Control.into() });
            assert_eq!(app.get_search_focus(), searched + 1, "{what}: Ctrl+F was lost");
            app.set_main_focus(app.get_main_focus() + 1);
            self.settle();
        }
    }

    impl Drop for Shown {
        fn drop(&mut self) {
            self.ctl.release_test_window();
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// The sign-in from Settings, with the last thing typed its password: put away by the
    /// sign-in, by the sign-in with a notice after it, and by "Back".
    #[test]
    fn the_shortcuts_work_at_once_after_a_sign_in_from_settings() {
        let _loop = crate::controller::test_loop::take();
        for (width, height) in [(1143.0, 746.0), (820.0, 560.0)] {
            let shown = Shown::new("nexus-keys-sign-in", width, height);
            let app = shown.ctl.ui.global::<ui::App>();
            for (what, notice) in [("a sign-in", false), ("a sign-in and a notice", true)] {
                app.set_show_sign_in(true);
                shown.settle();
                shown.click(width / 2.0, height / 2.0 - 60.0);
                shown.key("w");
                assert!(!shown.lost(), "no field was found there");
                shown.picture(&format!("keys-form-{width}"));
                if notice { app.set_nexus_notice("It records.".into()); }
                app.set_show_sign_in(false);
                shown.settle();
                if notice {
                    let before = shown.plays.get();
                    shown.key(" ");
                    assert_eq!(shown.plays.get(), before, "a key went past the notice");
                    app.set_nexus_notice("".into());
                }
                shown.shortcuts_work(what);
            }
        }
    }

    /// The other ways met in ordinary use: each had an element with the keyboard, and it went.
    #[test]
    fn the_shortcuts_work_whatever_had_the_keyboard_and_went() {
        let _loop = crate::controller::test_loop::take();
        let shown = Shown::new("nexus-keys-others", 1143.0, 746.0);
        let ui = &shown.ctl.ui;
        let (app, settings) = (ui.global::<ui::App>(), ui.global::<ui::Settings>());

        // "Later" of the recap notice, by the keyboard.
        app.set_recap_text("What is recorded.".into());
        app.set_recap_open(true);
        shown.settle();
        shown.key(Key::Tab);
        shown.key(Key::Return);
        for _ in 0..40 {
            if !app.get_recap_open() { break; }
            shown.key(Key::Tab);
            shown.key(Key::Return);
        }
        assert!(!app.get_recap_open(), "Later was not reached");
        // (It gives the keyboard back itself since C100.)
        shown.shortcuts_are_there("the recap notice");

        // A field of Settings, and another of its tabs chosen with the mouse.
        app.set_route("settings".into());
        app.set_page(ui::Page::Settings);
        settings.set_tab(4);
        settings.set_device_name("Porch".into());
        shown.settle();
        shown.click(1000.0, 293.0);
        assert!(a_text_field_has_it_at(ui.window(), 1000.0, 293.0), "the click missed the Device name field (has it moved?)");
        shown.key("w");
        assert!(!shown.lost(), "no field was found there");
        settings.set_tab(0);
        shown.shortcuts_work("a tab of Settings");

        // The form that changes the password, sent.
        settings.set_tab(4);
        shown.settle();
        shown.click(1036.0, 434.0);
        shown.click(500.0, 528.0);
        assert!(a_text_field_has_it_at(ui.window(), 500.0, 528.0), "the click missed the current password field (has it moved?)");
        shown.key("w");
        assert!(!shown.lost(), "no field was found there");
        settings.set_password_changed(true);
        shown.shortcuts_work("the password form");
    }

    /// What has the keyboard keeps it: the search box, here.
    #[test]
    fn nothing_that_has_the_keyboard_loses_it_to_a_key() {
        let _loop = crate::controller::test_loop::take();
        let shown = Shown::new("nexus-keys-kept", 1143.0, 746.0);
        let app = shown.ctl.ui.global::<ui::App>();
        app.set_search_focus(app.get_search_focus() + 1);
        shown.settle();
        for key in ["a", " ", "b"] { shown.key(key); }
        assert_eq!((app.get_search_text().as_str(), shown.plays.get()), ("a b", 0));
    }

    /// Real keys come by winit, which no test window has: the rule is asked there.
    #[test]
    fn every_real_key_is_asked_about_first() {
        let source = include_str!("nexus/signin.rs");
        let hook = source.split("on_winit_window_event").nth(1).unwrap();
        assert!(hook[..hook.find("EventResult::Propagate").unwrap()].contains("keyboard::key_comes("));
    }
}
