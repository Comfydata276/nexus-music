//! WC-1h (WC-GAP): in `ArtistLinks`, a multi-performer line's first artist must begin at the
//! same x as a single-performer line (no 4 px empty-text shift), and each following artist must
//! begin after the full measured prefix including its separator.

use slint::{ComponentHandle, ModelRc, VecModel};
use slint::private_unstable_api::re_exports::{
    AccessibleStringProperty, ItemRc, LogicalRect, WindowInner,
};

use super::tests::Shown;
use crate::subsonic::{Credit, Song};
use crate::ui;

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

/// WC-1h: in a tracklist at 1143x746, the first performer ("Birch") of "Birch & Acacia" begins at
/// the same x as a one-performer link ("Alder") within 0.5 px, and "Acacia" begins at Birch's x
/// plus the measured width of "Birch & ".
#[test]
fn multi_performer_first_artist_aligns_with_single_performer_and_keeps_separator_gap() {
    let _loop = crate::controller::test_loop::take();
    let shown = Shown::new("artist-links-gap", 1143.0, 746.0);

    let solo = Song {
        id: "s-solo".into(),
        title: "Pier Solo".into(),
        artist: "Alder".into(),
        artist_id: "ar-alder".into(),
        artists: vec![Credit { id: "ar-alder".into(), name: "Alder".into(), ..Default::default() }],
        size: 700,
        duration: 200,
        ..Default::default()
    };
    let duet = Song {
        id: "s-duet".into(),
        title: "Pier Duet".into(),
        artist: "Birch & Acacia".into(),
        artist_id: "ar-birch".into(),
        artists: vec![
            Credit { id: "ar-birch".into(), name: "Birch".into(), ..Default::default() },
            Credit { id: "ar-acacia".into(), name: "Acacia".into(), ..Default::default() },
        ],
        size: 700,
        duration: 200,
        ..Default::default()
    };
    let prefix_probe = Song {
        id: "s-probe".into(),
        title: "Pier Probe".into(),
        artist: "Birch & ".into(),
        artist_id: "ar-probe".into(),
        size: 700,
        duration: 200,
        ..Default::default()
    };

    let (app, view) = (shown.ctl.ui.global::<ui::App>(), shown.ctl.ui.global::<ui::View>());
    let rows = vec![
        shown.ctl.track_row(&solo),
        shown.ctl.track_row(&duet),
        shown.ctl.track_row(&prefix_probe),
    ];
    view.set_tracks(ModelRc::new(VecModel::from(rows)));
    view.set_label("Album".into());
    view.set_title("Pier Hall".into());
    view.set_meta("3 songs".into());
    view.set_loading(false);
    app.set_route("album/pier".into());
    app.set_page(ui::Page::Tracklist);
    shown.settle();

    let solo_rect = label_rect(&shown, "Alder").expect("one-performer link Alder missing");
    let birch_rect = label_rect(&shown, "Birch").expect("first performer link Birch missing");
    let acacia_rect = label_rect(&shown, "Acacia").expect("second performer link Acacia missing");
    let prefix_rect = label_rect(&shown, "Birch & ").expect("prefix probe link 'Birch & ' missing");

    assert!(
        (birch_rect.origin.x - solo_rect.origin.x).abs() <= 0.5,
        "first performer Birch ({}) must start at the same x as one-performer Alder ({})",
        birch_rect.origin.x,
        solo_rect.origin.x,
    );
    let expected_acacia_x = birch_rect.origin.x + prefix_rect.size.width;
    assert!(
        (acacia_rect.origin.x - expected_acacia_x).abs() <= 0.5,
        "second performer Acacia ({}) must start at Birch x ({}) + measured 'Birch & ' width ({}) = {expected_acacia_x}",
        acacia_rect.origin.x,
        birch_rect.origin.x,
        prefix_rect.size.width,
    );
    assert!(
        acacia_rect.origin.x > birch_rect.origin.x + birch_rect.size.width,
        "Acacia ({}) must begin after Birch's end ({}) with separator room",
        acacia_rect.origin.x,
        birch_rect.origin.x + birch_rect.size.width,
    );
}
