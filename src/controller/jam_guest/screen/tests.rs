//! The Jam's screens as a person has them: what is in sight at the sizes a laptop has, and what a
//! click on it tells the Jam's server.

use super::super::tests::{LINK, SOUNDS, Server, entry, forget_toast, own, signed_in, song, toast, with_window};
use super::*;
use nexus_core::nexus::jam::{Upto, app};
use nexus_core::nexus::jam::guest::{Closing, Matches, Now, Over, State, ToGuest};
use nexus_core::nexus::jam::joined::Heard;
use nexus_core::nexus::jam::text::Shown as Text;
use slint::platform::{Key, PointerEventButton, WindowEvent};
use slint::private_unstable_api::re_exports::{ComplexText, ItemRc, LogicalRect, SimpleText, WindowInner};
use slint::{LogicalPosition, LogicalSize};

use crate::jam_guest::stage;

const SIZES: [(f32, f32); 2] = [(820.0, 560.0), (1143.0, 746.0)];

/// A piece of text in the window, and what of it is inside everything that holds it.
struct Said {
    text: String,
    at: LogicalRect,
    seen: LogicalRect,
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
        if let Ok(folder) = std::env::var("NEXUS_TEST_SHOTS") {
            let size = (picture.width(), picture.height());
            image::save_buffer(format!("{folder}/guest-{name}-{}x{}.png", size.0, size.1), picture.as_bytes(), size.0, size.1, image::ColorType::Rgba8).unwrap();
        }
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
            (Closing::Ended, "The Jam has ended.", false), (Closing::Removed, "The host removed you from the Jam.", true), (Closing::LinkReplaced, words::DEAD_LINK, false),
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
                assert_eq!(screens.sees(words::JOIN_AGAIN), again && ctl.guest.shown.borrow().ended.as_ref().unwrap().again, "{words}");
                screens.click(words::JOIN_A_JAM, 0);
                assert!(screens.sees(words::JOIN) && ctl.guest.shown.borrow().stage == Stage::Door);
            }
        }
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
        for (press, name) in &presses[..5] {
            forget_toast(ctl);
            press();
            assert_eq!((server.presses(), toast(ctl).as_str()), (vec![], words::NOT_ALLOWED), "{name}");
        }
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
        // It goes with its row, and when the line does.
        server.shows(|view| view.queue = Upto::new(vec![entry("Bright", None), entry("Cloud", Some(2))]).unwrap(), true);
        assert!(!menu.get_open());
        server.shows(|_| {}, true);
        right("Bright");
        assert!(menu.get_open());
        server.shows(|view| (view.state, view.now) = (State::HostAway, None), true);
        assert!(!menu.get_open());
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
        ctl.play_songs(vec![song("D")], 0, "", false);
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
