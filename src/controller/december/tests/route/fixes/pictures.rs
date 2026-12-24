//! The place of a picture in December's lists is never empty (WIN-FIX5): a song that is gone from
//! the library and a genre have an icon there, as rows without artwork have everywhere else.
use super::*;
use slint::private_unstable_api::re_exports::{ClippedImage, ImageItem};

/// What is drawn where the picture of the row with this name goes, and where that is.
fn picture_of(win: &Shown, name: &str) -> Option<(slint::Image, LogicalRect)> {
    fn visit(item: &ItemRc, place: LogicalRect, found: &mut Option<(slint::Image, LogicalRect)>) {
        let image = item.downcast::<ImageItem>().map(|image| image.as_pin_ref().source())
            .or_else(|| item.downcast::<ClippedImage>().map(|image| image.as_pin_ref().source()));
        let own = item.geometry();
        let at = LogicalRect::new(item.map_to_window(own.origin), own.size);
        if let Some(image) = image.filter(|image| image.size().width > 0 && at.size.width > 0. && place.contains(at.center())) {
            *found = Some((image, at));
        }
        let mut child = item.first_child();
        while let Some(at) = child {
            visit(&at, place, found);
            child = at.next_sibling();
        }
    }
    let text = last_text(win, name);
    let place = LogicalRect::new((text.min_x() - 56., text.min_y() - 10.).into(), (56., 40.).into());
    let mut found = None;
    visit(&WindowInner::from_pub(win.ctl.ui.window()).window_item_rc().unwrap(), place, &mut found);
    found
}

#[test]
fn every_row_of_decembers_lists_has_something_in_its_pictures_place() {
    let mut answer = example(3);
    let rank = answer.songs[0].clone();
    answer.unique_songs = 2;
    answer.songs.push(Rank { key: "gone".into(), name: "Copper Rain".into(), plays: 1, ..rank });
    answer.genres[0].name = "Chamber Folk".into();
    answer.artists[0].name = "Tidal Window".into();
    answer.albums[0].name = "Slow Harbour".into();
    let card = |id: &str| CardData { id: id.into(), ..Default::default() };
    let library = Library {
        songs: vec![Song { id: "song".into(), title: "Glass Lantern".into(), ..Default::default() }],
        artists: vec![card("juniper")], albums: vec![card("glass")], ..Default::default()
    };
    let playlist = Playlist { id: "night".into(), name: "Night Drive".into(), ..Default::default() };
    let there = december::project(Some(&answer), ViewState::default(), Some(&library), &[playlist]);
    // Nothing of it is in the library any more.
    let gone = december::project(Some(&answer), ViewState::default(), Some(&Library::default()), &[]);
    let rows = ["Glass Lantern", "Copper Rain", "Tidal Window", "Slow Harbour", "Chamber Folk", "Night Drive"];
    run(|win, live| {
        let ctl = &win.ctl;
        for (width, height) in [(820., 560.), (1143., 746.)] {
            ctl.ui.window().set_size(slint::LogicalSize::new(width, height));
            ctl.ui.global::<ui::App>().set_queue_open(width >= 1100.);
            for (what, page) in [("there", &there), ("gone", &gone)] {
                painted(ctl, live);
                ctl.apply_page(page.clone(), 0.);
                win.settle();
                let view = ctl.ui.global::<ui::View>();
                let mut missing = Vec::new();
                let mut drawn = Vec::new();
                for name in rows {
                    view.set_scroll_y(view.get_scroll_y() + 220. - last_text(win, name).min_y());
                    win.settle();
                    win.picture(&format!("december-place-{width}-{what}-{}", name.replace(' ', "-").to_lowercase()));
                    match picture_of(win, name) {
                        Some((image, at)) => drawn.push((image, at.center().x)),
                        None => missing.push(name),
                    }
                }
                assert!(missing.is_empty(), "{width}, {what}: nothing in the pictures' place of {missing:?}");
                // The two songs alike and in line, whether the library has them or not; each other
                // list its own.
                assert_eq!(drawn[0].0, drawn[1].0, "{width}, {what}: songs");
                assert!((drawn[0].1 - drawn[1].1).abs() <= 0.5, "{width}, {what}: out of line");
                for (nth, (image, _)) in drawn.iter().enumerate().skip(1) {
                    assert!(drawn[..nth].iter().skip(1).all(|(other, _)| other != image), "{width}, {what}: {}", rows[nth]);
                }
            }
        }
    });
}
