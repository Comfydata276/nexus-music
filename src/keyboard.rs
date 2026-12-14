//! The keyboard, when nothing in the window has it (C99).
//!
//! Slint gives the keyboard to nothing when the element that had it is removed (a form put
//! away, a notice answered, another tab of Settings) and tells nobody; from then on every key
//! was lost until a click. So a key pressed while nothing has the keyboard first gives it to
//! the window's own shortcuts. One rule, here, for whatever had it: no page needs its own.

use slint::ComponentHandle;

use crate::ui;

/// A key is about to come to the window.
pub fn key_comes(ui: &ui::MainWindow) {
    if nothing_has_it(ui.window()) {
        ui.invoke_keys_to_window();
    }
}

/// Whether what had the keyboard is gone. (Slint says this nowhere in its public part. The
/// window's generated code is built on this same module, of this same version.)
fn nothing_has_it(window: &slint::Window) -> bool {
    slint::private_unstable_api::re_exports::WindowInner::from_pub(window).focus_item.borrow().upgrade().is_none()
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use slint::platform::{Key, PointerEventButton, WindowEvent};

    use super::*;
    use crate::config;
    use crate::controller::Controller;

    struct Shown { ctl: Rc<Controller>, dir: std::path::PathBuf, plays: Rc<Cell<u32>> }

    impl Shown {
        fn new(name: &str, width: f32, height: f32) -> Self {
            let dir = std::env::temp_dir().join(config::temp_for(std::path::Path::new(name)));
            let ctl = Controller::test_window(config::Paths::in_dir(&dir));
            let plays = Rc::new(Cell::new(0));
            let count = plays.clone();
            ctl.ui.global::<ui::Player>().on_toggle(move || count.set(count.get() + 1));
            let listening = ctl.ui.as_weak();
            ctl.ui.global::<ui::Listening>().on_dismiss(move || listening.unwrap().global::<ui::Listening>().set_page("".into()));
            let recap = ctl.ui.as_weak();
            ctl.ui.global::<ui::App>().on_recap_later(move || recap.unwrap().global::<ui::App>().set_recap_open(false));
            ctl.ui.window().set_size(slint::LogicalSize::new(width, height));
            ctl.ui.show().unwrap();
            ctl.ui.global::<ui::App>().set_signed_in(true);
            let shown = Self { ctl, dir, plays };
            shown.settle();
            shown
        }

        fn settle(&self) {
            for _ in 0..4 {
                slint::platform::update_timers_and_animations();
                self.ctl.ui.window().take_snapshot().unwrap();
            }
        }

        /// A key as the window gets it: the rule first, then the key itself.
        fn key(&self, text: impl Into<slint::SharedString>) {
            let text = text.into();
            key_comes(&self.ctl.ui);
            self.ctl.ui.window().dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
            self.ctl.ui.window().dispatch_event(WindowEvent::KeyReleased { text });
            self.settle();
        }

        fn click(&self, x: f32, y: f32) {
            let (position, button) = (slint::LogicalPosition::new(x, y), PointerEventButton::Left);
            self.ctl.ui.window().dispatch_event(WindowEvent::PointerPressed { position, button });
            self.ctl.ui.window().dispatch_event(WindowEvent::PointerReleased { position, button });
            self.settle();
        }

        fn picture(&self, name: &str) {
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
        shown.shortcuts_work("the recap notice");

        // A field of Settings, and another of its tabs chosen with the mouse.
        app.set_route("settings".into());
        app.set_page(ui::Page::Settings);
        settings.set_tab(4);
        settings.set_device_name("Porch".into());
        shown.settle();
        shown.click(1000.0, 433.0);
        shown.key("w");
        assert!(!shown.lost(), "no field was found there");
        settings.set_tab(0);
        shown.shortcuts_work("a tab of Settings");

        // The form that changes the password, sent.
        settings.set_tab(4);
        shown.settle();
        shown.click(1036.0, 361.0);
        shown.click(500.0, 455.0);
        shown.key("w");
        assert!(!shown.lost(), "no field was found there");
        settings.set_password_changed(true);
        shown.shortcuts_work("the password form");
    }

    /// What has the keyboard keeps it: the search box, and a button of Settings.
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
