//! WIN-FIX-11: on a playlist's Recommended rows (`OfferRow` with `own == true`), the `+` add
//! button is hidden in Offline mode and while the server can't be reached, at both 820x560 and
//! 1143x746, and returns when online again.

use slint::{ComponentHandle, ModelRc, VecModel};
use slint::private_unstable_api::re_exports::{
    AccessibleStringProperty, ItemRc, LogicalRect, WindowInner,
};

use super::tests::Shown;
use crate::ui;

fn find_rect(item: &ItemRc, label: &str, in_sight: bool) -> Option<LogicalRect> {
    if in_sight && !item.is_visible() {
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
        if let Some(found) = find_rect(&at, label, in_sight) {
            return Some(found);
        }
        child = at.next_sibling();
    }
    None
}

fn label_rect(shown: &Shown, label: &str) -> Option<LogicalRect> {
    shown.settle();
    let root = WindowInner::from_pub(shown.ctl.ui.window()).window_item_rc().unwrap();
    find_rect(&root, label, true)
}

/// Scrolls the page until the Recommended row is in the middle of the window: at 820x560 it
/// starts below the fold, and what is scrolled away is not "visible".
fn bring_into_sight(shown: &Shown, label: &str, height: f32) {
    shown.settle();
    let root = WindowInner::from_pub(shown.ctl.ui.window()).window_item_rc().unwrap();
    let at = find_rect(&root, label, false).unwrap_or_else(|| panic!("{label:?} is not on the page at all"));
    let view = shown.ctl.ui.global::<ui::View>();
    view.set_scroll_y((view.get_scroll_y() + height / 2.0 - at.center().y).min(0.0));
    shown.settle();
}

#[test]
fn fix11_recommended_add_button_hidden_offline_at_820_and_1143() {
    let _loop = crate::controller::test_loop::take();
    for (width, height) in [(820.0_f32, 560.0_f32), (1143.0, 746.0)] {
        let shown = Shown::new(&format!("recommended-offline-{}", width as u32), width, height);
        let (app, view) = (shown.ctl.ui.global::<ui::App>(), shown.ctl.ui.global::<ui::View>());
        view.set_label("Playlist".into());
        view.set_title("Test Playlist".into());
        view.set_meta("1 song".into());
        view.set_loading(false);
        view.set_tracks(ModelRc::new(VecModel::from(vec![ui::Track {
            id: "alder".into(),
            title: "Alder".into(),
            artist: "Wren".into(),
            ..Default::default()
        }])));
        view.set_offers_heading("Recommended".into());
        view.set_offers_note("Based on what's in this playlist.".into());
        view.set_offers(ModelRc::new(VecModel::from(vec![
            ui::Offer {
                title: "Fern".into(),
                artist: "Wren".into(),
                about: "Meadow".into(),
                song: "fern".into(),
                unavailable: false,
                ..Default::default()
            },
            ui::Offer {
                title: "Gorse".into(),
                artist: "Wren".into(),
                about: "Hill".into(),
                song: "gorse".into(),
                unavailable: true,
                ..Default::default()
            },
        ])));
        app.set_route("playlist/p".into());
        app.set_page(ui::Page::Tracklist);
        app.set_offline(false);
        shown.settle();

        const ROW: &str = "Fern, Wren, Meadow";
        bring_into_sight(&shown, ROW, height);
        assert!(
            label_rect(&shown, ROW).is_some(),
            "{width}x{height}: the Recommended row is not in sight"
        );

        let online_add = label_rect(&shown, "Add to this playlist")
            .unwrap_or_else(|| panic!("{width}x{height}: '+' button missing online"));
        assert!(
            online_add.origin.x + online_add.size.width <= width,
            "{width}x{height}: '+' button clipped outside window: {online_add:?}"
        );

        app.set_offline(true);
        shown.settle();
        assert!(
            label_rect(&shown, ROW).is_some(),
            "{width}x{height}: the Recommended row must stay in sight offline"
        );
        assert!(
            label_rect(&shown, "Add to this playlist").is_none(),
            "{width}x{height}: '+' button on Recommended rows must be hidden when offline/unreachable"
        );

        app.set_offline(false);
        shown.settle();
        assert!(
            label_rect(&shown, ROW).is_some(),
            "{width}x{height}: the Recommended row must stay in sight when online again"
        );
        assert!(
            label_rect(&shown, "Add to this playlist").is_some(),
            "{width}x{height}: '+' button must return when online again"
        );
    }
}

#[test]
fn recommended_section_has_no_refresh_button_at_820_and_1143() {
    let _loop = crate::controller::test_loop::take();
    for (width, height) in [(820.0_f32, 560.0_f32), (1143.0, 746.0)] {
        let shown = Shown::new(&format!("recommended-no-refresh-{}", width as u32), width, height);
        let (app, view) = (shown.ctl.ui.global::<ui::App>(), shown.ctl.ui.global::<ui::View>());
        view.set_label("Playlist".into());
        view.set_title("Harbour Slate".into());
        view.set_meta("1 song".into());
        view.set_loading(false);
        view.set_tracks(ModelRc::new(VecModel::from(vec![ui::Track {
            id: "alder".into(),
            title: "Alder".into(),
            artist: "Wren".into(),
            ..Default::default()
        }])));
        view.set_offers_heading("Recommended".into());
        view.set_offers_note("Based on what's in this playlist.".into());
        view.set_offers(ModelRc::new(VecModel::from(vec![ui::Offer {
            title: "Fern".into(),
            artist: "Wren".into(),
            about: "Meadow".into(),
            song: "fern".into(),
            unavailable: false,
            ..Default::default()
        }])));
        app.set_route("playlist/p".into());
        app.set_page(ui::Page::Tracklist);
        app.set_offline(false);
        shown.settle();

        const ROW: &str = "Fern, Wren, Meadow";
        bring_into_sight(&shown, ROW, height);
        let row = label_rect(&shown, ROW)
            .unwrap_or_else(|| panic!("{width}x{height}: Recommended row missing"));
        assert!(
            row.origin.x >= 0.0 && row.origin.x + row.size.width <= width,
            "{width}x{height}: Recommended row clipped: {row:?}"
        );
        let add = label_rect(&shown, "Add to this playlist")
            .unwrap_or_else(|| panic!("{width}x{height}: '+' button missing"));
        assert!(
            add.origin.x + add.size.width <= width,
            "{width}x{height}: '+' button clipped: {add:?}"
        );
        let root = WindowInner::from_pub(shown.ctl.ui.window()).window_item_rc().unwrap();
        assert!(
            find_rect(&root, "Refresh", false).is_none(),
            "{width}x{height}: Recommended must offer no Refresh button"
        );
        assert!(
            label_rect(&shown, "Refresh").is_none(),
            "{width}x{height}: Recommended must show no Refresh button"
        );
    }
}
