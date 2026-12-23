//! WIN-FIX2 F: December's first song is named in full on its card, however long its title.
use super::*;

const LONG_TITLE: &str = "The Long Way Home Past the Lantern Works, the Shuttered Ferry House and the Orchard Wall, \
    as Remembered on a Winter Evening by Someone Who Had Meant to Leave Much Earlier and Stayed for One More Song";

/// Every place `wanted` is drawn, in reading order.
fn places(win: &Shown, wanted: &str) -> Vec<LogicalRect> {
    fn visit(item: &ItemRc, wanted: &str, found: &mut Vec<LogicalRect>) {
        let text = item.downcast::<ComplexText>().map(|t| t.as_pin_ref().text().to_string())
            .or_else(|| item.downcast::<SimpleText>().map(|t| t.as_pin_ref().text().to_string()));
        if text.as_deref() == Some(wanted) {
            let r = item.geometry();
            found.push(LogicalRect::new(item.map_to_window(r.origin), r.size));
        }
        let mut child = item.first_child();
        while let Some(at) = child {
            visit(&at, wanted, found);
            child = at.next_sibling();
        }
    }
    let mut found = Vec::new();
    visit(&WindowInner::from_pub(win.ctl.ui.window()).window_item_rc().unwrap(), wanted, &mut found);
    found
}

#[test]
fn december_first_songs_long_title_is_whole_on_its_card() {
    assert!((190..=210).contains(&LONG_TITLE.len()));
    run(|win, live| {
        let ctl = &win.ctl;
        painted(ctl, live);
        for (width, height) in [(820., 560.), (1143., 746.)] {
            ctl.ui.window().set_size(slint::LogicalSize::new(width, height));
            ctl.ui.global::<ui::App>().set_queue_open(width >= 1100.);
            let mut answer = example(3);
            ctl.apply_page(ready_answer(&answer), 0.);
            win.settle();
            let ordinary = places(win, "Glass Lantern");
            let (line, row) = (ordinary[0].height(), ordinary[1].height());

            answer.first_play.as_mut().unwrap().title = LONG_TITLE.into();
            answer.songs[0].name = LONG_TITLE.into();
            ctl.apply_page(ready_answer(&answer), 0.);
            win.settle();
            win.picture(&format!("win-fix2-first-song-{width}"));
            let titles = places(win, LONG_TITLE);
            assert_eq!(titles.len(), 2, "the card and the list's row");
            // The words need this many lines at the very least: no letter of this face at this
            // size is narrower than 5 px, and 200 of them average over 9.
            let least = (LONG_TITLE.len() as f32 * 9.0 / titles[0].width()).ceil();
            assert!(least >= 3.0, "too short a title to show anything at {width}");
            assert!(titles[0].height() >= least * line, "{} of {} px at {width}: the title is cut", titles[0].height(), least * line);
            assert_eq!(titles[1].height(), row, "the list's row grew at {width}");
            // The artist and the time follow it, on the card.
            let time = ctl.ui.global::<ui::View>().get_december().blocks.iter().find(|b| !b.song.is_empty()).unwrap().time;
            let (artist, time) = (places(win, "Juniper Static")[0], places(win, &time)[0]);
            assert!(artist.min_y() >= titles[0].max_y() && time.min_y() > artist.min_y(), "at {width}");
            assert!(titles[1].min_y() > time.max_y(), "the list runs into the card at {width}");
            // All of it in sight as the page opens, nothing scrolled.
            assert!(titles[0].min_y() >= 60. && time.max_y() <= height - 84., "at {width}x{height}: {:?} to {time:?}", titles[0]);
        }
    });
}
