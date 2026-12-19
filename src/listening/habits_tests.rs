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
