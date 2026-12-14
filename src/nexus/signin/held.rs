//! H1: the question about a listening history the server holds since its data was put back.
//! Core decides (`nexus_core::nexus::client`, `held_history`); this shows it and passes on what
//! is pressed. Where it sits among the window's other questions is `ui/app.slint`'s.

use super::*;

/// Core's words on it, and the person's answer to core.
pub(super) fn install(ui: &ui::MainWindow) {
    let held = ui.global::<ui::Held>();
    held.set_title(words::HELD_TITLE.into());
    held.set_question(words::HELD_QUESTION.into());
    held.set_meanwhile(words::HELD_MEANWHILE.into());
    held.set_password_words(words::HELD_PASSWORD.into());
    held.set_working_words(words::HELD_WORKING.into());
    held.set_keep_label(words::HELD_KEEP.into());
    held.set_delete_label(words::HELD_DELETE.into());
    held.set_later_label(words::HELD_LATER.into());
    // Either answer needs the server, and the person is waiting for it (C32).
    held.on_keep(|| {
        person_waiting();
        tell(Happened::Held(HeldInput::Keep));
    });
    held.on_delete_again(|password| {
        person_waiting();
        tell(Happened::Held(HeldInput::DeleteAgain { password: Typed::new(&password) }));
    });
    held.on_later(|| tell(Happened::Held(HeldInput::Later)));
}

/// Asked for by the person, where the history itself would be.
pub fn open() {
    tell(Happened::Held(HeldInput::Open));
}

pub(super) fn show(status: Option<HeldStatus>, said: Option<&'static str>) {
    crate::controller::with(|ctl| {
        let held = ctl.ui.global::<ui::Held>();
        held.set_working(status.as_ref().is_some_and(|status| status.working));
        held.set_words(status.as_ref().and_then(|status| status.words.as_deref()).unwrap_or_default().into());
        held.set_ask(status.as_ref().is_some_and(|status| status.ask));
        crate::listening::held_is(ctl, status.is_some());
        if let Some(said) = said { ctl.toast_note(said); }
    });
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use slint::platform::{Key, WindowEvent};

    use super::*;
    use crate::controller::Controller;

    struct Shown { ctl: Rc<Controller>, dir: std::path::PathBuf, pressed: Rc<RefCell<Vec<String>>> }

    impl Shown {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(config::temp_for(std::path::Path::new(name)));
            let ctl = Controller::test_window(config::Paths::in_dir(&dir));
            install(&ctl.ui);
            let pressed = Rc::new(RefCell::new(Vec::new()));
            let held = ctl.ui.global::<ui::Held>();
            let to = pressed.clone();
            held.on_keep(move || to.borrow_mut().push("keep".into()));
            let to = pressed.clone();
            held.on_delete_again(move |password| to.borrow_mut().push(format!("delete {password}")));
            let to = pressed.clone();
            held.on_later(move || to.borrow_mut().push("later".into()));
            ctl.ui.window().set_size(slint::LogicalSize::new(820.0, 560.0));
            ctl.ui.show().unwrap();
            ctl.ui.global::<ui::App>().set_signed_in(true);
            let shown = Self { ctl, dir, pressed };
            shown.settle();
            shown
        }

        fn settle(&self) {
            for _ in 0..4 {
                slint::platform::update_timers_and_animations();
                self.ctl.ui.window().take_snapshot().unwrap();
            }
        }

        fn up(&self) -> bool {
            self.settle();
            self.ctl.ui.get_held_drawn()
        }

        fn key(&self, text: impl Into<slint::SharedString>) {
            let text = text.into();
            self.ctl.ui.window().dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
            self.ctl.ui.window().dispatch_event(WindowEvent::KeyReleased { text });
            self.settle();
        }

        fn picture(&self, name: &str) -> Vec<u8> {
            self.settle();
            let picture = self.ctl.ui.window().take_snapshot().unwrap();
            if let Ok(folder) = std::env::var("NEXUS_TEST_SHOTS") {
                let (wide, high) = (picture.width(), picture.height());
                image::save_buffer(format!("{folder}/{name}-{wide}x{high}.png"), picture.as_bytes(), wide, high, image::ColorType::Rgba8).unwrap();
            }
            picture.as_bytes().to_vec()
        }

        fn pressed(&self) -> Vec<String> {
            self.pressed.take()
        }
    }

    impl Drop for Shown {
        fn drop(&mut self) {
            self.ctl.release_test_window();
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// Whatever else asks or tells something of its own is first, and it comes up over the
    /// plain window when that is done.
    #[test]
    fn it_waits_for_every_other_question_and_for_the_plain_window() {
        let _loop = crate::controller::test_loop::take();
        let shown = Shown::new("nexus-held-order");
        let ui = &shown.ctl.ui;
        let (app, prompt, held) = (ui.global::<ui::App>(), ui.global::<ui::Prompt>(), ui.global::<ui::Held>());
        let (jam, linked, menu, pane) = (ui.global::<ui::Jam>(), ui.global::<ui::Linked>(), ui.global::<ui::Menu>(), ui.global::<ui::Listening>());
        jam.set_offered(true);
        app.set_recap_text("What is recorded.".into());
        let before_it: [(&str, &dyn Fn(bool)); 6] = [
            ("the sign-in", &|on| app.set_show_sign_in(on)),
            ("what the server records", &|on| app.set_nexus_notice(if on { "It records." } else { "" }.into())),
            ("the recap notice", &|on| app.set_recap_open(on)),
            ("the requests notice", &|on| app.set_requests_upgrade(if on { "Changed." } else { "" }.into())),
            ("a prompt", &|on| prompt.set_open(on)),
            ("a sheet of Settings", &|on| pane.set_page(if on { "recording" } else { "" }.into())),
        ];
        let not_over: [(&str, &dyn Fn(bool)); 4] = [
            ("the Jam panel", &|on| jam.set_open(on)),
            ("Connect", &|on| linked.set_open(on)),
            ("a menu", &|on| menu.set_open(on)),
            ("an offer of Connect's", &|on| linked.set_offer(if on { "Play here" } else { "" }.into())),
        ];
        for (name, other) in before_it.iter().chain(&not_over) {
            (other(true), held.set_ask(true));
            assert!(!shown.up(), "in the middle of {name}");
            other(false);
            assert!(shown.up(), "not after {name}");
            held.set_ask(false);
            assert!(!shown.up());
        }
        held.set_ask(true);
        assert!(shown.up());
        // Up, it gives its place to the first kind, and has it back after; to the second never.
        for (name, other) in before_it {
            other(true);
            assert!(!shown.up(), "over {name}");
            other(false);
            assert!(shown.up(), "gone for good after {name}");
        }
        for (name, other) in not_over {
            other(true);
            assert!(shown.up(), "{name}");
            other(false);
        }
        assert!(shown.pressed().is_empty());
    }

    /// Every word and button in sight at the sizes a laptop has, each reached and pressed by
    /// the keyboard, and nothing answered by a key meant for the window behind.
    #[test]
    fn it_is_answered_by_the_keyboard_at_both_sizes() {
        let _loop = crate::controller::test_loop::take();
        let shown = Shown::new("nexus-held-keys");
        let held = shown.ctl.ui.global::<ui::Held>();
        for (width, height) in [(1143.0, 746.0), (820.0, 560.0)] {
            shown.ctl.ui.window().set_size(slint::LogicalSize::new(width, height));
            // Signed in by the form a moment ago: what had the keyboard then is gone.
            let app = shown.ctl.ui.global::<ui::App>();
            app.set_show_sign_in(true);
            shown.settle();
            let field = slint::LogicalPosition::new(width / 2.0, height / 2.0 - 60.0);
            let button = slint::platform::PointerEventButton::Left;
            shown.ctl.ui.window().dispatch_event(WindowEvent::PointerPressed { position: field, button });
            shown.ctl.ui.window().dispatch_event(WindowEvent::PointerReleased { position: field, button });
            shown.key("w");
            shown.picture("held-form");
            app.set_show_sign_in(false);
            let plain = shown.picture("held-none");
            held.set_ask(true);
            assert!(shown.up());
            assert!(shown.picture("held-question") != plain);
            for key in [Key::Return.into(), slint::SharedString::from(" "), "k".into()] { shown.key(key); }
            assert!(shown.pressed().is_empty(), "nothing is chosen before a button is");
            // Later, delete it again, keep it.
            shown.key(Key::Tab);
            shown.key(Key::Return);
            assert_eq!(shown.pressed(), ["later"]);
            shown.key(Key::Tab);
            shown.key(Key::Tab);
            shown.key(Key::Return);
            assert_eq!(shown.pressed(), ["keep"]);
            held.set_working(true);
            shown.picture("held-working");
            held.set_working(false);
            shown.key(Key::Escape);
            assert_eq!(shown.pressed(), ["later"]);

            // "Delete it again" asks for the password, in its field at once.
            (held.set_ask(false), shown.up(), held.set_ask(true), shown.up());
            shown.key(Key::Tab);
            shown.key(Key::Tab);
            shown.key(Key::Return);
            let asked = shown.picture("held-password");
            for letter in ["m", "a", "d", "e", " ", "u", "p"] { shown.key(letter); }
            assert!(shown.picture("held-password-typed") != asked);
            shown.key(Key::Return);
            assert_eq!(shown.pressed(), ["delete made up"]);
            shown.key(Key::Return);
            assert!(shown.pressed().is_empty(), "what was typed is gone");
            held.set_words(words::HELD_WRONG_PASSWORD.into());
            assert!(shown.picture("held-wrong") != asked);
            held.set_words("".into());
            // Back, and then away.
            shown.key(Key::Escape);
            assert!(shown.pressed().is_empty() && shown.up());
            shown.key(Key::Escape);
            assert_eq!(shown.pressed(), ["later"]);
            held.set_ask(false);
            assert!(!shown.up());
            // The window's shortcuts have the keyboard again: Escape closes the panel of Jams.
            let jam = shown.ctl.ui.global::<ui::Jam>();
            (jam.set_offered(true), jam.set_open(true));
            shown.key(Key::Escape);
            assert!(!jam.get_open(), "the keyboard went with the question");
        }
    }

    /// Where the figures would be: that it is held, and the way to the question.
    #[test]
    fn the_stats_page_says_it_is_held_and_leads_to_the_question() {
        let page = crate::pages::stats_page(0, None, words::HELD_STATS, None, &[]);
        assert_eq!((page.notice.as_str(), page.notice_action.as_str(), page.empty.as_str()), (words::HELD_STATS, words::HELD_ANSWER, ""));
        let controller = include_str!("../../controller.rs");
        assert!(controller.contains("Some(Route::Stats(_)) => crate::listening::answer_held(),"));
        let listening = include_str!("../../listening.rs");
        assert!(listening.contains("pub(crate) fn answer_held() {\n    crate::nexus::open_held_question();"));
        assert!(listening.contains("if HELD.get() { return crate::nexus::open_held_question(); }"), "Settings' Delete leads there too");
    }
}
