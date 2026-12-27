use super::*;
use crate::pages::{PageData, stats_page};
use events::read_queue::{Access, Call, ReadQueue, Status};
use lookback::StatsData;

fn starts() -> Vec<events::plays::Play> {
    use chrono::{FixedOffset, TimeZone};
    use events::{Began, EventId, Kind, PlayedFrom, Record, Sound, plays, recap};
    let zone = FixedOffset::east_opt(10 * 3600).unwrap();
    let rows = [(1u8, 11, 1), (2, 12, 20), (3, 12, 20)].map(|(n, month, day)| {
        let at = zone.with_ymd_and_hms(2026, month, day, 1, u32::from(n), 0).unwrap();
        let placed = Record::new(EventId::from_bytes([n; 16]), at.timestamp_millis() as u64, Kind::Start {
            song_id: "s-1".into(), title: "Lantern".into(), artist: "Pine".into(), album: "Coast".into(),
            genres: vec![], from: PlayedFrom::Queue, began: Began::PressedHere, sound: Sound::Streamed, position_ms: 0,
        }).unwrap().place(u64::from(n)).unwrap();
        recap::Row::start(&placed, recap::StartFacts::default()).unwrap().original().to_owned()
    });
    let device = account::DeviceId::new(1).unwrap();
    let mut plays = plays::read(rows.iter().map(|row| plays::StoredRow::recap(device, row, None)));
    plays.sort_by_key(|play| play.started_at_ms);
    plays[0].heard_ms = Some(45_000);
    plays
}

fn access(context: Context, lookback: bool) -> Access {
    Access {
        session: nexus_core::nexus::client::AppSession {
            scope: context.scope(), verified: true, offline: false, checking: false,
        },
        overview: true, lookback, held: false,
    }
}

fn read_for(period: usize) -> Displayed {
    let now = chrono::DateTime::parse_from_rfc3339("2026-12-20T09:00:00+10:00").unwrap();
    let key = access(tests::context(), true).stats(period, &now, stats::span(period, &now)).unwrap();
    let Page::Stats { query: Some(query), .. } = key.page() else { panic!("look-back") };
    let result = lookback::tally(&starts(), query, None, 0, None);
    let data = StatsData::Lookback { answer: Box::new(result), first_heard: None };
    Displayed::new(key, now.date_naive(), Some(Data::Stats(data)))
}

fn page(read: &Displayed) -> PageData {
    let Page::Stats { period, .. } = read.key.page() else { panic!("stats") };
    stats_page(period, None, "", read.input(), &[])
}

#[test]
fn stats_habits_follow_read() {
    let read = read_for(stats::ALL);
    let initial = page(&read);
    assert_eq!(initial.stats_habits.len(), 3);
    assert_eq!(initial.stats_habits_note, "Some listening times are estimates.");
    assert_eq!(initial.stats_habits[0].range, "1–20 Dec 2026");
    assert!(initial.stats_habits[0].bars[19].today);
    let previous = initial.stats_habits[0].previous.as_ref().unwrap().token.clone();

    let json = serde_json::to_value(&initial).unwrap();
    assert!(json.get("stats_habits").is_none() && json.get("stats_habits_note").is_none());

    // Run the actual Windows read, paging after all_starts before heard_30s.
    let key = read.key;
    let ctx = tests::context();
    let day = read.today.unwrap().date();
    let receipt = || account::Receipt {
        stamp: Stamp {
            backend: ctx.backend, account: ctx.account, restore: ctx.restore, life: ctx.life,
            change: 7, tag: account::StampTag::from_bytes([1; 32]),
        },
        music_login_count: 1,
    };
    let plays = starts();
    let mut paths = Vec::new();
    let mut transport = |queue: &mut ReadQueue, call: Call| {
        let (path, body, _) = call.post().unwrap();
        paths.push(path.to_string());
        let bytes = if path == events::STATS_PATH {
            let result = StatsPage { starts: 3, recent: Vec::new(), next: None, account_revision: None };
            account::encode(&Reply::Done { result, receipt: receipt() }).unwrap().bytes().to_vec()
        } else {
            assert_eq!(path, lookback::PATH);
            let request: lookback::Request = account::read(body.bytes()).unwrap();
            let result = lookback::tally(&plays, request.query, Some(plays[0].started_at_ms), 0, None);
            account::encode(&Reply::Done { result, receipt: receipt() }).unwrap().bytes().to_vec()
        };
        tests::checked(queue, call, Ok(TransportReply { status: 200, body: bytes }))
    };
    let mut queue = ReadQueue::default();
    let start = queue.select(1, Some(key)).prepare.unwrap();
    let all = transport(&mut queue, start).prepare.unwrap();
    let partial = transport(&mut queue, all);
    let (status, early) = queue.view(partial.show.unwrap()).unwrap();
    assert_eq!(status, Status::Partial);
    let mut read = Displayed::new(key, day, early.cloned());
    assert!(page(&read).stats_first_title.is_empty());
    let paged = read.browse_month(previous);
    assert_eq!(paged[0].range, "1–30 Nov 2026");
    assert_eq!(paged[0].bars[0].height, 32);
    assert_eq!(paged[1..], initial.stats_habits[1..]);
    let done = transport(&mut queue, partial.prepare.unwrap());
    assert!(done.prepare.is_none() && done.wait.is_none(), "paging scheduled another request");
    let (status, data) = queue.view(done.show.unwrap()).unwrap();
    assert_eq!(status, Status::Ready);
    let next = Displayed::new(key, day, data.cloned());
    let mut completed = page(&next);
    let mut slot = Some(read);
    Displayed::install(&mut slot, Some(next), &mut completed);
    let mut read = slot.unwrap();
    assert_eq!(completed.stats_first_title, "Lantern");
    assert_eq!(completed.stats_first_time, ", Sun 1 Nov 2026, about 1:01 am");
    assert_eq!(completed.stats_habits[0].range, "1–30 Nov 2026");
    assert_eq!(completed.stats_habits[1..], initial.stats_habits[1..]);
    let tick = queue.refresh(1, false).prepare.unwrap();
    let unchanged = transport(&mut queue, tick);
    assert!(unchanged.prepare.is_none() && unchanged.wait.is_none());
    assert_eq!(paths, [events::STATS_PATH, lookback::PATH, lookback::PATH, events::STATS_PATH]);
    assert!(matches!(queue.view(unchanged.show.unwrap()), Some((Status::Ready, Some(_)))));
    assert_eq!(page(&read).stats_habits, completed.stats_habits);
    assert_eq!(read.browse_month(completed.stats_habits[0].next.as_ref().unwrap().token.clone()), initial.stats_habits);

    // Chip A → B → A: the original A reply must leave the second A alone.
    for current in [ctx, Context { life: ctx.life + 1, ..ctx },
        Context { account: account::AccountId::new(3).unwrap(), ..ctx }] {
        let mut queue = ReadQueue::default();
        let old = queue.select(1, Some(key));
        let other = read_for(0).key;
        let _ = queue.select(2, Some(other));
        let new = queue.select(3, Some(key));
        let now = chrono::DateTime::parse_from_rfc3339("2026-12-20T09:00:00+10:00").unwrap();
        let live = access(current, true).stats(stats::ALL, &now, stats::span(stats::ALL, &now));
        let _ = queue.boundary(1, live);
        assert!(queue.view(old.show.unwrap()).is_none());
        assert!(queue.view(new.show.unwrap()).is_some());
        if current != ctx {
            let _ = queue.boundary(3, live);
            assert!(queue.view(new.show.unwrap()).is_none());
        }
    }
    let fresh = Displayed::new(read_for(0).key, day, None);
    assert!(fresh.month.is_none());
    assert!(page(&fresh).stats_habits.is_empty());
    read.data = Some(StatsData::Overview(stats::Overview { starts: 1, partial: true, ..Default::default() }));
    let fallback = page(&read);
    assert_eq!(fallback.stats.len(), 4);
    assert_eq!(fallback.notice, stats::partial());
    assert!(fallback.stats_habits.is_empty() && fallback.stats_habits_note.is_empty());
    for blank in [fallback, PageData::default()] {
        let json = serde_json::to_value(blank).unwrap();
        assert!(json.get("stats_habits").is_none() && json.get("stats_habits_note").is_none());
    }
}

#[test]
fn empty_lookback_keeps_the_unreadable_warning() {
    let mut read = read_for(stats::ALL);
    let empty = lookback::tally(&[], read.input().unwrap().calendar.unwrap().query, None, 1, None);
    read.data = Some(StatsData::Lookback { answer: Box::new(empty), first_heard: None });
    let blank = page(&read);
    assert_eq!(blank.stats_habits_note, "Some records couldn’t be read. These figures may be incomplete.");
    assert_eq!(blank.empty, stats::empty(stats::ALL));
    assert!(blank.stats_habits.is_empty() && blank.stats.is_empty());
}

#[test]
fn slint_receives_chart_words_links_and_heights_and_clears_them() {
    use crate::config::{Paths, temp_for};
    use slint::{Model, LogicalPosition, platform::{PointerEventButton, WindowEvent}};

    let _event_loop = crate::controller::test_loop::take();
    let folder = std::env::temp_dir().join(temp_for(std::path::Path::new("habits")));
    let ctl = Controller::test_window(Paths::in_dir(&folder));
    let window = ctl.ui.window();
    window.set_size(slint::LogicalSize::new(820., 560.));
    ctl.ui.show().unwrap();
    ctl.open_stats_fixture(stats::ALL);
    install(&ctl.ui);
    let read = read_for(stats::ALL);
    let context = tests::context();
    calls::TEST_LYRICS.set(Some((context, false)));
    ctl.apply_page(page(&read), 0.);
    DISPLAYED.set(Some(read));
    let view = ctl.ui.global::<ui::View>();
    let settle = || {
        for _ in 0..3 {
            slint::platform::update_timers_and_animations();
            window.take_snapshot().unwrap();
        }
    };
    settle();
    view.set_scroll_y(-250.);
    settle();
    let scroll = view.get_scroll_y();
    assert!(scroll < 0.);
    // In this two-month fixture each end has one link. Find the first
    // violet ink in the right column below the chips, above the plot.
    // Use a new snapshot each time so the shorter Next label has to work too.
    let click_link = || {
        window.dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(10., 10.) });
        settle();
        let image = window.take_snapshot().unwrap();
        let (x, y) = (175..455).flat_map(|y| (735..785).map(move |x| (x, y))).find(|&(x, y)| {
            let offset = (y * image.width() as usize + x) * 4;
            let pixel = &image.as_bytes()[offset..offset + 3];
            pixel[2] > 180 && pixel[2].saturating_sub(pixel[1]) > 45 && pixel[2].saturating_sub(pixel[0]) > 20
        }).expect("a visible month link on the daily chart");
        let position = LogicalPosition::new(x as f32, y as f32);
        let button = PointerEventButton::Left;
        window.dispatch_event(WindowEvent::PointerMoved { position });
        window.dispatch_event(WindowEvent::PointerPressed { position, button });
        window.dispatch_event(WindowEvent::PointerReleased { position, button });
        settle();
        assert_eq!(view.get_scroll_y(), scroll);
        assert!(!READS.with_borrow(reads::Window::subscribed), "month navigation started a read");
    };
    let charts = view.get_stats_habits();
    assert_eq!(charts.row_count(), 3);
    let december = charts.row_data(0).unwrap();
    assert_eq!(december.title, "Song starts by day");
    assert_eq!(december.previous_label, "Previous month");
    assert!(december.next_label.is_empty());
    assert_eq!(december.bars.row_data(19).unwrap().steps, 64);
    assert!(december.bars.row_data(19).unwrap().today);
    assert_eq!(view.get_stats_habits_note(), "Some listening times are estimates.");
    let hours = charts.row_data(1).unwrap().bars.row_data(1).unwrap().caption;
    let tracks = view.get_tracks().row_count();
    assert!(tracks > 0);
    HELD.set(true);
    view.invoke_stats_month(december.previous_token.clone());
    HELD.set(false);
    calls::TEST_LYRICS.set(Some((Context { life: context.life + 1, ..context }, false)));
    view.invoke_stats_month(december.previous_token.clone());
    calls::TEST_LYRICS.set(Some((context, false)));
    assert_eq!(charts.row_data(0).unwrap().dates, december.dates);
    click_link();
    DISPLAYED.with_borrow(|slot| assert_eq!(slot.as_ref().unwrap().month.as_deref(), Some("2026-11")));
    let november = charts.row_data(0).unwrap();
    assert_eq!(november.dates, "1–30 Nov 2026");
    let first = november.bars.row_data(0).unwrap();
    assert_eq!(first.steps, 32);
    assert_eq!(first.caption, "Sun 1 Nov 2026 · 1 start");
    assert_eq!(first.tick, "1");
    assert_eq!(november.next_label, "Next month");
    assert_eq!(charts.row_data(1).unwrap().bars.row_data(1).unwrap().caption, hours);
    assert_eq!(view.get_tracks().row_count(), tracks);
    click_link();
    DISPLAYED.with_borrow(|slot| assert_eq!(slot.as_ref().unwrap().month.as_deref(), Some("2026-12")));
    assert_eq!(charts.row_data(0).unwrap().dates, december.dates);
    assert_eq!(view.get_tracks().row_count(), tracks);
    ctl.apply_page(PageData::default(), 0.);
    assert_eq!(view.get_stats_habits().row_count(), 0);
    assert!(view.get_stats_habits_note().is_empty());
    end_window_thread();
    calls::TEST_LYRICS.set(None);
    ctl.release_test_window();
    let _ = std::fs::remove_dir_all(folder);
}

/// The number of a song in the list turns into a play button under the pointer: not where the row
/// only names a song, as there the button would do nothing.
#[test]
fn a_song_with_nothing_to_play_offers_no_play_button() {
    use crate::config::{Paths, temp_for};
    use slint::{LogicalPosition, platform::{PointerEventButton, WindowEvent}};
    use slint::private_unstable_api::re_exports::{AccessibleStringProperty, ItemRc, WindowInner};

    /// Where the rows of that song begin, and the middle of each.
    fn rows_of(item: &ItemRc, label: &str, out: &mut Vec<(f32, f32)>) {
        if item.is_accessible() && item.accessible_string_property(AccessibleStringProperty::Label).is_some_and(|spoken| spoken == label) {
            let own = item.geometry();
            let at = item.map_to_window(own.origin);
            out.push((at.x, at.y + own.size.height / 2.));
        }
        let mut child = item.first_child();
        while let Some(at) = child {
            rows_of(&at, label, out);
            child = at.next_sibling();
        }
    }

    let _event_loop = crate::controller::test_loop::take();
    let folder = std::env::temp_dir().join(temp_for(std::path::Path::new("dead-row")));
    let ctl = Controller::test_window(Paths::in_dir(&folder));
    let window = ctl.ui.window();
    // (Tall enough for all three rows, below the figures.)
    window.set_size(slint::LogicalSize::new(1143., 1600.));
    ctl.ui.show().unwrap();
    ctl.open_stats_fixture(0);
    let song = |id: &str| crate::subsonic::Song { id: id.into(), title: "Low tide".into(), artist: "Pine".into(), ..Default::default() };
    ctl.apply_page(PageData { songs: vec![song("a"), song(""), song("b")], local: true, show_number: true, show_cover: true, ..Default::default() }, 0.);
    let view = ctl.ui.global::<ui::View>();
    let pressed = Rc::new(RefCell::new(Vec::new()));
    let rows = pressed.clone();
    view.on_track_activated(move |row| rows.borrow_mut().push(row));
    let settle = || for _ in 0..3 {
        slint::platform::update_timers_and_animations();
        window.take_snapshot().unwrap();
    };
    settle();
    let press = |x: f32, y: f32| {
        let (position, button) = (LogicalPosition::new(x, y), PointerEventButton::Left);
        window.dispatch_event(WindowEvent::PointerMoved { position });
        settle();
        window.dispatch_event(WindowEvent::PointerPressed { position, button });
        window.dispatch_event(WindowEvent::PointerReleased { position, button });
        // (Away, so that two presses are never one double click.)
        window.dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(1., 1.) });
        settle();
        std::mem::take(&mut *pressed.borrow_mut())
    };
    let mut rows = Vec::new();
    rows_of(&WindowInner::from_pub(window).window_item_rc().unwrap(), "Low tide, Pine", &mut rows);
    assert!(rows.len() == 3 && rows.iter().all(|&(_, y)| (0. ..1500.).contains(&y)), "{rows:?}");
    // (The number is the first thing in a row: 24 px wide, 12 px in.)
    let after = rows.iter().map(|&(x, y)| press(x + 28., y)).collect::<Vec<_>>();
    assert_eq!(after, [vec![0], vec![], vec![2]]);
    ctl.release_test_window();
    let _ = std::fs::remove_dir_all(folder);
}

/// A song that was heard and isn't in the library (a flow's own song never is): on "Your stats" it is
/// dimmed and says so, as in a playlist, and so does a press on it. Not before there is a copy of the
/// library to go by.
#[test]
fn a_song_heard_that_isnt_in_the_library_says_so() {
    use slint::Model;
    use crate::config::{Paths, temp_for};
    let _event_loop = crate::controller::test_loop::take();
    let folder = std::env::temp_dir().join(temp_for(std::path::Path::new("named-row")));
    let ctl = Controller::test_window(Paths::in_dir(&folder));
    ctl.open_stats_fixture(0);
    let song = |id: &str| crate::subsonic::Song { id: id.into(), title: "Low tide".into(), artist: "Pine".into(), ..Default::default() };
    let page = |looked_up: bool| PageData { songs: vec![song("a"), song("")], local: true, looked_up, ..Default::default() };
    let rows = || ctl.ui.global::<ui::View>().get_tracks().iter().map(|row| (row.artist.to_string(), row.unavailable)).collect::<Vec<_>>();
    let said = || {
        let toast = ctl.ui.global::<ui::Toast>();
        toast.set_text("".into());
        ctl.play_page_track(1);
        toast.get_text().to_string()
    };
    // The copy was read for a change just now: the next change waits.
    let mut reads = crate::search::Reads::default();
    reads.looked(0, true);
    reads.looked(1_000, true);
    ctl.library_reads.set(reads);
    let waits = || ctl.library_reads.get().wait(2_000).is_some();
    ctl.apply_page(page(false), 0.);
    assert_eq!((rows(), said()), (vec![("Pine".to_string(), false), ("Pine".to_string(), false)], String::new()));
    assert!(waits(), "nothing was pressed that a new copy could have");
    // The copy of the library is there now, and changes nothing but that.
    ctl.apply_page(page(true), 0.);
    let dimmed = vec![("Pine".to_string(), false), ("Not in your library · Pine".to_string(), true)];
    assert_eq!((rows(), said()), (dimmed.clone(), "Not in your library".to_string()));
    assert!(!waits(), "the press has the library looked at now, as a press on Requests does");
    ctl.redraw_unavailable();
    assert_eq!(rows(), dimmed, "a look at what plays offline lit it");
    ctl.release_test_window();
    let _ = std::fs::remove_dir_all(folder);
}

/// An artist that was heard and isn't in the library (only a flow has them) has no page to open: a
/// press on them among the top artists says so, as on such a song, and there is no menu. Not before
/// there is a copy of the library to go by. An artist with a page opens it.
#[test]
fn an_artist_heard_that_isnt_in_the_library_says_so() {
    use crate::config::{Paths, temp_for};
    use crate::pages::{CardData, Kind, ShelfData};
    use slint::{LogicalPosition, platform::{PointerEventButton, WindowEvent}};
    use slint::private_unstable_api::re_exports::{AccessibleStringProperty, ItemRc, WindowInner};

    /// The middle of the card with that name.
    fn card_of(item: &ItemRc, name: &str) -> Option<(f32, f32)> {
        if item.is_accessible() && item.accessible_string_property(AccessibleStringProperty::Label).is_some_and(|spoken| spoken == name) {
            let own = item.geometry();
            let at = item.map_to_window(own.origin);
            return Some((at.x + own.size.width / 2., at.y + own.size.height / 2.));
        }
        let mut child = item.first_child();
        while let Some(at) = child {
            if let Some(found) = card_of(&at, name) {
                return Some(found);
            }
            child = at.next_sibling();
        }
        None
    }

    let _event_loop = crate::controller::test_loop::take();
    let folder = std::env::temp_dir().join(temp_for(std::path::Path::new("named-artist")));
    let ctl = Controller::test_window(Paths::in_dir(&folder));
    ctl.wire();
    let window = ctl.ui.window();
    window.set_size(slint::LogicalSize::new(1143., 746.));
    ctl.ui.show().unwrap();
    ctl.open_stats_fixture(0);
    let artist = |id: &str, title: &str| CardData { kind: Kind::Artist, id: id.into(), title: title.into(), ..Default::default() };
    let page = |looked_up: bool| PageData {
        lead: vec![ShelfData { title: "Top artists".into(), cards: vec![artist("art-pine", "Pine"), artist("", "Cedar")], ..Default::default() }],
        local: true, looked_up, ..Default::default()
    };
    let (toast, menu) = (ctl.ui.global::<ui::Toast>(), ctl.ui.global::<ui::Menu>());
    let settle = || for _ in 0..3 {
        slint::platform::update_timers_and_animations();
        window.take_snapshot().unwrap();
    };
    // What the app says of it.
    let press = |name: &str, button: PointerEventButton| {
        settle();
        let (x, y) = card_of(&WindowInner::from_pub(window).window_item_rc().unwrap(), name).unwrap_or_else(|| panic!("no card of {name}"));
        assert!((0. ..746.).contains(&y), "{name} is out of sight, at {y}");
        let position = LogicalPosition::new(x, y);
        toast.set_text("".into());
        window.dispatch_event(WindowEvent::PointerMoved { position });
        settle();
        window.dispatch_event(WindowEvent::PointerPressed { position, button });
        window.dispatch_event(WindowEvent::PointerReleased { position, button });
        // (Away, so that two presses are never one double click.)
        window.dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(1., 1.) });
        settle();
        toast.get_text().to_string()
    };

    ctl.apply_page(page(false), 0.);
    assert_eq!(press("Cedar", PointerEventButton::Left), "", "with no copy of the library yet, nobody can say it isn't there");
    ctl.apply_page(page(true), 0.);
    assert_eq!(press("Cedar", PointerEventButton::Left), crate::ids::NOT_IN_LIBRARY);
    assert_eq!(ctl.current_route(), Some(Route::Stats(0)), "the page stays");
    press("Cedar", PointerEventButton::Right);
    assert!(!menu.get_open(), "a menu for an artist the library doesn't have");

    press("Pine", PointerEventButton::Right);
    assert!(menu.get_open());
    menu.set_open(false);
    assert_eq!(press("Pine", PointerEventButton::Left), "");
    assert_eq!(ctl.current_route(), Some(Route::Artist("art-pine".into())));
    ctl.release_test_window();
    let _ = std::fs::remove_dir_all(folder);
}

#[test]
fn midnight_retires_only_the_read_that_crossed_the_boundary() {
    use chrono::{FixedOffset, TimeZone};
    let zone = FixedOffset::east_opt(10 * 3600).unwrap();
    let before = zone.with_ymd_and_hms(2026, 12, 31, 23, 59, 59).unwrap();
    let after = zone.with_ymd_and_hms(2027, 1, 1, 0, 0, 0).unwrap();
    let session = tests::context();
    let key_at = |period, now: chrono::DateTime<FixedOffset>, lookback| {
        access(session, lookback).stats(period, &now, stats::span(period, &now)).unwrap()
    };
    for period in [0, 1, 2, stats::ALL, 4, 5, 6, 2025, 2026] {
        let old = key_at(period, before, true);
        let new = key_at(period, after, true);
        assert_ne!(old, new);
        let mut queue = ReadQueue::default();
        let prior = queue.select(17, Some(old));
        assert!(queue.view(prior.show.unwrap()).is_some());
        let fresh = queue.boundary(17, Some(new));
        assert!(queue.view(prior.show.unwrap()).is_none(), "yesterday's reply on chip {period}");
        let _ = queue.boundary(17, Some(old));
        assert!(matches!(queue.view(fresh.show.unwrap()), Some((Status::Loading, None))));
        assert_eq!(queue.selected(), Some(new));
        let mut read = Displayed::new(old, before.date_naive(), None);
        read.month = Some("2026-11".into());
        let mut slot = Some(read);
        let next = Displayed::new(new, after.date_naive(), None);
        Displayed::install(&mut slot, Some(next), &mut PageData::default());
        assert!(slot.unwrap().month.is_none());
    }
    // LBQ keys include the day even for legacy servers. Their All time request stays identical.
    assert_eq!(key_at(stats::ALL, before, false).page(), key_at(stats::ALL, after, false).page());
}
