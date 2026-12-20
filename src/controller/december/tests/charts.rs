// Exercise the bars that Slint actually drew, including the empty slots.
use super::*;
use core_page::ChartBar;
use slint::private_unstable_api::re_exports::{AccessibleStringProperty, LogicalRect};
use slint::{LogicalPosition, platform::WindowEvent};

const SIZES: [(f32, f32); 2] = [(820., 560.), (1143., 746.)];

fn labels(win: &ui::MainWindow) -> Vec<(String, LogicalRect)> {
    fn visit(item: &ItemRc, out: &mut Vec<(String, LogicalRect)>) {
        if item.is_accessible()
            && let Some(label) = item.accessible_string_property(AccessibleStringProperty::Label) {
            let r = item.geometry();
            out.push((label.to_string(), LogicalRect::new(item.map_to_window(r.origin), r.size)));
        }
        let mut child = item.first_child();
        while let Some(at) = child {
            visit(&at, out);
            child = at.next_sibling();
        }
    }
    let mut out = Vec::new();
    visit(&WindowInner::from_pub(win.window()).window_item_rc().unwrap(), &mut out);
    out
}

fn one(items: &[(String, LogicalRect)], label: &str) -> LogicalRect {
    let mut matches = items.iter().filter(|(name, _)| name == label);
    let r = matches.next().unwrap_or_else(|| panic!("missing spoken label {label}")).1;
    assert!(matches.next().is_none(), "spoken twice: {label}");
    r
}

fn reveal(win: &ui::MainWindow, bars: &[ChartBar]) -> Vec<LogicalRect> {
    let view = win.global::<ui::View>();
    let first = one(&labels(win), &bars[0].spoken);
    view.set_scroll_y(view.get_scroll_y() + 170. - first.min_y());
    words(win);
    let items = labels(win);
    let slots: Vec<_> = bars.iter().map(|b| one(&items, &b.spoken)).collect();
    let first = slots[0];
    assert!(first.width() > 0. && first.height() >= 64.);
    for (i, slot) in slots.iter().enumerate() {
        assert!((slot.min_x() - first.min_x() - i as f32 * first.width()).abs() < 0.5);
        assert!((slot.width() - first.width()).abs() < 0.5);
        assert_eq!(slot.min_y(), first.min_y());
    }
    let width = win.window().size().width as f32 / win.window().scale_factor();
    let right = if width >= 1100. { width * 0.74 - 16. } else { width - 8. };
    assert!(slots.last().unwrap().max_x() <= right, "plot outside page at {width}");
    check_ink(win, bars, &slots);
    slots
}

// The fixtures have both peak and ordinary bars, plus gaps. Compare their ink
// to each other so this holds with any theme. Exclude ticks and the baseline.
fn check_ink(win: &ui::MainWindow, bars: &[ChartBar], slots: &[LogicalRect]) {
    let picture = win.window().take_snapshot().unwrap();
    let pixel = |x: f32, y: f32| {
        let at = y as usize * picture.width() as usize + x as usize;
        let p = picture.as_slice()[at];
        [p.r, p.g, p.b]
    };
    let gap = slots[bars.iter().position(|b| b.height == 0).unwrap()];
    let paper = pixel(gap.center().x, gap.min_y() + 32.);
    let ink = |i: usize| pixel(slots[i].center().x, slots[i].min_y() + 54.);
    let peak = ink(bars.iter().position(|b| b.emphasis).unwrap());
    assert_ne!(peak, paper);
    for (i, (bar, slot)) in bars.iter().zip(slots).enumerate() {
        let (x, top) = (slot.center().x, slot.min_y());
        assert_eq!(pixel(x, top + 67.), paper, "Today underline on {}", bar.spoken);
        assert_eq!(ink(i) == peak, bar.emphasis, "peak emphasis on {}", bar.spoken);
        let height = (0..64).filter(|&y| pixel(x, top + y as f32) != paper).count();
        assert!(height.abs_diff(bar.height as usize) <= 1, "height {height} on {}", bar.spoken);
        if bar.height > 0 {
            let width = (slot.min_x().ceil() as usize..slot.max_x() as usize)
                .filter(|&x| pixel(x as f32, top + 54.) != paper).count();
            assert!((width as f32 - (slot.width() * 0.72).min(44.)).abs() <= 2., "bar width {width}");
        }
    }
}

fn hover(win: &ui::MainWindow, slot: LogicalRect, caption: &str) {
    let position = LogicalPosition::new(slot.center().x, slot.min_y() + 25.);
    win.window().dispatch_event(WindowEvent::PointerMoved { position });
    assert!(words(win).iter().any(|s| s == caption), "missing tooltip {caption}");
    win.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(10., 10.) });
    assert!(!words(win).iter().any(|s| s == caption), "stale tooltip {caption}");
}

#[test]
fn december_days_keep_31_slots_gaps_and_hover() {
    let _loop = crate::controller::test_loop::take();
    let answer = two_dates(example(3));
    let core = core_page::view(Some(&answer), &LibraryCandidates::default(), ViewState::default());
    let days = core.blocks.iter().find_map(|b| match b { Block::Days(d) => Some(d), _ => None }).unwrap();
    assert_eq!(days.bars.len(), 31);
    assert_eq!(days.bars.iter().filter(|b| b.height > 0).count(), 2);
    for (width, height) in SIZES {
        let win = window(width, height);
        draw(&win, &PageData::default(), &page(&answer));
        words(&win);
        one(&labels(&win), &days.spoken);
        let slots = reveal(&win, &days.bars);
        // Both ends must take hover, even on the 31st with the queue beside the page.
        for i in [0, 1, 7, 30] {
            hover(&win, slots[i], &days.bars[i].spoken);
        }
        win.hide().unwrap();
    }
}
