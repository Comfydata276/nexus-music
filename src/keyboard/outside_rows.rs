//! OUTSIDE-ROWS-MENU: right-clicking an outside album or artist row on Search's All tab
//! (`OutsideColumn`) goes through `View.card-menu`, matching the cards on the Albums and Artists
//! tabs, and the opened menu stays inside the minimum 820x560 window.

use std::cell::RefCell;
use std::rc::Rc;

use nexus_core::nexus::asks;
use slint::{ComponentHandle, Model};
use slint::platform::{PointerEventButton, WindowEvent};
use slint::private_unstable_api::re_exports::{
    AccessibleStringProperty, ItemRc, LogicalRect, WindowInner,
};

use super::tests::Shown;
use crate::asks::scene;
use crate::controller::Route;
use crate::pages::{PageData, beyond};
use crate::ui;

fn find_rect(item: &ItemRc, match_label: &dyn Fn(&str) -> bool) -> Option<LogicalRect> {
    if !item.is_visible() {
        return None;
    }
    if item
        .accessible_string_property(AccessibleStringProperty::Label)
        .is_some_and(|name| match_label(name.as_str()))
        && item.geometry().size.width > 0.0
        && item.geometry().size.height > 0.0
    {
        let own = item.geometry();
        return Some(LogicalRect::new(item.map_to_window(own.origin), own.size));
    }
    let mut child = item.first_child();
    while let Some(at) = child {
        if let Some(found) = find_rect(&at, match_label) {
            return Some(found);
        }
        child = at.next_sibling();
    }
    None
}

fn item_rect(shown: &Shown, match_label: &dyn Fn(&str) -> bool) -> Option<LogicalRect> {
    shown.settle();
    let root = WindowInner::from_pub(shown.ctl.ui.window()).window_item_rc().unwrap();
    find_rect(&root, match_label)
}

fn right_click(shown: &Shown, x: f32, y: f32) {
    let (position, button) = (slint::LogicalPosition::new(x, y), PointerEventButton::Right);
    shown.ctl.ui.window().dispatch_event(WindowEvent::PointerPressed { position, button });
    shown.ctl.ui.window().dispatch_event(WindowEvent::PointerReleased { position, button });
    shown.settle();
}

fn search_all_with_outside_rows(name: &str) -> (Shown, Rc<RefCell<Vec<(ui::CardKind, String)>>>) {
    let shown = Shown::new(name, 820.0, 560.0);
    let calls = Rc::new(RefCell::new(Vec::new()));
    let seen = calls.clone();
    let ctl = Rc::downgrade(&shown.ctl);
    shown.ctl.ui.global::<ui::View>().on_card_menu(move |card, x, y| {
        seen.borrow_mut().push((card.kind, card.id.to_string()));
        if let Some(ctl) = ctl.upgrade() {
            ctl.open_card_menu(&card, x, y);
        }
    });
    let found = asks::Found {
        looked: true,
        albums: vec![scene::album(9, "Rain")],
        artists: vec![scene::artist(5, "Saffron Pylon")],
        ..Default::default()
    };
    let data = beyond::searched(&PageData::default(), scene::ON, Ok(found), None);
    shown.ctl.navigate_with(Route::Search("Rain".into()), Some(data));
    shown.settle();
    (shown, calls)
}

/// Right-clicking an outside album row in `OutsideColumn` on Search's All tab opens the same
/// outside-album menu as the Albums tab, and the menu stays inside an 820x560 window.
#[test]
fn outside_album_row_on_search_all_opens_outside_menu_inside_820x560() {
    let _loop = crate::controller::test_loop::take();
    let (shown, calls) = search_all_with_outside_rows("outside-rows-album-menu");

    let row = item_rect(&shown, &|label| label.starts_with("Rain, "))
        .expect("outside album row missing on Search All at 820x560");
    assert!(
        row.origin.x >= 0.0
            && row.origin.x + row.size.width <= 820.0
            && row.origin.y >= 0.0
            && row.origin.y + row.size.height <= 560.0,
        "outside album row out of 820x560 viewport: {row:?}",
    );

    // Click the row body, clear of the + button at its right edge.
    let click_x = row.origin.x + (row.size.width - 40.0) / 2.0;
    right_click(&shown, click_x, row.center().y);

    assert_eq!(
        *calls.borrow(),
        vec![(ui::CardKind::Request, scene::mbid(9).as_str().to_string())],
        "right-clicking an outside album row on Search All did not invoke View.card-menu",
    );
    let menu = shown.ctl.ui.global::<ui::Menu>();
    assert!(menu.get_open(), "outside album menu did not open");
    let labels: Vec<String> = menu.get_entries().iter().map(|entry| entry.label.to_string()).collect();
    assert_eq!(labels, ["Request album", "Open album", "Go to artist"]);

    for label in ["Request album", "Open album", "Go to artist"] {
        let entry = item_rect(&shown, &|name| name == label)
            .unwrap_or_else(|| panic!("menu entry {label:?} missing at 820x560"));
        assert!(
            entry.origin.x >= 0.0
                && entry.origin.x + entry.size.width <= 820.0
                && entry.origin.y >= 0.0
                && entry.origin.y + entry.size.height <= 560.0,
            "menu entry {label:?} fell outside 820x560 window: {entry:?}",
        );
    }
}

/// Right-clicking an outside artist row in `OutsideColumn` on Search's All tab calls
/// `View.card-menu` just as cards on the Artists tab do, and leaves no menu open (outside
/// artists have no menu today).
#[test]
fn outside_artist_row_on_search_all_calls_card_menu_without_opening_a_menu() {
    let _loop = crate::controller::test_loop::take();
    let (shown, calls) = search_all_with_outside_rows("outside-rows-artist-menu");

    let row = item_rect(&shown, &|label| label.starts_with("Saffron Pylon, "))
        .expect("outside artist row missing on Search All at 820x560");
    assert!(
        row.origin.x >= 0.0
            && row.origin.x + row.size.width <= 820.0
            && row.origin.y >= 0.0
            && row.origin.y + row.size.height <= 560.0,
        "outside artist row out of 820x560 viewport: {row:?}",
    );

    right_click(&shown, row.center().x, row.center().y);

    assert_eq!(
        *calls.borrow(),
        vec![(ui::CardKind::OutsideArtist, scene::mbid(5).as_str().to_string())],
        "right-clicking an outside artist row on Search All did not invoke View.card-menu",
    );
    assert!(
        !shown.ctl.ui.global::<ui::Menu>().get_open(),
        "outside artist row must not open a menu (matches Artists tab)",
    );
}
