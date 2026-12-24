use super::*;
use slint::private_unstable_api::re_exports::LogicalRect;

mod first_song;
mod period_keys;
mod pictures;
mod ranks;
mod stats_keys;
mod stats_notice;

// In the page and its scrollable children. The ranked song repeats the opening
// card's title, so take the last instance in reading order.
fn last_text(win: &Shown, wanted: &str) -> LogicalRect {
    fn visit(item: &ItemRc, wanted: &str, found: &mut Option<LogicalRect>) {
        let text = item.downcast::<ComplexText>().map(|t| t.as_pin_ref().text().to_string())
            .or_else(|| item.downcast::<SimpleText>().map(|t| t.as_pin_ref().text().to_string()));
        if text.as_deref() == Some(wanted) {
            let r = item.geometry();
            *found = Some(LogicalRect::new(item.map_to_window(r.origin), r.size));
        }
        let mut child = item.first_child();
        while let Some(at) = child {
            visit(&at, wanted, found);
            child = at.next_sibling();
        }
    }
    let mut found = None;
    visit(&WindowInner::from_pub(win.ctl.ui.window()).window_item_rc().unwrap(), wanted, &mut found);
    found.unwrap_or_else(|| panic!("missing text {wanted}"))
}

#[test]
fn december_keys_reach_the_last_paragraph_and_return_to_the_header() {
    run(|win, live| {
        let ctl = &win.ctl;
        let view = ctl.ui.global::<ui::View>();
        let moved = Rc::new(Cell::new(false));
        let called = moved.clone();
        view.on_move_selection(move |_, _| called.set(true));
        painted(ctl, live);
        for (width, height, plays) in [(820., 560., 1), (820., 560., 3), (1143., 746., 3)] {
            ctl.ui.window().set_size(slint::LogicalSize::new(width, height));
            ctl.ui.global::<ui::App>().set_queue_open(width >= 1100.);
            let mut answer = example(plays);
            answer.genres.clear(); // No remaining live link, even to a genre search.
            answer.unique_genres = 0;
            ctl.apply_page(page(&answer), 0.);
            win.settle();
            ctl.ui.invoke_keys_to_window();
            win.key(Key::Tab); // Back has focus.
            let last = || last_text(win, core_page::ABOUT_LINES.last().unwrap());
            let bottom = height - 84.; // Above the player, with no one-host strip.
            assert!(last().max_y() > bottom);
            win.key(Key::DownArrow);
            let step = view.get_scroll_y();
            assert!(step < 0., "Down did not scroll at {width}, {plays} plays");
            win.key(Key::UpArrow);
            assert_eq!(view.get_scroll_y(), 0.);
            win.key(Key::End);
            let end = view.get_scroll_y();
            assert!(last().min_y() >= view.get_search_top() && last().max_y() <= bottom);
            win.key(Key::DownArrow);
            assert_eq!(view.get_scroll_y(), end, "scrolled past About");
            win.key(Key::PageUp);
            assert!(view.get_scroll_y() > end);
            win.key(Key::Home);
            win.key(Key::UpArrow);
            assert_eq!(view.get_scroll_y(), 0.);
            assert!(last_text(win, core_page::TITLE).min_y() >= view.get_search_top());
            for _ in 0..12 {
                win.key(Key::PageDown);
                if view.get_scroll_y() == end { break; }
            }
            assert_eq!(view.get_scroll_y(), end, "Page Down stopped before About");
            assert!(last().max_y() <= bottom);
            win.key(Key::Home);
            assert_eq!(view.get_scroll_y(), 0.);
            assert!(!moved.get(), "December sent a scroll key to track selection");
        }
        assert_eq!(win.plays.get(), 0);
    });
}

#[test]
fn december_scroll_keys_respect_queue_focus() {
    run(|win, live| {
        let ctl = &win.ctl;
        painted(ctl, live);
        let app = ctl.ui.global::<ui::App>();
        let player = ctl.ui.global::<ui::Player>();
        let view = ctl.ui.global::<ui::View>();
        app.set_queue_open(true);
        player.set_queue(slint::ModelRc::new(slint::VecModel::from(vec![ui::Track::default(); 3])));
        player.set_queue_cursor(0);
        ctl.ui.invoke_keys_to_window();
        win.key(Key::F6);
        assert!(app.get_keys_in_queue());
        win.key(Key::DownArrow);
        assert_eq!(player.get_queue_cursor(), 1);
        win.key(Key::UpArrow);
        assert_eq!(player.get_queue_cursor(), 0);
        for key in [Key::End, Key::Home, Key::PageDown, Key::PageUp] {
            win.key(key);
            assert_eq!(view.get_scroll_y(), 0., "the queue owns the keys");
        }
        win.key(Key::F6);
        win.key(Key::PageDown);
        assert!(!app.get_keys_in_queue() && view.get_scroll_y() < 0.);
        assert_eq!(player.get_queue_cursor(), 0);
    });
}

// Use the real history and loading shell. As in the Stats return test, nobody
// runs the worker's posted jobs. Supply the answer at the paint boundary.
fn back_to_loading(win: &Shown, live: Live, destination: Route) -> f32 {
    let ctl = &win.ctl;
    painted(ctl, live);
    let view = ctl.ui.global::<ui::View>();
    let saved = 180. - last_text(win, "Glasswork").min_y();
    assert!(saved < -300.);
    view.set_scroll_y(saved);
    win.settle();
    ctl.navigate_with(destination.clone(), Some(PageData::default()));
    assert_eq!(ctl.current_route(), Some(destination));
    assert!(view.get_december().title.is_empty());
    ctl.step(-1);
    win.settle();
    assert_eq!(ctl.current_route(), Some(listening::december_route(live)));
    assert_eq!(view.get_december().message, core_page::LOADING_MESSAGE);
    view.set_scroll_y(0.); // Short shell has no scroll range.
    saved
}

#[test]
fn december_back_restores_the_ranked_row_once_then_the_stats_chip() {
    run(|win, live| {
        let ctl = &win.ctl;
        let view = ctl.ui.global::<ui::View>();
        for destination in [Route::Album("glass".into()), Route::Artist("juniper".into()),
                            Route::Playlist("night".into()), Route::Genre("Folk".into())] {
            let saved = back_to_loading(win, live, destination);
            ctl.apply_page(ready(2), view.get_scroll_y());
            win.settle();
            assert_eq!(view.get_scroll_y(), saved, "lost December position during loading");
            assert!((last_text(win, "Glasswork").min_y() - 180.).abs() < 1.);
            view.set_scroll_y(-104.);
            ctl.apply_page(ready(3), view.get_scroll_y());
            win.settle();
            assert_eq!(view.get_scroll_y(), -104., "restored twice");

            ctl.step(-1);
            win.settle();
            assert_eq!(ctl.current_route(), Some(Route::Stats(2023)));
            view.set_scroll_y(0.);
            let mut parent = crate::pages::stats_page(2023, None, "", None, &[]);
            parent.stats = vec![("5".into(), "plays".into()); 36];
            ctl.apply_page(parent, view.get_scroll_y());
            win.settle();
            assert_eq!(view.get_scroll_y(), -228.);
            assert_eq!(view.get_sub_kinds().row_data(view.get_sub_kind() as usize).unwrap(), "2023");

            ctl.step(1);
            win.settle();
            view.set_scroll_y(0.);
            ctl.apply_page(ready(3), view.get_scroll_y());
            win.settle();
            assert_eq!(view.get_scroll_y(), -104., "Forward lost the newer place");
        }
    });
}

#[test]
fn december_back_clamps_to_the_shorter_answer() {
    run(|win, live| {
        win.ctl.ui.window().set_size(slint::LogicalSize::new(820., 560.));
        win.ctl.ui.global::<ui::App>().set_queue_open(false);
        let saved = back_to_loading(win, live, Route::Album("glass".into()));
        let view = win.ctl.ui.global::<ui::View>();
        win.ctl.apply_page(ready(1), view.get_scroll_y());
        win.settle();
        assert!(saved < view.get_scroll_y() && view.get_scroll_y() < 0.);
        let end = last_text(win, core_page::ABOUT_LINES.last().unwrap()).max_y();
        assert!((420.0..=476.0).contains(&end), "last paragraph ends at {end}");
    });
}

#[test]
fn december_pending_return_yields_to_home_navigation_and_withdrawal() {
    run(|win, live| {
        let ctl = &win.ctl;
        let view = ctl.ui.global::<ui::View>();
        for action in ["Home", "leave", "withdraw"] {
            back_to_loading(win, live, Route::Album("glass".into()));
            match action {
                "Home" => {
                    ctl.ui.invoke_keys_to_window();
                    win.key(Key::Home); // Already at zero. The key still cancels the return.
                }
                "leave" => {
                    ctl.step(-1);
                    assert_eq!(ctl.current_route(), Some(Route::Stats(2023)));
                    listening::open_december(ctl); // A fresh press, not Forward.
                }
                _ => {
                    listening::december_changed(ctl, None, noon());
                    cleared(ctl);
                    listening::december_changed(ctl, Some(live), noon());
                    listening::open_december(ctl);
                }
            }
            assert_eq!(ctl.current_route(), Some(listening::december_route(live)));
            ctl.apply_page(ready(3), view.get_scroll_y());
            win.settle();
            assert_eq!(view.get_scroll_y(), 0., "stale position after {action}");
        }
    });
}

#[test]
fn december_song_body_selects_on_click_and_plays_once_on_double_click() {
    use slint::{LogicalPosition, platform::PointerEventButton};
    run(|win, live| {
        let ctl = &win.ctl;
        let view = ctl.ui.global::<ui::View>();
        let player = ctl.ui.global::<ui::Player>();
        let queue = slint::ModelRc::new(slint::VecModel::from(vec![
            ui::Track { title: "Keep this next".into(), ..Default::default() },
            ui::Track { title: "Keep this too".into(), ..Default::default() },
        ]));
        player.set_queue(queue.clone());
        // Keep real selection. Count both possible routes to playback BEFORE
        // either can replace the queue, without starting an audio engine.
        view.on_track_clicked(|index, ctrl, shift| {
            crate::controller::with(|ctl| ctl.track_clicked(index as usize, ctrl, shift));
        });
        let activated = Rc::new(Cell::new(0));
        let count = activated.clone();
        view.on_december_activate(move |_, _| count.set(count.get() + 1));
        let count = activated.clone();
        view.on_track_activated(move |_| count.set(count.get() + 1));
        let window = ctl.ui.window();
        let song_body = || {
            win.settle();
            let title = || last_text(win, "Glass Lantern");
            view.set_scroll_y(view.get_scroll_y() + 220. - title().min_y());
            win.settle();
            let at = title().center();
            assert!((200.0..260.0).contains(&at.y));
            let position = LogicalPosition::new(at.x, at.y);
            window.dispatch_event(WindowEvent::PointerMoved { position });
            position
        };
        let click = |position| {
            let button = PointerEventButton::Left;
            window.dispatch_event(WindowEvent::PointerPressed { position, button });
            window.dispatch_event(WindowEvent::PointerReleased { position, button });
        };
        for (width, height) in [(820., 560.), (1143., 746.)] {
            window.set_size(slint::LogicalSize::new(width, height));
            ctl.ui.global::<ui::App>().set_queue_open(width >= 1100.);
            painted(ctl, live);
            let position = song_body();
            click(position);
            assert_eq!(activated.get(), 0, "one click started playback at {width}");
            assert_eq!(player.get_queue(), queue);
            assert_eq!(view.get_selection_count(), 1);
            assert_eq!(view.get_cursor_row(), 0);
            slint::platform::update_timers_and_animations();
            click(position);
            assert_eq!(activated.take(), 1, "double-click must play exactly once at {width} {position:?}");

            ctl.clear_selection();
            ctl.apply_page(page(&example(2)), 0.); // Same words, no library match.
            let missing = song_body();
            click(missing);
            click(missing);
            assert_eq!(activated.get(), 0, "unavailable song activated");
            assert_eq!(view.get_selection_count(), 0);
            assert_eq!(win.plays.get(), 0);
        }
    });
}

#[test]
fn december_pointer_back_leaves_space_for_playback() {
    use slint::{LogicalPosition, platform::PointerEventButton};
    run(|win, live| {
        let ctl = &win.ctl;
        let view = ctl.ui.global::<ui::View>();
        ctl.ui.global::<ui::App>().on_go_back(|| { crate::controller::with(|ctl| ctl.step(-1)); });
        view.on_open_december(|| { crate::controller::with(listening::open_december); });
        for button in [PointerEventButton::Left, PointerEventButton::Back] {
            painted(ctl, live);
            let at = last_text(win, "Back").center();
            // Exercise the app's side-button handler in the panel margin,
            // outside the header button's own pointer handler.
            let position = if button == PointerEventButton::Back {
                LogicalPosition::new(500., 66.) // panel padding above the scroll view
            } else { LogicalPosition::new(at.x, at.y) };
            let window = ctl.ui.window();
            window.dispatch_event(WindowEvent::PointerMoved { position });
            window.dispatch_event(WindowEvent::PointerPressed { position, button });
            window.dispatch_event(WindowEvent::PointerReleased { position, button });
            win.settle();
            assert_eq!(ctl.current_route(), Some(Route::Stats(2023)), "Back via {button:?}");
            let before = win.plays.get();
            win.key(" ");
            assert_eq!(win.plays.get(), before + 1, "Space after {button:?}");
            assert_eq!(ctl.current_route(), Some(Route::Stats(2023)));
        }
    });
}

#[test]
fn december_keyboard_back_allows_enter_to_reopen() {
    run(|win, live| {
        let ctl = &win.ctl;
        ctl.ui.global::<ui::App>().on_go_back(|| { crate::controller::with(|ctl| ctl.step(-1)); });
        ctl.ui.global::<ui::View>().on_open_december(|| { crate::controller::with(listening::open_december); });
        painted(ctl, live);
        ctl.ui.invoke_keys_to_window();
        win.key(Key::Tab);
        win.key(" ");
        assert_eq!(ctl.current_route(), Some(Route::Stats(2023)));
        win.key(Key::Return);
        assert_eq!(ctl.current_route(), Some(listening::december_route(live)));
        assert_eq!(win.plays.get(), 0);
    });
}

#[test]
fn december_posted_offline_session_clears_before_next_turn() {
    run(|win, mut live| {
        painted(&win.ctl, live);
        live.access.session.offline = true;
        listening::TEST_DECEMBER.set(Some((live, noon())));
        let posted = test_loop::single_reply(listening::session_changed);
        assert!(listening::fixture_has_december());
        posted();
        cleared(&win.ctl);
    });
}

#[test]
fn december_hidden_then_restored_without_recording_stays_clear() {
    run(|win, mut live| {
        painted(&win.ctl, live);
        listening::hide(&win.ctl);
        assert!(win.ctl.ui.global::<ui::View>().get_december().title.is_empty());
        assert!(!listening::fixture_has_december());
        live.recording = RecordingState::Off;
        listening::TEST_DECEMBER.set(Some((live, noon())));
        listening::restore(&win.ctl);
        cleared(&win.ctl);
    });
}

#[test]
fn december_leaving_the_account_forgets_the_visit() {
    run(|win, live| {
        painted(&win.ctl, live);
        win.ctl.leave("");
        cleared(&win.ctl);
    });
}
