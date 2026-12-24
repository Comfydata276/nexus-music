//! The name a button shows while the pointer rests on it, when a press changes that name
//! (WIN-FIX5): its box is as wide as the words, and all of it is in the window.

use std::time::{Duration, Instant};

use slint::platform::WindowEvent;
use slint::private_unstable_api::re_exports::{
    AccessibleStringProperty, ComplexText, ItemRc, LogicalRect, SimpleText, WindowInner, WindowKind,
};
use slint::{ComponentHandle, Model};

use super::tests::Shown;
use crate::ui;

type Picture = slint::SharedPixelBuffer<slint::Rgba8Pixel>;

const SIZES: [(f32, f32); 2] = [(1143.0, 746.0), (820.0, 560.0)];
/// A place with nothing to point at.
const NOWHERE: (f32, f32) = (4.0, 300.0);

fn written(item: &ItemRc) -> Option<String> {
    item.downcast::<ComplexText>().map(|text| text.as_pin_ref().text().to_string())
        .or_else(|| item.downcast::<SimpleText>().map(|text| text.as_pin_ref().text().to_string()))
        .filter(|text| !text.is_empty())
}

fn find<T>(item: &ItemRc, what: &impl Fn(&ItemRc) -> Option<T>) -> Option<T> {
    if let Some(found) = what(item) {
        return Some(found);
    }
    let mut child = item.first_child();
    while let Some(at) = child {
        if let Some(found) = find(&at, what) {
            return Some(found);
        }
        child = at.next_sibling();
    }
    None
}

fn placed(item: &ItemRc) -> LogicalRect {
    let own = item.geometry();
    LogicalRect::new(item.map_to_window(own.origin), own.size)
}

/// The middle of the button that a screen reader calls this.
#[track_caller]
fn button(shown: &Shown, label: &str) -> (f32, f32) {
    shown.settle();
    let window = WindowInner::from_pub(shown.ctl.ui.window());
    let at = find(&window.window_item_rc().unwrap(), &|item| {
        let named = item.accessible_string_property(AccessibleStringProperty::Label).is_some_and(|name| name == label);
        (named && item.is_visible() && item.geometry().size.width > 0.0).then(|| placed(item).center())
    });
    let at = at.unwrap_or_else(|| panic!("no button {label:?}"));
    (at.x, at.y)
}

fn point_at(shown: &Shown, (x, y): (f32, f32)) {
    shown.ctl.ui.window().dispatch_event(WindowEvent::PointerMoved { position: slint::LogicalPosition::new(x, y) });
    shown.settle();
}

/// The pointer stays where it is. A name takes half a second to come.
fn rest(shown: &Shown, millis: u64) {
    let until = Instant::now() + Duration::from_millis(millis);
    while Instant::now() < until {
        std::thread::sleep(Duration::from_millis(20));
        shown.settle();
    }
}

/// The name that is up: its words, and where they and the box round them are, the one against the
/// other.
fn name_up(shown: &Shown) -> Option<(String, LogicalRect, LogicalRect)> {
    fn look(item: &ItemRc, around: LogicalRect) -> Option<(String, LogicalRect, LogicalRect)> {
        if let Some(words) = written(item) {
            return Some((words, placed(item), around));
        }
        let mut child = item.first_child();
        while let Some(at) = child {
            if let Some(found) = look(&at, placed(item)) {
                return Some(found);
            }
            child = at.next_sibling();
        }
        None
    }
    let window = WindowInner::from_pub(shown.ctl.ui.window());
    let popup = window.active_popups().iter().find(|popup| matches!(popup.window_kind, WindowKind::ToolTip))
        .map(|popup| popup.component.clone())?;
    look(&ItemRc::new_root(popup), LogicalRect::default())
}

/// It says this, inside its box, with the same room on both sides. `snug`: and the box is no wider
/// than the words ask. (A name that gets shorter keeps the box it had.) How wide the box is.
#[track_caller]
fn fits(shown: &Shown, says: &str, snug: bool, width: f32) -> f32 {
    let (words, text, around) = name_up(shown).unwrap_or_else(|| panic!("{says:?}: no name is up, so this shows nothing"));
    assert_eq!(words, says);
    let (left, right) = (text.min_x() - around.min_x(), around.max_x() - text.max_x());
    assert!(left >= 9.0 && right >= 9.0, "{says:?} at {width}: over the edge of its box, {text:?} in {around:?}");
    assert!((left - right).abs() <= 1.0, "{says:?} at {width}: not in the middle, {left} and {right}");
    assert!(!snug || left <= 11.0, "{says:?} at {width}: the box is wider than its words, {left} on each side");
    around.size.width
}

/// How many columns of the window differ between two pictures of it.
fn columns_that_differ(one: &Picture, other: &Picture) -> usize {
    assert_eq!((one.width(), one.height()), (other.width(), other.height()));
    let wide = one.width() as usize;
    let mut differs = vec![false; wide];
    for (at, (a, b)) in one.as_slice().iter().zip(other.as_slice()).enumerate() {
        differs[at % wide] |= a != b;
    }
    differs.into_iter().filter(|differs| *differs).count()
}

const REPEAT: [&str; 3] = ["Repeat", "Repeat one", "Turn off repeat"];

fn press_with_the_name_up(shown: &Shown, at: (f32, f32), width: f32, names: &[(&str, bool)], picture: &str) {
    point_at(shown, NOWHERE);
    point_at(shown, at);
    rest(shown, 700);
    for (nth, (name, snug)) in names.iter().enumerate() {
        if nth > 0 {
            shown.click(at.0, at.1);
            shown.settle();
        }
        shown.picture(&format!("name-{picture}-{width}-{nth}"));
        fits(shown, name, *snug, width);
    }
    point_at(shown, NOWHERE);
    assert!(name_up(shown).is_none());
}

/// The PC's own bar and the Jam's: Repeat pressed three times round with its name up, begun at
/// each of the three.
#[test]
fn repeats_name_fits_its_box_after_every_press() {
    let _loop = crate::controller::test_loop::take();
    for size in SIZES {
        for jam in [false, true] {
            let shown = Shown::new("nexus-name-repeat", size.0, size.1);
            let (player, guest) = (shown.ctl.ui.global::<ui::Player>(), shown.ctl.ui.global::<ui::Guest>());
            player.set_has_track(true);
            let ui = shown.ctl.ui.as_weak();
            player.on_cycle_repeat(move || {
                let ui = ui.unwrap();
                let player = ui.global::<ui::Player>();
                player.set_repeat((player.get_repeat() + 1) % 3);
            });
            let ui = shown.ctl.ui.as_weak();
            guest.on_cycle_repeat(move || {
                let ui = ui.unwrap();
                let guest = ui.global::<ui::Guest>();
                guest.set_repeat((guest.get_repeat() + 1) % 3);
            });
            if jam {
                guest.set_offered(true);
                guest.set_stage(2);
                guest.set_has_song(true);
                guest.set_can_repeat(2);
            }
            for first in 0..3 {
                player.set_repeat(first as i32);
                guest.set_repeat(first as i32);
                let at = button(&shown, REPEAT[first]);
                // It is snug for as long as no name was longer than the one it came up with.
                let names: Vec<_> = (0..4).map(|step| {
                    let name = REPEAT[(first + step) % 3];
                    (name, name.len() >= REPEAT[first].len())
                }).collect();
                press_with_the_name_up(&shown, at, size.0, &names, &format!("{}{first}", if jam { "jam" } else { "own" }));
            }
        }
    }
}

/// A list of songs with the first one's title given.
fn a_list(shown: &Shown, first: &str) {
    let app = shown.ctl.ui.global::<ui::App>();
    app.set_queue_open(false);
    app.set_page(ui::Page::Tracklist);
    let view = shown.ctl.ui.global::<ui::View>();
    shown.ctl.apply_page(crate::pages::PageData { title: "Glasswork".into(), ..Default::default() }, 0.0);
    view.set_loading(false);
    view.set_show_number(true);
    let songs = (0..5).map(|nth| {
        let title = if nth == 0 { first.to_string() } else { format!("Song {nth}") };
        ui::Track { id: format!("{nth}").into(), title: title.into(), progress: -1.0, ..Default::default() }
    });
    view.set_tracks(slint::ModelRc::new(slint::VecModel::from_iter(songs)));
    shown.settle();
}

/// The heart of a song in a list stands near the window's right edge, and what it says gets much
/// longer: the box goes to the left, not out of the window.
#[test]
fn a_name_that_gets_longer_at_the_windows_edge_stays_in_the_window() {
    let _loop = crate::controller::test_loop::take();
    const LIKED: &str = "Remove from Liked songs (not saved yet)";
    for (width, height) in SIZES {
        let shown = Shown::new("nexus-name-edge", width, height);
        a_list(&shown, "Song 0");
        let view = shown.ctl.ui.global::<ui::View>();
        let tracks = view.get_tracks();
        let like = |liked: bool| {
            let mut track = tracks.row_data(0).expect("the list is there");
            (track.starred, track.star_pending) = (liked, liked);
            tracks.set_row_data(0, track);
            shown.settle();
        };
        let at = button(&shown, "Add to Liked songs");
        // As it looks with the longer name and no box yet.
        point_at(&shown, NOWHERE);
        like(true);
        point_at(&shown, at);
        rest(&shown, 300);
        assert!(name_up(&shown).is_none(), "too late for this to show anything");
        let bare = shown.ctl.ui.window().take_snapshot().unwrap();
        point_at(&shown, NOWHERE);
        like(false);
        point_at(&shown, at);
        rest(&shown, 700);
        fits(&shown, "Add to Liked songs", true, width);
        like(true);
        shown.picture(&format!("name-edge-{width}"));
        let long = fits(&shown, LIKED, true, width);
        assert!(at.0 + long > width, "{width}: not at the edge, so this shows nothing");
        let seen = columns_that_differ(&bare, &shown.ctl.ui.window().take_snapshot().unwrap());
        assert!(seen as f32 >= long - 1.0, "{width}: {seen} of its {long} are in the window");
    }
}

/// A name wider than the whole window begins at the window's left edge and loses its end, not its
/// beginning, as it always did.
#[test]
fn a_name_wider_than_the_window_shows_its_beginning() {
    let _loop = crate::controller::test_loop::take();
    for (width, height) in SIZES {
        let shown = Shown::new("nexus-name-endless", width, height);
        let title = "Glass Lantern on a very long winter night ".repeat(8);
        a_list(&shown, &title);
        point_at(&shown, button(&shown, "Add to Liked songs"));
        let play = button(&shown, &format!("Play {title}"));
        point_at(&shown, play);
        rest(&shown, 700);
        shown.picture(&format!("name-endless-{width}"));
        let (words, text, around) = name_up(&shown).expect("no name is up, so this shows nothing");
        assert_eq!(words, format!("Play {title}"));
        assert!(around.size.width > width, "{width}: not that wide, so this shows nothing");
        assert!(around.min_x() == 0.0 && text.min_x() >= 9.0, "{width}: its beginning is out of the window, {text:?} in {around:?}");
    }
}
