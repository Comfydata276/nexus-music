// Exercise the bars that Slint actually drew, including the empty slots.
use super::*;
use core_page::ChartBar;
use slint::private_unstable_api::re_exports::{AccessibleStringProperty, LogicalRect};
use slint::{LogicalPosition, platform::WindowEvent};

const SIZES: [(f32, f32); 2] = [(820., 560.), (1143., 746.)];

pub(super) fn labels(win: &ui::MainWindow) -> Vec<(String, LogicalRect)> {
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
    let text = word_items(win);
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
    let ticks: Vec<_> = text.iter().filter_map(|(word, item)| {
        let r = item.geometry();
        let pos = item.map_to_window(r.origin);
        if !(first.min_y() + 65.0..first.max_y()).contains(&pos.y) { return None; }
        if pos.x + r.width() <= first.min_x() || pos.x >= right { return None; }
        assert!(pos.x >= first.min_x() - 0.5 && pos.x + r.width() <= slots.last().unwrap().max_x() + 0.5,
            "tick {word} outside the strip at {width}");
        Some(word.as_str())
    }).collect();
    assert_eq!(ticks, bars.iter().map(|b| b.tick.as_str()).filter(|s| !s.is_empty()).collect::<Vec<_>>());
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

pub(super) fn bar_labels(answer: &Lookback) -> Vec<String> {
    let core = core_page::view(Some(answer), &LibraryCandidates::default(), ViewState::default());
    let mut out = Vec::new();
    for block in core.blocks {
        match block {
            Block::Days(d) => out.extend(d.bars.into_iter().map(|b| b.spoken)),
            Block::Habits(h) => out.extend(h.charts.into_iter().flat_map(|c| c.bars).map(|b| b.spoken)),
            _ => {}
        }
    }
    out
}

// A tie on every chart and a smaller bar to distinguish emphasis from ordinary ink.
fn tied() -> Lookback {
    let mut answer = example(5);
    answer.days.clear();
    for (day, hour, plays) in [(1, 7, 2), (2, 19, 2), (3, 20, 1)] {
        let date = LocalDate::from_ymd(2026, 12, day).unwrap();
        let heard_ms = plays * 30_000;
        answer.days.push(DayTotal { date, plays, heard_ms });
        answer.by_weekday_plays[day as usize] = plays; // 1 December is Tuesday.
        answer.by_weekday_heard_ms[day as usize] = heard_ms;
        answer.by_hour_plays[hour] = plays;
        answer.by_hour_heard_ms[hour] = heard_ms;
    }
    answer
}

#[test]
fn december_habits_stack_weekdays_before_hours() {
    let _loop = crate::controller::test_loop::take();
    let answer = tied();
    let core = core_page::view(Some(&answer), &LibraryCandidates::default(), ViewState::default());
    let Some(Block::Habits(h)) = core.blocks.last() else { panic!("expected Habits") };
    let [week, hours] = h.charts.as_slice() else { panic!("expected two charts") };
    assert_eq!((week.bars.len(), hours.bars.len()), (7, 24));
    for (width, height) in SIZES {
        let win = window(width, height);
        draw(&win, &PageData::default(), &page(&answer));
        let shown = words(&win);
        let items = labels(&win);
        one(&items, &h.spoken);
        let first = one(&items, &week.bars[0].spoken);
        assert!(first.max_y() < one(&items, &hours.bars[0].spoken).min_y());
        for chart in &h.charts {
            let slots = reveal(&win, &chart.bars);
            assert!(shown.contains(&chart.summary));
            for i in [0, chart.bars.len() - 1] {
                hover(&win, slots[i], &chart.bars[i].spoken);
                assert!(words(&win).contains(&chart.summary), "summary lost after hover");
            }
        }
        win.hide().unwrap();
    }
}

#[test]
fn december_charts_mark_all_tied_peaks_without_today_or_controls() {
    let _loop = crate::controller::test_loop::take();
    let answer = tied();
    let core = core_page::view(Some(&answer), &LibraryCandidates::default(), ViewState::default());
    let [.., Block::Days(d), Block::Habits(h)] = core.blocks.as_slice() else { panic!("missing charts") };
    for (width, height) in SIZES {
        let win = window(width, height);
        let mut all = words(&win);
        draw(&win, &PageData::default(), &page(&answer));
        let shown = words(&win);
        let start = shown.iter().position(|s| s == &core.title).unwrap() - 1;
        // Exact text excludes period chips, Today and both month links.
        all.splice(start..start, expected(&core));
        assert_eq!(shown, all);
        for bars in [&d.bars, &h.charts[0].bars, &h.charts[1].bars] {
            assert_eq!(bars.iter().filter(|b| b.emphasis).count(), 2);
            reveal(&win, bars); // Includes the painted peak and no-underline checks.
        }
        win.hide().unwrap();
    }
}

#[test]
fn december_refresh_removes_habits_then_days() {
    fn about_y(win: &ui::MainWindow) -> f32 {
        let (_, item) = word_items(win).into_iter().find(|(s, _)| s == core_page::ABOUT_HEADING).unwrap();
        item.map_to_window(item.geometry().origin).y
    }
    let _loop = crate::controller::test_loop::take();
    for (width, height) in SIZES {
        let win = window(width, height);
        let both = two_dates(example(3));
        let mut old = page(&both);
        draw(&win, &PageData::default(), &old);
        let mut prior_y = about_y(&win);
        let mut previous = bar_labels(&both);
        let items = labels(&win);
        for name in &previous { one(&items, name); }
        for (answer, count) in [(example(3), 31), (example(1), 0)] {
            let next = page(&answer);
            draw(&win, &old, &next);
            let y = about_y(&win);
            assert!(y < prior_y, "About did not move up after refresh");
            let current = bar_labels(&answer);
            assert_eq!(current.len(), count);
            let items = labels(&win);
            for name in &current { one(&items, name); }
            for name in previous.iter().filter(|name| !current.contains(name)) {
                assert!(!items.iter().any(|(label, _)| label == name), "stale chart: {name}");
            }
            // A fresh page with the same data must put About at exactly the same height.
            let fresh = window(width, height);
            draw(&fresh, &PageData::default(), &next);
            assert_eq!(y, about_y(&fresh), "blank space where the removed chart was");
            assert_eq!(words(&win), words(&fresh));
            fresh.hide().unwrap();
            prior_y = y;
            previous = current;
            old = next;
        }
        win.hide().unwrap();
    }
}
