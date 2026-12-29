//! WIN-MENUS item 3: submenus open beside the parent menu on hover, click and keyboard Right,
//! stay inside 820x560 and 1143x746 (flipping left or shifting up when needed), close on moving
//! to another parent row or Left / Escape, and never show a Back panel.

use slint::ComponentHandle;
use slint::platform::WindowEvent;
use slint::private_unstable_api::re_exports::{
    AccessibleStringProperty, ItemRc, LogicalRect, WindowInner,
};

use super::tests::Shown;
use crate::subsonic::{Credit, Playlist, Song};

fn find_rect(item: &ItemRc, label: &str) -> Option<LogicalRect> {
    if !item.is_visible() {
        return None;
    }
    if item
        .accessible_string_property(AccessibleStringProperty::Label)
        .is_some_and(|name| name == label)
        && item.geometry().size.width > 0.0
        && item.geometry().size.height > 0.0
    {
        let own = item.geometry();
        return Some(LogicalRect::new(item.map_to_window(own.origin), own.size));
    }
    let mut child = item.first_child();
    while let Some(at) = child {
        if let Some(found) = find_rect(&at, label) {
            return Some(found);
        }
        child = at.next_sibling();
    }
    None
}

fn label_rect(shown: &Shown, label: &str) -> Option<LogicalRect> {
    shown.settle();
    let root = WindowInner::from_pub(shown.ctl.ui.window()).window_item_rc().unwrap();
    find_rect(&root, label)
}

fn move_to(shown: &Shown, x: f32, y: f32) {
    shown
        .ctl
        .ui
        .window()
        .dispatch_event(WindowEvent::PointerMoved { position: slint::LogicalPosition::new(x, y) });
    shown.settle();
}

fn multi_artist_song() -> Song {
    Song {
        id: "song:recording:one".into(),
        title: "Shade".into(),
        artist: "Birch & Acacia".into(),
        artists: vec![
            Credit { id: "birch".into(), name: "Birch".into() },
            Credit { id: "acacia".into(), name: "Acacia".into() },
        ],
        album: "Rain".into(),
        album_id: "alb1".into(),
        size: 700,
        duration: 240,
        ..Default::default()
    }
}

/// Hovering "Add to playlist" in an open song menu opens its submenu beside the parent at
/// 820x560 while keeping the parent visible and showing no Back row.
#[test]
fn hovering_a_submenu_row_opens_submenu_beside_parent_at_820x560() {
    let _loop = crate::controller::test_loop::take();
    let shown = Shown::new("submenu-hover-820", 820.0, 560.0);
    shown.ctl.wire_actions();
    shown.ctl.playlists.borrow_mut().push(Playlist {
        id: "pl1".into(),
        name: "Road".into(),
        ..Default::default()
    });
    shown.ctl.open_song_menu(multi_artist_song(), 140.0, 120.0);
    shown.settle();

    let add_row = label_rect(&shown, "Add to playlist").expect("Add to playlist row missing");
    move_to(&shown, add_row.center().x, add_row.center().y);

    let new_pl = label_rect(&shown, "New playlist")
        .expect("hovering Add to playlist did not open submenu with New playlist");
    let road = label_rect(&shown, "Road")
        .expect("hovering Add to playlist did not list playlist Road");
    assert!(label_rect(&shown, "Add to playlist").is_some(), "parent row must stay visible");
    assert!(label_rect(&shown, "Back").is_none(), "Back row must never appear");
    assert!(
        new_pl.origin.x >= add_row.origin.x + add_row.size.width - 10.0,
        "submenu must sit to the right of parent when room allows: parent={add_row:?} sub={new_pl:?}",
    );
    for rect in [new_pl, road] {
        assert!(
            rect.origin.x >= 0.0
                && rect.origin.x + rect.size.width <= 820.0
                && rect.origin.y >= 0.0
                && rect.origin.y + rect.size.height <= 560.0,
            "submenu row fell outside 820x560: {rect:?}",
        );
    }
}
