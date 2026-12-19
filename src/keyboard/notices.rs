//! What comes over the window keeps the keyboard and the mouse to itself (C100): each notice,
//! sheet and question, and the sign-in form opened from Settings, at both sizes of a laptop.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use slint::platform::{Key, WindowEvent};
use slint::private_unstable_api::re_exports::{WindowInner, WindowKind};
use slint::{ComponentHandle, Model};

use super::tests::Shown;
use crate::ui;

const SIZES: [(f32, f32); 2] = [(1143.0, 746.0), (820.0, 560.0)];

/// The window with a song in its player and its sidebar full, and everything that is pressed in
/// it written down: `behind` for what belongs to the window, `answers` for the notices' own.
struct Over { shown: Shown, behind: Rc<RefCell<Vec<&'static str>>>, answers: Rc<RefCell<Vec<String>>> }

impl Over {
    fn new(name: &str, (width, height): (f32, f32)) -> Self {
        let shown = Shown::new(name, width, height);
        let ui = &shown.ctl.ui;
        let (behind, answers) = (Rc::new(RefCell::new(Vec::new())), Rc::new(RefCell::new(Vec::new())));
        let (app, player, view) = (ui.global::<ui::App>(), ui.global::<ui::Player>(), ui.global::<ui::View>());
        let pressed = |what: &'static str| {
            let to = behind.clone();
            move || to.borrow_mut().push(what)
        };
        player.set_has_track(true);
        player.on_toggle(pressed("play"));
        player.on_next(pressed("next"));
        player.on_previous(pressed("previous"));
        player.on_toggle_mute(pressed("mute"));
        player.on_toggle_shuffle(pressed("shuffle"));
        player.on_cycle_repeat(pressed("repeat"));
        player.on_toggle_star(pressed("like"));
        player.on_open_mini(pressed("mini"));
        let to = pressed("volume");
        player.on_set_volume(move |_| to());
        let to = pressed("volume");
        player.on_change_volume(move |_| to());
        let to = pressed("seek");
        player.on_seek_by(move |_| to());
        let to = pressed("seek");
        player.on_seek(move |_| to());
        let to = pressed("sleep");
        player.on_choose_sleep(move |_, _| to());
        let to = pressed("queue");
        app.on_set_queue_open(move |_| to());
        let to = pressed("navigate");
        app.on_navigate(move |_| to());
        app.on_go_back(pressed("back"));
        app.on_go_forward(pressed("forward"));
        app.on_new_playlist(pressed("playlist"));
        app.on_refresh(pressed("refresh"));
        app.on_undo(pressed("undo"));
        app.on_sign_out(pressed("sign out"));
        let to = pressed("search");
        app.on_search(move |_| to());
        view.on_select_all(pressed("select"));

        let said = |what: &'static str, close: fn(&ui::MainWindow)| {
            let (to, window) = (answers.clone(), ui.as_weak());
            move || {
                to.borrow_mut().push(what.to_string());
                close(&window.unwrap());
            }
        };
        app.on_notice_seen(said("nexus ok", |ui| ui.global::<ui::App>().set_nexus_notice("".into())));
        app.on_requests_upgrade_seen(said("requests ok", |ui| ui.global::<ui::App>().set_requests_upgrade("".into())));
        app.on_recap_accept(said("accept", |ui| ui.global::<ui::App>().set_recap_open(false)));
        app.on_recap_later(said("later", |ui| ui.global::<ui::App>().set_recap_open(false)));
        ui.global::<ui::Listening>().on_dismiss(said("done", |ui| ui.global::<ui::Listening>().set_page("".into())));
        // A2: the notice at a server that takes choices, its presses by name.
        let (to, window) = (answers.clone(), ui.as_weak());
        ui.global::<ui::RecapChoice>().on_press(move |press| {
            to.borrow_mut().push(press.to_string());
            window.unwrap().global::<ui::RecapChoice>().set_notice(false);
        });
        ui.global::<ui::RecapChoice>().on_read_recorded(said("read", |ui| ui.global::<ui::RecapChoice>().set_notice(false)));
        let prompt = ui.global::<ui::Prompt>();
        prompt.on_cancelled(said("cancel", |ui| ui.global::<ui::Prompt>().set_open(false)));
        prompt.on_dismissed(said("dismiss", |ui| ui.global::<ui::Prompt>().set_open(false)));
        let confirm = said("confirm", |ui| ui.global::<ui::Prompt>().set_open(false));
        prompt.on_confirmed(move |_| confirm());
        let over = Self { shown, behind, answers };
        over.shown.settle();
        over
    }

    fn app(&self) -> ui::App<'_> { self.shown.ctl.ui.global::<ui::App>() }

    fn key(&self, key: Key) { self.shown.key(key) }

    fn back_tab(&self) {
        let window = self.shown.ctl.ui.window();
        window.dispatch_event(WindowEvent::KeyPressed { text: Key::Shift.into() });
        self.shown.key(Key::Backtab);
        window.dispatch_event(WindowEvent::KeyReleased { text: Key::Shift.into() });
    }

    fn held(&self, with: Key, key: impl Into<slint::SharedString>) {
        let window = self.shown.ctl.ui.window();
        window.dispatch_event(WindowEvent::KeyPressed { text: with.into() });
        self.shown.key(key);
        window.dispatch_event(WindowEvent::KeyReleased { text: with.into() });
    }

    fn answered(&self) -> Vec<String> {
        self.shown.settle();
        self.answers.take()
    }

    fn point_at(&self, (x, y): (f32, f32)) {
        let position = slint::LogicalPosition::new(x, y);
        self.shown.ctl.ui.window().dispatch_event(WindowEvent::PointerMoved { position });
        self.shown.settle();
    }

    /// The pointer stays where it is.
    fn rest(&self, millis: u64) {
        let until = Instant::now() + Duration::from_millis(millis);
        while Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
            self.shown.settle();
        }
    }

    fn tooltip(&self) -> bool {
        let window = WindowInner::from_pub(self.shown.ctl.ui.window());
        window.active_popups().iter().any(|popup| matches!(popup.window_kind, WindowKind::ToolTip))
    }

    #[track_caller]
    fn nothing_behind(&self, what: &str) {
        assert_eq!(self.behind.take(), Vec::<&str>::new(), "{what}: pressed behind it");
    }

    /// The search box has the keyboard, with "a" in it.
    fn in_the_search_box(&self) {
        let app = self.app();
        app.set_search_text("".into());
        app.set_search_focus(app.get_search_focus() + 1);
        self.shown.settle();
        self.shown.key("a");
        assert_eq!(app.get_search_text(), "a");
    }

    /// The search box has it again, as it was.
    #[track_caller]
    fn back_in_the_search_box(&self, what: &str) {
        self.shown.settle();
        self.shown.key("b");
        assert_eq!(self.app().get_search_text(), "ab", "{what}: what had the keyboard before has it again");
        self.behind.take();
    }
}

/// "Next" in the player and "Clear search" in the search box, at each of `SIZES`, and a place
/// with nothing to point at.
const NEXT: [(f32, f32); 2] = [(614.0, 695.0), (453.0, 509.0)];
const CLEAR: [(f32, f32); 2] = [(807.0, 30.0), (646.0, 30.0)];
const NOWHERE: (f32, f32) = (4.0, 300.0);

struct Notice {
    name: &'static str,
    open: fn(&ui::MainWindow),
    /// Its buttons in the order Tab comes to them, by what they answer.
    buttons: &'static [&'static str],
    escape: &'static [&'static str],
}

const NOTICES: [Notice; 6] = [
    Notice {
        name: "what the server records",
        open: |ui| ui.global::<ui::App>().set_nexus_notice("It records what you play.".into()),
        buttons: &["nexus ok"],
        escape: &[],
    },
    Notice {
        name: "requests changed",
        open: |ui| {
            ui.global::<ui::App>().set_requests_upgrade_title("Requests has changed".into());
            ui.global::<ui::App>().set_requests_upgrade("It is asked for elsewhere now.".into());
        },
        buttons: &["requests ok"],
        escape: &[],
    },
    Notice {
        name: "the recap notice",
        open: |ui| {
            let app = ui.global::<ui::App>();
            app.set_recap_title("A look back at your year".into());
            app.set_recap_text("What is recorded for it.".into());
            app.set_recap_open(true);
        },
        buttons: &["later", "accept"],
        escape: &["later"],
    },
    Notice {
        name: "what is recorded, read again",
        open: |ui| {
            ui.global::<ui::Listening>().set_recording_notice("It records what you play.".into());
            ui.global::<ui::Listening>().set_page("recording".into());
        },
        buttons: &["done"],
        escape: &["done"],
    },
    Notice {
        name: "the recap notice, read again",
        open: |ui| {
            ui.global::<ui::Listening>().set_recap_accepted("What is recorded for it.".into());
            ui.global::<ui::Listening>().set_page("recap".into());
        },
        buttons: &["done"],
        escape: &["done"],
    },
    Notice {
        name: "the recap notice at a server that takes choices",
        open: |ui| crate::nexus::put_recap_choice(ui, Some(&super::recap_choice::view(Some(nexus_core::nexus::events::recap::Recording::NotTold))), true),
        buttons: &["read", "switch_off", "ok"],
        escape: &["closed"],
    },
];

/// Return or Space on a button answers the notice; before a Tab they do nothing; no number of
/// Tabs, either way, leads out of it; and what had the keyboard has it again after.
#[test]
fn a_notice_is_answered_by_the_keyboard_and_lets_nothing_out() {
    let _loop = crate::controller::test_loop::take();
    for size in SIZES {
        let over = Over::new("nexus-over-keys", size);
        for Notice { name, open, buttons, escape } in &NOTICES {
            let show = || {
                over.in_the_search_box();
                open(&over.shown.ctl.ui);
                over.shown.settle();
            };
            show();
            over.shown.picture(&format!("over-{}-{}", name.replace([' ', ','], "-"), size.0));
            for key in [" ", "m", "\n", "x"] { over.shown.key(key); }
            for key in [Key::LeftArrow, Key::RightArrow, Key::DownArrow] { over.key(key); }
            for (with, key) in [(Key::Control, "f"), (Key::Control, ","), (Key::Control, "z"), (Key::Control, "r")] { over.held(with, key); }
            over.held(Key::Control, Key::UpArrow);
            over.nothing_behind(name);
            assert!(over.answered().is_empty(), "{name}: answered by a key meant for the window");
            assert_eq!(over.app().get_search_text(), "a", "{name}: typed behind it");

            // Each button, by Return and by Space, and from the other end.
            for (at, button) in buttons.iter().enumerate() {
                for press in [Key::Return.into(), slint::SharedString::from(" ")] {
                    open(&over.shown.ctl.ui);
                    over.shown.settle();
                    for _ in 0..=at { over.key(Key::Tab); }
                    if at == 0 { over.shown.picture(&format!("over-{}-tab-{}", name.replace([' ', ','], "-"), size.0)); }
                    over.shown.key(press);
                    assert_eq!(over.answered(), [*button], "{name}: button {at} by Tab");
                    over.nothing_behind(name);
                }
                open(&over.shown.ctl.ui);
                over.shown.settle();
                for _ in 0..=at { over.back_tab(); }
                over.key(Key::Return);
                assert_eq!(over.answered(), [buttons[buttons.len() - 1 - at]], "{name}: button {at} by Shift+Tab");
                over.nothing_behind(name);
            }

            // Wherever Tab has led, Return answers it or does nothing.
            for tabs in if size == SIZES[1] { vec![2, 3, 5, 8] } else { vec![4] } {
                for backwards in [false, true] {
                    open(&over.shown.ctl.ui);
                    over.shown.settle();
                    for _ in 0..tabs { if backwards { over.back_tab() } else { over.key(Key::Tab) } }
                    over.key(Key::Return);
                    over.nothing_behind(&format!("{name}, {tabs} Tabs"));
                    assert!(over.answered().iter().all(|answer| buttons.contains(&answer.as_str())));
                }
            }

            // Escape.
            open(&over.shown.ctl.ui);
            over.shown.settle();
            over.key(Key::Escape);
            assert_eq!(over.answered(), *escape, "{name}: Escape");
            over.nothing_behind(name);
            if escape.is_empty() {
                over.key(Key::Tab);
                over.key(Key::Return);
                assert_eq!(over.answered(), [buttons[0]], "{name}: still there after Escape");
            }
            over.back_in_the_search_box(name);
        }
    }
}

/// A press anywhere beside its box reaches nothing behind and answers nothing, nor does the
/// wheel over it.
#[test]
fn the_mouse_reaches_nothing_behind_a_notice() {
    let _loop = crate::controller::test_loop::take();
    for size in SIZES {
        let over = Over::new("nexus-over-mouse", size);
        let (width, height) = size;
        for Notice { name, open, .. } in &NOTICES {
            open(&over.shown.ctl.ui);
            over.shown.settle();
            let (window, button) = (over.shown.ctl.ui.window(), slint::platform::PointerEventButton::Left);
            for down in [12.0, 30.0, 80.0, height - 70.0, height - 42.0, height - 15.0] {
                for across in 1..24 {
                    let position = slint::LogicalPosition::new(width * across as f32 / 24.0, down);
                    window.dispatch_event(WindowEvent::PointerPressed { position, button });
                    window.dispatch_event(WindowEvent::PointerReleased { position, button });
                    window.dispatch_event(WindowEvent::PointerScrolled { position, delta_x: 0.0, delta_y: -40.0 });
                }
                over.shown.settle();
            }
            over.nothing_behind(name);
            assert!(over.answered().is_empty(), "{name}: answered by a press beside it");
            over.key(Key::Tab);
            over.key(Key::Return);
            assert_eq!(over.answered().len(), 1, "{name}: not there any more, or without the keyboard");
        }
    }
}

/// The app gives the keyboard to the window when a page has come or a song is asked for. With
/// something over the window that waits: it would be the buttons behind that Tab leads to.
#[test]
fn a_page_that_comes_behind_a_notice_does_not_take_the_keyboard() {
    let _loop = crate::controller::test_loop::take();
    let over = Over::new("nexus-over-page", SIZES[0]);
    for Notice { name, open, buttons, .. } in &NOTICES {
        open(&over.shown.ctl.ui);
        over.shown.settle();
        over.key(Key::Tab);
        over.app().set_main_focus(over.app().get_main_focus() + 1);
        over.shown.settle();
        over.key(Key::Return);
        assert_eq!(over.answered(), [buttons[0]], "{name}");
        over.nothing_behind(name);
        // Or anything else that takes it, the search box here.
        open(&over.shown.ctl.ui);
        over.shown.settle();
        over.app().set_search_focus(over.app().get_search_focus() + 1);
        over.shown.settle();
        over.shown.key("z");
        assert_eq!(over.app().get_search_text(), "", "{name}: typed behind it");
        over.key(Key::Tab);
        over.key(Key::Return);
        assert_eq!(over.answered(), [buttons[0]], "{name}");
        over.nothing_behind(name);
    }
}

/// One after the other, each starts with the keyboard on none of its buttons: a Return held a
/// moment too long does not accept the next one unread.
#[test]
fn the_next_notice_is_not_answered_by_the_key_that_answered_the_last() {
    let _loop = crate::controller::test_loop::take();
    let over = Over::new("nexus-over-next", SIZES[1]);
    for open in NOTICES.iter().take(3).map(|notice| notice.open) { open(&over.shown.ctl.ui); }
    over.shown.settle();
    for answer in ["requests ok", "nexus ok", "later"] {
        over.key(Key::Return);
        assert!(over.answered().is_empty());
        over.key(Key::Tab);
        over.key(Key::Return);
        assert_eq!(over.answered(), [answer]);
    }
    over.nothing_behind("three in a row");
}

/// A prompt that comes while a notice is up is first, and the notice is there after it, each
/// with the keyboard; and the other way round the notice waits for the prompt.
#[test]
fn a_prompt_and_a_notice_take_turns() {
    let _loop = crate::controller::test_loop::take();
    let over = Over::new("nexus-over-turns", SIZES[0]);
    let ctl = over.shown.ctl.clone();
    for Notice { name, open, buttons, .. } in &NOTICES {
        for prompt_first in [false, true] {
            over.in_the_search_box();
            if !prompt_first { open(&ctl.ui); over.shown.settle(); }
            ctl.open_prompt("Name your playlist", "", "Create playlist", Some(""), false);
            over.shown.settle();
            if prompt_first { open(&ctl.ui); over.shown.settle(); }
            for letter in ["m", "a", "p"] { over.shown.key(letter); }
            assert_eq!(ctl.ui.global::<ui::Prompt>().get_text(), "map", "{name}: the prompt's field has the keyboard");
            over.key(Key::Escape);
            assert_eq!(over.answered(), ["dismiss"], "{name}");
            over.key(Key::Tab);
            over.key(Key::Return);
            assert_eq!(over.answered(), [buttons[0]], "{name}, after the prompt");
            over.nothing_behind(name);
        }
    }
}

/// A question's buttons by the keyboard: from its field, or with none.
#[test]
fn a_prompt_is_answered_by_the_keyboard() {
    let _loop = crate::controller::test_loop::take();
    for size in SIZES {
        let over = Over::new("nexus-over-prompt", size);
        let ctl = over.shown.ctl.clone();
        for text in [None, Some("Porch")] {
            for (tabs, backwards, answer) in [(1, false, "cancel"), (2, false, "confirm"), (1, true, "confirm")] {
                // (Back from the field is the box itself first.)
                let tabs = if backwards && text.is_some() { 2 } else { tabs };
                over.in_the_search_box();
                ctl.open_prompt("Rename playlist", "Made up.", "Save", text, false);
                over.shown.settle();
                for _ in 0..tabs { if backwards { over.back_tab() } else { over.key(Key::Tab) } }
                over.shown.picture(&format!("over-prompt-{}-{tabs}-{}", text.is_some(), size.0));
                over.key(Key::Return);
                assert_eq!(over.answered(), [answer], "{text:?} {tabs} {backwards}");
                over.back_in_the_search_box("a prompt");
            }
        }
        // One that deletes something: on the safe one from the start, as it was.
        for (tabs, answer) in [(0, "cancel"), (1, "confirm"), (2, "cancel")] {
            ctl.open_prompt("Delete playlist", "Made up.", "Delete", None, true);
            over.shown.settle();
            for _ in 0..tabs { over.key(Key::Tab); }
            over.key(Key::Return);
            assert_eq!(over.answered(), [answer]);
        }
        over.nothing_behind("a prompt");
    }
}

/// The sign-in form opened from Settings: its own fields and buttons only, by the keyboard and
/// by the mouse. "Back" and Escape lead to the button it was opened with, but Escape does not
/// throw away a password that is typed.
#[test]
fn the_sign_in_form_over_the_window_keeps_the_keyboard() {
    let _loop = crate::controller::test_loop::take();
    for size in SIZES {
        let (width, height) = size;
        let over = Over::new("nexus-over-form", size);
        let (ui, app) = (&over.shown.ctl.ui, over.app());
        let settings = ui.global::<ui::Settings>();
        let signed = over.answers.clone();
        app.on_sign_in(move |_, _, password| signed.borrow_mut().push(format!("sign in {password}")));
        app.set_nexus_sign_in_wanted(true);
        app.set_route("settings".into());
        app.set_page(ui::Page::Settings);
        settings.set_tab(4);
        app.set_main_focus(app.get_main_focus() + 1);
        over.shown.settle();
        // To its button, by the keyboard.
        let mut tabs = 0;
        while !app.get_show_sign_in() {
            tabs += 1;
            assert!(tabs < 20, "the button that opens the form was not found");
            settings.set_tab(4);
            app.set_main_focus(app.get_main_focus() + 1);
            over.shown.settle();
            for _ in 0..tabs { over.key(Key::Tab); }
            over.key(Key::Return);
        }
        over.behind.take();
        over.shown.settle();
        over.shown.picture(&format!("over-form-{width}"));

        // The first Tab is the address.
        over.key(Key::Tab);
        for letter in ["q", "z"] { over.shown.key(letter); }
        over.shown.picture(&format!("over-form-typed-{width}"));
        for backwards in [false, true] {
            for _ in 0..11 { if backwards { over.back_tab() } else { over.key(Key::Tab) } }
        }
        for key in [" ", "m"] { over.shown.key(key); }
        over.nothing_behind("the form, by the keyboard");
        assert!(app.get_show_sign_in());
        // The bar above it, and where the player was.
        for down in [30.0, height - 42.0] {
            for across in 1..12 { over.shown.click((width - 160.0) * across as f32 / 12.0, down); }
        }
        over.nothing_behind("the form, by the mouse");
        assert!(app.get_show_sign_in());

        // A password typed is not thrown away by Escape.
        app.set_main_focus(app.get_main_focus() + 1);
        over.shown.settle();
        for _ in 0..3 { over.key(Key::Tab); }
        for letter in ["m", "a", "d", "e"] { over.shown.key(letter); }
        over.key(Key::Escape);
        assert!(app.get_show_sign_in(), "Escape threw away what was typed");
        over.key(Key::Return);
        assert_eq!(over.answered(), ["sign in made"]);
        // With none there it is "Back", and the keyboard is where it was.
        over.key(Key::Escape);
        assert!(!app.get_show_sign_in(), "Escape is Back");
        over.shown.settle();
        over.key(Key::Return);
        assert!(app.get_show_sign_in(), "the button it was opened with has the keyboard");
        over.nothing_behind("the form");
    }
}

/// While a menu is open Tab moves in it, as the arrows do, and Return chooses from it, whatever
/// behind it has the keyboard.
#[test]
fn a_menu_keeps_tab_and_return_to_itself() {
    let _loop = crate::controller::test_loop::take();
    let over = Over::new("nexus-over-menu", SIZES[0]);
    let menu = over.shown.ctl.ui.global::<ui::Menu>();
    let chosen = over.answers.clone();
    menu.on_move({
        let window = over.shown.ctl.ui.as_weak();
        move |delta| {
            let ui = window.unwrap();
            let menu = ui.global::<ui::Menu>();
            menu.set_cursor((menu.get_cursor() + delta).clamp(0, 2));
        }
    });
    menu.on_accept({
        let window = over.shown.ctl.ui.as_weak();
        move || {
            let ui = window.unwrap();
            let menu = ui.global::<ui::Menu>();
            let at = menu.get_cursor();
            if at >= 0 { chosen.borrow_mut().push(menu.get_entries().row_data(at as usize).unwrap().id.to_string()); }
        }
    });
    let entry = |id: &str| ui::MenuEntry { id: id.into(), label: id.into(), ..Default::default() };
    for behind in [0, 1, 2, 3] {
        over.app().set_main_focus(over.app().get_main_focus() + 1);
        over.shown.settle();
        for _ in 0..behind { over.key(Key::Tab); }
        menu.set_entries(slint::ModelRc::new(slint::VecModel::from(vec![entry("one"), entry("two"), entry("three")])));
        menu.set_cursor(-1);
        menu.set_open(true);
        over.shown.settle();
        over.key(Key::Tab);
        over.key(Key::Return);
        assert_eq!(over.answered(), ["one"], "{behind}");
        over.key(Key::Tab);
        over.key(Key::Return);
        assert_eq!(over.answered(), ["two"], "{behind}");
        over.back_tab();
        over.key(Key::Return);
        assert_eq!(over.answered(), ["one"], "{behind}");
        menu.set_open(false);
        over.shown.settle();
        over.nothing_behind("a menu");
    }
}

/// C53: core is told when the recap notice is on screen and when it is not: closed, or with
/// another notice, a prompt or the password's sheet in its place. A yes held until it can be
/// sent is then never sent for what the person cannot see.
#[test]
fn the_recap_notice_is_on_screen_only_when_nothing_is_before_it() {
    let _loop = crate::controller::test_loop::take();
    let over = Over::new("nexus-over-recap", SIZES[0]);
    let ui = &over.shown.ctl.ui;
    let (app, prompt, pane) = (over.app(), ui.global::<ui::Prompt>(), ui.global::<ui::Listening>());
    let told = Rc::new(RefCell::new(Vec::new()));
    let to = told.clone();
    app.on_recap_shown(move || to.borrow_mut().push("shown"));
    let to = told.clone();
    app.on_recap_hidden(move || to.borrow_mut().push("hidden"));
    app.set_recap_open(true);
    over.shown.settle();
    assert!(!ui.get_recap_drawn() && told.take().is_empty(), "there are no words to show yet");
    (NOTICES[2].open)(ui);
    over.shown.settle();
    assert!(ui.get_recap_drawn());
    assert_eq!(told.take(), ["shown"]);
    let before_it: [(&str, &dyn Fn(bool)); 4] = [
        ("what the server records", &|on| app.set_nexus_notice(if on { "It records." } else { "" }.into())),
        ("requests changed", &|on| app.set_requests_upgrade(if on { "Changed." } else { "" }.into())),
        ("a prompt", &|on| prompt.set_open(on)),
        ("the password", &|on| pane.set_page(if on { "delete" } else { "" }.into())),
    ];
    for (name, other) in before_it {
        other(true);
        over.shown.settle();
        assert!(!ui.get_recap_drawn(), "{name}");
        assert_eq!(told.take(), ["hidden"], "{name}");
        other(false);
        over.shown.settle();
        assert!(ui.get_recap_drawn(), "{name}");
        assert_eq!(told.take(), ["shown"], "{name}");
    }
    app.set_recap_open(false);
    over.shown.settle();
    assert_eq!(told.take(), ["hidden"]);
}

/// The sheet that asks for the password: round its own, and Escape is "Cancel" until something
/// is typed.
#[test]
fn the_password_sheet_keeps_what_is_typed_from_escape() {
    let _loop = crate::controller::test_loop::take();
    let over = Over::new("nexus-over-password", SIZES[1]);
    let pane = over.shown.ctl.ui.global::<ui::Listening>();
    let sent = over.answers.clone();
    pane.on_delete(move |password| sent.borrow_mut().push(format!("delete {password}")));
    over.in_the_search_box();
    pane.set_page("delete".into());
    over.shown.settle();
    over.key(Key::Escape);
    assert_eq!(over.answered(), ["done"]);
    over.back_in_the_search_box("the password's sheet");
    pane.set_page("delete".into());
    over.shown.settle();
    for letter in ["m", "a", "d", "e"] { over.shown.key(letter); }
    over.key(Key::Escape);
    assert!(over.answered().is_empty() && pane.get_page() == "delete");
    over.key(Key::Return);
    assert_eq!(over.answered(), ["delete made"]);
    for _ in 0..9 { over.key(Key::Tab); }
    over.nothing_behind("the password's sheet");
}

/// The window made larger or smaller with a notice up: it is as if it had come up at that size.
#[test]
fn a_notice_follows_the_size_of_the_window() {
    let _loop = crate::controller::test_loop::take();
    let picture = |over: &Over| {
        over.shown.settle();
        over.shown.ctl.ui.window().take_snapshot().unwrap().as_bytes().to_vec()
    };
    for (first, then) in [(SIZES[0], SIZES[1]), (SIZES[1], SIZES[0])] {
        for notice in [&NOTICES[0], &NOTICES[2], &NOTICES[3]] {
            let over = Over::new("nexus-over-size", then);
            (notice.open)(&over.shown.ctl.ui);
            let right = picture(&over);
            drop(over);
            let over = Over::new("nexus-over-size", first);
            (notice.open)(&over.shown.ctl.ui);
            over.shown.settle();
            over.shown.ctl.ui.window().set_size(slint::LogicalSize::new(then.0, then.1));
            let resized = picture(&over);
            over.shown.picture(&format!("over-resized-{}", then.0));
            assert!(resized == right, "{} from {first:?} to {then:?}", notice.name);
        }
    }
}

/// The name a button shows when the pointer rests on it takes no keys: with it up, they go
/// where they went without it.
#[test]
fn the_shortcuts_work_with_the_pointer_resting_on_a_button() {
    let _loop = crate::controller::test_loop::take();
    for (size, next) in SIZES.into_iter().zip(NEXT) {
        let over = Over::new("nexus-over-tip", size);
        over.point_at(next);
        over.shown.click(next.0, next.1);
        assert_eq!(over.behind.take(), ["next"], "that is not where Next is");
        over.rest(700);
        assert!(over.tooltip(), "no name is up, so this shows nothing");
        over.shown.picture(&format!("over-tip-{}", size.0));
        over.shown.key(" ");
        assert_eq!(over.behind.take(), ["play"]);
        over.shown.key("m");
        assert_eq!(over.behind.take(), ["mute"]);
        let searched = over.app().get_search_focus();
        over.held(Key::Control, "f");
        assert_eq!(over.app().get_search_focus(), searched + 1);
        assert!(over.tooltip());
    }
}

/// And a field that has the keyboard keeps it, before, while and after the name is up.
#[test]
fn a_field_keeps_the_keyboard_with_the_pointer_resting_on_a_button() {
    let _loop = crate::controller::test_loop::take();
    for (at, size) in SIZES.into_iter().enumerate() {
        let over = Over::new("nexus-over-tip-field", size);
        for (button, cleared) in [(NEXT[at], false), (CLEAR[at], true)] {
            over.in_the_search_box();
            over.point_at(button);
            if cleared {
                over.shown.click(button.0, button.1);
                assert_eq!(over.app().get_search_text(), "", "that is not where Clear search is");
            }
            over.shown.key("b");
            over.rest(700);
            assert!(over.tooltip(), "no name is up, so this shows nothing");
            for letter in ["m", " ", "c"] { over.shown.key(letter); }
            assert!(over.tooltip());
            over.point_at(NOWHERE);
            assert!(!over.tooltip());
            for letter in ["m", " ", "d"] { over.shown.key(letter); }
            assert_eq!(over.app().get_search_text(), if cleared { "bm cm d" } else { "abm cm d" });
            over.behind.borrow_mut().retain(|what| *what != "search");
            over.nothing_behind("a field");
        }
    }
}

/// A notice that comes in the half second before the name does: that opens above the notice,
/// and the notice has the keyboard all the same, also when something behind has taken it.
#[test]
fn a_notice_is_answered_with_the_pointer_resting_on_a_button() {
    let _loop = crate::controller::test_loop::take();
    for (size, next) in SIZES.into_iter().zip(NEXT) {
        let over = Over::new("nexus-over-tip-notice", size);
        for Notice { name, open, buttons, .. } in &NOTICES {
            for taken_behind in [false, true] {
                over.point_at(NOWHERE);
                over.point_at(next);
                over.rest(200);
                assert!(!over.tooltip(), "too late for this to show anything");
                open(&over.shown.ctl.ui);
                over.rest(600);
                assert!(over.tooltip(), "{name}: no name is up, so this shows nothing");
                if taken_behind {
                    over.app().set_search_focus(over.app().get_search_focus() + 1);
                    over.shown.settle();
                    over.shown.key("z");
                    assert_eq!(over.app().get_search_text(), "", "{name}: typed behind it");
                }
                over.key(Key::Tab);
                over.key(Key::Return);
                assert_eq!(over.answered(), [buttons[0]], "{name}, taken behind {taken_behind}");
                over.nothing_behind(name);
            }
        }
    }
}

/// OK on "Earlier requests on this PC" puts it away for this run also when that cannot be
/// written down (a full disk), and then it is there again at the next start.
#[test]
fn a_notice_goes_when_its_ok_cannot_be_written() {
    let _loop = crate::controller::test_loop::take();
    let over = Over::new("nexus-over-unwritten", SIZES[0]);
    let ctl = over.shown.ctl.clone();
    let window = Rc::downgrade(&ctl);
    over.app().on_requests_upgrade_seen(move || window.upgrade().unwrap().requests_upgrade_seen());
    let folder = ctl.paths.settings.parent().unwrap().to_path_buf();
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(&ctl.paths.asking, br#"{"wants":[{"album":"Glass Orchard","state":"Waiting"}]}"#).unwrap();
    let start = || crate::requests::upgrade::run(&ctl.paths).unwrap();
    let words = start().unwrap();
    // A file where its folder should be: nothing can be written in it.
    let aside = folder.with_extension("aside");
    for writable in [false, true] {
        if !writable {
            std::fs::rename(&folder, &aside).unwrap();
            std::fs::write(&folder, b"").unwrap();
        }
        over.app().set_requests_upgrade(words.as_str().into());
        over.shown.settle();
        over.key(Key::Tab);
        over.key(Key::Return);
        if !writable {
            std::fs::remove_file(&folder).unwrap();
            std::fs::rename(&aside, &folder).unwrap();
        }
        assert_eq!(over.app().get_requests_upgrade(), "", "still over the window, writable {writable}");
        assert_eq!(start().is_some(), !writable, "at the next start, writable {writable}");
    }
}

/// C102 item 7: a notice longer than the window has room for scrolls by the keys (the arrows,
/// Page Up and Down, Home and End), wherever the keyboard is in it, so that it can be read to
/// its end and answered by the keyboard alone. (The list an app update dropped is one: it has a
/// line for each.) On 1e4c3e53 only the wheel and the bar moved it.
#[test]
fn a_long_notice_scrolls_by_the_keys() {
    let _loop = crate::controller::test_loop::take();
    for size in SIZES {
        let over = Over::new("nexus-over-long", size);
        let lines: Vec<String> = (1..=150).map(|n| format!("Line {n} of the import list that was dropped.")).collect();
        over.app().set_requests_upgrade(lines.join("\n").into());
        let picture = || {
            over.shown.settle();
            over.shown.ctl.ui.window().take_snapshot().unwrap().as_bytes().to_vec()
        };
        let top = picture();
        over.shown.picture(&format!("over-long-top-{}", size.0));
        over.key(Key::DownArrow);
        let down = picture();
        assert!(down != top, "{size:?}: Down did not scroll it");
        over.key(Key::PageDown);
        let page = picture();
        assert!(page != down, "{size:?}: Page Down did not scroll it");
        over.key(Key::End);
        let end = picture();
        assert!(end != page, "{size:?}: End did not scroll it");
        for key in [Key::DownArrow, Key::PageDown, Key::End] { over.key(key); }
        assert!(picture() == end, "{size:?}: past the end");
        over.key(Key::UpArrow);
        assert!(picture() != end, "{size:?}: Up did not scroll it");
        over.key(Key::Home);
        assert!(picture() == top, "{size:?}: Home is not the top");
        // From its button too: the keys still scroll it, and Return answers it. (Compared with
        // the view just before End, the button's ring already drawn, so that the ring alone
        // cannot pass it: fix round 1, the reader's "later".)
        over.key(Key::Tab);
        let focused = picture();
        over.key(Key::End);
        assert!(picture() != focused, "{size:?}: End from the button");
        over.shown.picture(&format!("over-long-end-{}", size.0));
        over.key(Key::Return);
        assert_eq!(over.answered(), ["requests ok"], "{size:?}");
        over.nothing_behind(&format!("{size:?}"));
    }
}
