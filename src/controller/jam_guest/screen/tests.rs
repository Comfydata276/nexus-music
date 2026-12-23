//! The Jam's screens as a person has them: what is in sight at the sizes a laptop has, and what a
//! click on it tells the Jam's server.

use super::super::tests::{LINK, SOUNDS, Server, entry, forget_toast, id, own, signed_in, song, toast, with_window};
use super::*;
use nexus_core::nexus::jam::{Upto, app};
use nexus_core::nexus::jam::guest::{Closing, Matches, Now, Over, State, ToGuest};
use nexus_core::nexus::jam::joined::Heard;
use nexus_core::nexus::jam::joined::aims::Asked;
use nexus_core::nexus::jam::text::Shown as Text;
use slint::platform::{Key, PointerEventButton, WindowEvent};
use slint::private_unstable_api::re_exports::{AccessibleStringProperty, ComplexText, ItemRc, LogicalRect, SimpleText, WindowInner};
use slint::{LogicalPosition, LogicalSize};

use crate::jam_guest::stage;

const SIZES: [(f32, f32); 2] = [(820.0, 560.0), (1143.0, 746.0)];

/// A piece of text in the window, and what of it is inside everything that holds it.
struct Said {
    text: String,
    at: LogicalRect,
    seen: LogicalRect,
}

/// For a person to look at, where they are asked for.
fn shot(picture: &slint::SharedPixelBuffer<slint::Rgba8Pixel>, name: &str) {
    if let Ok(folder) = std::env::var("NEXUS_TEST_SHOTS") {
        let size = (picture.width(), picture.height());
        image::save_buffer(format!("{folder}/guest-{name}-{}x{}.png", size.0, size.1), picture.as_bytes(), size.0, size.1, image::ColorType::Rgba8).unwrap();
    }
}

struct Screens<'a> {
    ctl: &'a Rc<Controller>,
}

impl<'a> Screens<'a> {
    fn new(ctl: &'a Rc<Controller>) -> Self {
        ctl.wire_guest();
        ctl.wire_actions();
        ctl.ui.show().unwrap();
        ctl.ui.global::<ui::App>().set_signed_in(true);
        let screens = Self { ctl };
        screens.sized(SIZES[0]);
        screens
    }

    fn sized(&self, (width, height): (f32, f32)) {
        self.ctl.ui.window().set_size(LogicalSize::new(width, height));
        self.settle();
    }

    fn settle(&self) {
        for _ in 0..3 {
            slint::platform::update_timers_and_animations();
            self.ctl.ui.window().take_snapshot().unwrap();
        }
    }

    fn picture(&self, name: &str) -> Vec<u8> {
        self.settle();
        let picture = self.ctl.ui.window().take_snapshot().unwrap();
        shot(&picture, name);
        picture.as_bytes().to_vec()
    }

    /// Everything that is written in the window and in sight.
    fn says(&self) -> Vec<Said> {
        fn look(item: &ItemRc, within: LogicalRect, out: &mut Vec<Said>) {
            if !item.is_visible() {
                return;
            }
            let own = item.geometry();
            let at = LogicalRect::new(item.map_to_window(own.origin), own.size);
            let text = item.downcast::<ComplexText>().map(|text| text.as_pin_ref().text().to_string())
                .or_else(|| item.downcast::<SimpleText>().map(|text| text.as_pin_ref().text().to_string()));
            let seen = at.intersection(&within).unwrap_or_default();
            if let Some(text) = text.filter(|text| !text.is_empty() && seen.size.height > 0.0) {
                out.push(Said { text, at, seen });
            }
            let mut child = item.first_child();
            while let Some(at) = child {
                look(&at, within, out);
                child = at.next_sibling();
            }
        }
        self.settle();
        let mut out = Vec::new();
        let root = WindowInner::from_pub(self.ctl.ui.window()).window_item_rc().unwrap();
        look(&root, root.geometry(), &mut out);
        out
    }

    fn sees(&self, part: &str) -> bool {
        self.says().iter().any(|said| said.text.contains(part) && said.seen.size.height > said.at.size.height - 0.5)
    }

    fn press(&self, at: LogicalPosition, button: PointerEventButton) {
        let window = self.ctl.ui.window();
        window.dispatch_event(WindowEvent::PointerMoved { position: at });
        self.settle();
        window.dispatch_event(WindowEvent::PointerPressed { position: at, button });
        window.dispatch_event(WindowEvent::PointerReleased { position: at, button });
        self.settle();
    }

    /// On the nth thing in sight that says exactly this.
    fn click(&self, text: &str, nth: usize) {
        let all = self.says();
        let said = all.iter().filter(|said| said.text == text).nth(nth).unwrap_or_else(|| panic!("no {text:?} in sight"));
        let middle = said.seen.center();
        self.press(LogicalPosition::new(middle.x, middle.y), PointerEventButton::Left);
    }

    fn at(&self, text: &str) -> LogicalPosition {
        let all = self.says();
        let middle = all.iter().rfind(|said| said.text == text).unwrap_or_else(|| panic!("no {text:?} in sight")).seen.center();
        LogicalPosition::new(middle.x, middle.y)
    }

    /// Where the button is that a screen reader calls this; None: it is not there.
    fn button(&self, label: &str) -> Option<LogicalPosition> {
        fn look(item: &ItemRc, label: &str) -> Option<LogicalPosition> {
            if !item.is_visible() {
                return None;
            }
            if item.accessible_string_property(AccessibleStringProperty::Label).is_some_and(|name| name == label) && item.geometry().size.width > 0.0 {
                let own = item.geometry();
                let at = LogicalRect::new(item.map_to_window(own.origin), own.size).center();
                return Some(LogicalPosition::new(at.x, at.y));
            }
            let mut child = item.first_child();
            while let Some(at) = child {
                if let Some(found) = look(&at, label) {
                    return Some(found);
                }
                child = at.next_sibling();
            }
            None
        }
        self.settle();
        look(&WindowInner::from_pub(self.ctl.ui.window()).window_item_rc().unwrap(), label)
    }

    fn press_twice(&self, text: &str) {
        let at = self.at(text);
        self.press(at, PointerEventButton::Left);
        self.press(at, PointerEventButton::Left);
    }

    fn click_button(&self, label: &str) {
        self.press(self.button(label).unwrap_or_else(|| panic!("no button {label:?}")), PointerEventButton::Left);
    }

    fn key(&self, text: impl Into<SharedString>) {
        let (window, text) = (self.ctl.ui.window(), text.into());
        window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        window.dispatch_event(WindowEvent::KeyReleased { text });
        self.settle();
    }

    fn guest(&self) -> ui::Guest<'_> {
        self.ctl.ui.global()
    }

    fn panel(&self) -> ui::Jam<'_> {
        self.ctl.ui.global()
    }
}

fn over(why: Closing) -> ToGuest {
    ToGuest::Over(Over { why })
}

/// Every word of the page that never changes is there, and is core's.
#[test]
fn no_word_is_left_out() {
    let names = include_str!("../../../../ui/guest-types.slint").split_once("export global Say {").unwrap().1.matches("in property <string> ").count();
    let set = include_str!("../screen.rs").split_once("say!(say:").unwrap().1.split_once(");").unwrap().0.matches("set_").count();
    assert_eq!(names, set);
}

#[test]
fn a_row_that_stays_is_painted_anew_in_its_place() {
    let model = VecModel::from(vec![(1, "a"), (2, "b"), (3, "c")]);
    let read = || model.iter().collect::<Vec<_>>();
    let same = |a: &(i32, &str), b: &(i32, &str)| a.0 == b.0;
    assert!(!keep_rows(&model, vec![(1, "a"), (2, "B"), (3, "c"), (4, "d")], same), "none went");
    assert_eq!(read(), [(1, "a"), (2, "B"), (3, "c"), (4, "d")]);
    assert!(keep_rows(&model, vec![(3, "c"), (2, "b")], same));
    assert_eq!(read(), [(3, "c"), (2, "b")]);
    assert!(keep_rows(&model, vec![], same) && read().is_empty());
}

/// With a build that has none of it the window is the same to a dot, whatever else is known; with
/// one that has, the way in is there from any server.
#[test]
fn nothing_of_it_is_drawn_where_the_build_has_none() {
    with_window(|ctl| {
        let shut = stage::shut();
        let screens = Screens::new(ctl);
        for size in SIZES {
            screens.sized(size);
            let before = screens.picture("none");
            let guest = screens.guest();
            (guest.set_stage(2), guest.set_door_open(true), guest.set_strip("In a Jam".into()), screens.panel().set_open(true));
            assert!(screens.picture("none-again") == before);
            (guest.set_stage(0), guest.set_door_open(false), screens.panel().set_open(false));
        }
        drop(shut);
    });
}

/// From the side bar to the way out, with the pointer.
#[test]
fn a_person_joins_looks_round_and_leaves() {
    with_window(|ctl| {
        let screens = Screens::new(ctl);
        let mut server = Server::new(ctl);
        screens.sized(SIZES[1]);
        screens.click("Jam", 0);
        for said in [words::JOIN_A_JAM, words::JAM_LINK, words::PASTE, words::YOUR_NAME, words::NAME_RULE, words::WHERE_IT_PLAYS, words::MAY_BE_KEPT, words::JOIN] {
            assert!(screens.sees(said), "{said}");
        }
        // What is wrong is said under its box, and what was typed stays.
        screens.guest().set_link("https://jams.example.org/other".into());
        screens.guest().set_name("Sam".into());
        screens.click(words::JOIN, 0);
        assert!(screens.sees(words::NOT_A_LINK) && stage::sockets(|all| all.is_empty()));
        assert_eq!(screens.guest().get_link(), "https://jams.example.org/other");
        ctl.settings.borrow_mut().offline = true;
        screens.guest().set_link(LINK.into());
        screens.click(words::JOIN, 0);
        assert!(screens.sees(words::OFFLINE) && !screens.sees(words::NOT_A_LINK));
        ctl.settings.borrow_mut().offline = false;
        screens.click(words::JOIN, 0);
        assert!(screens.sees(words::JOINING) && !screens.sees(words::OFFLINE));
        screens.click(words::CANCEL, 0);
        assert!(screens.sees(words::JOIN) && stage::sockets(|all| all[0].closed));

        screens.click(words::JOIN, 0);
        server.lets_in(true);
        SOUNDS.set(Some(false));
        for said in [words::IN_A_JAM, words::LEAVE, "Bright", "Cloud", "Dawn", "Tune", words::YOU_CHOOSE, "In a Jam · 3 people here", words::CLEAR_QUEUE, words::TAKE_BACK] {
            assert!(screens.sees(said), "{said}");
        }
        assert_eq!(ctl.ui.get_named(), "Tune - Band");
        screens.click("People 3", 0);
        for said in ["You're in as Sam.", words::HERE_NOW, words::HOST, words::HOST_DOES, words::YOU, "Ann"] {
            assert!(screens.sees(said), "{said}");
        }
        screens.click(words::LEAVE, 0);
        assert!(server.is_let_go());
        assert!(screens.sees(words::JOIN) && !screens.sees("Tune") && !screens.sees("In a Jam · "));
        assert_eq!(screens.guest().get_queue().row_count() + screens.guest().get_people().row_count(), 0, "nobody's name is kept");
        assert_eq!(own(ctl), ("B C".into(), false));
        assert!(ctl.ui.get_named().contains("Title B"));
    });
}

/// How it ended is said where the person is looking, until it is pressed away.
#[test]
fn how_it_ended_is_said_until_it_is_pressed_away() {
    with_window(|ctl| {
        let screens = Screens::new(ctl);
        let mut server = Server::new(ctl);
        for (why, words, again) in [
            (Closing::Ended, "The Jam has ended.", false), (Closing::Removed, "The host removed you from the Jam.", false), (Closing::LinkReplaced, words::DEAD_LINK, false),
        ] {
            for open in [true, false] {
                forget_toast(ctl);
                assert_eq!(ctl.guest_joins(LINK, "Sam"), None);
                server.lets_in(true);
                screens.panel().set_open(open);
                screens.settle();
                server.tells(over(why));
                assert!(screens.sees(words), "{words}");
                assert_eq!(toast(ctl) == words, !open, "{words}");
                if !open {
                    // On the strip, which opens the panel.
                    screens.click(words, 0);
                    assert!(screens.panel().get_open());
                }
                assert_eq!(screens.sees(words::JOIN_AGAIN), again, "{words}");
                screens.click(words::JOIN_A_JAM, 0);
                assert!(screens.sees(words::JOIN) && ctl.guest.shown.borrow().stage == Stage::Door);
            }
        }
    });
}

/// Connect lies over the panel and leaves it open behind: what is behind is not seen.
#[test]
fn the_end_is_said_beside_connect_too() {
    with_window(|ctl| {
        let screens = Screens::new(ctl);
        let server = Server::joined(ctl, true);
        SOUNDS.set(Some(false));
        let linked = ctl.ui.global::<ui::Linked>();
        linked.set_on(true);
        screens.panel().set_open(true);
        linked.set_open(true);
        forget_toast(ctl);
        server.tells(over(Closing::Ended));
        assert_eq!(toast(ctl), "The Jam has ended.");
        // On the strip as well, which leads to the panel.
        screens.click("The Jam has ended.", 0);
        assert!(!linked.get_open() && screens.panel().get_open() && screens.sees(words::JOIN_A_JAM));
    });
}

/// The queue's button beside the join page, on a server with no Jams of its own.
#[test]
fn the_queue_comes_in_the_join_pages_place() {
    with_window(|ctl| {
        let screens = Screens::new(ctl);
        let _server = Server::new(ctl);
        let app = ctl.ui.global::<ui::App>();
        for size in SIZES {
            screens.sized(size);
            app.set_queue_open(true);
            app.set_queue_over(false);
            // (What the side bar's Jam does; at the smaller size it is below the fold.)
            screens.panel().set_open(true);
            screens.settle();
            assert!(!screens.panel().get_offered() && screens.sees(words::WHERE_IT_PLAYS), "{size:?}");
            screens.click_button("Queue");
            assert!(!screens.panel().get_open() && !screens.sees(words::WHERE_IT_PLAYS), "{size:?}");
            assert!(if size.0 < 1100.0 { app.get_queue_over() } else { app.get_queue_open() }, "{size:?}");
        }
    });
}

/// Closed while it is being joined, by its X or by Escape: called off, as by Cancel. Out of sight
/// for any other reason, what came of it is said over the page.
#[test]
fn joining_is_called_off_with_the_page_and_never_refused_unsaid() {
    with_window(|ctl| {
        let screens = Screens::new(ctl);
        let _server = Server::new(ctl);
        for by_key in [false, true] {
            screens.panel().set_open(true);
            assert_eq!(ctl.guest_joins(LINK, "Sam"), None);
            screens.settle();
            if by_key {
                let app = ctl.ui.global::<ui::App>();
                app.set_main_focus(app.get_main_focus() + 1);
                screens.settle();
                screens.key(Key::Escape);
            } else {
                screens.click_button("Close");
            }
            assert!(!screens.panel().get_open(), "by key {by_key}");
            assert_eq!(ctl.guest.shown.borrow().stage, Stage::Door, "by key {by_key}");
            assert!(stage::sockets(|all| all.last().unwrap().closed), "by key {by_key}");
        }
        for (open, connect) in [(false, false), (true, true), (true, false)] {
            forget_toast(ctl);
            ctl.ui.global::<ui::Linked>().set_on(true);
            ctl.ui.global::<ui::Linked>().set_open(connect);
            screens.panel().set_open(open);
            assert_eq!(ctl.guest_joins(LINK, "Sam"), None);
            stage::hears(Heard::Opened);
            stage::hears(Heard::Message(br#"{"no":{"why":"full"}}"#));
            ctl.guest_show();
            let shown = ctl.guest.shown.borrow().clone();
            assert_eq!(shown.stage, Stage::Door);
            let words = shown.door.wrong.clone().expect("why not");
            assert_eq!(toast(ctl) == words, !open || connect, "open {open}, Connect {connect}");
        }
    });
}

#[test]
fn joining_again_offline_says_why_not() {
    with_window(|ctl| {
        let screens = Screens::new(ctl);
        let mut server = Server::new(ctl);
        screens.panel().set_open(true);
        assert_eq!(ctl.guest_joins(LINK, "Sam"), None);
        server.lets_in(true);
        SOUNDS.set(Some(false));
        // Its place gone to another line: it may be joined again.
        server.tells(over(Closing::Replaced));
        assert!(screens.sees(words::JOIN_AGAIN));
        ctl.settings.borrow_mut().offline = true;
        screens.click(words::JOIN_AGAIN, 0);
        assert!(screens.sees(words::OFFLINE) && screens.sees(words::JOIN_AGAIN));
        ctl.settings.borrow_mut().offline = false;
    });
}

/// The bar's buttons, by the names a screen reader has for them, are the Jam's; with steering
/// off they are there, and say why.
#[test]
fn the_bar_is_the_jams() {
    with_window(|ctl| {
        let screens = Screens::new(ctl);
        let mut server = Server::joined(ctl, true);
        SOUNDS.set(Some(false));
        let guest = screens.guest();
        let before = own(ctl);
        type Press<'a> = &'a dyn Fn();
        let presses: [(Press<'_>, &str); 6] = [
            (&|| guest.invoke_toggle(), "pause"), (&|| guest.invoke_next(), "skip"), (&|| guest.invoke_previous(), "back"), (&|| guest.invoke_shuffle(), "shuffle true"),
            (&|| guest.invoke_cycle_repeat(), "repeat \"all\""), (&|| guest.invoke_seek(61.5), "seek 61500"),
        ];
        for (press, told) in &presses {
            press();
            assert_eq!(server.presses(), [*told]);
        }
        server.shows(|_| {}, false);
        screens.panel().set_open(true);
        assert!(screens.sees(words::NOT_ALLOWED), "beside the controls that are grey");
        for (press, name) in &presses {
            forget_toast(ctl);
            press();
            assert_eq!((server.presses(), toast(ctl).as_str()), (vec![], words::NOT_ALLOWED), "{name}");
        }
        // The bar itself, where a finger would seek.
        forget_toast(ctl);
        let (from, to) = (screens.at(&crate::controller::clock(guest.get_position() as u32)), screens.at("3:20"));
        screens.press(LogicalPosition::new((from.x + to.x) / 2.0, from.y), PointerEventButton::Left);
        assert_eq!((server.presses(), toast(ctl).as_str()), (vec![], words::NOT_ALLOWED));
        assert_eq!((guest.get_can_play(), guest.get_can_seek(), guest.get_can_rows(), guest.get_can_clear(), guest.get_can_next()), (1, 1, 0, 0, 0));
        assert_eq!(own(ctl), before);
        // The clock goes on by itself between two views.
        let at = guest.get_position();
        server.hears(2_000);
        assert!((1.0..4.0).contains(&(guest.get_position() - at)), "{at} {}", guest.get_position());
    });
}

/// What is held on the seek bar stays held through a new state of the same song, and is let go,
/// with why, when the song changes: nothing is sought in the next one.
#[test]
fn a_seek_that_is_held_is_for_the_song_it_was_begun_on() {
    for changes in [false, true] {
        with_window(|ctl| {
            let screens = Screens::new(ctl);
            let mut server = Server::joined(ctl, true);
            SOUNDS.set(Some(false));
            screens.panel().set_open(false);
            // Between the two times of the bar.
            let (from, to) = (screens.at(&crate::controller::clock(screens.guest().get_position() as u32)), screens.at("3:20"));
            let at = |part: f32| LogicalPosition::new(from.x + (to.x - from.x) * part, from.y);
            let window = ctl.ui.window();
            window.dispatch_event(WindowEvent::PointerMoved { position: at(0.3) });
            window.dispatch_event(WindowEvent::PointerPressed { position: at(0.3), button: PointerEventButton::Left });
            window.dispatch_event(WindowEvent::PointerMoved { position: at(0.6) });
            screens.settle();
            assert!(screens.guest().get_seeking());
            forget_toast(ctl);
            server.shows(|view| if changes {
                view.now = view.now.take().map(|now| Now { song: super::super::tests::id("Next"), title: Text::new("Next"), position_ms: 0, ..now });
            }, true);
            screens.settle();
            assert_eq!(toast(ctl), if changes { words::SONG_ENDED } else { "" });
            window.dispatch_event(WindowEvent::PointerReleased { position: at(0.6), button: PointerEventButton::Left });
            screens.settle();
            let told = server.presses();
            assert_eq!(told.len(), usize::from(!changes), "{told:?}");
            assert!(changes || told[0].starts_with("seek 1"), "{told:?}");
            assert!(!screens.guest().get_seeking());
        });
    }
}

/// The bar goes from under the pointer with its song, or with the Jam: nothing is held any more.
#[test]
fn a_held_seek_goes_with_its_bar() {
    with_window(|ctl| {
        let screens = Screens::new(ctl);
        let mut server = Server::joined(ctl, true);
        SOUNDS.set(Some(false));
        let hold = || {
            let (from, to) = (screens.at(&crate::controller::clock(screens.guest().get_position() as u32)), screens.at("3:20"));
            let position = LogicalPosition::new((from.x + to.x) / 2.0, from.y);
            ctl.ui.window().dispatch_event(WindowEvent::PointerMoved { position });
            ctl.ui.window().dispatch_event(WindowEvent::PointerPressed { position, button: PointerEventButton::Left });
            screens.settle();
            assert!(screens.guest().get_seeking());
        };
        let let_go = || {
            ctl.ui.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(1.0, 1.0), button: PointerEventButton::Left });
            screens.settle();
        };
        hold();
        server.shows(|view| (view.state, view.now) = (State::Waiting, None), true);
        screens.settle();
        assert!(!screens.guest().get_seeking());
        let_go();
        forget_toast(ctl);
        server.shows(|_| {}, true);
        screens.settle();
        assert_eq!((server.presses(), toast(ctl).as_str()), (vec![], ""));
        hold();
        server.tells(over(Closing::Ended));
        screens.settle();
        assert!(!screens.guest().get_seeking());
        let_go();
    });
}

/// The own song, and a followed device's, are painted by functions that run all the time.
#[test]
fn nothing_of_the_own_player_is_drawn_over_the_jam() {
    for followed in [false, true] {
        with_window(|ctl| {
            let screens = Screens::new(ctl);
            ctl.set_link_steering(followed);
            let mut server = Server::joined(ctl, true);
            SOUNDS.set(Some(false));
            for size in SIZES {
                screens.sized(size);
                screens.panel().set_open(false);
                for page in [ui::Page::Home, ui::Page::NowPlaying, ui::Page::Lyrics] {
                    ctl.ui.global::<ui::App>().set_page(page);
                    for _ in 0..3 {
                        ctl.tick();
                        ctl.sync_transport();
                        ctl.sync_queue();
                        ctl.sync_playing();
                        ctl.sync_tray();
                        ctl.sync_mini();
                        server.hears(250);
                    }
                    assert!(screens.sees("Tune"), "{page:?}");
                    for own in ["Title A", "Title B", "Title C", "Made up"] {
                        assert!(!screens.sees(own), "{own} on {page:?}, followed {followed}");
                    }
                    assert_eq!(ctl.ui.get_named(), "Tune - Band");
                    let tray = ctl.tray_state.borrow().clone().unwrap();
                    assert_eq!((tray.title.as_str(), tray.artist.as_str(), tray.playing, tray.can_press, tray.can_like), ("Tune", "Band", true, true, false));
                }
            }
            ctl.ui.global::<ui::App>().set_page(ui::Page::Home);
            ctl.guest_press(Press::Leave);
            assert!(!ctl.ui.get_named().contains("Tune"));
            assert!(!ctl.tray_state.borrow().as_ref().is_some_and(|tray| tray.title == "Tune"));
            ctl.set_link_steering(false);
        });
    }
}

/// The tray's menu and the taskbar's buttons take no press where the host alone chooses, nor
/// while the line is lost; and what they show then is still the Jam's. Nobody asks for it here:
/// it comes with what is shown.
#[test]
fn the_tray_and_the_taskbar_are_grey_where_the_host_alone_chooses() {
    with_window(|ctl| {
        let _screens = Screens::new(ctl);
        let look = || ctl.tray_state.borrow().as_ref().map(|tray| (tray.title.to_string(), tray.playing, tray.can_press, tray.can_like)).unwrap();
        let mut server = Server::joined(ctl, true);
        SOUNDS.set(Some(false));
        assert_eq!(look(), ("Tune".into(), true, true, false));
        server.shows(|_| {}, false);
        assert_eq!(look(), ("Tune".into(), true, false, false));
        server.shows(|_| {}, true);
        assert_eq!(look(), ("Tune".into(), true, true, false));
        stage::hears(Heard::Closed);
        ctl.guest_show();
        assert!(!look().2, "the line is lost");
        ctl.guest_press(Press::Leave);
        ctl.sync_tray();
        let own = look();
        assert_eq!((own.0.as_str(), own.2), ("Title B", true));
    });
}

#[test]
fn the_mini_player_is_the_jams_while_in_one() {
    with_window(|ctl| {
        let _screens = Screens::new(ctl);
        ctl.open_mini();
        ctl.sync_mini();
        let look = || ctl.mini.borrow().as_ref().map(|mini| (mini.get_song().to_string(), mini.get_artist().to_string(), mini.get_playing(), mini.get_can_press(), mini.get_can_like())).unwrap();
        assert_eq!(look().0, "Title B");
        let mut server = Server::joined(ctl, true);
        SOUNDS.set(Some(false));
        ctl.tick();
        assert_eq!(look(), ("Tune".into(), "Band".into(), true, true, false));
        assert_eq!(ctl.mini.borrow().as_ref().unwrap().get_device_line(), "In a Jam · 3 people here");
        ctl.mini.borrow().as_ref().unwrap().invoke_set_playing(false);
        assert_eq!(server.presses(), ["pause"]);
        ctl.mini.borrow().as_ref().unwrap().invoke_next();
        assert_eq!(server.presses(), ["skip"]);
        server.shows(|_| {}, false);
        assert_eq!(look(), ("Tune".into(), "Band".into(), true, false, false));
        stage::hears(Heard::Closed);
        ctl.guest_show();
        assert_eq!((look().2, look().3), (false, false), "nothing runs on while the line is lost");
        ctl.guest_press(Press::Leave);
        ctl.sync_mini();
        assert_eq!((look().0.as_str(), look().2, look().3), ("Title B", false, true));
        assert_eq!(ctl.mini.borrow().as_ref().unwrap().get_device_line(), "");
        let mini = ctl.mini.borrow_mut().take();
        mini.unwrap().hide().unwrap();
    });
}

#[test]
fn a_row_is_played_moved_removed_and_taken_back() {
    with_window(|ctl| {
        let screens = Screens::new(ctl);
        let mut server = Server::joined(ctl, true);
        SOUNDS.set(Some(false));
        screens.sized(SIZES[1]);
        screens.panel().set_open(true);
        let menu = ctl.ui.global::<ui::Menu>();
        let entries = || menu.get_entries().iter().map(|entry| entry.label.to_string()).collect::<Vec<_>>();
        let right = |text: &str| screens.press(screens.at(text), PointerEventButton::Right);

        right("Bright");
        assert_eq!((menu.get_open(), entries()), (true, vec![words::PLAY_NOW.into(), words::REMOVE.into()]));
        menu.invoke_activated(menu.get_entries().row_data(0).unwrap().id);
        assert_eq!((server.presses(), menu.get_open()), (vec!["jump".into()], false));
        right("Bright");
        menu.invoke_activated(menu.get_entries().row_data(1).unwrap().id);
        assert_eq!(server.presses(), ["remove"]);
        right("Dawn");
        assert_eq!(entries(), [words::PLAY_NOW, words::TAKE_BACK]);
        // It goes with its row, and not when the line does: a press then says why.
        server.shows(|view| view.queue = Upto::new(vec![entry("Bright", None), entry("Cloud", Some(2))]).unwrap(), true);
        assert!(!menu.get_open());
        server.shows(|_| {}, true);
        right("Bright");
        assert!(menu.get_open());
        stage::hears(Heard::Closed);
        ctl.guest_show();
        assert!(menu.get_open());
        forget_toast(ctl);
        menu.invoke_activated(menu.get_entries().row_data(0).unwrap().id);
        assert!(!menu.get_open() && !toast(ctl).is_empty());
        for press in [&(|| screens.guest().invoke_jump(id("Bright").to_hex().into())) as &dyn Fn(), &|| screens.press_twice("Bright")] {
            forget_toast(ctl);
            press();
            assert!(!toast(ctl).is_empty(), "a row that is grey says why");
        }
        ctl.guest_press(Press::Leave);
        assert_eq!(ctl.guest_joins(LINK, "Sam"), None);
        server.lets_in(true);
        // Off: one's own can be taken back, and of the others there is nothing to press.
        server.shows(|_| {}, false);
        right("Bright");
        assert!(!menu.get_open());
        right("Dawn");
        assert_eq!((menu.get_open(), entries()), (true, vec![words::TAKE_BACK.into()]));
        ctl.close_menu();
        server.shows(|_| {}, true);
        screens.click(words::TAKE_BACK, 0);
        assert_eq!(server.presses(), ["withdraw"]);
        server.shows(|view| view.queue = Upto::new(vec![entry("Bright", None), entry("Cloud", Some(2))]).unwrap(), true);
        assert_eq!(screens.guest().get_queue().row_count(), 2);

        // Dragged: the first behind the second, unless the rows are others by then.
        let (from, to) = (screens.at("Bright"), screens.at("Cloud"));
        let drag = |let_go: &mut dyn FnMut()| {
            let window = ctl.ui.window();
            window.dispatch_event(WindowEvent::PointerMoved { position: from });
            window.dispatch_event(WindowEvent::PointerPressed { position: from, button: PointerEventButton::Left });
            for step in 1..=5 {
                window.dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(from.x, from.y + (to.y - from.y) * step as f32 / 5.0) });
            }
            let_go();
            window.dispatch_event(WindowEvent::PointerReleased { position: to, button: PointerEventButton::Left });
            screens.settle();
        };
        drag(&mut || {});
        assert_eq!(server.presses(), ["move"]);
        // One of the guests' further on comes first by its menu.
        server.shows(|view| (view.more, view.later) = (4, Upto::new(vec![entry("Far", Some(2))]).unwrap()), true);
        right("Far");
        assert_eq!(entries(), [words::PLAY_NOW, words::PLAY_NEXT, words::REMOVE]);
        menu.invoke_activated(menu.get_entries().row_data(1).unwrap().id);
        assert_eq!(server.presses(), ["move"]);
        server.shows(|_| {}, true);
        forget_toast(ctl);
        drag(&mut || server.shows(|view| view.queue = Upto::new(vec![entry("Bright", None), entry("New", None), entry("Cloud", Some(2))]).unwrap(), true));
        assert_eq!((server.presses(), toast(ctl).as_str()), (vec![], words::CHANGED));

        // Clear asks, and goes away with the Jam.
        screens.click(words::CLEAR_QUEUE, 0);
        let prompt = ctl.ui.global::<ui::Prompt>();
        assert!(prompt.get_open() && prompt.get_title() == words::CLEAR_QUESTION);
        ctl.dismiss_prompt();
        assert_eq!(server.presses(), Vec::<String>::new());
        ctl.ui.global::<ui::Guest>().invoke_clear();
        ctl.prompt_confirmed("");
        assert_eq!(server.presses(), ["clear"]);
        ctl.ui.global::<ui::Guest>().invoke_clear();
        server.tells(over(Closing::Ended));
        assert!(!prompt.get_open());
    });
}

/// The answer to the search of that number.
fn matches(n: u64, titles: &[&str]) -> ToGuest {
    let song = |title: &&str| {
        let mut handle = [0; 16];
        handle.iter_mut().zip(title.as_bytes()).for_each(|(to, byte)| *to = *byte);
        app::Song { handle: Handle::from_bytes(handle), title: Text::new(title), artist: Text::new("Band") }
    };
    ToGuest::Matches(Matches { n, found: Upto::new(titles.iter().map(song).collect()).unwrap() })
}

#[test]
fn a_song_is_looked_for_and_added_or_played() {
    with_window(|ctl| {
        let screens = Screens::new(ctl);
        let mut server = Server::joined(ctl, true);
        SOUNDS.set(Some(false));
        screens.panel().set_open(true);
        screens.click(words::FIND_A_SONG, 0);
        assert!(screens.sees(words::FIND_HINT));
        // The box has the keyboard: a letter, and a space, are typed and steer nothing.
        ["w", "o", " ", "w"].into_iter().for_each(|letter| screens.key(letter));
        assert_eq!(screens.guest().get_box(), "wo w");
        screens.key(Key::Return);
        assert_eq!(server.presses(), ["search wo w"]);
        server.tells(matches(server.search, &["Ember", "Fjord"]));
        assert!(screens.sees("Ember") && screens.sees("Fjord"));
        assert_eq!(screens.guest().get_box(), "wo w", "what is typed is never written over");
        screens.click(words::ADD, 1);
        assert!(screens.sees(words::ADDING));
        assert_eq!(server.presses(), ["add"]);
        let menu = ctl.ui.global::<ui::Menu>();
        screens.press(screens.at("Ember"), PointerEventButton::Right);
        assert_eq!(menu.get_entries().iter().map(|entry| entry.label.to_string()).collect::<Vec<_>>(), [words::PLAY_NOW, words::PLAY_NEXT, words::ADD_TO_QUEUE]);
        ctl.close_menu();
        server.shows(|_| {}, false);
        screens.press(screens.at("Ember"), PointerEventButton::Right);
        assert_eq!(menu.get_entries().iter().map(|entry| entry.label.to_string()).collect::<Vec<_>>(), [words::ADD_TO_QUEUE]);
        ctl.close_menu();
    });
}

/// A song of one's own that the host has not under that name: Find opens on it, once.
#[test]
fn a_song_of_ones_own_that_is_not_found_opens_the_search_once() {
    with_window(|ctl| {
        let screens = Screens::new(ctl);
        let mut server = Server::joined(ctl, false);
        SOUNDS.set(Some(false));
        screens.panel().set_open(false);
        ctl.play_songs(vec![song("D")], 0, "", Asked::Song);
        assert_eq!(server.presses(), ["search Title D Made up"]);
        assert!(!screens.panel().get_open());
        // (Then by its title alone.)
        server.tells(matches(server.search, &[]));
        assert_eq!(server.presses(), ["search Title D"]);
        server.tells(matches(server.search, &["Title D again"]));
        assert!(screens.panel().get_open() && screens.sees("Title D again"));
        assert_eq!((screens.guest().get_pane(), screens.guest().get_box().as_str()), (FIND, "Title D"));
        screens.panel().set_open(false);
        server.shows(|_| {}, true);
        server.hears(2_000);
        assert!(!screens.panel().get_open(), "once");
        // Another account's numbers begin again, and so do these.
        signed_in(ctl, Some(9));
        assert!(server.is_let_go());
        assert_eq!((ctl.guest.said.get(), ctl.guest.screen.opened.get()), (0, 0));
    });
}

/// Delete goes on down the queue, and is never the page's behind it.
#[test]
fn after_delete_the_keyboard_is_on_the_next_row() {
    with_window(|ctl| {
        let screens = Screens::new(ctl);
        let mut server = Server::joined(ctl, true);
        SOUNDS.set(Some(false));
        screens.sized(SIZES[1]);
        screens.panel().set_open(true);
        // On the first row, by a menu's way of saying which: Return plays it.
        let app = ctl.ui.global::<ui::App>();
        app.set_main_focus(app.get_main_focus() + 1);
        screens.settle();
        assert!((0..200).any(|_| { screens.key(Key::Tab); screens.panel().get_has_keys() }), "the panel is never come to");
        (0..4).for_each(|_| screens.key(Key::Tab));
        let without = |gone: usize| Upto::new([entry("Bright", None), entry("Cloud", Some(2)), entry("Dawn", Some(1))][gone..].to_vec()).unwrap();
        screens.key(Key::Delete);
        assert_eq!(server.presses(), ["remove"]);
        server.shows(|view| view.queue = without(1), true);
        screens.settle();
        assert!(screens.panel().get_has_keys());
        screens.key(Key::Delete);
        assert_eq!(server.presses(), ["remove"], "the next one");
        server.shows(|view| view.queue = without(2), true);
        screens.settle();
        screens.key(Key::Delete);
        assert_eq!(server.presses(), ["withdraw"], "and one's own is taken back");
        server.shows(|view| view.queue = Upto::none(), true);
        screens.settle();
        assert!(!screens.panel().get_has_keys());
        screens.key(" ");
        assert_eq!(server.presses(), ["pause"], "with no row left the window has it");
    });
}

/// What had the keyboard goes while another program is in front (its row, or the Jam): back here, the first key is the window's.
#[test]
fn gone_while_another_program_was_in_front_the_window_has_the_keyboard() {
    for ends in [false, true] {
        with_window(|ctl| {
            let screens = Screens::new(ctl);
            let mut server = Server::joined(ctl, true);
            SOUNDS.set(Some(false));
            screens.sized(SIZES[1]);
            screens.panel().set_open(true);
            screens.tabs_until(|| screens.panel().get_has_keys());
            (0..4).for_each(|_| screens.key(Key::Tab));
            assert!(screens.guest().get_keys_on() != "", "not on a row: this shows nothing");
            let window = ctl.ui.window();
            window.dispatch_event(WindowEvent::WindowActiveChanged(false));
            screens.settle();
            if ends {
                stage::hears(Heard::Message(br#"{"over":{"why":"ended"}}"#));
                ctl.guest_show();
            } else {
                server.shows(|view| view.queue = Upto::none(), true);
            }
            screens.settle();
            window.dispatch_event(WindowEvent::WindowActiveChanged(true));
            screens.settle();
            assert!(!screens.panel().get_has_keys());
            let before = own(ctl);
            // (As the window has every key: `Screens::key` goes past that.)
            crate::keyboard::key_comes(&ctl.ui);
            screens.key(" ");
            if ends {
                assert_ne!(own(ctl), before, "Space is not the own player's again");
            } else {
                assert_eq!(server.presses(), ["pause"], "the first key is lost");
            }
        });
    }
}

impl Screens<'_> {
    /// The keyboard to the window, and by Tab from there until `there` says so. How many it took.
    fn tabs_until(&self, there: impl Fn() -> bool) -> usize {
        let app = self.ctl.ui.global::<ui::App>();
        app.set_main_focus(app.get_main_focus() + 1);
        self.settle();
        (1..300).find(|_| { self.key(Key::Tab); there() }).expect("never come to by Tab")
    }

    /// Whether what has the keyboard is all of it inside whatever holds it.
    fn keys_in_sight(&self) -> bool {
        /// `of`, and what is left of it in sight, from what holds it down.
        fn look(item: &ItemRc, within: LogicalRect, of: &ItemRc) -> Option<(LogicalRect, LogicalRect)> {
            let own = item.geometry();
            let at = LogicalRect::new(item.map_to_window(own.origin), own.size);
            if item == of {
                return Some((at, at.intersection(&within).unwrap_or_default()));
            }
            let within = if item.borrow().as_ref().clips_children() { at.intersection(&within).unwrap_or_default() } else { within };
            let mut child = item.first_child();
            while let Some(at) = child {
                if let Some(found) = look(&at, within, of) {
                    return Some(found);
                }
                child = at.next_sibling();
            }
            None
        }
        self.settle();
        let window = WindowInner::from_pub(self.ctl.ui.window());
        let (root, item) = (window.window_item_rc().unwrap(), window.focus_item.borrow().upgrade().expect("something has the keyboard"));
        let (at, seen) = look(&root, root.geometry(), &item).expect("it is in the window");
        seen.size.height > at.size.height - 0.5
    }

    /// From the first thing in the panel on by Tab through all of it, and back up: each stop is in sight. How many there are.
    fn all_in_sight(&self) -> usize {
        self.tabs_until(|| self.panel().get_has_keys());
        let through = |key: Key| {
            let mut stops = 0;
            while self.panel().get_has_keys() {
                assert!(self.keys_in_sight(), "{:?}: stop {stops} by {key:?} is out of sight", self.ctl.ui.window().size());
                stops += 1;
                assert!(stops < 100, "round and round");
                self.key(key);
            }
            stops
        };
        let down = through(Key::Tab);
        self.key(Key::Backtab);
        assert_eq!(through(Key::Backtab), down, "as many back as there");
        down
    }

    /// A key held down for a while.
    fn holds(&self, text: impl Into<SharedString>) {
        let (window, text) = (self.ctl.ui.window(), text.into());
        window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        self.settle();
        for _ in 0..3 {
            window.dispatch_event(WindowEvent::KeyPressRepeated { text: text.clone() });
            self.settle();
        }
        window.dispatch_event(WindowEvent::KeyReleased { text });
        self.settle();
    }
}

/// Tab goes down the whole queue, and back up, and each row it comes to is in sight.
#[test]
fn tab_brings_each_row_of_the_queue_into_sight() {
    with_window(|ctl| {
        let screens = Screens::new(ctl);
        let mut server = Server::joined(ctl, true);
        SOUNDS.set(Some(false));
        let titles: Vec<String> = (0..24).map(|at| format!("Glass Lantern {at}")).collect();
        let far = |view: &mut nexus_core::nexus::jam::guest::View| {
            view.queue = Upto::new(titles[..20].iter().map(|title| entry(title, None)).collect()).unwrap();
            view.more = 9;
            view.later = Upto::new(titles[20..].iter().map(|title| entry(title, Some(2))).collect()).unwrap();
        };
        for size in SIZES {
            screens.sized(size);
            screens.panel().set_open(true);
            server.shows(far, true);
            let on = || screens.guest().get_keys_on().to_string();
            // (The fixture's names are the first letters of the titles: told apart by the row's place.)
            screens.tabs_until(|| !on().is_empty());
            let mut seen = Vec::new();
            while !on().is_empty() {
                assert!(screens.keys_in_sight(), "{size:?}: the row after {} is out of sight", seen.len());
                seen.push(on());
                assert!(seen.len() <= 24, "{size:?}: round and round");
                screens.key(Key::Tab);
            }
            assert_eq!(seen.len(), 24, "{size:?}: Tab left the queue early");
            screens.picture("tab-end-of-queue");
            // From "Clear queue" back up to the first.
            let mut back = 0;
            screens.key(Key::Backtab);
            while !on().is_empty() {
                assert!(screens.keys_in_sight(), "{size:?}: going up, {back} rows on");
                back += 1;
                assert!(back <= 24);
                screens.key(Key::Backtab);
            }
            assert_eq!(back, 24, "{size:?}: Shift+Tab left the queue early");
        }
    });
}

/// The same with songs of one's own among them, whose Take back is a stop too: from below it is the row's first.
#[test]
fn tab_brings_each_take_back_into_sight() {
    with_window(|ctl| {
        let screens = Screens::new(ctl);
        let mut server = Server::joined(ctl, true);
        SOUNDS.set(Some(false));
        let titles: Vec<String> = (0..20).map(|at| format!("Glass Lantern {at}")).collect();
        for size in SIZES {
            screens.sized(size);
            screens.panel().set_open(true);
            // (The last of one's own has the heading of what comes later below it: the row under that brings only half of it.)
            server.shows(|view| {
                view.queue = Upto::new(titles.iter().enumerate().map(|(at, title)| entry(title, (at % 4 == 3).then_some(1))).collect()).unwrap();
                view.more = 9;   // (or there is no heading)
                view.later = Upto::new((0..6).map(|at| entry(&format!("Copper {at}"), None)).collect()).unwrap();
            }, true);
            let stops = screens.all_in_sight();
            assert!(stops >= 31, "{size:?}: {stops}");
        }
    });
}

/// The same for what was found: its Play now and its Add.
#[test]
fn tab_brings_each_song_found_into_sight() {
    with_window(|ctl| {
        let screens = Screens::new(ctl);
        let mut server = Server::joined(ctl, true);
        SOUNDS.set(Some(false));
        let titles: Vec<String> = (0..10).map(|at| format!("{at} Ember")).collect();
        let titles: Vec<&str> = titles.iter().map(String::as_str).collect();
        for size in SIZES {
            screens.sized(size);
            screens.panel().set_open(true);
            screens.guest().set_pane(FIND);
            screens.guest().set_box("ember".into());
            screens.guest().invoke_typed();
            screens.guest().invoke_search();
            server.presses();
            server.tells(matches(server.search, &titles));
            let stops = screens.all_in_sight();
            assert!(stops >= 2 * titles.len(), "{size:?}: {stops}");
            screens.picture("tab-end-of-found");
        }
    });
}

/// The cover opens Now Playing and closes it, as the ordinary bar's does: a stop of its own, Enter
/// or Space, and the keyboard stays on it. A held key is one press.
#[test]
fn the_bars_cover_is_come_to_by_tab() {
    /// As the app does: a page opened gives the keyboard back to the window.
    fn opens(ctl: &Rc<Controller>, page: ui::Page) {
        let app = ctl.ui.global::<ui::App>();
        app.set_page(page);
        app.set_main_focus(app.get_main_focus() + 1);
    }
    with_window(|ctl| {
        let screens = Screens::new(ctl);
        let mut server = Server::joined(ctl, true);
        SOUNDS.set(Some(false));
        let app = ctl.ui.global::<ui::App>();
        app.on_navigate(|to| { with(|ctl| { assert_eq!(to, "now-playing"); opens(ctl, ui::Page::NowPlaying); }); });
        app.on_go_back(|| { with(|ctl| opens(ctl, ui::Page::Home)); });
        let on_it = |label: &str| {
            let window = WindowInner::from_pub(ctl.ui.window());
            let (Some(at), Some(item)) = (screens.button(label), window.focus_item.borrow().upgrade()) else { return false };
            let own = item.geometry();
            let place = LogicalRect::new(item.map_to_window(own.origin), own.size);
            place.size.width == 56.0 && place.contains(slint::private_unstable_api::re_exports::LogicalPoint::new(at.x, at.y))
        };
        for (size, key) in SIZES.into_iter().zip([SharedString::from(" "), Key::Return.into()]) {
            screens.sized(size);
            screens.tabs_until(|| on_it("Open Now Playing"));
            screens.picture("cover-keys");
            screens.holds(key.clone());
            assert_eq!(app.get_page(), ui::Page::NowPlaying, "{size:?}");
            assert!(on_it("Close Now Playing"), "{size:?}: the keyboard is elsewhere");
            screens.key(key);
            assert_eq!(app.get_page(), ui::Page::Home, "{size:?}");
            assert_eq!(server.presses(), Vec::<String>::new(), "Space there is no press on the host's player");
        }
        // The Jam over, its bar goes with the keyboard on it: the window has it again.
        screens.tabs_until(|| on_it("Open Now Playing"));
        let before = own(ctl).1;
        server.tells(over(Closing::Ended));
        screens.key(" ");
        assert_ne!(own(ctl).1, before, "this PC's own music");
    });
}

/// The same by way of its buttons: Tab past the boxes to Join, and Enter there.
#[test]
fn joined_by_the_button_from_the_keyboard_the_window_has_it_again() {
    with_window(|ctl| {
        let screens = Screens::new(ctl);
        let mut server = Server::new(ctl);
        screens.sized(SIZES[1]);
        screens.click("Jam", 0);
        screens.guest().set_link(LINK.into());
        screens.guest().set_name("Sam".into());
        // The link, Paste, the name, Join.
        for _ in 0..3 {
            screens.key(Key::Tab);
            assert!(screens.panel().get_has_keys());
        }
        screens.key(" ");
        assert_eq!(ctl.guest.shown.borrow().stage, Stage::Joining);
        server.lets_in(true);
        SOUNDS.set(Some(false));
        screens.settle();
        screens.key(" ");
        assert_eq!(server.presses(), ["pause"]);
    });
}

/// Refused then, the keyboard is in the link's box, where the next one is typed: Space is not the own player's.
#[test]
fn refused_after_the_button_the_keyboard_is_in_the_links_box() {
    with_window(|ctl| {
        let screens = Screens::new(ctl);
        let _server = Server::new(ctl);
        let before = own(ctl);
        screens.sized(SIZES[1]);
        screens.click("Jam", 0);
        screens.guest().set_link(LINK.into());
        screens.guest().set_name("Sam".into());
        (0..3).for_each(|_| screens.key(Key::Tab));
        screens.key(" ");
        assert_eq!(ctl.guest.shown.borrow().stage, Stage::Joining);
        screens.settle();
        stage::hears(Heard::Opened);
        stage::hears(Heard::Message(br#"{"no":{"why":"full"}}"#));
        ctl.guest_show();
        screens.settle();
        assert_eq!(ctl.guest.shown.borrow().stage, Stage::Door);
        assert!(screens.panel().get_has_keys(), "nobody has the keyboard");
        screens.guest().set_link("".into());
        "a b".chars().for_each(|letter| screens.key(letter.to_string()));
        assert_eq!(screens.guest().get_link(), "a b");
        assert_eq!(own(ctl), before);
    });
}

/// The box of "Find a song" has the keyboard as it opens; when it goes, the window has it again.
#[test]
fn the_find_box_gives_the_keyboard_back() {
    with_window(|ctl| {
        let screens = Screens::new(ctl);
        let mut server = Server::joined(ctl, true);
        SOUNDS.set(Some(false));
        screens.panel().set_open(true);
        screens.settle();
        screens.click(words::FIND_A_SONG, 0);
        assert!(screens.panel().get_has_keys());
        "a b".chars().for_each(|letter| screens.key(letter.to_string()));
        assert_eq!(screens.guest().get_box(), "a b");
        assert_eq!(server.presses(), ["search a b"], "a space typed there is no press on the player");
        screens.guest().set_pane(QUEUE);
        screens.settle();
        screens.key(" ");
        assert_eq!(server.presses(), ["pause"]);
    });
}

/// The join page opens with the keyboard in the link's box, and a refusal leaves it where it was.
#[test]
fn the_join_page_is_filled_in_with_the_keyboard_alone() {
    with_window(|ctl| {
        let screens = Screens::new(ctl);
        let mut server = Server::new(ctl);
        let before = own(ctl);
        screens.sized(SIZES[1]);
        screens.click("Jam", 0);
        assert!(screens.panel().get_has_keys(), "the window knows where the keyboard is");
        "not a link".chars().for_each(|letter| screens.key(letter.to_string()));
        assert_eq!(screens.guest().get_link(), "not a link");
        assert_eq!(own(ctl), before, "a space typed there is no press on the player");
        screens.key(Key::Return);
        assert!(screens.sees(words::NOT_A_LINK));
        screens.key("x");
        assert_eq!(screens.guest().get_link(), "not a linkx");
        screens.guest().set_link(LINK.into());
        screens.guest().set_name("Sam".into());
        screens.key(Key::Return);
        assert_eq!(ctl.guest.shown.borrow().stage, Stage::Joining);
        stage::hears(Heard::Opened);
        stage::hears(Heard::Message(br#"{"no":{"why":"full"}}"#));
        ctl.guest_show();
        assert_eq!(ctl.guest.shown.borrow().stage, Stage::Door);
        screens.key(Key::Return);
        assert_eq!(ctl.guest.shown.borrow().stage, Stage::Joining, "the box still has the keyboard");
        server.lets_in(true);
        SOUNDS.set(Some(false));
        screens.settle();
        screens.key(" ");
        assert_eq!(server.presses(), ["pause"], "in the Jam the window has it");
    });
}

/// Where this PC can host one too, its own page is in front again once the other's Jam is over.
#[test]
fn after_a_jam_the_side_bar_opens_what_it_opened_before() {
    with_window(|ctl| {
        let screens = Screens::new(ctl);
        let mut server = Server::new(ctl);
        screens.sized(SIZES[1]);
        screens.panel().set_offered(true);
        screens.click("Jam", 0);
        assert!(screens.sees("Start a Jam"));
        screens.click(words::JOIN_A_JAM, 0);
        assert!(screens.sees(words::WHERE_IT_PLAYS));
        // Put away and opened again, what was begun there is there.
        screens.click_button("Close");
        screens.click("Jam", 0);
        assert!(screens.sees(words::WHERE_IT_PLAYS));
        assert_eq!(ctl.guest_joins(LINK, "Sam"), None);
        server.lets_in(true);
        SOUNDS.set(Some(false));
        screens.click(words::LEAVE, 0);
        assert!(screens.sees(words::WHERE_IT_PLAYS), "where it was left from");
        screens.click_button("Close");
        screens.click("Jam", 0);
        assert!(screens.sees("Start a Jam") && !screens.sees(words::WHERE_IT_PLAYS));
        screens.panel().set_offered(false);
    });
}

/// Whatever goes from under the keyboard, the window has it again: Space plays or pauses, and
/// Escape puts the panel away.
#[test]
fn the_keyboard_is_never_lost_with_a_row_or_a_page() {
    with_window(|ctl| {
        let screens = Screens::new(ctl);
        let mut server = Server::joined(ctl, true);
        SOUNDS.set(Some(false));
        screens.sized(SIZES[1]);
        let to_the_panel = || {
            screens.panel().set_open(true);
            let app = ctl.ui.global::<ui::App>();
            app.set_main_focus(app.get_main_focus() + 1);
            screens.settle();
            assert!((0..200).any(|_| { screens.key(Key::Tab); screens.panel().get_has_keys() }), "the panel is never come to");
        };
        // Past Leave and the three pieces, on the first row.
        to_the_panel();
        (0..4).for_each(|_| screens.key(Key::Tab));
        screens.key(Key::Return);
        assert_eq!(server.presses(), ["jump"]);
        server.shows(|view| view.queue = Upto::new(vec![entry("Cloud", Some(2))]).unwrap(), true);
        screens.settle();
        screens.key(" ");
        assert_eq!(server.presses(), ["pause"], "after its row went");
        // Out of the Jam by the keyboard.
        server.shows(|_| {}, true);
        to_the_panel();
        screens.key(Key::Return);
        assert!(server.is_let_go());
        let before = own(ctl).1;
        screens.key(" ");
        assert_ne!(own(ctl).1, before, "this PC's own again");
        screens.key(Key::Escape);
        assert!(!screens.panel().get_open());
    });
}

/// The texts that are hardest to draw, and the moments nobody waits for, at both sizes. The pictures are looked at by
/// a person; here only that what must be read is there.
#[test]
fn hard_names_and_passing_moments_at_the_sizes_a_laptop_has() {
    const NAME: &str = "Maximiliana Feathers (2)";
    with_window(|ctl| {
        let screens = Screens::new(ctl);
        let mut server = Server::new(ctl);
        let linked = ctl.ui.global::<ui::Linked>();
        for size in SIZES {
            screens.sized(size);
            screens.panel().set_open(true);
            assert_eq!(ctl.guest_joins(LINK, "Sam"), None);
            server.lets_in(true);
            SOUNDS.set(Some(false));
            // A name of the longest with its number, one from right to left, somebody who left, no artist, and one's own.
            let label = |text: &str| nexus_core::nexus::jam::text::Label::kept(text).expect("a name the server keeps");
            let by = |title: &str, by: u64, name: Option<&str>| nexus_core::nexus::jam::guest::Entry { name: name.map(label), ..entry(title, Some(by)) };
            let hard = |view: &mut nexus_core::nexus::jam::guest::View| {
                view.queue = Upto::new(vec![
                    by("Lanterns", 2, Some(NAME)), by("\u{5e9}\u{5d9}\u{5e8} \u{5e9}\u{5dc} \u{5dc}\u{5d9}\u{5dc}\u{5d4}", 3, Some("\u{5d3}\u{5e0}\u{5d9}\u{5d0}\u{5dc}")), by("Gone Song", 4, None),
                    nexus_core::nexus::jam::guest::Entry { artist: Text::new(""), ..entry("No Artist", Some(1)) }, entry("Mine", Some(1)),
                ]).unwrap();
                view.people = Upto::new([(1, "Sam"), (2, NAME), (3, "\u{5d3}\u{5e0}\u{5d9}\u{5d0}\u{5dc}")].map(|(participant, name)| nexus_core::nexus::jam::guest::Person { participant, name: label(name) }).to_vec()).unwrap();
                (view.more, view.later) = (12, Upto::new(vec![by("Far away", 2, Some(NAME)), entry("Mine too", Some(1))]).unwrap());
            };
            server.shows(hard, true);
            screens.picture("hard-queue");
            assert!(screens.sees("(2)") && screens.sees("Lanterns"), "{size:?}");
            // What there is of one's own artist is a word of it, or nothing.
            assert!(!screens.says().iter().any(|said| said.text.starts_with(" · ") && said.at.size.width < 40.0), "{size:?}");
            screens.guest().set_pane(2);
            screens.picture("hard-people");
            assert!(screens.sees("(2)"), "{size:?}");

            screens.guest().set_pane(FIND);
            screens.guest().set_box("ember".into());
            screens.guest().invoke_typed();
            screens.guest().invoke_search();
            assert_eq!(server.presses(), ["search ember"]);
            screens.picture("find-searching");
            server.tells(matches(server.search, &["Ember", "Embers in the Valley of Small Hours and Other Unfinished Business", "\u{5e9}\u{5d9}\u{5e8}", "Emberly"]));
            screens.picture("find-found");
            screens.click(words::ADD, 0);
            assert!(screens.sees(words::ADDING), "{size:?}");
            screens.picture("find-adding");
            let n = server.hears(500).into_iter().find_map(|word| if let nexus_core::nexus::jam::guest::FromGuest::Add(add) = word { Some(add.n) } else { None }).expect("an add");
            stage::hears(Heard::Message(format!(r#"{{"result":{{"n":{n},"outcome":"added"}}}}"#).as_bytes()));
            ctl.guest_show();
            screens.picture("find-added");
            assert!(screens.sees(words::ADDED), "{size:?}");

            screens.guest().set_pane(QUEUE);
            server.shows(|view| view.queue = Upto::none(), true);
            screens.picture("queue-empty");
            assert!(screens.sees(words::QUEUE_EMPTY), "{size:?}");
            // The bar with a song of somebody who left; then with a request that plays, and a press on its way.
            server.shows(|view| view.now = view.now.take().map(|now| Now { by: Some(4), name: None, ..now }), true);
            screens.picture("bar-gone");
            assert!(screens.sees(words::GONE), "{size:?}");
            server.shows(|view| view.now = view.now.take().map(|now| Now { by: Some(2), name: Some(label(NAME)), ..now }), true);
            ctl.next_track();
            ctl.guest_show();
            assert!(!screens.guest().get_working().is_empty());
            screens.picture("bar-working");
            assert!(screens.sees(&screens.guest().get_working()), "{size:?}");
            assert_eq!(server.presses(), ["skip"]);
            stage::hears(Heard::Closed);
            ctl.guest_show();
            assert!(screens.sees(words::RECONNECTING) && screens.sees("Tune"), "{size:?}");
            screens.picture("reconnecting-with-a-song");
            linked.set_on(true);
            linked.set_open(true);
            linked.set_one_host(true);
            screens.picture("connect-in-a-jam");
            linked.set_one_host(false);
            linked.set_open(false);

            ctl.open_mini();
            ctl.sync_mini();
            ctl.tick();
            let mini = ctl.mini.borrow_mut().take();
            mini.as_ref().unwrap().window().set_size(LogicalSize::new(380.0, 124.0));
            shot(&mini.as_ref().unwrap().window().take_snapshot().unwrap(), "mini");
            mini.unwrap().hide().unwrap();
            ctl.guest_press(Press::Leave);
        }
    });
}

/// Each piece at both sizes, and Leave in sight on all of them.
#[test]
fn every_piece_is_whole_at_the_sizes_a_laptop_has() {
    const LONG: &str = "The Long Road Home Through the Valley of Small Hours and Other Unfinished Business (Live at the Old Boathouse)";
    with_window(|ctl| {
        let screens = Screens::new(ctl);
        let mut server = Server::new(ctl);
        for size in SIZES {
            screens.sized(size);
            screens.panel().set_open(true);
            let mut seen = vec![screens.picture("door")];
            assert!(screens.sees(words::JOIN) && screens.sees(words::MAY_BE_KEPT), "{size:?}");
            screens.guest().set_link("not a link".into());
            screens.guest().set_name("A name that is far too long for anybody".into());
            screens.guest().invoke_join();
            seen.push(screens.picture("door-wrong"));
            assert_eq!(ctl.guest_joins(LINK, "Sam"), None);
            seen.push(screens.picture("joining"));
            server.lets_in(true);
            SOUNDS.set(Some(false));
            let many = |view: &mut nexus_core::nexus::jam::guest::View| {
                let songs = (0..30).map(|at| entry(&if at % 3 == 1 { format!("{at} {LONG}") } else { format!("Glass Lantern {at}") }, [None, Some(2), Some(1)][at % 3])).collect::<Vec<_>>();
                view.queue = Upto::new(songs).unwrap();
                view.more = 7;
                view.later = Upto::new(vec![entry("Far away", Some(1))]).unwrap();
            };
            for steer in [true, false] {
                let name = if steer { "on" } else { "off" };
                server.shows(many, steer);
                for (pane, piece) in ["queue", "find", "people"].into_iter().enumerate() {
                    screens.guest().set_pane(pane as i32);
                    seen.push(screens.picture(&format!("{piece}-{name}")));
                    assert!(screens.sees(words::LEAVE) && screens.sees("In a Jam · 3 people here"), "{piece} {name} {size:?}");
                }
            }
            screens.guest().set_pane(QUEUE);
            server.shows(|view| (view.state, view.now) = (State::Radio, None), true);
            seen.push(screens.picture("station"));
            server.shows(|view| view.now = view.now.take().map(|now| Now { title: Text::new(LONG), by: Some(2), name: entry("x", Some(2)).name, ..now }), true);
            ctl.ui.global::<ui::App>().set_page(ui::Page::NowPlaying);
            seen.push(screens.picture("now-playing"));
            ctl.ui.global::<ui::App>().set_page(ui::Page::Home);
            server.shows(|view| (view.state, view.now) = (State::HostAway, None), true);
            assert!(screens.sees(words::LEAVE));
            seen.push(screens.picture("host-away"));
            stage::hears(Heard::Closed);
            ctl.guest_show();
            assert!(screens.sees(words::RECONNECTING) && screens.sees(words::LEAVE));
            seen.push(screens.picture("reconnecting"));
            screens.panel().set_open(false);
            seen.push(screens.picture("closed"));
            screens.panel().set_open(true);
            ctl.guest_press(Press::Leave);
            forget_toast(ctl);
            assert_eq!(ctl.guest_joins(LINK, "Sam"), None);
            server.lets_in(true);
            server.tells(over(Closing::Removed));
            seen.push(screens.picture("over"));
            ctl.guest_press(Press::Dismiss);
            let count = seen.len();
            seen.sort();
            seen.dedup();
            assert_eq!(seen.len(), count, "two of them look the same");
        }
    });
}
