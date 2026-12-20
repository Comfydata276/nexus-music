use super::*;
use slint::private_unstable_api::re_exports::LogicalRect;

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
