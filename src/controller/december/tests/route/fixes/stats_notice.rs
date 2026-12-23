//! "Your stats": the line that says a look has failed comes and goes with the page standing still
//! (WIN-FIX4): at the top and further down, at both sizes.
use super::*;
use slint::private_unstable_api::re_exports::{Item, Orientation};
use nexus_core::nexus::events::stats::{UNREACHABLE, partial};

const FIGURE: &str = "Figure 1";

/// The page with its figures, and what it says of the last look.
fn page(notice: &str) -> PageData {
    let mut page = crate::pages::stats_page(0, None, "", None, &[]);
    page.stats = (1..=6).map(|i| (format!("Figure {i}"), "minutes listened".into())).collect();
    page.tracks_title = "Top songs".into();
    page.songs = (0..12).map(|i| Song { id: i.to_string(), title: format!("Song {i}"), ..Default::default() }).collect();
    page.notice = notice.into();
    page
}

fn says(win: &Shown, notice: &str) {
    win.ctl.apply_page(page(notice), win.ctl.ui.global::<ui::View>().get_scroll_y());
    win.settle();
}

#[test]
fn a_failed_looks_line_comes_and_goes_and_the_page_stands_still() {
    let _loop = test_loop::take();
    for (width, height) in [(820., 560.), (1143., 746.)] {
        let win = Shown::new("stats-notice", width, height);
        win.ctl.open_stats_fixture(0);
        win.ctl.ui.global::<ui::App>().set_queue_open(width >= 1100.);
        for scroll in [0., -120.] {
            says(&win, "");
            win.ctl.ui.global::<ui::View>().set_scroll_y(scroll);
            win.settle();
            let stands = |what: &str, before: &[f32]| {
                let now = ["Your stats", FIGURE, "Top songs", "Song 2"].map(|text| last_text(&win, text).min_y());
                assert!(before.is_empty() || now == before, "{width} at {scroll}, {what}: {before:?} became {now:?}");
                now
            };
            let before = stands("", &[]);
            says(&win, UNREACHABLE);
            win.picture(&format!("stats-notice-{width}{scroll}"));
            stands("said", &before);
            says(&win, "");
            stands("gone again", &before);
        }
    }
}

/// It stands between the title and the figures, whole and over neither; so do two sentences, which
/// may take a second line.
#[test]
fn a_failed_looks_line_is_whole_between_the_title_and_the_figures() {
    let _loop = test_loop::take();
    let both = format!("{UNREACHABLE} {}", partial());
    for (width, height, right) in [(820., 560., 812.), (1143., 746., 830.)] {
        let win = Shown::new("stats-notice-line", width, height);
        win.ctl.open_stats_fixture(0);
        win.ctl.ui.global::<ui::App>().set_queue_open(width >= 1100.);
        for notice in [UNREACHABLE, both.as_str()] {
            says(&win, notice);
            win.picture(&format!("stats-notice-line-{width}-{}", notice.len()));
            let (title, line, figure) = (last_text(&win, "Your stats"), last_text(&win, notice), last_text(&win, FIGURE));
            // (The letters of the title end above the foot of its box: 34 px high, with room for a "y".)
            assert!(line.min_y() >= title.min_y() + 34. && line.max_y() <= figure.min_y() - 18., "{width}: {title:?}, {line:?}, {figure:?}");
            assert!(line.min_x() >= title.min_x() - 0.5 && line.max_x() <= right, "{width}: {line:?}");
            let window = WindowInner::from_pub(win.ctl.ui.window());
            let item = item_with(&window.window_item_rc().unwrap(), notice).expect("drawn");
            let words = item.downcast::<ComplexText>().expect("it wraps");
            let tall = words.as_pin_ref().layout_info(Orientation::Vertical, line.width(), &window.window_adapter(), &item);
            assert!(line.height() + 0.5 >= tall.preferred.max(tall.min), "{width}: cut off, {line:?} for {}", tall.preferred);
            // (14 px letters: one line is under 24 px high, two are over it.)
            let wide = words.as_pin_ref().layout_info(Orientation::Horizontal, -1., &window.window_adapter(), &item).preferred;
            assert_eq!(wide > line.width(), line.height() > 24., "{width}: {wide} of words in {line:?}");
        }
    }
}

fn item_with(at: &ItemRc, wanted: &str) -> Option<ItemRc> {
    if at.is_visible() && at.downcast::<ComplexText>().is_some_and(|text| text.as_pin_ref().text() == wanted) {
        return Some(at.clone());
    }
    let mut child = at.first_child();
    while let Some(next) = child {
        if let Some(found) = item_with(&next, wanted) {
            return Some(found);
        }
        child = next.next_sibling();
    }
    None
}
