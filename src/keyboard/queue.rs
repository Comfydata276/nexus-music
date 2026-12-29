//! The keys are for the list that was pressed last, the queue's or the page's (C101): in the
//! window, at both sizes of a laptop, with the queue beside the page and over it.

use std::cell::RefCell;
use std::rc::Rc;

use slint::platform::{Key, PointerEventButton, WindowEvent};
use slint::{ComponentHandle, Model, ModelRc, VecModel};

use super::tests::Shown;
use crate::subsonic::Song;
use crate::ui;

const SIZES: [(f32, f32); 2] = [(1143.0, 746.0), (820.0, 560.0)];
/// The middle of the queue's first row, and from there to the next.
const FIRST: f32 = 292.0;
const ROW: f32 = 64.0;

/// A playlist open, one of its songs chosen, and songs coming up beside it. What the page is
/// asked to do is written down; the queue's own keys act on the queue.
struct Both { shown: Shown, page: Rc<RefCell<Vec<String>>>, x: f32 }

impl Both {
    /// `hand`: how many of the songs were queued by hand.
    fn new(name: &str, (width, height): (f32, f32), coming: &str, hand: usize) -> Self {
        let shown = Shown::new(name, width, height);
        let ctl = &shown.ctl;
        ctl.wire_playback();
        let (app, player, view) = (ctl.ui.global::<ui::App>(), ctl.ui.global::<ui::Player>(), ctl.ui.global::<ui::View>());
        {
            let mut pb = ctl.playback.borrow_mut();
            let titles = std::iter::once('P').chain(coming.chars());
            pb.queue = titles.enumerate().map(|(at, title)| Song {
                id: format!("id-{title}"), title: title.to_string(), queued: (1..=hand).contains(&at), duration: 200, ..Default::default()
            }).collect();
            pb.order = (0..pb.queue.len()).collect();
            pb.cursor = 0;
        }
        player.set_queue(ModelRc::from(ctl.queue_model.clone()));
        player.set_has_track(true);
        player.set_context("Porch".into());
        ctl.sync_queue();

        let page = Rc::new(RefCell::new(Vec::new()));
        let row = |title: &str| ui::Track { id: title.into(), title: title.into(), ..Default::default() };
        view.set_tracks(ModelRc::new(VecModel::from(vec![row("Copper"), row("Harbour"), row("Lantern")])));
        view.set_title("Window Walk".into());
        view.set_cursor_row(1);
        view.set_selection_count(1);
        view.set_loading(false);
        app.set_page(ui::Page::Tracklist);
        let said = page.clone();
        view.on_move_selection(move |by, _| said.borrow_mut().push(format!("move {by}")));
        let said = page.clone();
        view.on_remove_selection(move || said.borrow_mut().push("remove".into()));
        let said = page.clone();
        view.on_select_all(move || said.borrow_mut().push("all".into()));
        let said = page.clone();
        view.on_activate_selection(move || said.borrow_mut().push("play".into()));
        let said = page.clone();
        view.on_track_clicked(move |row, _, _| said.borrow_mut().push(format!("pick {row}")));
        let said = page.clone();
        view.on_track_menu(move |row, _, _| said.borrow_mut().push(format!("menu {row}")));
        app.set_queue_open(width >= 1100.0);
        app.set_queue_over(width < 1100.0);
        shown.settle();
        Self { shown, page, x: width - 120.0 }
    }

    fn app(&self) -> ui::App<'_> { self.shown.ctl.ui.global::<ui::App>() }
    fn player(&self) -> ui::Player<'_> { self.shown.ctl.ui.global::<ui::Player>() }

    /// The songs coming up, as the panel lists them; `|` is the heading between its parts.
    fn coming(&self) -> String {
        self.player().get_queue().iter().map(|row| if row.title.is_empty() { "|".into() } else { row.title.to_string() }).collect()
    }

    /// The song the keyboard's ring is on.
    fn ring(&self) -> Option<String> {
        if !self.app().get_keys_in_queue() { return None; }
        let row = usize::try_from(self.player().get_queue_cursor()).ok()?;
        Some(self.player().get_queue().row_data(row)?.title.to_string())
    }

    fn page_did(&self) -> Vec<String> { std::mem::take(&mut *self.page.borrow_mut()) }

    /// A press as the window gets it: the rule first, then the press itself.
    fn press(&self, x: f32, y: f32, button: PointerEventButton) {
        let window = self.shown.ctl.ui.window();
        let position = slint::LogicalPosition::new(x, y);
        window.dispatch_event(WindowEvent::PointerMoved { position });
        super::press_comes(&self.shown.ctl.ui, x, y);
        window.dispatch_event(WindowEvent::PointerPressed { position, button });
    }

    fn let_go(&self, x: f32, y: f32, button: PointerEventButton) {
        let position = slint::LogicalPosition::new(x, y);
        self.shown.ctl.ui.window().dispatch_event(WindowEvent::PointerReleased { position, button });
        self.shown.settle();
    }

    fn click(&self, x: f32, y: f32) {
        self.press(x, y, PointerEventButton::Left);
        self.let_go(x, y, PointerEventButton::Left);
    }

    fn click_row(&self, row: usize) { self.click(self.x, FIRST + ROW * row as f32); }

    fn alt(&self, key: Key) {
        let window = self.shown.ctl.ui.window();
        window.dispatch_event(WindowEvent::KeyPressed { text: Key::Alt.into() });
        self.shown.key(key);
        window.dispatch_event(WindowEvent::KeyReleased { text: Key::Alt.into() });
        self.shown.settle();
    }

    /// The queue's next song comes on by itself, as the engine rolls into it.
    fn plays_on(&self) {
        {
            let mut pb = self.shown.ctl.playback.borrow_mut();
            pb.cursor += 1;
            pb.turned();
        }
        self.shown.ctl.sync_queue();
        self.shown.settle();
    }

    /// Back, to the song before: the one that played comes ahead again.
    fn goes_back(&self) {
        {
            let mut pb = self.shown.ctl.playback.borrow_mut();
            pb.cursor -= 1;
            pb.turned();
        }
        self.shown.ctl.sync_queue();
        self.shown.settle();
    }

    /// The row the keyboard's ring is on.
    fn ring_row(&self) -> i32 { self.player().get_queue_cursor() }
}

/// The morning tester's fault: a click on a row, then the key.
#[test]
fn a_key_after_a_click_on_a_queue_row_is_for_that_row() {
    let _loop = crate::controller::test_loop::take();
    for size in SIZES {
        let both = Both::new("nexus-queue-click", size, "ABCDEF", 0);
        both.click_row(1);
        assert_eq!(both.ring().as_deref(), Some("B"), "{size:?}");
        both.shown.picture(&format!("queue-clicked-{}", size.0));
        both.shown.key(Key::Delete);
        assert_eq!((both.coming().as_str(), both.page_did()), ("ACDEF", vec![]), "{size:?}: Delete");
        both.click_row(0);
        both.shown.key(Key::DownArrow);
        assert_eq!(both.ring().as_deref(), Some("C"), "{size:?}: Down");
        both.shown.key(Key::Backspace);
        assert_eq!((both.coming().as_str(), both.page_did()), ("ADEF", vec![]), "{size:?}: Down, Backspace");
        both.click_row(2);
        both.shown.key(Key::UpArrow);
        assert_eq!(both.ring().as_deref(), Some("D"), "{size:?}: Up");
        let played = Rc::new(RefCell::new(Vec::new()));
        let to = played.clone();
        both.player().on_queue_activated(move |row| to.borrow_mut().push(row));
        both.shown.key(Key::Return);
        assert_eq!((played.take(), both.page_did()), (vec![1], vec![]), "{size:?}: Return");
    }
}

/// The search box had the keyboard: a click on a row takes it out, as one on the page does.
#[test]
fn a_click_on_a_queue_row_takes_the_keyboard_out_of_a_field() {
    let _loop = crate::controller::test_loop::take();
    let both = Both::new("nexus-queue-field", SIZES[0], "ABC", 0);
    both.app().set_search_focus(both.app().get_search_focus() + 1);
    both.shown.settle();
    both.shown.key("a");
    assert_eq!(both.app().get_search_text(), "a");
    both.click_row(1);
    both.shown.key(Key::Backspace);
    assert_eq!((both.app().get_search_text().as_str(), both.coming().as_str()), ("a", "AC"));
}

#[test]
fn the_ring_stays_on_a_song_that_is_moved() {
    let _loop = crate::controller::test_loop::take();
    for size in SIZES {
        let both = Both::new("nexus-queue-move", size, "ABCDE", 0);
        both.click_row(1);
        both.alt(Key::DownArrow);
        assert_eq!((both.coming().as_str(), both.ring().as_deref()), ("ACBDE", Some("B")), "{size:?}");
        both.alt(Key::UpArrow);
        both.alt(Key::UpArrow);
        assert_eq!((both.coming().as_str(), both.ring().as_deref()), ("BACDE", Some("B")), "{size:?}");
        // Dragged two places down, with the mouse.
        let y = FIRST;
        both.press(both.x, y, PointerEventButton::Left);
        for step in 1..=16 {
            let position = slint::LogicalPosition::new(both.x, y + 8.0 * step as f32);
            both.shown.ctl.ui.window().dispatch_event(WindowEvent::PointerMoved { position });
        }
        both.let_go(both.x, y + 128.0, PointerEventButton::Left);
        assert_eq!((both.coming().as_str(), both.ring().as_deref()), ("ACBDE", Some("B")), "{size:?}: dragged");
        both.shown.key(Key::Delete);
        assert_eq!((both.coming().as_str(), both.page_did()), ("ACDE", vec![]), "{size:?}");
    }
}

/// Past the heading, which goes when nothing is left over it.
#[test]
fn the_ring_stays_on_a_song_that_is_moved_past_the_heading() {
    let _loop = crate::controller::test_loop::take();
    let both = Both::new("nexus-queue-heading", SIZES[0], "ABCD", 1);
    assert_eq!(both.coming(), "A|BCD");
    both.click_row(0);
    both.alt(Key::DownArrow);
    assert_eq!((both.coming().as_str(), both.ring().as_deref()), ("ABCD", Some("A")));
    let both = Both::new("nexus-queue-heading-2", SIZES[0], "ABCD", 2);
    assert_eq!(both.coming(), "AB|CD");
    both.click_row(1);
    both.alt(Key::DownArrow);
    assert_eq!((both.coming().as_str(), both.ring().as_deref()), ("A|BCD", Some("B")));
    both.alt(Key::UpArrow);
    assert_eq!((both.coming().as_str(), both.ring().as_deref()), ("AB|CD", Some("B")));
    both.click_row(3);
    assert_eq!(both.ring().as_deref(), Some("C"), "the rows after the heading");
    both.shown.key(Key::Delete);
    assert_eq!(both.coming(), "AB|D");
}

/// In the panel and not on a row: no list takes Delete, and the arrows begin at the top.
#[test]
fn a_press_beside_the_rows_leaves_delete_nothing_to_take() {
    let _loop = crate::controller::test_loop::take();
    for size in SIZES {
        let (left, right) = (size.0 - 270.0, size.0 - 60.0);
        for (what, x, y, tab) in [
            ("the song that plays", left + 100.0, 180.0, 0),
            ("the heading", left + 60.0, 238.0, 0),
            ("the heading between the parts", left + 60.0, FIRST + 2.0 * ROW + 12.0, 0),
            ("the panel's top", right - 10.0, 72.0, 0),
            ("Recently played", left + 120.0, 92.0, 1),
        ] {
            let both = Both::new("nexus-queue-beside", size, "AB|CD".replace('|', "").as_str(), 2);
            both.click_row(0);
            both.click(x, y);
            assert_eq!((both.app().get_queue_tab(), both.app().get_keys_in_queue(), both.ring()), (tab, true, None), "{size:?}: {what}");
            for key in [Key::Delete, Key::Backspace, Key::Return] { both.shown.key(key); }
            assert_eq!((both.coming().as_str(), both.page_did()), ("AB|CD", vec![]), "{size:?}: {what}");
            both.shown.key(Key::DownArrow);
            both.shown.key(Key::Delete);
            // (With "Recently played" shown, Down is the page's, and the keys with it: C102 item 4.)
            let (left, page): (_, &[&str]) = if tab == 0 { ("B|CD", &[]) } else { ("AB|CD", &["move 1", "remove"]) };
            assert_eq!((both.coming().as_str(), both.page_did()), (left, page.iter().map(|one| one.to_string()).collect()), "{size:?}: {what}, Down");
        }
    }
}

#[test]
fn a_press_on_the_page_gives_it_the_keys_again() {
    let _loop = crate::controller::test_loop::take();
    for size in SIZES {
        for button in [PointerEventButton::Left, PointerEventButton::Right] {
            let both = Both::new("nexus-queue-page", size, "ABC", 0);
            both.click_row(1);
            // Into a row of the page's list. (By the key that flips, it was the same.)
            both.app().set_keys_in_queue(true);
            let y = if size.1 > 600.0 { 480.0 } else { 440.0 };
            both.press(size.0 * 0.4, y, button);
            both.let_go(size.0 * 0.4, y, button);
            let pressed = both.page_did();
            assert_eq!(pressed.len(), 1, "{size:?}: no row of the page there: {pressed:?}");
            both.shown.key(Key::DownArrow);
            both.shown.key(Key::Delete);
            assert_eq!((both.coming().as_str(), both.page_did()), ("ABC", vec!["move 1".to_string(), "remove".into()]), "{size:?}");
            // The key that flips goes back to the row it left.
            both.shown.key(Key::F6);
            assert_eq!(both.ring().as_deref(), Some("B"), "{size:?}");
        }
    }
}

/// Neither list: the player bar, the title bar, a message with its "Undo", a menu.
#[test]
fn a_press_on_neither_list_moves_nothing() {
    let _loop = crate::controller::test_loop::take();
    for size in SIZES {
        let both = Both::new("nexus-queue-neither", size, "ABC", 0);
        let toast = both.shown.ctl.ui.global::<ui::Toast>();
        toast.set_text("Removed from the playlist".into());
        toast.set_action("Undo".into());
        toast.set_visible(true);
        both.shown.settle();
        for (what, x, y) in [
            ("the player bar", 60.0, size.1 - 20.0), ("the title bar", size.0 * 0.22, 8.0),
            ("the message", if size.0 > 1100.0 { 571.0 } else { 330.0 }, size.1 - 122.0),
        ] {
            both.click_row(1);
            both.click(x, y);
            assert_eq!(both.ring().as_deref(), Some("B"), "{size:?}: {what}, from the queue");
            both.click(size.0 * 0.4, 300.0);
            both.page_did();
            both.click(x, y);
            assert_eq!(both.ring(), None, "{size:?}: {what}, from the page");
        }
    }
}

/// A right click puts the ring on the row; the menu has the keys while it is up.
#[test]
fn a_row_s_menu_leaves_the_keyboard_on_the_row() {
    let _loop = crate::controller::test_loop::take();
    for size in SIZES {
        let both = Both::new("nexus-queue-menu", size, "ABC", 0);
        let (menu, window) = (both.shown.ctl.ui.global::<ui::Menu>(), both.shown.ctl.ui.as_weak());
        both.player().on_queue_menu(move |_, _, _| window.unwrap().global::<ui::Menu>().set_open(true));
        let window = both.shown.ctl.ui.as_weak();
        menu.on_dismissed(move || window.unwrap().global::<ui::Menu>().set_open(false));
        let y = FIRST + ROW;
        both.press(both.x, y, PointerEventButton::Right);
        both.let_go(both.x, y, PointerEventButton::Right);
        assert!(menu.get_open(), "{size:?}");
        let muted = both.player().get_muted();
        for key in [Key::Delete, Key::Backspace] { both.shown.key(key); }
        both.alt(Key::DownArrow);
        both.shown.key("m");
        assert_eq!((both.coming().as_str(), both.player().get_muted()), ("ABC", muted), "{size:?}: a key went past the menu");
        // Away with it by a click over the page, which is the menu's and not the page's.
        both.click(size.0 * 0.4, 300.0);
        assert!(!menu.get_open(), "{size:?}");
        both.shown.key(Key::Delete);
        assert_eq!((both.coming().as_str(), both.page_did()), ("AC", vec![]), "{size:?}");
    }
}

/// C102 item 5: with a menu open the keys are its until it closes; none acts on what is behind
/// it. The player's own keys still reach the player, as C100 left them: Space before an entry
/// is chosen, Left and Right, and the arrows with Ctrl. On 1e4c3e53 F6 flipped the lists behind
/// the menu, Ctrl+A lit the page's songs, Page Down and End moved the page's row, and Alt+Left
/// went to the page before with the menu still open.
#[test]
fn with_a_menu_open_no_key_acts_on_what_is_behind_it() {
    let _loop = crate::controller::test_loop::take();
    for size in SIZES {
        let both = Both::new("nexus-queue-menu-keys", size, "ABC", 0);
        let (menu, window) = (both.shown.ctl.ui.global::<ui::Menu>(), both.shown.ctl.ui.as_weak());
        both.player().on_queue_menu(move |_, _, _| window.unwrap().global::<ui::Menu>().set_open(true));
        let window = both.shown.ctl.ui.as_weak();
        menu.on_dismissed(move || window.unwrap().global::<ui::Menu>().set_open(false));
        let asked = Rc::new(RefCell::new(Vec::<String>::new()));
        let app = both.app();
        let said = asked.clone();
        app.on_go_back(move || said.borrow_mut().push("back".into()));
        let said = asked.clone();
        app.on_go_forward(move || said.borrow_mut().push("forward".into()));
        let said = asked.clone();
        app.on_refresh(move || said.borrow_mut().push("refresh".into()));
        let said = asked.clone();
        app.on_undo(move || said.borrow_mut().push("undo".into()));
        let said = asked.clone();
        app.on_navigate(move |to| said.borrow_mut().push(format!("to {to}")));
        let toggled = Rc::new(std::cell::Cell::new(0));
        let count = toggled.clone();
        both.player().on_toggle(move || count.set(count.get() + 1));
        let y = FIRST + ROW;
        both.press(both.x, y, PointerEventButton::Right);
        both.let_go(both.x, y, PointerEventButton::Right);
        assert!(menu.get_open(), "{size:?}");
        let (muted, search) = (both.player().get_muted(), app.get_search_focus());
        let window = both.shown.ctl.ui.window();
        let with = |held: Key, key: slint::SharedString| {
            window.dispatch_event(WindowEvent::KeyPressed { text: held.into() });
            both.shown.key(key);
            window.dispatch_event(WindowEvent::KeyReleased { text: held.into() });
            both.shown.settle();
        };
        // The player's own: Space, before an entry is chosen.
        both.shown.key(" ");
        assert_eq!(toggled.get(), 1, "{size:?}: Space");
        for key in [Key::F6, Key::PageDown, Key::End, Key::Home, Key::PageUp, Key::F5, Key::Delete, Key::Backspace] {
            both.shown.key(key);
        }
        both.shown.key("m");
        for key in ["a", "f", "z", "r", ","] { with(Key::Control, key.into()); }
        // (Alt+Down is the menu's: it moves to its first entry.)
        for key in [Key::LeftArrow, Key::RightArrow, Key::DownArrow] { with(Key::Alt, key.into()); }
        assert!(menu.get_open(), "{size:?}: the menu went");
        assert_eq!(
            (both.coming().as_str(), both.ring().as_deref(), both.page_did(), asked.take(), app.get_search_focus(), both.player().get_muted()),
            ("ABC", Some("B"), vec![], vec![], search, muted),
            "{size:?}: a key went past the menu"
        );
        // Escape puts it away; then the keys are for what they were for.
        both.shown.key(Key::Escape);
        assert!(!menu.get_open(), "{size:?}");
        both.shown.key(Key::Delete);
        assert_eq!((both.coming().as_str(), both.page_did()), ("AC", vec![]), "{size:?}");
    }
}

/// The next song comes on while a row is chosen: the ring goes with its song, and from the one
/// that came on to none.
#[test]
fn the_ring_stays_on_its_song_while_the_queue_plays_on() {
    let _loop = crate::controller::test_loop::take();
    let both = Both::new("nexus-queue-on", SIZES[0], "ABCDE", 1);
    assert_eq!(both.coming(), "A|BCDE");
    both.click_row(3);
    assert_eq!(both.ring().as_deref(), Some("C"));
    both.plays_on();
    assert_eq!((both.coming().as_str(), both.ring().as_deref()), ("BCDE", Some("C")));
    both.plays_on();
    both.shown.key(Key::Delete);
    assert_eq!(both.coming(), "DE");
    both.click_row(0);
    both.plays_on();
    both.shown.key(Key::Delete);
    assert_eq!((both.coming().as_str(), both.ring(), both.page_did()), ("E", None, vec![]), "the song clicked plays now");
}

/// What a click did it still does: a row half out of view is not moved under the pointer, so
/// the second click of two is on the same row, and plays it.
#[test]
fn a_click_does_not_scroll_the_queue() {
    let _loop = crate::controller::test_loop::take();
    let both = Both::new("nexus-queue-scroll", SIZES[1], "ABCDEFGH", 0);
    let played = Rc::new(RefCell::new(Vec::new()));
    let to = played.clone();
    both.player().on_queue_activated(move |row| to.borrow_mut().push(row));
    let y = 458.0;
    both.click(both.x, y);
    both.click(both.x, y);
    assert_eq!((both.ring().as_deref(), played.take()), (Some("D"), vec![3]));
    // The arrows still bring theirs into view.
    both.shown.key(Key::DownArrow);
    both.shown.picture("queue-down-820");
    both.click(both.x, y - 4.0);
    assert_eq!(both.ring().as_deref(), Some("E"));
}

/// With no queue to be in, the page has the keys, or they can be given back to it.
#[test]
fn the_keyboard_is_not_left_in_a_queue_that_is_gone() {
    let _loop = crate::controller::test_loop::take();
    for size in SIZES {
        // Put away.
        let both = Both::new("nexus-queue-gone", size, "AB", 0);
        both.click_row(1);
        both.app().set_queue_open(false);
        both.app().set_queue_over(false);
        both.shown.settle();
        both.shown.key(Key::DownArrow);
        assert_eq!(both.page_did(), ["move 1"], "{size:?}");
        // Emptied, by Delete: one more takes nothing of the page's, and Tab goes back to it.
        let both = Both::new("nexus-queue-empty", size, "AB", 0);
        both.click_row(0);
        for _ in 0..3 { both.shown.key(Key::Delete); }
        assert_eq!((both.coming().as_str(), both.page_did()), ("", vec![]), "{size:?}");
        both.shown.key(Key::Tab);
        both.shown.key(Key::DownArrow);
        assert_eq!(both.page_did(), ["move 1"], "{size:?}");
    }
}

/// C102 item 4: with nothing in the queue to move through (its last song plays, or "Recently
/// played" is shown), a key that moves is the page's, and the keys go with it. On 1e4c3e53 the
/// arrows did nothing there until a press on the page, or Tab / F6.
#[test]
fn with_nothing_in_the_queue_to_move_through_the_arrows_are_the_page_s() {
    let _loop = crate::controller::test_loop::take();
    for size in SIZES {
        let left = size.0 - 270.0;
        // The last song of the queue double-clicked: it plays, nothing comes after it.
        let both = Both::new("nexus-queue-last", size, "AB", 0);
        both.click_row(1);
        both.plays_on();
        both.plays_on();
        assert_eq!((both.coming().as_str(), both.app().get_keys_in_queue()), ("", true), "{size:?}");
        both.shown.key(Key::DownArrow);
        assert_eq!((both.page_did(), both.app().get_keys_in_queue()), (vec!["move 1".to_string()], false), "{size:?}: Down");
        both.shown.key(Key::Return);
        assert_eq!(both.page_did(), ["play"], "{size:?}: then Return");
        // "Recently played" pressed: every key that moves.
        let both = Both::new("nexus-queue-recent", size, "AB", 0);
        both.click_row(0);
        both.click(left + 120.0, 92.0);
        assert_eq!((both.app().get_queue_tab(), both.app().get_keys_in_queue()), (1, true), "{size:?}");
        both.shown.key(Key::PageDown);
        assert!(!both.app().get_keys_in_queue(), "{size:?}: the keys went with it");
        for key in [Key::UpArrow, Key::End, Key::Home, Key::PageUp] { both.shown.key(key); }
        assert_eq!(both.page_did(), ["move 10", "move -1", "move 1000000", "move -1000000", "move -10"], "{size:?}");
        // Where the queue has songs to move through, as before: those keys stay the queue's.
        let both = Both::new("nexus-queue-has", size, "AB", 0);
        both.click_row(0);
        for key in [Key::PageDown, Key::End, Key::Home, Key::PageUp] { both.shown.key(key); }
        assert_eq!((both.page_did(), both.ring().as_deref()), (vec![], Some("A")), "{size:?}");
        both.shown.key(Key::DownArrow);
        assert_eq!((both.page_did(), both.ring().as_deref()), (vec![], Some("B")), "{size:?}");
    }
}

/// C102 fix round 1: another device's queue painted dimmed (that device asleep or its link
/// lost, or its rows awaited) is there but can't be used just now. With the keys in it (pressed
/// before, or on a dimmed row), Down, Delete and Return take nothing from the playlist behind it,
/// as on C101; once the device is back, Down moves in its queue again.
#[test]
fn a_queue_held_just_now_keeps_the_keys_and_the_playlist_behind_it_its_songs() {
    let _loop = crate::controller::test_loop::take();
    for size in SIZES {
        for (held, clicked_after) in [("dimmed", false), ("dimmed", true), ("rows awaited", false), ("stale", false)] {
            // (Rows awaited: the other device's rows haven't come; none are painted.)
            let coming = if held == "rows awaited" { "" } else { "ABC" };
            let both = Both::new("nexus-queue-held", size, coming, 0);
            let linked = both.shown.ctl.ui.global::<ui::Linked>();
            let hold = |on: bool| match held {
                "dimmed" => { linked.set_one_host(on); linked.set_dimmed(on); }
                "rows awaited" => linked.set_awaiting_full(on),
                _ => linked.set_stale(on),
            };
            if !clicked_after { both.click_row(0); }
            hold(true);
            if clicked_after { both.click_row(0); }
            assert!(both.app().get_keys_in_queue(), "{size:?} {held}: the keys are the queue's");
            for key in [Key::DownArrow, Key::Delete, Key::Return, Key::End, Key::Delete] { both.shown.key(key); }
            assert_eq!((both.page_did(), both.app().get_keys_in_queue(), both.coming()), (vec![], true, coming.to_string()),
                "{size:?} {held} (clicked after: {clicked_after}): nothing left the playlist or the queue");
            hold(false);
            both.shown.key(Key::DownArrow);
            if coming.is_empty() {
                // Its view came with nothing to come: a move is the page's (item 4).
                assert_eq!((both.page_did(), both.app().get_keys_in_queue()), (vec!["move 1".to_string()], false), "{size:?} {held}: back");
            } else {
                assert_eq!((both.page_did(), both.ring().as_deref()), (vec![], Some("B")), "{size:?} {held}: back, Down is the queue's");
            }
        }
    }
}

/// C102 item 6: at 820x560 the search's list lies over the open queue. A press while it is up
/// picks a suggestion or puts the list away, and reaches neither list beneath it, so it leaves
/// the keys where they were. On 1e4c3e53 a press on a suggestion's right-hand part counted as
/// "the queue, on no row", and on its left-hand part as the page. (Fix round 1, should-know 4:
/// x = 600, which at 820 is over both the list and the queue, and the row each press chose.)
#[test]
fn a_press_on_the_search_s_list_leaves_the_keys_where_they_were() {
    let _loop = crate::controller::test_loop::take();
    for size in SIZES {
        for (keys_in_queue, x) in [(false, size.0 - 120.0), (true, size.0 * 0.4), (false, size.0 * 0.4), (true, 600.0), (false, 600.0)] {
            let both = Both::new("nexus-queue-search", size, "ABC", 0);
            if keys_in_queue { both.click_row(1); }
            let search = both.shown.ctl.ui.global::<ui::Search>();
            let picked = Rc::new(RefCell::new(Vec::new()));
            let said = picked.clone();
            search.on_activate(move |at| said.borrow_mut().push(at));
            let one = |title: &str| ui::Suggestion { kind: 2, title: title.into(), subtitle: "Song".into(), ..Default::default() };
            search.set_items(ModelRc::new(VecModel::from(vec![one("Hour Three"), one("Hour Four"), one("Hour One")])));
            search.set_open(true);
            both.shown.settle();
            both.shown.picture(&format!("search-over-queue-{}", size.0));
            let before = (both.app().get_keys_in_queue(), both.ring());
            both.click(x, 146.0);
            assert_eq!((both.app().get_keys_in_queue(), both.ring()), before, "{size:?} at {x}: {keys_in_queue}");
            // Beside the list (x = width - 120) the press puts it away and picks nothing; on it,
            // the press picks the row under it, the second ("Hour Four"), at 820 over the queue.
            let beside = x == size.0 - 120.0;
            let chose = if beside { vec![] } else { vec![1] };
            assert_eq!((picked.take(), search.get_open()), (chose, !beside), "{size:?} at {x}: what the press chose");
        }
    }
}

/// Another page that is opened has the keys, with the mouse and by the keyboard (a search's
/// result, or back to the page before). The queue's row is kept for the key that flips.
#[test]
fn a_page_that_is_opened_has_the_keys() {
    let _loop = crate::controller::test_loop::take();
    for size in SIZES {
        let both = Both::new("nexus-queue-route", size, "ABC", 0);
        both.click_row(1);
        super::page_opened(&both.shown.ctl.ui);
        assert_eq!(both.ring(), None, "{size:?}: with the mouse");
        both.shown.key(Key::F6);
        assert_eq!(both.ring().as_deref(), Some("B"), "{size:?}");
        super::page_opened(&both.shown.ctl.ui);
        assert_eq!(both.ring(), None, "{size:?}: by a key");
        for key in [Key::DownArrow, Key::Return, Key::Delete] { both.shown.key(key); }
        assert_eq!((both.coming().as_str(), both.page_did()), ("ABC", vec!["move 1".to_string(), "play".into(), "remove".into()]), "{size:?}");
        both.shown.key(Key::Tab);
        assert_eq!(both.ring().as_deref(), Some("B"), "{size:?}: back to the row");
    }
}

/// Ctrl+A lights the page's songs: Delete is then for those.
#[test]
fn ctrl_a_gives_the_page_the_keys() {
    let _loop = crate::controller::test_loop::take();
    for size in SIZES {
        let both = Both::new("nexus-queue-all", size, "ABC", 0);
        both.click_row(1);
        let window = both.shown.ctl.ui.window();
        window.dispatch_event(WindowEvent::KeyPressed { text: Key::Control.into() });
        both.shown.key("a");
        window.dispatch_event(WindowEvent::KeyReleased { text: Key::Control.into() });
        both.shown.key(Key::Delete);
        assert_eq!((both.coming().as_str(), both.page_did()), ("ABC", vec!["all".to_string(), "remove".into()]), "{size:?}");
    }
}

/// The ring's song gone by something else than Delete here: no row, so that the next Delete
/// takes nothing. (Shuffle switched off, with the song before the one that plays.)
#[test]
fn a_song_that_goes_by_itself_leaves_no_ring() {
    let _loop = crate::controller::test_loop::take();
    for size in SIZES {
        let both = Both::new("nexus-queue-unshuffled", size, "ABCDE", 0);
        both.click_row(1);
        {
            let mut pb = both.shown.ctl.playback.borrow_mut();
            pb.order = vec![2, 0, 1, 3, 4, 5];
            pb.cursor = 1;
        }
        both.shown.ctl.sync_queue();
        both.shown.settle();
        assert_eq!((both.coming().as_str(), both.ring()), ("ACDE", None), "{size:?}");
        both.shown.key(Key::Delete);
        assert_eq!((both.coming().as_str(), both.page_did()), ("ACDE", vec![]), "{size:?}");
        both.shown.key(Key::DownArrow);
        assert_eq!(both.ring().as_deref(), Some("A"), "{size:?}");
        // After Delete here it keeps its place, for the next; the last goes to the one before.
        for left in ["CDE", "DE", "E", ""] {
            both.shown.key(Key::Delete);
            assert_eq!(both.coming(), left, "{size:?}");
            assert_eq!(both.ring(), left.chars().next().map(String::from), "{size:?}");
        }
    }
}

/// The key that flips, with nothing clicked: as it was.
#[test]
fn the_key_that_flips_does_as_before() {
    let _loop = crate::controller::test_loop::take();
    for (size, flip) in SIZES.into_iter().zip([Key::Tab, Key::F6]) {
        let both = Both::new("nexus-queue-flip", size, "ABC", 0);
        both.shown.key(Key::DownArrow);
        both.shown.key(Key::Delete);
        assert_eq!(both.page_did(), ["move 1", "remove"], "{size:?}");
        both.shown.key(flip);
        assert_eq!(both.ring().as_deref(), Some("A"), "{size:?}");
        both.shown.key(Key::DownArrow);
        both.shown.key(Key::Delete);
        assert_eq!((both.coming().as_str(), both.ring().as_deref(), both.page_did()), ("AC", Some("C"), vec![]), "{size:?}");
        both.shown.key(flip);
        both.shown.key(Key::Delete);
        assert_eq!((both.coming().as_str(), both.page_did()), ("AC", vec!["remove".to_string()]), "{size:?}");
    }
}

/// Real presses come by winit, as real keys do.
#[test]
fn every_real_press_is_asked_about_first() {
    let source = include_str!("../nexus/signin.rs");
    let hook = source.split("on_winit_window_event").nth(1).unwrap();
    assert!(hook[..hook.find("EventResult::Propagate").unwrap()].contains("keyboard::press_comes("));
}

/// C102 fix round 1, MUST 5: a queue song's menu left open while the song that plays ends (or
/// Ctrl+Right) acts on the song it was opened on. "Remove from queue" takes that song from
/// where it is now; if it has come on, or the queue was changed under the menu, nothing is
/// taken and the person is told. "Play next" and "Add to queue" were always the song's own.
/// On 1f96b373 the menu removed the song now in the old place: the neighbour.
#[test]
fn a_queue_song_s_menu_acts_on_that_song_after_the_queue_plays_on() {
    let _loop = crate::controller::test_loop::take();
    let changed = "The queue changed. Check it and try again.";
    let toast = |both: &Both| {
        let toast = both.shown.ctl.ui.global::<ui::Toast>();
        let said = toast.get_visible().then(|| toast.get_text().to_string());
        toast.set_visible(false);
        said
    };
    for size in SIZES {
        // Opened on B, then A ends: B is taken, not C now in its old place.
        let both = Both::new("nexus-queue-menu-on", size, "ABCD", 0);
        let ctl = &both.shown.ctl;
        ctl.open_queue_menu(1, 0., 0.);
        both.plays_on();
        assert_eq!(both.coming(), "BCD", "{size:?}");
        ctl.act_on_menu("remove-queue");
        assert_eq!((both.coming().as_str(), toast(&both)), ("CD", None), "{size:?}: B opened on");

        // Opened on A, which then comes on: nothing is taken.
        let both = Both::new("nexus-queue-menu-came", size, "ABCD", 0);
        let ctl = &both.shown.ctl;
        ctl.open_queue_menu(0, 0., 0.);
        both.plays_on();
        ctl.act_on_menu("remove-queue");
        assert_eq!((both.coming().as_str(), toast(&both).as_deref()), ("BCD", Some(changed)), "{size:?}: A came on");

        // The queue changed under the menu (B taken by a key): C is still ahead, and is taken
        // (J6: the menu follows its song; until J6 nothing was taken).
        let both = Both::new("nexus-queue-menu-edit", size, "ABCD", 0);
        let ctl = &both.shown.ctl;
        ctl.open_queue_menu(2, 0., 0.);
        ctl.remove_upcoming_here(1);
        both.shown.settle();
        ctl.act_on_menu("remove-queue");
        assert_eq!((both.coming().as_str(), toast(&both)), ("AD", None), "{size:?}: changed under it");

        // "Add to queue" from a menu opened on C, after A ends: C is queued as a second copy.
        let both = Both::new("nexus-queue-menu-next", size, "ABCD", 0);
        let ctl = &both.shown.ctl;
        ctl.open_queue_menu(2, 0., 0.);
        both.plays_on();
        ctl.act_on_menu("add-queue");
        both.shown.settle();
        assert_eq!(both.coming(), "C|BCD", "{size:?}: add to queue");
    }
}

/// C102 fix round 1, item 4: a menu opened over a field or a panel that has the keyboard has
/// the keys before them. Ctrl+F, "Hour", right-click a suggestion: no letter, Backspace or
/// Delete edits the search behind the menu; Space and Left go to the player, as they do with
/// the keys at the window; Escape puts the menu away and leaves the suggestions, and only the
/// next Escape closes those. With Connect open and a row's menu beside it, Escape puts the menu
/// away first and the next one closes Connect. On a9ee69f2 Escape closed the suggestions and
/// Connect under the menu, and the letters, Backspace and Space edited the search.
#[test]
fn a_menu_over_a_field_or_a_panel_has_the_keys_before_them() {
    let _loop = crate::controller::test_loop::take();
    // Each miss is written down, so one run shows them all.
    let mut missed = Vec::new();
    let mut check = |what: String, ok: bool| if !ok { missed.push(what) };
    for size in SIZES {
        let both = Both::new("nexus-menu-over-field", size, "ABC", 0);
        let window = both.shown.ctl.ui.window();
        let (menu, search, app) = (both.shown.ctl.ui.global::<ui::Menu>(), both.shown.ctl.ui.global::<ui::Search>(), both.app());
        let weak = both.shown.ctl.ui.as_weak();
        menu.on_dismissed(move || weak.unwrap().global::<ui::Menu>().set_open(false));
        let weak = both.shown.ctl.ui.as_weak();
        let asked = Rc::new(RefCell::new(Vec::<String>::new()));
        let said = asked.clone();
        search.on_menu(move |at, _, _| {
            said.borrow_mut().push(format!("menu {at}"));
            weak.unwrap().global::<ui::Menu>().set_open(true);
        });
        let said = asked.clone();
        both.player().on_toggle(move || said.borrow_mut().push("toggle".into()));
        let said = asked.clone();
        both.player().on_seek_by(move |by| said.borrow_mut().push(format!("seek {by}")));
        window.dispatch_event(WindowEvent::KeyPressed { text: Key::Control.into() });
        both.shown.key("f");
        window.dispatch_event(WindowEvent::KeyReleased { text: Key::Control.into() });
        for letter in ["H", "o", "u", "r"] { both.shown.key(letter); }
        assert_eq!(app.get_search_text().as_str(), "Hour", "{size:?}: the search has the keys");
        let one = |title: &str| ui::Suggestion { kind: 2, title: title.into(), subtitle: "Song".into(), ..Default::default() };
        search.set_items(ModelRc::new(VecModel::from(vec![one("Hour Three"), one("Hour Four"), one("Hour One")])));
        search.set_open(true);
        both.shown.settle();
        let x = size.0 * 0.4;
        both.press(x, 146.0, PointerEventButton::Right);
        both.let_go(x, 146.0, PointerEventButton::Right);
        assert!(menu.get_open(), "{size:?}: no menu");
        let opened = asked.take();
        assert!(opened.len() == 1 && opened[0].starts_with("menu "), "{size:?}: {opened:?}");
        for key in [slint::SharedString::from("m"), Key::Backspace.into(), Key::Delete.into(), " ".into(), Key::LeftArrow.into()] {
            both.shown.key(key);
        }
        let seen = (app.get_search_text().to_string(), asked.take(), menu.get_open(), search.get_open());
        check(format!("{size:?}: a key went to the search behind the menu: {seen:?}"),
            seen == ("Hour".into(), vec!["toggle".to_string(), "seek -5".to_string()], true, true));
        // (Put back as it was, to see Escape on its own.)
        app.set_search_text("Hour".into());
        menu.set_open(true);
        search.set_open(true);
        both.shown.settle();
        both.shown.key(Key::Escape);
        let seen = (menu.get_open(), search.get_open());
        check(format!("{size:?}: Escape put away the wrong one: {seen:?}"), seen == (false, true));
        menu.set_open(false);
        both.shown.key(Key::Escape);
        let seen = (search.get_open(), app.get_search_text().to_string());
        check(format!("{size:?}: the next Escape: {seen:?}"), seen == (false, "Hour".into()));

        // Connect open, a row's menu beside it.
        let both = Both::new("nexus-menu-over-connect", size, "ABC", 0);
        let (menu, linked) = (both.shown.ctl.ui.global::<ui::Menu>(), both.shown.ctl.ui.global::<ui::Linked>());
        let weak = both.shown.ctl.ui.as_weak();
        menu.on_dismissed(move || weak.unwrap().global::<ui::Menu>().set_open(false));
        linked.set_open(true);
        both.shown.settle();
        menu.set_open(true);
        both.shown.settle();
        both.shown.key(Key::Escape);
        let seen = (menu.get_open(), linked.get_open());
        check(format!("{size:?}: Escape closed Connect under the menu: {seen:?}"), seen == (false, true));
        menu.set_open(false);
        linked.set_open(true);
        both.shown.key(Key::Escape);
        check(format!("{size:?}: the next Escape left Connect"), !linked.get_open());
    }
    assert!(missed.is_empty(), "{missed:#?}");
}

/// J6 (the lead's input of 16 Dec, 09:36, and its rulings): a queue song's menu follows the entry
/// it was opened on, by the entry's own number, wherever it has been moved and whatever else came
/// or went. It refuses only when the entry is gone, has come on since the menu was opened (an
/// entry that played and came back ahead by Back or Shuffle is the same entry), or the whole
/// queue was replaced. On e2eeed13 each of the first three changes below refused, and the menu
/// opened before Back took the song that had played.
#[test]
fn a_queue_song_s_menu_follows_its_entry() {
    let _loop = crate::controller::test_loop::take();
    let changed = "The queue changed. Check it and try again.";
    let toast = |both: &Both| {
        let toast = both.shown.ctl.ui.global::<ui::Toast>();
        let said = toast.get_visible().then(|| toast.get_text().to_string());
        toast.set_visible(false);
        said
    };
    let song = |title: &str| Song { id: format!("id-{title}"), title: title.into(), duration: 200, ..Default::default() };
    for size in SIZES {
        // Something put to play next ahead of it: C is still taken.
        let both = Both::new("nexus-queue-follow-next", size, "ABCD", 0);
        let ctl = &both.shown.ctl;
        ctl.open_queue_menu(2, 0., 0.);
        ctl.enqueue_here(vec![song("X")], true);
        both.shown.settle();
        assert_eq!(both.coming(), "X|ABCD", "{size:?}");
        ctl.act_on_menu("remove-queue");
        assert_eq!((both.coming().as_str(), toast(&both)), ("X|ABD", None), "{size:?}: after play next");

        // Moved, as a guest might move it to play next: still that song (ruling 1).
        let both = Both::new("nexus-queue-follow-moved", size, "ABCD", 0);
        let ctl = &both.shown.ctl;
        ctl.open_queue_menu(2, 0., 0.);
        ctl.move_upcoming_here(2, 0, true);
        both.shown.settle();
        assert_eq!(both.coming(), "C|ABD", "{size:?}");
        ctl.act_on_menu("remove-queue");
        assert_eq!((both.coming().as_str(), toast(&both)), ("ABD", None), "{size:?}: moved");

        // Two copies of one song: the copy the menu was opened on, when the other is taken.
        let both = Both::new("nexus-queue-follow-twin", size, "ABAC", 0);
        let ctl = &both.shown.ctl;
        ctl.open_queue_menu(2, 0., 0.);
        ctl.remove_upcoming_here(0);
        both.shown.settle();
        ctl.act_on_menu("remove-queue");
        assert_eq!((both.coming().as_str(), toast(&both)), ("BC", None), "{size:?}: twin");

        // Opened on B, which then plays, and Back brings it ahead again: the same entry, and it
        // has been on since the menu was opened, so nothing is taken (ruling 2).
        let both = Both::new("nexus-queue-follow-back", size, "ABCD", 0);
        let ctl = &both.shown.ctl;
        both.plays_on();
        ctl.open_queue_menu(0, 0., 0.);
        both.plays_on();
        both.goes_back();
        assert_eq!(both.coming(), "BCD", "{size:?}");
        ctl.act_on_menu("remove-queue");
        assert_eq!((both.coming().as_str(), toast(&both).as_deref()), ("BCD", Some(changed)), "{size:?}: came back");

        // A menu opened on it after it came back is its own: B is taken.
        ctl.open_queue_menu(0, 0., 0.);
        ctl.act_on_menu("remove-queue");
        assert_eq!((both.coming().as_str(), toast(&both)), ("CD", None), "{size:?}: opened after");

        // The whole queue replaced, even by one with the same songs: nothing is taken.
        let both = Both::new("nexus-queue-follow-whole", size, "ABCD", 0);
        let ctl = &both.shown.ctl;
        ctl.open_queue_menu(1, 0., 0.);
        ctl.replace_queue_at(["P", "A", "B", "C", "D"].map(song).to_vec(), 0, 0.0, 0, "");
        both.shown.settle();
        ctl.act_on_menu("remove-queue");
        assert_eq!((both.coming().as_str(), toast(&both).as_deref()), ("ABCD", Some(changed)), "{size:?}: replaced");
    }
}

/// J6: the keys know two copies of one song apart, by each entry's own number. On e2eeed13 the
/// ring was lost when the other copy was taken, and stayed in the old place when the two copies
/// changed places, leaving the copy that was moved.
#[test]
fn the_ring_knows_two_copies_of_a_song_apart() {
    let _loop = crate::controller::test_loop::take();
    for size in SIZES {
        let both = Both::new("nexus-queue-twins", size, "AAB", 0);
        both.click_row(1);
        both.shown.ctl.remove_upcoming_here(0);
        both.shown.settle();
        assert_eq!((both.coming().as_str(), both.ring().as_deref(), both.ring_row()), ("AB", Some("A"), 0), "{size:?}: the other copy taken");
        both.shown.key(Key::Delete);
        assert_eq!(both.coming(), "B", "{size:?}");

        let both = Both::new("nexus-queue-twins-moved", size, "ABA", 0);
        both.click_row(0);
        both.alt(Key::DownArrow);
        both.alt(Key::DownArrow);
        assert_eq!((both.coming().as_str(), both.ring_row()), ("BAA", 2), "{size:?}: moved past its twin");
    }
}
