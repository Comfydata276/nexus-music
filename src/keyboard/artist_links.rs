//! WC-1h (WC-GAP): in `ArtistLinks`, a multi-performer line's first artist must begin at the
//! same x as a single-performer line (no 4 px empty-text shift), and each following artist must
//! begin after the full measured prefix including its separator.

use std::cell::RefCell;
use std::rc::Rc;

use slint::{ComponentHandle, Model, ModelRc, VecModel};
use slint::platform::{PointerEventButton, WindowEvent};
use slint::private_unstable_api::re_exports::{
    AccessibleStringProperty, ItemRc, LogicalRect, WindowInner,
};

use super::tests::Shown;
use crate::pages::{OfferData, playlist_page};
use crate::subsonic::{Credit, Playlist, Song};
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

fn bring_into_sight(shown: &Shown, label: &str, height: f32) {
    shown.settle();
    let root = WindowInner::from_pub(shown.ctl.ui.window()).window_item_rc().unwrap();
    let at = find_rect(&root, label, false).unwrap_or_else(|| panic!("{label:?} is not on the page at all"));
    let view = shown.ctl.ui.global::<ui::View>();
    view.set_scroll_y((view.get_scroll_y() + height / 2.0 - at.center().y).min(0.0));
    shown.settle();
}

fn right_click(shown: &Shown, x: f32, y: f32) {
    let (position, button) = (slint::LogicalPosition::new(x, y), PointerEventButton::Right);
    shown.ctl.ui.window().dispatch_event(WindowEvent::PointerPressed { position, button });
    shown.ctl.ui.window().dispatch_event(WindowEvent::PointerReleased { position, button });
    shown.settle();
}

fn menu_labels(shown: &Shown) -> Vec<String> {
    let menu = shown.ctl.ui.global::<ui::Menu>();
    assert!(menu.get_open(), "expected context menu to be open");
    menu.get_entries().iter().map(|entry| entry.label.to_string()).collect()
}

fn close_menu(shown: &Shown) {
    shown.ctl.ui.global::<ui::Menu>().set_open(false);
    shown.settle();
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

/// WIN-NAME-MENU: right-clicking an artist's name (single artist or second performer of a duet)
/// or an album's name in a song row (`TrackRow`) opens the song's own context menu with the exact
/// same entries as right-clicking the title, without navigating; left-clicking still navigates.
#[test]
fn right_click_on_artist_and_album_names_opens_song_menu_without_navigating() {
    let _loop = crate::controller::test_loop::take();
    for (width, height) in [(1143.0_f32, 746.0_f32), (820.0, 560.0)] {
        let shown = Shown::new(&format!("name-menu-track-{}", width as u32), width, height);
        let navigated = Rc::new(RefCell::new(Vec::<String>::new()));
        let seen = navigated.clone();
        let view = shown.ctl.ui.global::<ui::View>();
        view.on_card_activated(move |card| seen.borrow_mut().push(card.id.to_string()));
        let ctl_weak = Rc::downgrade(&shown.ctl);
        view.on_track_menu(move |row, x, y| {
            if let Some(ctl) = ctl_weak.upgrade() {
                ctl.open_track_menu(row as usize, x, y);
            }
        });

        let solo = Song {
            id: "s-solo".into(),
            title: "Pier Solo".into(),
            artist: "Alder".into(),
            artist_id: "ar-alder".into(),
            artists: vec![Credit { id: "ar-alder".into(), name: "Alder".into(), ..Default::default() }],
            album: "Pier Album".into(),
            album_id: "al-pier".into(),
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
            album: "Duet Album".into(),
            album_id: "al-duet".into(),
            size: 700,
            duration: 200,
            ..Default::default()
        };

        let data = playlist_page(Playlist {
            id: "p".into(),
            name: "Pier Hall".into(),
            song_count: 2,
            songs: vec![solo, duet],
            ..Default::default()
        });
        let app = shown.ctl.ui.global::<ui::App>();
        app.set_queue_open(false);
        app.set_queue_over(false);
        view.set_tracks(shown.ctl.tracks_model.clone().into());
        shown.ctl.apply_page(data, 0.0);
        app.set_route("playlist/p".into());
        app.set_page(ui::Page::Tracklist);
        view.set_loading(false);
        shown.settle();

        bring_into_sight(&shown, "Pier Duet, Birch & Acacia", height);
        let row0 = label_rect(&shown, "Pier Solo, Alder").expect("row 0 missing");
        let alder = label_rect(&shown, "Alder").expect("single artist link Alder missing");
        // Baseline: right-click row 0's title (upper half of row, aligned with text column).
        right_click(&shown, alder.origin.x + 8.0, row0.origin.y + 10.0);
        let solo_title_menu = menu_labels(&shown);
        assert!(!solo_title_menu.is_empty(), "{width}x{height}: title menu must have entries");
        close_menu(&shown);

        // Right-click single artist's name -> same menu, no navigation.
        right_click(&shown, alder.center().x, alder.center().y);
        assert_eq!(
            menu_labels(&shown),
            solo_title_menu,
            "{width}x{height}: right-clicking single artist name must open the same song menu as title"
        );
        assert!(navigated.borrow().is_empty(), "{width}x{height}: right-click on artist must not navigate");
        close_menu(&shown);

        // Right-click album name where the album column is shown (wide page >= 600px at 1143x746).
        if width >= 1100.0 {
            let album = label_rect(&shown, "Pier Album").expect("album link missing at 1143x746");
            right_click(&shown, album.origin.x + 6.0, album.center().y);
            assert_eq!(
                menu_labels(&shown),
                solo_title_menu,
                "{width}x{height}: right-clicking album name must open the same song menu as title"
            );
            assert!(navigated.borrow().is_empty(), "{width}x{height}: right-click on album must not navigate");
            close_menu(&shown);
        }

        // Baseline for duet row 1's title, then right-click second performer ("Acacia").
        let row1 = label_rect(&shown, "Pier Duet, Birch & Acacia").expect("row 1 missing");
        let birch = label_rect(&shown, "Birch").expect("first performer link Birch missing");
        let acacia = label_rect(&shown, "Acacia").expect("second performer link Acacia missing");
        right_click(&shown, birch.origin.x + 8.0, row1.origin.y + 10.0);
        let duet_title_menu = menu_labels(&shown);
        close_menu(&shown);

        right_click(&shown, acacia.center().x, acacia.center().y);
        assert_eq!(
            menu_labels(&shown),
            duet_title_menu,
            "{width}x{height}: right-clicking second performer name must open the same song menu as title"
        );
        assert!(navigated.borrow().is_empty(), "{width}x{height}: right-click on second performer must not navigate");
        close_menu(&shown);

        // Guard: left-clicking the second performer still navigates to that artist.
        shown.click(acacia.center().x, acacia.center().y);
        assert_eq!(
            *navigated.borrow(),
            vec!["ar-acacia".to_string()],
            "{width}x{height}: left-click on performer must still open artist page"
        );
    }
}

/// WIN-NAME-MENU: right-clicking artist or album names in Recommended (`OfferRow`) and artist
/// names in the Queue (`QueueRow`) opens the row's own menu without navigating, while the player
/// bar's artist name stays without a menu.
#[test]
fn right_click_on_offer_and_queue_names_opens_row_menu_without_navigating() {
    let _loop = crate::controller::test_loop::take();
    for (width, height) in [(1143.0_f32, 746.0_f32), (820.0, 560.0)] {
        let shown = Shown::new(&format!("name-menu-offer-queue-{}", width as u32), width, height);
        let navigated = Rc::new(RefCell::new(Vec::<String>::new()));
        let offer_menus = Rc::new(RefCell::new(Vec::<i32>::new()));
        let queue_menus = Rc::new(RefCell::new(Vec::<i32>::new()));

        let view = shown.ctl.ui.global::<ui::View>();
        let player = shown.ctl.ui.global::<ui::Player>();
        let app = shown.ctl.ui.global::<ui::App>();

        let seen = navigated.clone();
        view.on_card_activated(move |card| seen.borrow_mut().push(card.id.to_string()));
        let seen = offer_menus.clone();
        view.on_offer_menu(move |index, _, _| seen.borrow_mut().push(index));
        let seen = queue_menus.clone();
        player.on_queue_menu(move |index, _, _| seen.borrow_mut().push(index));

        let mut data = playlist_page(Playlist {
            id: "p".into(),
            name: "Pier Hall".into(),
            song_count: 1,
            songs: vec![Song {
                id: "s-1".into(),
                title: "Pier One".into(),
                artist: "Alder".into(),
                artist_id: "ar-alder".into(),
                size: 700,
                duration: 200,
                ..Default::default()
            }],
            ..Default::default()
        });
        data.offers_heading = "Recommended".into();
        data.offers_note = "Based on what's in this playlist.".into();
        data.offers = vec![OfferData {
            title: "Fern Song".into(),
            artist: "Fern".into(),
            artist_id: "ar-fern".into(),
            artist_name: "Fern".into(),
            about: "Meadow".into(),
            album: "al-meadow".into(),
            album_title: "Meadow".into(),
            song: "s-fern".into(),
            ..Default::default()
        }];

        app.set_queue_open(false);
        app.set_queue_over(false);
        view.set_tracks(shown.ctl.tracks_model.clone().into());
        shown.ctl.apply_page(data, 0.0);
        app.set_route("playlist/p".into());
        app.set_page(ui::Page::Tracklist);
        view.set_loading(false);
        shown.settle();

        // 1. Recommended row (`OfferRow`): bring into sight, right-click artist and album names.
        bring_into_sight(&shown, "Fern Song, Fern, Meadow", height);
        let offer_artist = label_rect(&shown, "Fern").expect("OfferRow artist link missing");
        let offer_album = label_rect(&shown, "Meadow").expect("OfferRow album link missing");
        right_click(&shown, offer_artist.origin.x + 6.0, offer_artist.center().y);
        right_click(&shown, offer_album.origin.x + 6.0, offer_album.center().y);
        assert_eq!(
            *offer_menus.borrow(),
            vec![0, 0],
            "{width}x{height}: right-click on OfferRow artist and album must open offer menu"
        );
        assert!(navigated.borrow().is_empty(), "{width}x{height}: right-click on OfferRow names must not navigate");

        // 2. Queue row (`QueueRow`): open queue panel, right-click first and second artist names.
        let queued = Song {
            id: "s-q".into(),
            title: "Queue Tune".into(),
            artist: "Oak & Elm".into(),
            artist_id: "ar-oak".into(),
            artists: vec![
                Credit { id: "ar-oak".into(), name: "Oak".into(), ..Default::default() },
                Credit { id: "ar-elm".into(), name: "Elm".into(), ..Default::default() },
            ],
            size: 700,
            duration: 200,
            ..Default::default()
        };
        let queued_row = shown.ctl.track_row(&queued);
        player.set_queue(ModelRc::new(VecModel::from(vec![queued_row])));
        app.set_queue_open(width >= 1100.0);
        app.set_queue_over(width < 1100.0);
        shown.settle();

        let oak = label_rect(&shown, "Oak").expect("QueueRow first artist link missing");
        let elm = label_rect(&shown, "Elm").expect("QueueRow second artist link missing");
        right_click(&shown, oak.center().x, oak.center().y);
        right_click(&shown, elm.center().x, elm.center().y);
        assert_eq!(
            *queue_menus.borrow(),
            vec![0, 0],
            "{width}x{height}: right-click on QueueRow artist names must open queue menu"
        );
        assert!(navigated.borrow().is_empty(), "{width}x{height}: right-click on QueueRow artist must not navigate");

        // 3. Guard: player bar artist name stays without a menu.
        app.set_queue_open(false);
        app.set_queue_over(false);
        let bar_song = Song {
            id: "s-bar".into(),
            title: "Bar Tune".into(),
            artist: "Yew".into(),
            artist_id: "ar-yew".into(),
            size: 700,
            duration: 200,
            ..Default::default()
        };
        player.set_has_track(true);
        player.set_track(shown.ctl.track_row(&bar_song));
        shown.settle();

        let yew = label_rect(&shown, "Yew").expect("player bar artist link missing");
        right_click(&shown, yew.origin.x + 6.0, yew.center().y);
        assert_eq!(queue_menus.borrow().len(), 2, "{width}x{height}: player bar artist must open no queue menu");
        assert_eq!(offer_menus.borrow().len(), 2, "{width}x{height}: player bar artist must open no offer menu");
        assert!(navigated.borrow().is_empty(), "{width}x{height}: right-click on player bar artist must not navigate");
    }
}
