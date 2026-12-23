//! The period choices of "Your stats", and the years under All time, take the keyboard
//! (WIN-FIX1 A, x38 W2): one Tab stop a row, Left and Right move the mark, Return or Space
//! chooses. The page's own keys, the queue's and the charts' are as they were.
use super::*;
use nexus_core::nexus::events::habits::{HabitBar, HabitChart};
use slint::platform::WindowEvent;
use slint::private_unstable_api::re_exports::AccessibleStringProperty;

const PERIODS: [&str; 4] = crate::pages::STATS_PERIODS;
const YEARS: [(&str, usize); 8] = [("Everything", 3), ("Last 3 months", 4), ("Last 6 months", 5),
    ("Last 12 months", 6), ("2026", 2026), ("2025", 2025), ("2024", 2024), ("2023", 2023)];

/// Page and queue at both walked sizes; the right edge of what the queue leaves in sight.
const SIZES: [(f32, f32, f32); 2] = [(820., 560., 532.), (1143., 746., 830.)];

struct Page { win: Shown, seeks: Rc<Cell<i32>>, songs: Rc<Cell<u32>> }

fn figures(period: usize, charts: bool, songs: usize) -> PageData {
    let mut page = crate::pages::stats_page(period, None, "", None, &[]);
    page.stats = (1..=6).map(|i| (format!("Figure {i}"), "minutes listened".into())).collect();
    if period >= 3 {
        page.filters = YEARS.iter().map(|(name, code)| (name.to_string(), *code)).collect();
        page.filter = YEARS.iter().position(|(_, code)| *code == period).unwrap();
    }
    if charts {
        page.stats_habits.push(HabitChart {
            title: "Song starts by hour".into(), range: String::new(), scale: "2 starts".into(), previous: None, next: None,
            bars: ["12 am to 1 am, 0 starts", "1 am to 2 am, 2 starts"].iter().map(|s| HabitBar {
                text: s.to_string(), height: 20, tick: String::new(), today: false,
            }).collect(),
        });
    }
    page.tracks_title = "Top songs".into();
    page.songs = (0..songs).map(|i| Song { id: i.to_string(), title: format!("Song {i}"), ..Default::default() }).collect();
    page
}

/// The page as the app has it: a chosen period is navigated to, and its figures then arrive.
fn page(period: usize, charts: bool, (width, height, _): (f32, f32, f32)) -> Page {
    let win = Shown::new("period-keys", width, height);
    win.ctl.open_stats_fixture(period);
    let ui = &win.ctl.ui;
    let (view, app, player) = (ui.global::<ui::View>(), ui.global::<ui::App>(), ui.global::<ui::Player>());
    view.on_set_kind(|index| { crate::controller::with(|ctl| ctl.navigate(Route::Stats(index as usize))); });
    view.on_set_sub_kind(|index| { crate::controller::with(|ctl| ctl.navigate(Route::Stats(YEARS[index as usize].1))); });
    view.on_move_selection(|delta, extend| { crate::controller::with(|ctl| ctl.move_selection(delta, extend)); });
    let (seeks, songs) = (Rc::new(Cell::new(0)), Rc::new(Cell::new(0)));
    let (sought, played) = (seeks.clone(), songs.clone());
    player.on_seek_by(move |_| sought.set(sought.get() + 1));
    view.on_activate_selection(move || played.set(played.get() + 1));
    player.set_queue(slint::ModelRc::new(slint::VecModel::from(vec![ui::Track::default(); 3])));
    app.set_queue_open(width >= 1100.);
    app.set_queue_over(width < 1100.);
    let page = Page { win, seeks, songs };
    page.arrive(period, charts);
    page.win.ctl.ui.invoke_keys_to_window();
    page
}

impl Page {
    fn arrive(&self, period: usize, charts: bool) {
        self.win.ctl.apply_page(figures(period, charts, 3), 0.);
        self.win.settle();
    }

    fn period(&self) -> usize {
        match self.win.ctl.current_route() { Some(Route::Stats(period)) => period, other => panic!("left the page for {other:?}") }
    }

    /// What has the keyboard, as a screen reader says it, and where it is.
    fn focused(&self) -> Option<(String, LogicalRect)> {
        // The nearest named item around it, as the screen reader's side finds it.
        fn within(at: &ItemRc, wanted: &ItemRc, named: Option<ItemRc>) -> Option<ItemRc> {
            let named = if at.is_accessible() { Some(at.clone()) } else { named };
            if at == wanted { return named; }
            let mut child = at.first_child();
            while let Some(next) = child {
                if let Some(found) = within(&next, wanted, named.clone()) { return Some(found); }
                child = next.next_sibling();
            }
            None
        }
        let window = WindowInner::from_pub(self.win.ctl.ui.window());
        let wanted = window.focus_item.borrow().upgrade()?;
        let item = within(&window.window_item_rc()?, &wanted, None)?;
        let name = item.accessible_string_property(AccessibleStringProperty::Label)?.to_string();
        let r = item.geometry();
        Some((name, LogicalRect::new(item.map_to_window(r.origin), r.size)))
    }

    /// The choice with the keyboard: one of `names`, drawn with its ring, all of it in sight.
    fn mark(&self, names: &[&str], right: f32) -> Option<String> {
        let (name, at) = self.focused()?;
        if !names.contains(&name.as_str()) { return None; }
        assert!(at.min_x() >= 232. && at.max_x() <= right + 0.5, "{name} is out of sight at {at:?}");
        let ui = &self.win.ctl.ui;
        let (view, theme) = (ui.global::<ui::View>(), ui.global::<ui::Theme>());
        let chosen = [(view.get_kinds(), view.get_kind()), (view.get_sub_kinds(), view.get_sub_kind())].into_iter()
            .any(|(names, at)| names.row_data(at as usize).is_some_and(|chosen| chosen == name.as_str()));
        let ink = if chosen { theme.get_base() } else { theme.get_text() };
        let picture = ui.window().take_snapshot().unwrap();
        let (x, y) = (at.min_x().round() as usize + 4, at.center().y as usize);
        let p = picture.as_slice()[y * picture.width() as usize + x];
        assert!(p.r.abs_diff(ink.red()) < 30 && p.g.abs_diff(ink.green()) < 30 && p.b.abs_diff(ink.blue()) < 30,
            "no ring drawn on {name}: {p:?} for {ink:?}");
        Some(name)
    }

    /// Tab until a choice of `names` has the keyboard: a person gives up long before twenty.
    fn tab_to(&self, names: &[&str], right: f32) -> String {
        for _ in 0..20 {
            self.win.key(Key::Tab);
            if let Some(name) = self.mark(names, right) { return name; }
        }
        panic!("twenty Tabs never reached any of {names:?}");
    }

    fn on_chart(&self) -> bool {
        self.focused().is_some_and(|(name, _)| name == "Song starts by hour")
    }

    fn nothing_else_happened(&self) {
        assert_eq!((self.win.plays.get(), self.seeks.get(), self.songs.get()), (0, 0, 0), "play/pause, seeks, songs played");
    }
}

#[test]
fn period_keys_tab_reaches_the_chosen_period_once_and_goes_on_to_the_charts() {
    let _loop = test_loop::take();
    for size in SIZES {
        for period in [0, 2] {
            let page = page(period, true, size);
            assert_eq!(page.tab_to(&PERIODS, size.2), PERIODS[period]);
            assert!(!page.win.ctl.ui.global::<ui::App>().get_keys_in_queue());
            page.win.key(Key::Tab);
            assert!(page.on_chart(), "the next Tab is on {:?}", page.focused());
            page.nothing_else_happened();
        }
    }
}

#[test]
fn period_keys_left_and_right_move_the_mark_and_return_or_space_chooses() {
    let _loop = test_loop::take();
    for size in SIZES {
        let page = page(0, true, size);
        page.tab_to(&PERIODS, size.2);
        for (key, at) in [(Key::LeftArrow, 0), (Key::RightArrow, 1), (Key::RightArrow, 2), (Key::RightArrow, 3),
            (Key::RightArrow, 3), (Key::LeftArrow, 2)] {
            page.win.key(key);
            assert_eq!(page.mark(&PERIODS, size.2).as_deref(), Some(PERIODS[at]));
            assert_eq!(page.period(), 0, "moving the mark chose a period");
        }
        page.win.key(Key::Return);
        assert_eq!(page.period(), 2);
        // The keyboard stays on the choice while the figures are looked up, and once they come.
        assert_eq!(page.mark(&PERIODS, size.2).as_deref(), Some(PERIODS[2]));
        page.arrive(2, true);
        assert_eq!(page.mark(&PERIODS, size.2).as_deref(), Some(PERIODS[2]));
        page.win.key(Key::LeftArrow);
        page.win.key(" ");
        assert_eq!(page.period(), 1);
        assert_eq!(page.mark(&PERIODS, size.2).as_deref(), Some(PERIODS[1]));
        page.nothing_else_happened();
    }
}

#[test]
fn period_keys_leaving_without_choosing_comes_back_to_the_chosen_period() {
    let _loop = test_loop::take();
    let page = page(1, true, SIZES[1]);
    page.tab_to(&PERIODS, SIZES[1].2);
    page.win.key(Key::RightArrow);
    page.win.key(Key::RightArrow);
    page.win.key(Key::Tab);
    assert!(page.on_chart());
    page.win.key(Key::Backtab);
    assert_eq!(page.mark(&PERIODS, SIZES[1].2).as_deref(), Some(PERIODS[1]));
    assert_eq!(page.period(), 1);
}

#[test]
fn period_keys_the_years_under_all_time_take_the_same_keys() {
    let _loop = test_loop::take();
    let names = YEARS.map(|(name, _)| name);
    for size in SIZES {
        let page = page(0, true, size);
        page.tab_to(&PERIODS, size.2);
        for _ in 0..3 { page.win.key(Key::RightArrow); }
        page.win.key(Key::Return);
        assert_eq!(page.period(), 3);
        // On to the finer choices before the years are known; they join the row under the mark.
        page.win.key(Key::Tab);
        assert_eq!(page.mark(&names, size.2).as_deref(), Some("Everything"));
        page.arrive(3, true);
        assert_eq!(page.mark(&names, size.2).as_deref(), Some("Everything"));
        for (name, _) in &YEARS[1..] {
            page.win.key(Key::RightArrow);
            assert_eq!(page.mark(&names, size.2).as_deref(), Some(*name));
        }
        page.win.key(Key::RightArrow);
        page.win.key(Key::Return);
        assert_eq!(page.period(), 2023);
        page.arrive(2023, true);
        assert_eq!(page.mark(&names, size.2).as_deref(), Some("2023"));
        page.win.key(Key::Tab);
        assert!(page.on_chart());
        page.win.key(Key::Backtab);
        page.win.key(Key::Backtab);
        assert_eq!(page.mark(&PERIODS, size.2).as_deref(), Some("All time"));
        page.nothing_else_happened();
    }
}

#[test]
fn period_keys_an_empty_period_is_not_a_trap_and_f6_still_changes_lists() {
    let _loop = test_loop::take();
    for size in SIZES {
        // No figures, no charts, and a queue: Tab gave the keys to the queue.
        let page = page(0, false, size);
        let app = page.win.ctl.ui.global::<ui::App>();
        let player = page.win.ctl.ui.global::<ui::Player>();
        page.tab_to(&PERIODS, size.2);
        assert!(!app.get_keys_in_queue());
        page.win.key(Key::F6);
        assert!(app.get_keys_in_queue() && page.mark(&PERIODS, size.2).is_none());
        let row = player.get_queue_cursor();
        page.win.key(Key::DownArrow);
        assert_eq!(player.get_queue_cursor(), row + 1);
        page.win.key(Key::F6);
        assert!(!app.get_keys_in_queue());
        assert_eq!(page.period(), 0);
        page.nothing_else_happened();
    }
}

/// Another program in front for a while, and back: the mark is where it was, and Left and Right go
/// on from it. The last year is the hard one: with the chosen year back in sight it is out of it,
/// and Slint takes the keyboard from what is out of sight at the next key, or as one is let go (the
/// Alt of Alt+Tab).
#[test]
fn period_keys_another_program_and_back_leaves_the_mark_where_it_was() {
    let _loop = test_loop::take();
    let years = YEARS.map(|(name, _)| name);
    for size in SIZES {
        for (period, names, last) in [(0, &PERIODS[..], 2), (3, &years[..], 7)] {
            let page = page(period, true, size);
            page.tab_to(names, size.2);
            for _ in 0..last { page.win.key(Key::RightArrow); }
            assert_eq!(page.mark(names, size.2).as_deref(), Some(names[last]));
            let window = page.win.ctl.ui.window();
            window.dispatch_event(WindowEvent::KeyPressed { text: Key::Alt.into() });
            window.dispatch_event(WindowEvent::WindowActiveChanged(false));
            page.win.settle();
            window.dispatch_event(WindowEvent::KeyReleased { text: Key::Alt.into() });
            page.win.settle();
            window.dispatch_event(WindowEvent::WindowActiveChanged(true));
            page.win.settle();
            assert_eq!(page.mark(names, size.2).as_deref(), Some(names[last]), "{size:?}: {:?} has the keyboard", page.focused());
            page.win.key(Key::LeftArrow);
            // (By name: under the row's left fade the ring is drawn half as light, and `mark` misses it.)
            assert_eq!(page.focused().map(|(name, _)| name).as_deref(), Some(names[last - 1]));
            page.win.key(Key::Tab);
            assert!(page.on_chart());
            page.win.key(Key::Backtab);
            assert_eq!(page.mark(names, size.2).as_deref(), Some(names[0]), "left without choosing");
            page.nothing_else_happened();
        }
    }
}

/// The page's reading keys stay the page's, from a period choice too: Return is then the song's.
#[test]
fn period_keys_the_reading_keys_are_the_pages_and_return_plays_the_song_they_reach() {
    let _loop = test_loop::take();
    let page = page(0, true, SIZES[1]);
    let view = page.win.ctl.ui.global::<ui::View>();
    page.tab_to(&PERIODS, SIZES[1].2);
    page.win.key(Key::RightArrow);
    page.win.key(Key::DownArrow);
    assert_eq!(view.get_cursor_row(), 0);
    page.win.key(Key::End);
    assert_eq!(view.get_cursor_row(), 2);
    page.win.key(Key::Return);
    assert_eq!((page.songs.get(), page.period()), (1, 0));
    page.win.key(" ");
    assert_eq!((page.win.plays.get(), page.period()), (1, 0));
    page.win.key(Key::RightArrow);
    assert_eq!(page.seeks.get(), 1);
}

/// Green before and after: a click chooses as it did and leaves the keyboard with the window.
#[test]
fn period_keys_a_click_leaves_the_keyboard_to_the_window() {
    let _loop = test_loop::take();
    for size in SIZES {
        let page = page(0, true, size);
        let at = last_text(&page.win, PERIODS[1]).center();
        page.win.click(at.x, at.y);
        assert_eq!(page.period(), 1);
        page.win.key(" ");
        assert_eq!((page.win.plays.get(), page.period()), (1, 1));
        page.win.key(Key::RightArrow);
        assert_eq!(page.seeks.get(), 1);
    }
}

/// Green before and after: the search page shares the row and is as it was.
#[test]
fn period_keys_the_search_pages_choices_are_no_new_stop() {
    let _loop = test_loop::take();
    let page = page(0, true, SIZES[1]);
    let ui = &page.win.ctl.ui;
    let kinds = crate::pages::SEARCH_FILTERS;
    ui.global::<ui::App>().set_route("search:lantern".into());
    ui.global::<ui::View>().set_kinds(slint::ModelRc::new(slint::VecModel::from(kinds.iter().map(|k| (*k).into()).collect::<Vec<slint::SharedString>>())));
    ui.global::<ui::Player>().set_queue(Default::default());
    page.win.settle();
    ui.invoke_keys_to_window();
    for _ in 0..20 {
        page.win.key(Key::Tab);
        assert!(page.focused().is_none_or(|(name, _)| !kinds.contains(&name.as_str())));
    }
}

/// The row goes, with the keyboard on it, when another page is opened; back again, it does not
/// take the keyboard by itself.
#[test]
fn period_keys_coming_back_to_the_page_leaves_the_keyboard_to_the_window() {
    let _loop = test_loop::take();
    let page = page(0, true, SIZES[1]);
    page.tab_to(&PERIODS, SIZES[1].2);
    let ui = &page.win.ctl.ui;
    let (app, view) = (ui.global::<ui::App>(), ui.global::<ui::View>());
    let kinds = view.get_kinds();
    app.set_route("home".into());
    app.set_page(ui::Page::Home);
    view.set_kinds(Default::default());
    page.win.settle();
    app.set_route("stats".into());
    app.set_page(ui::Page::Search);
    view.set_kinds(kinds);
    page.win.settle();
    assert!(page.mark(&PERIODS, SIZES[1].2).is_none());
    page.win.key(" ");
    assert_eq!((page.win.plays.get(), page.period()), (1, 0));
    assert_eq!(page.tab_to(&PERIODS, SIZES[1].2), PERIODS[0]);
}

/// The mouse takes the keyboard back to the window from a choice, as it was before the choices
/// had it: a period clicked (the chosen one too), "Your stats" clicked in the side bar.
#[test]
fn period_keys_the_mouse_takes_the_keyboard_back_to_the_window() {
    let _loop = test_loop::take();
    for size in SIZES {
        for (clicked, period) in [(PERIODS[1], 1), (PERIODS[0], 0)] {
            let page = page(0, true, size);
            page.tab_to(&PERIODS, size.2);
            let at = last_text(&page.win, clicked).center();
            page.win.click(at.x, at.y);
            assert_eq!(page.period(), period);
            page.win.key(" ");
            assert_eq!((page.win.plays.get(), page.period()), (1, period), "{clicked} clicked, then Space");
            page.win.key(Key::RightArrow);
            assert_eq!(page.seeks.get(), 1);
        }
        let page = page(0, true, size);
        page.tab_to(&PERIODS, size.2);
        page.win.key(Key::RightArrow);
        page.win.ctl.navigate(Route::Stats(0));
        page.win.settle();
        page.win.key(" ");
        assert_eq!((page.win.plays.get(), page.period()), (1, 0), "Your stats clicked, then Space");
    }
}

/// Green before and after: so does a song clicked, which Return then plays, choosing no period.
#[test]
fn period_keys_a_song_clicked_is_what_return_plays() {
    let _loop = test_loop::take();
    let page = page(0, false, SIZES[1]);
    let view = page.win.ctl.ui.global::<ui::View>();
    page.tab_to(&PERIODS, SIZES[1].2);
    view.on_track_clicked(|index, ctrl, shift| { crate::controller::with(|ctl| ctl.track_clicked(index as usize, ctrl, shift)); });
    let at = last_text(&page.win, "Song 0").center();
    page.win.click(at.x, at.y);
    page.win.key(Key::Return);
    assert_eq!((page.songs.get(), page.period()), (1, 0), "a song clicked, then Return");
}

/// The reader's S1: the ring moved off the chosen period, to either side of it, is one stop all
/// the same: the next Tab or Shift+Tab leaves the row, whichever way it goes.
#[test]
fn period_keys_a_row_is_one_stop_wherever_the_ring_was_moved() {
    let _loop = test_loop::take();
    let years = YEARS.map(|(name, _)| name);
    for size in SIZES {
        for (period, row, chosen) in [(1, &PERIODS[..], PERIODS[1]), (4, &years[..], YEARS[1].0)] {
            for (moved, leave) in [(Key::LeftArrow, Key::Tab), (Key::RightArrow, Key::Tab),
                (Key::LeftArrow, Key::Backtab), (Key::RightArrow, Key::Backtab)]
            {
                let page = page(period, true, size);
                assert_eq!(page.tab_to(row, size.2), chosen);
                page.win.key(moved);
                let ring = page.mark(row, size.2).unwrap();
                assert_ne!(ring, chosen);
                page.win.key(leave);
                let left = format!("from {ring}, {chosen} being chosen, {}", if leave == Key::Tab { "Tab" } else { "Shift+Tab" });
                assert_eq!(page.focused().map(|(name, _)| name).filter(|name| row.contains(&name.as_str())), None, "{left}");
                if leave == Key::Tab { assert!(page.on_chart(), "{left}"); }
                // Back into the row it is on the chosen one again.
                page.win.key(if leave == Key::Tab { Key::Backtab } else { Key::Tab });
                assert_eq!(page.mark(row, size.2).as_deref(), Some(chosen), "back, {left}");
                page.nothing_else_happened();
            }
        }
    }
}

/// WIN-FIX2 D (N7): the ring moved to the last year scrolls the chosen "Everything" wholly out
/// of sight; left by one Tab, the row is still one Shift+Tab back, at "Everything".
#[test]
fn period_keys_the_chosen_year_scrolled_out_of_sight_is_still_the_way_back() {
    let _loop = test_loop::take();
    let names = YEARS.map(|(name, _)| name);
    for size in [SIZES[0], (1105., 746., 792.), SIZES[1]] {
        let page = page(3, true, size);
        page.tab_to(&names, size.2);
        let home = last_text(&page.win, "Everything").min_x();
        for _ in 1..YEARS.len() { page.win.key(Key::RightArrow); }
        assert_eq!(page.mark(&names, size.2).as_deref(), Some("2023"));
        assert!(last_text(&page.win, "Everything").max_x() < home, "Everything never left sight at {size:?}: this shows nothing");
        page.win.key(Key::Tab);
        assert!(page.on_chart(), "one Tab leaves the row at {size:?}");
        page.win.key(Key::Backtab);
        assert_eq!(page.mark(&names, size.2).as_deref(), Some("Everything"), "Shift+Tab at {size:?}");
        assert_eq!(page.period(), 3);
        page.win.key(Key::Backtab);
        assert_eq!(page.mark(&PERIODS, size.2).as_deref(), Some("All time"), "one Shift+Tab leaves it at {size:?}");
        page.nothing_else_happened();
    }
}
