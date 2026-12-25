// The worker's grant and stale delivery are covered in signin/tests/stats_reads.
// Here a completed projection is already in Slint when the window is notified.
use super::*;
use crate::{keyboard::tests::Shown, controller::{Controller, HistoryEntry, Route, test_loop}, listening::{self, reads::Live}, local_time::Here};
use chrono::{DateTime, TimeZone};
use slint::platform::{Key, WindowEvent};
use std::{cell::Cell, rc::Rc};

fn noon() -> DateTime<Here> { Here.with_ymd_and_hms(2027, 1, 2, 12, 0, 0).earliest().unwrap() }

fn run(test: impl FnOnce(&Shown, Live)) {
    let _loop = test_loop::take();
    let win = Shown::new("december-route", 1143., 746.);
    win.ctl.open_stats_fixture(0);
    let live = listening::december_fixture();
    listening::TEST_DECEMBER.set(Some((live, noon())));
    test(&win, live);
    listening::TEST_DECEMBER.set(None);
    listening::end_window_thread();
}

fn ready(n: u64) -> PageData { ready_answer(&example(n)) }

fn ready_answer(answer: &Lookback) -> PageData {
    let library = Library { songs: vec![Song { id: "song".into(), cover_art: "art".into(), ..Default::default() }], ..Default::default() };
    december::project(Some(answer), ViewState::default(), Some(&library), &[])
}

fn painted(ctl: &Rc<Controller>, live: Live) {
    let now = noon();
    let query = core_page::query((now.offset().local_minus_utc() / 60) as i16);
    let key = live.access.december(query, &now).unwrap();
    listening::fixture_paint(key, now.date_naive());
    ctl.open_stats_fixture(2023);
    let route = listening::december_route(live);
    {
        let mut nav = ctl.nav.borrow_mut();
        nav.history[0].scroll = -228.;
        nav.history.push(HistoryEntry { route, scroll: 0. });
        nav.index = 1;
    }
    ctl.apply_page(ready(2), 0.);
    assert!(words(&ctl.ui).iter().any(|s| s == "Glass Lantern"));
    assert!(ctl.ui.global::<ui::View>().get_december().blocks.iter().any(|b| b.rows.iter().any(|r| r.art == "art")));
}

fn cleared(ctl: &Controller) {
    // No event pump, timer, response or layout between notification and these checks.
    let page = ctl.ui.global::<ui::View>().get_december();
    assert!(page.title.is_empty() && page.blocks.row_count() == 0 && page.announcement.is_empty(), "December still painted");
    assert!(ctl.page.borrow().december.is_none(), "action targets or cover keys retained");
    assert!(!listening::fixture_has_december(), "retained the old selection");
    assert_eq!(ctl.current_route(), Some(Route::Stats(2023)));
    assert!(ctl.nav.borrow().history.iter().all(|h| !matches!(h.route, Route::December { .. })));
}

#[test]
fn december_off_clears_painted_page_without_session_change() {
    run(|win, live| {
        let ctl = &win.ctl;
        use nexus_core::nexus::events::recap::Recording;
        use RecordingState::*;
        // Exercise the same UI callback as show_recap. Only the machine sample
        // and clock are injected. A comparison and Off can both look On + busy.
        let choice = |sample: Live, answer, busy| {
            listening::TEST_DECEMBER.set(Some((sample, noon())));
            let mut row = crate::keyboard::test_choice(answer);
            let scope = sample.access.session.scope;
            row.account = crate::app_nexus_calls::JournalAccount { backend_id: scope.backend, account: scope.account };
            row.life = scope.life;
            row.working = busy;
            crate::nexus::put_recap_choice(&ctl.ui, Some(&row), true);
        };
        for (state, answer, busy) in [
            (SwitchingOff, Some(Recording::On), true), // pressed
            (SwitchingOff, None, true), // confirming after a lost reply
            (Off, Some(Recording::Off), false), (Unknown, None, false),
        ] {
            painted(ctl, live);
            choice(live, Some(Recording::On), true); // comparison
            assert!(!ctl.ui.global::<ui::View>().get_december().title.is_empty());
            let lost = Live { recording: state, december_epoch: live.december_epoch + 1, ..live };
            choice(lost, answer, busy);
            cleared(ctl);
            choice(Live { recording: On, ..lost }, Some(Recording::On), false);
            cleared(ctl);
        }
        painted(ctl, live);
        choice(Live { december_epoch: 2, ..live }, Some(Recording::On), false);
        cleared(ctl); // Off and On both arrived before the UI caught up.
    });
}

#[test]
fn history_held_clears_open_december() {
    run(|win, mut live| {
        let ctl = &win.ctl;
        let labels = || charts::labels(&ctl.ui).into_iter().map(|(name, _)| name)
            .filter(|name| !name.is_empty()).collect::<std::collections::BTreeSet<_>>();
        let outside = labels();
        painted(ctl, live);
        let answer = two_dates(example(3));
        ctl.apply_page(ready_answer(&answer), 0.);
        words(&ctl.ui);
        let mut before = charts::bar_labels(&answer);
        assert_eq!(before.len(), 31 + 7 + 24);
        for block in core_page::view(Some(&answer), &LibraryCandidates::default(), ViewState::default()).blocks {
            match block {
                Block::Days(days) => before.push(days.spoken),
                Block::Habits(habits) => before.push(habits.spoken),
                _ => {}
            }
        }
        let painted_labels = charts::labels(&ctl.ui);
        assert_eq!(before.len(), 64);
        assert!(before.iter().all(|s| painted_labels.iter().any(|(name, _)| name == s)));
        let page = ctl.ui.global::<ui::View>().get_december();
        let overview = page.blocks.row_data(0).unwrap();
        let rows: Vec<_> = page.blocks.iter().flat_map(|b| b.rows.iter().collect::<Vec<_>>()).collect();
        assert!(rows.iter().any(|r| r.available) && rows.iter().any(|r| !r.available));
        before.push(overview.spoken.to_string());
        before.extend(overview.figures.iter().map(|f| f.spoken.to_string()));
        before.extend(rows.iter().map(|r| r.spoken.to_string()));
        before.push("Local time was estimated for 3 plays.".into());
        // Leave the pointer in a chart slot as the page is withdrawn.
        let slot = || charts::labels(&ctl.ui).into_iter().find(|(s, _)| s == &before[0]).unwrap().1;
        let view = ctl.ui.global::<ui::View>();
        view.set_scroll_y(view.get_scroll_y() + 200. - slot().min_y());
        win.settle();
        let at = slot().center();
        ctl.ui.window().dispatch_event(WindowEvent::PointerMoved { position: slint::LogicalPosition::new(at.x, at.y) });
        assert!(words(&ctl.ui).contains(&before[0]));
        // Include automatic text labels and notices, excluding the surrounding window.
        let all = labels().difference(&outside).cloned().collect::<std::collections::BTreeSet<_>>();
        assert!(before.iter().all(|name| all.contains(name)));
        let remaining = || labels().into_iter().filter(|name| all.contains(name)).collect::<Vec<_>>();
        live.access.held = true;
        listening::TEST_DECEMBER.set(Some((live, noon())));
        listening::held_is(ctl, true);
        cleared(ctl);
        // Still the same frame. Do not settle, scroll or request a snapshot.
        let immediate = remaining();
        assert!(immediate.is_empty(), "labels retained after withdrawal: {immediate:?}");
        ctl.ui.window().take_snapshot().unwrap();
        assert!(remaining().is_empty(), "labels returned on the first paint");
        assert!(!words(&ctl.ui).contains(&before[0]), "hover survived withdrawal");
        assert_eq!(ctl.ui.global::<ui::View>().get_notice_action(), "Answer now");
        assert!(!listening::fixture_selected());
    });
}

#[test]
fn december_scope_loss_drops_rows_and_art() {
    run(|win, live| {
        let ctl = &win.ctl;
        for change in ["offline", "unverified", "restore", "life", "account", "session", "backend", "lookback", "overview", "sign out"] {
            painted(ctl, live);
            let mut next = live;
            let session = &mut next.access.session;
            match change {
                "offline" => session.offline = true,
                "unverified" => session.verified = false,
                "restore" => session.scope.restore += 1,
                "life" => session.scope.life += 1,
                "account" => session.scope.account = crate::app_nexus_calls::AccountId::new(7).unwrap(),
                "session" => session.scope.generation += 1,
                "backend" => session.scope.backend = crate::app_nexus_calls::BackendId::from_bytes([8; 16]),
                "lookback" => next.access.lookback = false,
                "overview" => next.access.overview = false,
                _ => {} // sign out
            }
            listening::december_changed(ctl, (change != "sign out").then_some(next), noon());
            cleared(ctl);
            assert_no_personal_labels(&ctl.ui);
        }
    });
}

fn assert_no_personal_labels(win: &ui::MainWindow) {
    for (name, _) in charts::labels(win) {
        for old in ["Glass Lantern", "Juniper Static", "Glasswork", "Night Drive", "2 plays", "7:42 am"] {
            assert!(!name.contains(old), "retained December label {name}");
        }
    }
}

#[test]
fn december_entry_on_every_period_without_prefetch() {
    run(|win, live| {
        let ctl = &win.ctl;
        for period in [0, 1, 2, 3, 2023] {
            ctl.open_stats_fixture(period);
            ctl.render_stats(period, 0., None, "Empty period", None);
            let view = ctl.ui.global::<ui::View>();
            view.set_notice("Status".into());
            listening::december_changed(ctl, Some(live), noon());
            let text = words(&ctl.ui);
            let pos = |s: &str| text.iter().position(|t| t == s).unwrap_or_else(|| panic!("missing {s} on {period}"));
            assert!(pos("Status") < pos(core_page::TITLE) && pos(core_page::TITLE) < pos("Empty period"));
            assert_eq!(ctl.current_route(), Some(Route::Stats(period)));
            assert!(!listening::fixture_selected(), "prefetched on {period}");
            listening::december_changed(ctl, None, noon());
            assert!(view.get_december_entry().is_empty());
        }
    });
}

#[test]
fn december_has_no_entry_as_1_x_offers_it() {
    run(|win, live| {
        let ctl = &win.ctl;
        let live = Live { december: core_page::Policy::default(), ..live };
        for period in [0, 1, 2, 3, 2023] {
            ctl.open_stats_fixture(period);
            for at in [noon() - chrono::Duration::seconds(1), noon(), noon() + chrono::Duration::days(400)] {
                listening::december_changed(ctl, Some(live), at);
                assert!(ctl.ui.global::<ui::View>().get_december_entry().is_empty());
                assert!(listening::next_wake(live, at) > at.timestamp_millis() as u64);
            }
        }
    });
}

#[test]
fn december_opens_at_noon_and_rekeys_at_midnight() {
    run(|win, live| {
        let ctl = &win.ctl;
        let before = noon() - chrono::Duration::seconds(1);
        let view = ctl.ui.global::<ui::View>();
        listening::december_changed(ctl, Some(live), before);
        assert!(view.get_december_entry().is_empty());
        assert_eq!(listening::next_wake(live, before), noon().timestamp_millis() as u64);
        for day in [noon(), noon() + chrono::Duration::days(31)] {
            listening::december_changed(ctl, Some(live), day);
            assert_eq!(view.get_december_entry(), core_page::TITLE);
        }
        painted(ctl, live);
        let offset = chrono::FixedOffset::east_opt(noon().offset().local_minus_utc() + 3600).unwrap();
        let shifted = DateTime::<Here>::from_naive_utc_and_offset(noon().naive_utc(), offset);
        assert_eq!(shifted.date_naive(), noon().date_naive());
        listening::december_changed(ctl, Some(live), shifted);
        assert_eq!(view.get_december().message, core_page::LOADING_MESSAGE, "old offset retained");
        assert_no_personal_labels(&ctl.ui);
        painted(ctl, live);
        listening::december_changed(ctl, Some(live), noon() + chrono::Duration::hours(12));
        assert_eq!(view.get_december().blocks.row_count(), 0, "previous day's figures");
        assert!(matches!(ctl.current_route(), Some(Route::December { .. })));
        listening::december_changed(ctl, Some(live), before);
        cleared(ctl);
    });
}

#[test]
fn december_and_settings_share_recording_demand() {
    for (settings, child) in [(true, false), (true, true), (false, true), (true, true), (true, false), (false, false)] {
        assert_eq!(listening::recap_wanted(settings, child, true), settings || child);
        assert!(!listening::recap_wanted(settings, child, false));
    }
}

#[test]
fn december_back_restores_chip_and_scroll() {
    run(|win, live| {
        let ctl = &win.ctl;
        let view = ctl.ui.global::<ui::View>();
        ctl.ui.global::<ui::App>().on_go_back(|| { crate::controller::with(|ctl| ctl.step(-1)); });
        for alt in [false, true] {
            painted(ctl, live);
            if alt {
                ctl.ui.window().dispatch_event(WindowEvent::KeyPressed { text: Key::Alt.into() });
                win.key(Key::LeftArrow);
                ctl.ui.window().dispatch_event(WindowEvent::KeyReleased { text: Key::Alt.into() });
            } else {
                ctl.ui.invoke_keys_to_window();
                win.key(Key::Tab);
                win.key(Key::Return);
            }
            assert_eq!(ctl.current_route(), Some(Route::Stats(2023)));
            win.settle();
            // The software backend can retain a negative offset on the short
            // shell. Reproduce the viewport having clamped it before delivery.
            view.set_scroll_y(0.);
            let mut data = crate::pages::stats_page(2023, None, "", None, &[]);
            data.stats = vec![("5".into(), "plays".into()); 36];
            ctl.apply_page(data, view.get_scroll_y());
            win.settle();
            assert_eq!(view.get_kind(), 3);
            assert_eq!(view.get_sub_kinds().row_data(view.get_sub_kind() as usize).unwrap(), "2023");
            assert_eq!(view.get_scroll_y(), -228., "lost parent scroll on Back (Alt+Left={alt})");
            let opened = Rc::new(Cell::new(false));
            let seen = opened.clone();
            view.on_open_december(move || seen.set(true));
            win.key(Key::Return);
            assert!(opened.get(), "Back lost keyboard focus on the entry");
        }
        assert!(Route::parse("december").is_none());
    });
}

#[test]
fn december_keys_open_and_refresh_without_playback() {
    run(|win, live| {
        let ctl = &win.ctl;
        let app = ctl.ui.global::<ui::App>();
        let player = ctl.ui.global::<ui::Player>();
        app.set_queue_open(true);
        player.set_queue(slint::ModelRc::new(slint::VecModel::from(vec![ui::Track::default()])));
        let (opens, refreshes) = (Rc::new(Cell::new(0)), Rc::new(Cell::new(0)));
        let count = |n: Rc<Cell<i32>>| move || n.set(n.get() + 1);
        app.on_refresh(count(refreshes.clone()));
        let view = ctl.ui.global::<ui::View>();
        view.on_open_december(count(opens.clone()));
        view.set_december_entry(core_page::TITLE.into());
        win.settle();
        ctl.ui.invoke_keys_to_window();
        win.key(Key::Tab);
        win.key(Key::Return);
        win.key(" ");
        assert_eq!(opens.get(), 2, "entry did not take both keys");
        view.set_december_entry("".into());
        painted(ctl, live);
        win.key(Key::F5);
        ctl.ui.window().dispatch_event(WindowEvent::KeyPressed { text: Key::Control.into() });
        win.key("r");
        ctl.ui.window().dispatch_event(WindowEvent::KeyReleased { text: Key::Control.into() });
        assert_eq!(refreshes.get(), 2);
        win.key(Key::F6);
        assert!(app.get_keys_in_queue());
        assert_eq!(win.plays.get(), 0);
    });
}

#[test]
fn december_refresh_keeps_focus_and_missing_rows_inert() {
    run(|win, live| {
        let ctl = &win.ctl;
        painted(ctl, live);
        let view = ctl.ui.global::<ui::View>();
        let activated = Rc::new(Cell::new(None));
        let seen = activated.clone();
        view.on_december_activate(move |slot, row| seen.set(Some((slot, row))));
        ctl.ui.invoke_keys_to_window();
        for _ in 0..3 { win.key(Key::Tab); } // Back, Refresh, first song row
        win.key(Key::Return);
        let song = activated.take().expect("song row has the keyboard");
        ctl.apply_page(ready(3), view.get_scroll_y());
        win.settle();
        win.key(Key::Return);
        assert_eq!(activated.take(), Some(song), "changed counts lost the focused song");
        let original = view.get_december().blocks;
        let ranks = original.row_data(song.0 as usize).unwrap().rows;
        let count = original.row_count();
        for (next, expected) in [(ready_answer(&two_dates(example(3))), count + 1), (ready(2), count)] {
            ctl.apply_page(next, view.get_scroll_y());
            win.settle();
            win.key(Key::Return);
            assert_eq!(activated.take(), Some(song), "changing Habits lost the focused song");
            assert!(view.get_december().blocks == original, "replaced the page model");
            assert_eq!(original.row_count(), expected);
            assert!(original.row_data(song.0 as usize).unwrap().rows == ranks, "replaced the ranked delegates");
        }
        ctl.apply_page(page(&example(3)), view.get_scroll_y());
        assert!(words(&ctl.ui).iter().any(|s| s == "Glass Lantern"));
        win.key(Key::Return);
        assert_eq!(activated.get(), None, "removed song still activated");
    });
}

mod bars;
mod fixes;
