use super::*;
use slint::private_unstable_api::re_exports::{AccessibleRole, AccessibleStringProperty};

fn delegated(ui: &ui::MainWindow) -> Option<usize> {
    let item = WindowInner::from_pub(ui.window()).focus_item.borrow().upgrade()?;
    item.accessible_string_property(AccessibleStringProperty::DelegateFocus)?.parse().ok()
}

fn tab_to_chart(win: &Shown) {
    win.ctl.ui.invoke_keys_to_window();
    for _ in 0..16 {
        win.key(Key::Tab);
        if delegated(&win.ctl.ui).is_some() { return; }
    }
    panic!("Tab never reached a chart");
}

fn check(win: &Shown, index: usize, caption: &str, right: f32) {
    let ui = &win.ctl.ui;
    assert_eq!(delegated(ui), Some(index), "spoken slot for {caption}");
    let plot = WindowInner::from_pub(ui.window()).focus_item.borrow().upgrade().unwrap();
    assert_eq!(plot.accessible_role(), AccessibleRole::List);
    let mut child = plot.first_child();
    let selected = loop {
        let item = child.expect("no labelled child for the delegated index");
        if item.is_accessible() && item.accessible_string_property(AccessibleStringProperty::ItemIndex)
            .is_some_and(|s| s.parse::<usize>() == Ok(index)) { break item; }
        child = item.next_sibling();
    };
    assert_eq!(selected.accessible_role(), AccessibleRole::ListItem);
    assert_eq!(selected.accessible_string_property(AccessibleStringProperty::Label).unwrap(), caption);
    let top = ui.global::<ui::View>().get_search_top();
    let bottom = ui.window().size().height as f32 - 84.;
    let text = fixes::last_text(win, caption);
    let slot = charts::labels(ui).into_iter().find(|(name, rect)| name == caption && rect.height() >= 64.).unwrap().1;
    for r in [slot, text] {
        assert!(r.min_y() >= top && r.max_y() <= bottom && r.max_x() <= right, "{caption} outside {top}..{bottom} and {right}: {r:?}");
    }
}

#[test]
fn stats_without_month_links_reads_gaps_and_gives_the_queue_back_its_keys() {
    run(|win, _| {
        use nexus_core::nexus::events::habits::{HabitBar, HabitChart};
        let ui = &win.ctl.ui;
        let app = ui.global::<ui::App>();
        let player = ui.global::<ui::Player>();
        player.set_queue(slint::ModelRc::new(slint::VecModel::from(vec![ui::Track::default(); 3])));
        let captions = ["12 am to 1 am, 0 starts", "1 am to 2 am, 2 starts"];
        let mut data = crate::pages::stats_page(0, None, "", None, &[]);
        data.stats_habits.push(HabitChart {
            title: "Song starts by hour".into(), range: String::new(), scale: "2 starts".into(), previous: None, next: None,
            bars: captions.iter().enumerate().map(|(i, s)| HabitBar {
                text: s.to_string(), height: 64 * i as u8, tick: String::new(), today: false,
            }).collect(),
        });
        win.ctl.apply_page(data, 0.);
        ui.global::<ui::View>().set_december_entry("".into());
        let seeks = Rc::new(Cell::new(0));
        let count = seeks.clone();
        player.on_seek_by(move |_| count.set(count.get() + 1));
        for (width, height, right) in [(820., 560., 532.), (1143., 746., 830.)] {
            ui.window().set_size(slint::LogicalSize::new(width, height));
            app.set_queue_open(width >= 1100.);
            app.set_queue_over(width < 1100.);
            win.settle();
            tab_to_chart(win);
            assert!(!app.get_keys_in_queue());
            check(win, 0, captions[0], right);
            for (key, expected) in [(Key::LeftArrow, 0), (Key::RightArrow, 1), (Key::RightArrow, 1), (Key::LeftArrow, 0)] {
                win.key(key);
                check(win, expected, captions[expected], right);
            }
            // After the keyboard takes over, a movement within the same slot restores hover.
            let at = charts::labels(ui).into_iter().find(|(name, r)| name == captions[1] && r.height() >= 64.).unwrap().1.center();
            let point = |x| {
                ui.window().dispatch_event(WindowEvent::PointerMoved { position: slint::LogicalPosition::new(x, at.y) });
                win.settle();
            };
            point(at.x);
            check(win, 1, captions[1], right);
            win.key(Key::LeftArrow);
            check(win, 0, captions[0], right);
            point(at.x + 1.);
            check(win, 1, captions[1], right);
            assert_eq!(seeks.take(), 0);
            win.key(Key::F6);
            assert!(app.get_keys_in_queue());
            assert!(delegated(ui).is_none());
            win.key(Key::F6);
            win.key(Key::RightArrow);
            assert_eq!(seeks.take(), 1);
        }
    });
}

#[test]
fn december_one_tab_per_series_reads_the_same_caption_and_withdraws_it() {
    run(|win, mut live| {
        let ctl = &win.ctl;
        let ui = &ctl.ui;
        painted(ctl, live);
        let answer = two_dates(example(3));
        let labels = charts::bar_labels(&answer);
        ctl.apply_page(ready_answer(&answer), 0.);
        for (width, height, right) in [(1143., 746., 830.), (820., 560., 532.)] {
            ui.window().set_size(slint::LogicalSize::new(width, height));
            ui.global::<ui::App>().set_queue_open(width >= 1100.);
            ui.global::<ui::App>().set_queue_over(width < 1100.);
            win.settle();
            tab_to_chart(win);
            for (start, len) in [(0, 31), (31, 7), (38, 24)] {
                if start != 0 { win.key(Key::Tab); }
                check(win, 0, &labels[start], right);
                win.key(Key::RightArrow);
                check(win, 1, &labels[start + 1], right);
                for _ in 1..len { win.key(Key::RightArrow); }
                check(win, len - 1, &labels[start + len - 1], right);
            }
        }
        live.access.held = true;
        listening::TEST_DECEMBER.set(Some((live, noon())));
        listening::held_is(ctl, true);
        assert!(delegated(ui).is_none());
        assert!(charts::labels(ui).iter().all(|(s, _)| !labels.contains(s)));
        assert!(!words(ui).contains(&labels[61]));
    });
}

fn refresh_habits(series: usize, cover_only: bool) {
    run(|win, live| {
        let ctl = &win.ctl;
        let ui = &ctl.ui;
        ctl.ui.global::<ui::App>().set_queue_open(true);
        painted(ctl, live);
        let view = ui.global::<ui::View>();
        let first = two_dates(example(3));
        ctl.apply_page(ready_answer(&first), 0.);
        win.settle();
        tab_to_chart(win);
        for _ in 0..=series { win.key(Key::Tab); }
        for _ in 0..3 { win.key(Key::RightArrow); }
        let offset = [31, 38][series];
        check(win, 3, &charts::bar_labels(&first)[offset + 3], 830.);
        let charts = || view.get_december().blocks.iter().last().unwrap().charts;
        let before = charts();
        let slots = before.row_data(series).unwrap().bars;
        let sought = Rc::new(Cell::new(0));
        let seen = sought.clone();
        ui.global::<ui::Player>().on_seek_by(move |_| seen.set(seen.get() + 1));
        let answer = if cover_only { first } else { two_dates(example(8)) };
        let next = if cover_only {
            let song = Song { id: "song".into(), cover_art: "replacement".into(), ..Default::default() };
            let library = Library { songs: vec![song], ..Default::default() };
            let next = december::project(Some(&answer), ViewState::default(), Some(&library), &[]);
            let old = ctl.page.borrow();
            assert!(old.december.as_ref().unwrap().view == next.december.as_ref().unwrap().view);
            assert_ne!(old.december, next.december);
            next
        } else { ready_answer(&answer) };
        ctl.apply_page(next, view.get_scroll_y());
        win.settle();
        win.key(Key::RightArrow);
        assert_eq!(sought.get(), 0, "Right sought playback after refresh");
        check(win, 4, &charts::bar_labels(&answer)[offset + 4], 830.);
        assert_eq!(charts(), before);
        assert_eq!(charts().row_data(series).unwrap().bars, slots);
    });
}

#[test]
fn weekday_count_refresh_keeps_focus() { refresh_habits(0, false); }
#[test]
fn hour_count_refresh_keeps_focus() { refresh_habits(1, false); }
#[test]
fn weekday_cover_refresh_keeps_focus() { refresh_habits(0, true); }
#[test]
fn hour_cover_refresh_keeps_focus() { refresh_habits(1, true); }

#[test]
fn fewer_slots_clamp_without_seeking_or_reviving_an_old_position() {
    run(|win, live| {
        let ctl = &win.ctl;
        ctl.ui.global::<ui::App>().set_queue_open(true);
        painted(ctl, live);
        let view = ctl.ui.global::<ui::View>();
        let answer = two_dates(example(3));
        let labels = charts::bar_labels(&answer);
        ctl.apply_page(ready_answer(&answer), 0.);
        win.settle();
        tab_to_chart(win);
        win.key(Key::Tab);
        for _ in 0..5 { win.key(Key::RightArrow); }
        check(win, 5, &labels[36], 830.);
        let slots = || view.get_december().blocks.iter().last().unwrap().charts.row_data(0).unwrap().bars;
        let before = slots();
        let sought = Rc::new(Cell::new(0));
        let seen = sought.clone();
        ctl.ui.global::<ui::Player>().on_seek_by(move |_| seen.set(seen.get() + 1));
        // Real December replies have fixed series lengths. Exercise a shorter
        // series at the projection boundary, then grow it back.
        let mut short = ready_answer(&answer);
        let Some(Block::Habits(h)) = short.december.as_mut().unwrap().view.blocks.last_mut() else { panic!() };
        h.charts[0].bars.truncate(3);
        ctl.apply_page(short, view.get_scroll_y());
        win.settle();
        check(win, 2, &labels[33], 830.);
        assert_ne!(slots(), before);
        ctl.apply_page(ready_answer(&answer), view.get_scroll_y());
        win.settle();
        check(win, 2, &labels[33], 830.);
        win.key(Key::RightArrow);
        check(win, 3, &labels[34], 830.);
        assert_eq!(sought.get(), 0);
    });
}
