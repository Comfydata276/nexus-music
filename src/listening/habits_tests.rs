use super::*;
use crate::pages::{PageData, stats_page};
use lookback::{CountRule, LocalDate, StatsData};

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

fn read_for(period: usize) -> Read {
    let today = LocalDate::from_ymd(2026, 12, 20).unwrap();
    let query = lookback::Query {
        from_date: None, through_date: None, rule: CountRule::AllStarts, fallback_offset_min: 600,
    };
    let mut read = Read::new(ReadKey {
        context: tests::context(), period, span: stats::span(period, &crate::local_time::now()),
        today: Some(today), lookback_query: Some(query),
    });
    let result = lookback::tally(&starts(), query, None, 0, None);
    read.received(Ok(Some(StatsData::Lookback { answer: Box::new(result), first_heard: None })));
    read
}

fn page(read: &Read) -> PageData {
    stats_page(read.key.period, None, read.status, read.input(), &[])
}

#[test]
fn stats_habits_follow_read() {
    let mut read = read_for(stats::ALL);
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
    let ctx = key.context;
    let receipt = || account::Receipt {
        stamp: Stamp {
            backend: ctx.backend, account: ctx.account, restore: ctx.restore, life: ctx.life,
            change: 7, tag: account::StampTag::from_bytes([1; 32]),
        },
        music_login_count: 1,
    };
    let plays = starts();
    let mut paths = Vec::new();
    let mut transport = |_: Context, path: &str, body: &[u8]| {
        paths.push(path.to_string());
        let bytes = if path == events::STATS_PATH {
            let result = StatsPage { starts: 3, recent: Vec::new(), next: None, account_revision: None };
            account::encode(&Reply::Done { result, receipt: receipt() }).unwrap().bytes().to_vec()
        } else {
            assert_eq!(path, lookback::PATH);
            let request: lookback::Request = account::read(body).unwrap();
            let result = lookback::tally(&plays, request.query, Some(plays[0].started_at_ms), 0, None);
            account::encode(&Reply::Done { result, receipt: receipt() }).unwrap().bytes().to_vec()
        };
        Ok(TransportReply { status: 200, body: bytes })
    };
    let id = read.tracker.begin();
    read.in_flight = Some(id);
    let mut tracker = read.tracker.clone();
    let (done, failed) = fetch_with(key, &mut tracker, || true, &mut transport, |early| {
        read.received_with(Ok(Some(early)), true);
        assert!(page(&read).stats_first_title.is_empty());
        let paged = read.browse_month(previous.clone());
        assert_eq!(paged[0].range, "1–30 Nov 2026");
        assert_eq!(paged[0].bars[0].height, 32);
        assert_eq!(paged[1..], initial.stats_habits[1..]);
        assert_eq!(read.in_flight, Some(id));
        assert!(!read.again);
    }, |_| panic!("no busy reply"), |_, _| panic!("unexpected failure")).unwrap().unwrap();
    assert!(!failed);
    read.received_with(Ok(Some(done)), failed);
    let completed = page(&read);
    assert_eq!(completed.stats_first_title, "Lantern");
    assert_eq!(completed.stats_first_time, ", Sun 1 Nov 2026, about 1:01 am");
    assert_eq!(completed.stats_habits[0].range, "1–30 Nov 2026");
    assert_eq!(completed.stats_habits[1..], initial.stats_habits[1..]);
    read.in_flight = None;
    assert!(fetch_with(key, &mut tracker, || true, &mut transport, |_| panic!("unchanged"),
        |_| panic!("unexpected wait"), |_, _| panic!("unexpected failure")).unwrap().is_none());
    assert_eq!(paths, [events::STATS_PATH, lookback::PATH, lookback::PATH, events::STATS_PATH]);
    assert!(!read.received(Ok(None)));
    assert_eq!(page(&read).stats_habits, completed.stats_habits);
    assert_eq!(read.browse_month(completed.stats_habits[0].next.as_ref().unwrap().token.clone()), initial.stats_habits);

    // Chip A → B → A: the original A reply must leave the second A alone.
    for current in [ctx, Context { life: ctx.life + 1, ..ctx },
        Context { account: account::AccountId::new(3).unwrap(), ..ctx }] {
        let mut next = Read::new(key);
        next.in_flight = Some(id + 2);
        let mut slot = Some(next);
        assert_eq!(reply_target(&mut slot, key, id, Some(current), key.today), ReplyTarget::Superseded);
        assert_eq!(slot.as_ref().unwrap().in_flight, Some(id + 2));
        if current != ctx {
            assert_eq!(reply_target(&mut slot, key, id + 2, Some(current), key.today), ReplyTarget::Restart);
            assert!(slot.is_none());
        }
    }
    let fresh = Read::new(ReadKey { period: 0, ..read.key });
    assert!(fresh.month.is_none());
    assert!(page(&fresh).stats_habits.is_empty());
    read.received(Ok(Some(StatsData::Overview(stats::Overview { starts: 1, partial: true, ..Default::default() }))));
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
    let empty = lookback::tally(&[], read.key.lookback_query.unwrap(), None, 1, None);
    read.received(Ok(Some(StatsData::Lookback { answer: Box::new(empty), first_heard: None })));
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
    let context = read.key.context;
    calls::TEST_LYRICS.set(Some((context, false)));
    read.render(&ctl, 0.);
    READ.with_borrow_mut(|slot| *slot = Some(read));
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
        READ.with_borrow(|slot| {
            let read = slot.as_ref().unwrap();
            assert!(read.in_flight.is_none() && !read.again, "month navigation started a request");
        });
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
    READ.with_borrow(|slot| assert_eq!(slot.as_ref().unwrap().month.as_deref(), Some("2026-11")));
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
    READ.with_borrow(|slot| assert_eq!(slot.as_ref().unwrap().month.as_deref(), Some("2026-12")));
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

#[test]
fn midnight_retires_only_the_read_that_crossed_the_boundary() {
    use chrono::{FixedOffset, TimeZone};
    let zone = FixedOffset::east_opt(10 * 3600).unwrap();
    let before = zone.with_ymd_and_hms(2026, 12, 31, 23, 59, 59).unwrap();
    let after = zone.with_ymd_and_hms(2027, 1, 1, 0, 0, 0).unwrap();
    let session = tests::context();
    tests::TEST_LOOKBACK_SUPPORTED.set(Some(true));
    for period in [0, 1, 2, stats::ALL, 4, 5, 6, 2025, 2026] {
        let old = key_at(session, period, before);
        let new = key_at(session, period, after);
        assert_ne!(old.today, new.today);
        let mut prior = Read::new(old);
        prior.in_flight = Some(17);
        prior.month = Some("2026-11".into());
        let mut slot = Some(prior);
        assert_eq!(reply_target(&mut slot, old, 17, Some(session), old.today), ReplyTarget::Apply);
        assert_eq!(reply_target(&mut slot, old, 17, Some(session), new.today), ReplyTarget::Restart,
            "yesterday's reply would paint after midnight on chip {period}");
        assert!(slot.is_none());
        let mut fresh = Read::new(new);
        fresh.in_flight = Some(18);
        slot = Some(fresh);
        assert_eq!(reply_target(&mut slot, old, 17, Some(session), new.today), ReplyTarget::Superseded);
        assert_eq!(reply_target(&mut slot, new, 18, Some(session), new.today), ReplyTarget::Apply);
        assert!(slot.as_ref().unwrap().month.is_none());
    }
    tests::TEST_LOOKBACK_SUPPORTED.set(Some(false));
    assert!(key_at(session, stats::ALL, before) == key_at(session, stats::ALL, after));
    tests::TEST_LOOKBACK_SUPPORTED.set(None);
}
