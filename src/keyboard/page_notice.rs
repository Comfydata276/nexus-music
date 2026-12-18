//! The red line at the top of a page, such as Downloads' "… couldn't be downloaded. …" beside
//! "Retry failed", is read whole at both sizes of a laptop: it wraps, as the page's other long
//! lines do, inside the page's header, and "Retry failed" stays in sight (W-SMALL, x34 D1).
//! (Here for the window this module's tests already make.)

use slint::ComponentHandle;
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
