//! The red line at the top of a page, such as Downloads' "… couldn't be downloaded. …" beside
//! "Retry failed", is read whole at both sizes of a laptop: it wraps, as the page's other long
//! lines do, inside the page's header, and "Retry failed" stays in sight (W-SMALL, x34 D1).
//! With songs on the page, the header that grew for it pushes the action bar and the songs
//! down: nothing is drawn over the line.
//! (Here for the window this module's tests already make.)

use slint::{ComponentHandle, ModelRc, VecModel};
use slint::private_unstable_api::re_exports::{ComplexText, Item, ItemRc, LogicalRect, Orientation, SimpleText, TextWrap, WindowInner};

use super::tests::Shown;
use crate::ui;

const SIZES: [(f32, f32); 2] = [(820.0, 560.0), (1143.0, 746.0)];

/// The tester's line (x34 D1), and one as long as a long title and "and 2 other songs" make it.
const LINES: [&str; 2] = [
    "“Copper Two” couldn't be downloaded. Peer disconnected",
    "“Copper Two (the Long Version, Recorded Live at the Old Harbour Hall in 2019)” and 2 other songs couldn't be downloaded. Peer disconnected",
];

/// Where an item is in the window.
fn in_window(item: &ItemRc) -> LogicalRect {
    let rect = item.geometry();
    LogicalRect::new(item.map_to_window(rect.origin), rect.size)
}

fn text_of(item: &ItemRc) -> Option<String> {
    item.downcast::<ComplexText>().map(|text| text.as_pin_ref().text().to_string())
        .or_else(|| item.downcast::<SimpleText>().map(|text| text.as_pin_ref().text().to_string()))
}

/// Every visible item with this text, with where each of its parents is.
fn find(item: &ItemRc, words: &str, parents: &mut Vec<LogicalRect>, out: &mut Vec<(ItemRc, Vec<LogicalRect>)>) {
    if !item.is_visible() {
        return;
    }
    if text_of(item).as_deref() == Some(words) {
        out.push((item.clone(), parents.clone()));
    }
    parents.push(in_window(item));
    let mut child = item.first_child();
    while let Some(at) = child {
        find(&at, words, parents, out);
        child = at.next_sibling();
    }
    parents.pop();
}

fn the_one(shown: &Shown, words: &str) -> (ItemRc, Vec<LogicalRect>) {
    let root = WindowInner::from_pub(shown.ctl.ui.window()).window_item_rc().unwrap();
    let mut found = Vec::new();
    find(&root, words, &mut Vec::new(), &mut found);
    assert_eq!(found.len(), 1, "{words:?} is on screen once");
    found.pop().unwrap()
}

/// Inside each of its parents that has a size (so not drawn over what is below the header).
fn inside(rect: &LogicalRect, parents: &[LogicalRect], what: &str) {
    for parent in parents.iter().filter(|parent| parent.size.width > 0.0 && parent.size.height > 0.0) {
        assert!(rect.min_y() >= parent.min_y() - 0.5 && rect.max_y() <= parent.max_y() + 0.5
            && rect.min_x() >= parent.min_x() - 0.5 && rect.max_x() <= parent.max_x() + 0.5,
            "{what} at {rect:?} goes out of {parent:?}");
    }
}

#[test]
fn the_failure_line_is_whole_and_retry_failed_in_sight() {
    let _loop = crate::controller::test_loop::take();
    for (width, height) in SIZES {
        for (n, line) in LINES.into_iter().enumerate() {
            let shown = Shown::new(&format!("nexus-notice-{width}-{n}"), width, height);
            let (app, view) = (shown.ctl.ui.global::<ui::App>(), shown.ctl.ui.global::<ui::View>());
            view.set_label("On this PC".into());
            view.set_title("Downloads".into());
            view.set_meta("4 songs, 4 MB".into());
            view.set_notice(line.into());
            view.set_notice_action("Retry failed".into());
            app.set_route("downloads".into());
            app.set_page(ui::Page::Tracklist);
            shown.settle();
            shown.picture(&format!("notice-{width}-{n}"));

            let at = format!("{width}x{height}, line {n}");
            let (item, parents) = the_one(&shown, line);
            let rect = item.geometry();
            let text = item.downcast::<ComplexText>().unwrap_or_else(|| panic!("{at}: a plain text, so not wrapped"));
            let text = text.as_pin_ref();
            let adapter = WindowInner::from_pub(shown.ctl.ui.window()).window_adapter();
            let tall = text.layout_info(Orientation::Vertical, rect.size.width, &adapter, &item);
            let wide = text.layout_info(Orientation::Horizontal, rect.size.height, &adapter, &item);
            let wraps = text.wrap() != TextWrap::NoWrap;
            assert!(wraps || wide.preferred <= rect.size.width + 0.5,
                "{at}: one line of {} for {} of words: cut off", rect.size.width, wide.preferred);
            assert!(rect.size.height + 0.5 >= tall.preferred.max(tall.min),
                "{at}: {} high for {} of lines: cut off", rect.size.height, tall.preferred);
            inside(&in_window(&item), &parents, &format!("{at}: the line"));

            let (retry, parents) = the_one(&shown, "Retry failed");
            inside(&in_window(&retry), &parents, &format!("{at}: Retry failed"));
        }
    }
}

/// Songs downloaded and one failed: the header grows for the line, and the action bar, the
/// column header and the songs move down with it, so none of them is drawn over the line or
/// "Retry failed".
#[test]
fn the_failure_line_stays_clear_of_the_action_bar_and_the_songs() {
    let _loop = crate::controller::test_loop::take();
    for (width, height) in SIZES {
        for (n, line) in LINES.into_iter().enumerate() {
            let shown = Shown::new(&format!("nexus-notice-songs-{width}-{n}"), width, height);
            let (app, view) = (shown.ctl.ui.global::<ui::App>(), shown.ctl.ui.global::<ui::View>());
            let row = |title: &str| ui::Track { id: title.into(), title: title.into(), ..Default::default() };
            view.set_tracks(ModelRc::new(VecModel::from(vec![row("Copper One"), row("Copper Three")])));
            view.set_label("On this PC".into());
            view.set_title("Downloads".into());
            view.set_meta("2 songs, 8 MB".into());
            view.set_action("Download all".into());
            view.set_notice(line.into());
            view.set_notice_action("Retry failed".into());
            view.set_loading(false);
            app.set_route("downloads".into());
            app.set_page(ui::Page::Tracklist);
            shown.settle();
            shown.picture(&format!("notice-songs-{width}-{n}"));

            let at = format!("{width}x{height}, line {n}");
            let (bar_words, bar_parents) = the_one(&shown, "Download all");
            // The action bar: the outermost of the button's parents that is the bar's 72 px.
            let bar = bar_parents.iter().filter(|rect| (rect.size.height - 72.0).abs() < 0.5).next()
                .unwrap_or_else(|| panic!("{at}: no action bar around {:?}", in_window(&bar_words)));
            let (first_song, _) = the_one(&shown, "Copper One");
            for (words, what) in [(line, "the line"), ("Retry failed", "Retry failed")] {
                let (item, _) = the_one(&shown, words);
                let rect = in_window(&item);
                assert!(rect.max_y() <= bar.min_y() + 0.5, "{at}: {what} reaches {} under the action bar at {}", rect.max_y(), bar.min_y());
                assert!(rect.max_y() <= in_window(&first_song).min_y(), "{at}: {what} is over the first song");
            }
        }
    }
}
