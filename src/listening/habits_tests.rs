use super::*;
use crate::pages::{PageData, stats_page};
use lookback::{CountRule, DayTotal, LocalDate, StatsData};

fn read_for(period: usize) -> Read {
    let today = LocalDate::from_ymd(2026, 12, 20).unwrap();
    let query = lookback::Query {
        from_date: None, through_date: None, rule: CountRule::AllStarts, fallback_offset_min: 600,
    };
    let mut read = Read::new(ReadKey {
        context: tests::context(), period, span: stats::span(period, &crate::local_time::now()),
        today: Some(today), lookback_query: Some(query),
    });
    let mut result = lookback::tally(&[], query, None, 0, None);
    result.starts = 3;
    result.plays = 3;
    result.days = vec![
        DayTotal { date: LocalDate::from_ymd(2026, 11, 1).unwrap(), plays: 1, heard_ms: 0 },
        DayTotal { date: today, plays: 2, heard_ms: 0 },
    ];
    result.by_hour_plays[1] = 3;
    result.by_weekday_plays[6] = 3;
    result.fallback_local_plays = 1;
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

    read.in_flight = Some(17);
    let paged = read.browse_month(previous);
    assert_eq!(paged[0].range, "1–30 Nov 2026");
    assert_eq!(paged[0].bars[0].height, 32);
    assert_eq!(paged[1..], initial.stats_habits[1..]);
    assert_eq!(read.in_flight, Some(17));
    assert!(!read.again);
    // A later paint (including the first-song completion) keeps the selected month.
    assert_eq!(page(&read).stats_habits, paged);
    assert_eq!(read.browse_month(paged[0].next.as_ref().unwrap().token.clone()), initial.stats_habits);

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
    use slint::Model;

    let _event_loop = crate::controller::test_loop::take();
    let folder = std::env::temp_dir().join(temp_for(std::path::Path::new("habits")));
    let ctl = Controller::test_window(Paths::in_dir(&folder));
    let read = read_for(stats::ALL);
    let draw = |month: Option<&str>| {
        let calendar = events::habits::Calendar {
            query: read.key.lookback_query.unwrap(), today: read.key.today.unwrap(), month,
        };
        let (stats_habits, stats_habits_note) = events::habits::project(
            stats::ALL, read.data.as_ref().unwrap(), Some(calendar),
        );
        ctl.apply_page(PageData { stats_habits, stats_habits_note, ..Default::default() }, 0.);
    };
    let view = ctl.ui.global::<ui::View>();
    draw(None);
    let charts = view.get_stats_habits();
    assert_eq!(charts.row_count(), 3);
    let december = charts.row_data(0).unwrap();
    assert_eq!(december.title, "Song starts by day");
    assert_eq!(december.previous_label, "Previous month");
    assert!(december.next_label.is_empty());
    assert_eq!(december.bars.row_data(19).unwrap().steps, 64);
    assert!(december.bars.row_data(19).unwrap().today);
    assert_eq!(view.get_stats_habits_note(), "Some listening times are estimates.");
    draw(Some(december.previous_token.as_str()));
    let november = charts.row_data(0).unwrap();
    assert_eq!(november.dates, "1–30 Nov 2026");
    let first = november.bars.row_data(0).unwrap();
    assert_eq!(first.steps, 32);
    assert_eq!(first.caption, "Sun 1 Nov 2026 · 1 start");
    assert_eq!(first.tick, "1");
    ctl.apply_page(PageData::default(), 0.);
    assert_eq!(view.get_stats_habits().row_count(), 0);
    assert!(view.get_stats_habits_note().is_empty());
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
