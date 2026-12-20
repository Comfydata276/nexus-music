use super::*;
use slint::private_unstable_api::re_exports::{AccessibleRole, AccessibleStringProperty, LogicalRect, Orientation};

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

fn rect(item: &ItemRc) -> LogicalRect {
    let r = item.geometry();
    LogicalRect::new(item.map_to_window(r.origin), r.size)
}

// Inspect only list items in the focused plot. A caption can also be an
// ordinary accessible Text elsewhere, so a label alone doesn't find the bar.
fn slots(ui: &ui::MainWindow) -> Vec<(String, LogicalRect)> {
    let plot = WindowInner::from_pub(ui.window()).focus_item.borrow().upgrade().unwrap();
    assert_eq!(plot.accessible_role(), AccessibleRole::List);
    let mut result = Vec::new();
    let mut child = plot.first_child();
    while let Some(item) = child {
        if item.is_accessible() && item.accessible_role() == AccessibleRole::ListItem {
            let index = item.accessible_string_property(AccessibleStringProperty::ItemIndex).unwrap();
            assert_eq!(index.parse::<usize>().unwrap(), result.len());
            let name = item.accessible_string_property(AccessibleStringProperty::Label).unwrap();
            result.push((name.to_string(), rect(&item)));
        }
        child = item.next_sibling();
    }
    result
}

fn check(win: &Shown, index: usize, caption: &str, right: f32) {
    let ui = &win.ctl.ui;
    assert_eq!(delegated(ui), Some(index), "spoken slot for {caption}");
    let bars = slots(ui);
    assert_eq!(bars.iter().filter(|(name, _)| name == caption).count(), 1);
    assert_eq!(bars[index].0, caption);
    let slot = bars[index].1;
    let mut readings = word_items(ui).into_iter().filter(|(s, _)| bars.iter().any(|(name, _)| name == s));
    let (name, item) = readings.next().expect("missing chart caption");
    assert_eq!(name, caption);
    assert!(readings.next().is_none(), "two captions for the same chart");
    let text = rect(&item);
    let left = bars[0].1.min_x();
    let end = bars.last().unwrap().1.max_x();
    let top = ui.global::<ui::View>().get_search_top();
    let bottom = ui.window().size().height as f32 - 84.;
    for r in [slot, text] {
        assert!(r.width() > 0. && r.height() > 0. && r.min_x() >= left - 0.5 && r.max_x() <= end + 0.5);
        assert!(r.min_y() >= top && r.max_y() <= bottom && r.max_x() <= right, "{caption} outside {top}..{bottom} and {right}: {r:?}");
    }
    let adapter = WindowInner::from_pub(ui.window()).window_adapter();
    let preferred = |o, size| item.borrow().as_ref().layout_info(o, size, &adapter, &item).preferred;
    assert!(preferred(Orientation::Horizontal, text.height()) <= text.width() + 0.5, "elided {caption}");
    assert!(preferred(Orientation::Vertical, text.width()) <= text.height() + 0.5, "clipped {caption}");
    let picture = ui.window().take_snapshot().unwrap();
    let ink = ui.global::<ui::Theme>().get_text();
    let painted = |x: usize, y: usize| {
        let p = picture.as_slice()[y * picture.width() as usize + x];
        p.r.abs_diff(ink.red()) < 30 && p.g.abs_diff(ink.green()) < 30 && p.b.abs_diff(ink.blue()) < 30
    };
    assert!((text.min_y() as usize..text.max_y() as usize).any(|y|
        (text.min_x() as usize..text.max_x() as usize).any(|x| painted(x, y))), "invisible {caption}");
    // Test the outline at the edges, outside even a full-height bar.
    let x = slot.min_x().round() as usize;
    let last = slot.max_x().round() as usize - 1;
    let y = slot.min_y().round() as usize;
    assert!(last > x + 3 && slot.height() >= 65.);
    for edge in [x, last] {
        assert!((y + 2..y + 63).all(|row| painted(edge, row)), "missing outline on {caption} at {edge}");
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
            let at = slots(ui)[1].1.center();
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
        let previous_bars = before.row_data(series).unwrap().bars;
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
        let labels = charts::bar_labels(&answer);
        check(win, 4, &labels[offset + 4], 830.);
        assert_eq!(charts(), before);
        assert_eq!(charts().row_data(series).unwrap().bars, previous_bars);
        let spoken: Vec<_> = slots(ui).into_iter().map(|(label, _)| label).collect();
        assert_eq!(spoken, labels[offset..offset + previous_bars.row_count()]);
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
        ctl.apply_page(short.clone(), view.get_scroll_y());
        win.settle();
        check(win, 2, &labels[33], 830.);
        assert_ne!(slots(), before);
        ctl.apply_page(ready_answer(&answer), view.get_scroll_y());
        win.settle();
        check(win, 2, &labels[33], 830.);
        win.key(Key::RightArrow);
        check(win, 3, &labels[34], 830.);
        ctl.apply_page(short, view.get_scroll_y());
        win.settle();
        win.key(Key::RightArrow); // Already at the new right edge.
        check(win, 2, &labels[33], 830.);
        assert_eq!(sought.get(), 0);
    });
}

fn daily_stats() -> PageData {
    use nexus_core::nexus::events::habits;
    let today = LocalDate::from_ymd(2026, 12, 30).unwrap();
    let mut answer = example(12);
    answer.days[0].date = today;
    answer.rule = lookback::CountRule::AllStarts;
    let query = lookback::Query { rule: answer.rule, ..core_page::query(600) };
    let calendar = habits::Calendar { query, today, month: None };
    let data = lookback::StatsData::Lookback { answer: Box::new(answer), first_heard: None };
    let mut page = crate::pages::stats_page(2, None, "", None, &[]);
    (page.stats_habits, page.stats_habits_note) = habits::project(2, &data, Some(calendar));
    page
}

#[test]
fn real_daily_caption_fits_beside_the_narrow_queue() {
    run(|win, _| {
        let ui = &win.ctl.ui;
        ui.window().set_size(slint::LogicalSize::new(820., 560.));
        ui.global::<ui::App>().set_queue_over(true);
        let data = daily_stats();
        let caption = data.stats_habits[0].bars[29].text.clone();
        assert_eq!(caption, "Today, Wed 30 Dec 2026 · 12 starts");
        win.ctl.apply_page(data, 0.);
        win.settle();
        tab_to_chart(win);
        for _ in 0..29 { win.key(Key::RightArrow); }
        check(win, 29, &caption, 532.);
    });
}

fn withdraw_stats(sign_out: bool) {
    run(|win, mut live| {
        let ctl = &win.ctl;
        let ui = &ctl.ui;
        ctl.open_stats_fixture(2);
        let view = ui.global::<ui::View>();
        let data = daily_stats();
        let day = &data.stats_habits[0];
        let mut old = vec![day.title.clone(), day.range.clone(), day.scale.clone(), data.stats_habits_note.clone()];
        old.extend(data.stats_habits.iter().flat_map(|c| c.bars.iter().map(|b| b.text.clone())));
        let reading = day.bars[0].text.clone();
        let text = || current_word_items(ui).into_iter().map(|(s, _)| s).collect::<Vec<_>>();
        let labels = || charts::labels(ui).into_iter().map(|(s, _)| s).collect::<Vec<_>>();
        ctl.apply_page(data, 0.);
        win.settle();
        assert!(old[..4].iter().all(|s| !s.is_empty() && text().contains(s)));
        tab_to_chart(win);
        assert!(text().contains(&reading));
        let spoken = labels();
        assert!(old[4..].iter().all(|s| spoken.contains(s)));
        if sign_out {
            ctl.leave("");
        } else {
            live.access.held = true;
            listening::TEST_DECEMBER.set(Some((live, noon())));
            listening::held_is(ctl, true);
        }
        // No layout, timers, key events or snapshots before either check.
        let retained = |items: Vec<String>| items.into_iter().filter(|s| old.contains(s)).collect::<Vec<_>>();
        let words = retained(text());
        let names = retained(labels());
        assert!(words.is_empty() && names.is_empty(), "text {words:?}, labels {names:?}");
        assert_eq!(view.get_stats_habits().row_count(), 0);
        assert!(delegated(ui).is_none());
        win.settle();
        assert!(retained(text()).is_empty() && retained(labels()).is_empty());
    });
}

#[test]
fn stats_withdrawal_clears_chart_text_now() { withdraw_stats(false); }
#[test]
fn stats_sign_out_clears_chart_text_now() { withdraw_stats(true); }

// Keep the same chart under the keyboard as Playlists appears between
// the earlier rankings and Days, then remove it from the middle again.
fn shift_plot(plot: usize, offset: usize) {
    run(|win, live| {
        let ctl = &win.ctl;
        let ui = &ctl.ui;
        ui.global::<ui::App>().set_queue_open(true);
        painted(ctl, live);
        let view = ui.global::<ui::View>();
        let mut early = two_dates(example(3));
        early.playlists.clear();
        early.unique_playlists = 0;
        let late = two_dates(example(4));
        ctl.apply_page(ready_answer(&early), 0.);
        win.settle();
        tab_to_chart(win);
        for _ in 0..plot { win.key(Key::Tab); }
        for _ in 0..3 { win.key(Key::RightArrow); }
        check(win, 3, &charts::bar_labels(&early)[offset + 3], 830.);
        let sought = Rc::new(Cell::new(0));
        let seen = sought.clone();
        ui.global::<ui::Player>().on_seek_by(move |_| seen.set(seen.get() + 1));
        let count = view.get_december().blocks.row_count();
        for (reply, expected) in [(&late, count + 1), (&early, count)] {
            let labels = charts::bar_labels(reply);
            ctl.apply_page(ready_answer(reply), view.get_scroll_y());
            win.settle();
            assert_eq!(view.get_december().blocks.row_count(), expected);
            check(win, 3, &labels[offset + 3], 830.);
            win.key(Key::RightArrow);
            assert_eq!(sought.get(), 0, "shifted plot sent Right to the player");
            check(win, 4, &labels[offset + 4], 830.);
            win.key(Key::LeftArrow);
        }
    });
}

#[test]
fn shift_before_days() { shift_plot(0, 0); }
#[test]
fn shift_before_weekdays() { shift_plot(1, 31); }
#[test]
fn shift_before_hours() { shift_plot(2, 38); }

#[test]
fn shift_before_focused_song_uses_its_new_slot() {
    run(|win, live| {
        let ctl = &win.ctl;
        painted(ctl, live);
        let view = ctl.ui.global::<ui::View>();
        let activated = Rc::new(Cell::new(None));
        let seen = activated.clone();
        view.on_december_activate(move |slot, row| seen.set(Some((slot, row))));
        // Core currently orders Songs first. Insert Artists ahead of it at
        // the projection boundary without changing the surviving sections.
        let mut plain = ready(2);
        let blocks = &mut plain.december.as_mut().unwrap().view.blocks;
        let artists = blocks.remove(2);
        let mut longer = plain.clone();
        longer.december.as_mut().unwrap().view.blocks.insert(1, artists);
        ctl.apply_page(plain.clone(), 0.);
        win.settle();
        ctl.ui.invoke_keys_to_window();
        for _ in 0..3 { win.key(Key::Tab); }
        let rows = view.get_december().blocks.row_data(1).unwrap().rows;
        assert_eq!(rows.row_data(0).unwrap().track.id, "song");
        for (page, slot) in [(longer, 2), (plain, 1)] {
            ctl.apply_page(page, view.get_scroll_y());
            win.settle();
            win.key(Key::Return);
            assert_eq!(activated.take(), Some((slot, 0)));
            assert_eq!(view.get_december().blocks.row_data(slot as usize).unwrap().rows, rows);
            let focus = WindowInner::from_pub(ctl.ui.window()).focus_item.borrow().upgrade().unwrap();
            let row = rect(&focus);
            assert!(row.min_y() >= view.get_search_top() && row.max_y() <= 662., "rank offscreen: {row:?}");
        }
        let mut replaced = example(2);
        replaced.songs[0].key = "another".into();
        ctl.apply_page(ready_answer(&replaced), view.get_scroll_y());
        win.settle();
        assert_ne!(view.get_december().blocks.row_data(1).unwrap().rows, rows);
        win.key(Key::Return);
        assert_eq!(activated.take(), None);
    });
}
