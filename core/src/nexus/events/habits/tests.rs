use super::*;
use crate::nexus::account::DeviceId;
use crate::nexus::events::{
    Began, EventId, Kind, PlayedFrom, Record, Sound,
    lookback::{self, DayTotal, LibraryCandidates, StatsView},
    plays::{self, StoredRow},
    recap::{LocalTime, Row, StartFacts},
};
use chrono::{FixedOffset, TimeZone};
use serde_json::json;

fn date(day: &str) -> LocalDate {
    LocalDate::parse(day).unwrap()
}

fn calendar(period: usize, day: &str) -> Calendar<'static> {
    let today = date(day);
    let zone = FixedOffset::east_opt(10 * 3600).unwrap();
    let now = zone.from_local_datetime(&today.date().and_hms_opt(1, 0, 0).unwrap()).unwrap();
    Calendar { query: lookback::query_for_period(period, &now, CountRule::AllStarts), today, month: None }
}

// Sparse local days, with all starts in the first hour. The clock test below goes through tally.
fn answer(cal: Calendar<'_>, days: &[(&str, u64)]) -> Lookback {
    let mut result = lookback::tally(&[], cal.query, None, 0, None);
    for &(day, plays) in days {
        let date = date(day);
        result.days.push(DayTotal { date, plays, heard_ms: 0 });
        result.starts += plays;
        result.plays += plays;
        result.by_hour_plays[0] += plays;
        result.by_weekday_plays[date.date().weekday().num_days_from_monday() as usize] += plays;
    }
    result
}

fn view(period: usize, cal: Calendar<'_>, answer: &Lookback) -> StatsView {
    let data = StatsData::Lookback { answer: Box::new(answer.clone()), first_heard: None };
    lookback::project_stats(period, &data, &LibraryCandidates::default(), Some(cal))
}

#[test]
fn habits_by_chip() {
    for (period, lengths) in [
        (0, vec![24]), (1, vec![4, 24]), (2, vec![1, 24, 7]),
        (stats::ALL, vec![1, 24, 7]), (4, vec![1, 24, 7]),
        (5, vec![1, 24, 7]), (6, vec![1, 24, 7]), (2026, vec![1, 24, 7]),
    ] {
        let cal = calendar(period, "2026-01-01");
        let data = answer(cal, &[("2026-01-01", 1)]);
        let charts = view(period, cal, &data).habits;
        assert_eq!(charts.iter().map(|c| c.bars.len()).collect::<Vec<_>>(), lengths, "chip {period}");
        for chart in &charts {
            assert_eq!(chart.bars.iter().map(|b| u32::from(b.height)).sum::<u32>(), 64);
            assert_eq!(chart.scale, "Full height · 1 start");
        }
        if period == 1 {
            let week = &charts[0];
            assert_eq!(week.range, "29 Dec 2025 – 1 Jan 2026");
            assert_eq!(week.bars.iter().map(|b| b.tick.as_str()).collect::<Vec<_>>(), ["Mon", "Tue", "Wed", "Thu"]);
            assert!(week.previous.is_none() && week.next.is_none());
        }
    }
    let cal = calendar(2, "2026-12-20");
    let charts = view(2, cal, &answer(cal, &[("2026-12-03", 1), ("2026-12-17", 2)])).habits;
    assert_eq!(charts.iter().map(|c| c.title.as_str()).collect::<Vec<_>>(),
        ["Song starts by day", "Song starts by hour", "Song starts by weekday"]);
    let days = &charts[0];
    assert_eq!(days.range, "1–20 Dec 2026");
    assert_eq!(days.bars.len(), 20);
    assert_eq!(days.bars[2].height, 32);
    assert_eq!(days.bars[16].height, 64);
    assert_eq!(days.bars[19].text, "Today, Sun 20 Dec 2026 · 0 starts");
    assert_eq!(days.bars[19].height, 0);
    assert!(days.bars[19].today);
    assert_eq!(charts.iter().flat_map(|c| &c.bars).filter(|b| b.today).count(), 1);
    assert_eq!(days.bars.iter().filter(|b| !b.tick.is_empty()).map(|b| b.tick.as_str()).collect::<Vec<_>>(),
        ["1", "8", "15", "20"]);
}

#[test]
fn month_links() {
    let mut cal = calendar(4, "2024-05-31");
    let data = answer(cal, &[("2024-02-29", 4), ("2024-04-15", 1)]);
    let charts = view(4, cal, &data).habits;
    assert_eq!(charts.len(), 3);
    assert_eq!(charts[0].range, "1–30 Apr 2024");
    assert_eq!(charts[0].bars[14].height, 16);
    assert_eq!(charts[0].previous.as_ref().unwrap().token, "2024-03");
    assert_eq!(charts[0].next.as_ref().unwrap().token, "2024-05");
    cal.month = Some("2024-03");
    let march = view(4, cal, &data).habits;
    assert_eq!(march[0].scale, "No starts this month.");
    assert_eq!(march[0].bars.len(), 31);
    assert!(march[0].bars.iter().all(|b| b.height == 0));
    assert_eq!(march[1..], charts[1..]);
    cal.month = Some("2024-02");
    let feb = view(4, cal, &data).habits;
    assert_eq!(feb[0].range, "29 Feb 2024");
    assert!(feb[0].previous.is_none());
    assert_eq!(feb[0].bars.len(), 1);
    for bad in ["", "2024-01", "2024-06", "2024-99", "💿", "2024-3"] {
        cal.month = Some(bad);
        assert_eq!(view(4, cal, &data).habits, charts);
    }
    for (period, first) in [(4, "2025-10-01"), (5, "2025-07-01"), (6, "2025-01-01")] {
        let cal = calendar(period, "2026-01-01");
        let charts = view(period, cal, &answer(cal, &[(first, 1)])).habits;
        assert!(charts[0].previous.is_none());
        assert!(charts[0].next.is_some());
    }
    let cal = calendar(2024, "2026-01-01");
    let past = view(2024, cal, &answer(cal, &[("2024-12-02", 1)])).habits;
    assert_eq!(past[0].range, "1–31 Dec 2024");
    assert!(past[0].next.is_none());
    let cal = calendar(stats::ALL, "2026-01-01");
    let all = answer(cal, &[("1970-01-04", 1), ("2025-12-10", 1)]);
    let latest = view(stats::ALL, cal, &all).habits;
    assert_eq!(latest[0].next.as_ref().unwrap().token, "2026-01");
    let first = view(stats::ALL, Calendar { month: Some("1970-01"), ..cal }, &all).habits;
    assert_eq!(first[0].range, "4–31 Jan 1970");
    assert!(first[0].previous.is_none());
    assert_eq!(first.iter().map(|c| c.bars.len()).sum::<usize>(), 28 + 24 + 7);
}

#[test]
fn month_tokens_must_match_the_spelling_on_the_link() {
    let cal = calendar(4, "2024-05-31");
    let data = answer(cal, &[("2024-04-15", 1)]);
    let selected = |token| view(4, Calendar { month: Some(token), ..cal }, &data).habits;
    assert_eq!(selected("2024-+3"), selected("2024-04"), "invalid token must open April");
    assert_eq!(selected("2024-03")[0].range, "1–31 Mar 2024");
}

#[test]
fn starts_by_local_clock() {
    let cal = calendar(2, "2026-04-05");
    // Two occurrences of the same Sunday 2 am in Sydney when daylight saving ends.
    let rows = [(1u8, 1_775_315_700_000, 660), (2, 1_775_321_100_000, 600)].map(|(n, ms, offset)| {
        let placed = Record::new(EventId::from_bytes([n; 16]), ms, Kind::Start {
            song_id: "song".into(), title: "Song".into(), artist: "Artist".into(), album: "Album".into(),
            genres: vec![], from: PlayedFrom::Queue, began: Began::PressedHere, sound: Sound::Streamed, position_ms: 0,
        }).unwrap().place(u64::from(n)).unwrap();
        let local = LocalTime { offset_min: Some(offset), zone: Some("Australia/Sydney".into()) };
        Row::start(&placed, StartFacts { local, ..Default::default() }).unwrap().original().to_owned()
    });
    let mut plays = plays::read(rows.iter().map(|row| StoredRow::recap(DeviceId::new(1).unwrap(), row, None)));
    plays[0].heard_ms = Some(8_000);
    let data = lookback::tally(&plays, cal.query, None, 0, None);
    let charts = view(2, cal, &data).habits;
    assert_eq!(charts.len(), 3);
    assert_eq!(charts[0].bars[4].text, "Today, Sun 5 Apr 2026 · 2 starts");
    let hours = &charts[1].bars;
    assert_eq!(hours[2].text, "2 am to 3 am · 2 starts");
    assert_eq!(hours[11].text, "11 am to 12 pm · 0 starts");
    assert_eq!(hours[23].text, "11 pm to 12 am · 0 starts");
    assert_eq!(hours.iter().filter(|b| !b.tick.is_empty()).map(|b| b.tick.as_str()).collect::<Vec<_>>(),
        ["12 am", "6 am", "12 pm", "6 pm"]);
    assert_eq!(charts[2].bars[0].text, "Monday · 0 starts");
    assert_eq!(charts[2].bars[6].text, "Sunday · 2 starts");
    assert_eq!(charts[2].bars[6].height, 64);
}

#[test]
fn habit_words_and_steps() {
    let cal = calendar(6, "2027-08-31");
    let data = answer(cal, &[("2026-08-31", 1), ("2027-08-01", 2)]);
    let result = view(6, Calendar { month: Some("2026-08"), ..cal }, &data);
    let json = serde_json::to_value(&result).unwrap();
    assert_eq!(json["habits"][0], json!({
        "title":"Song starts by day","range":"31 Aug 2026","scale":"Full height · 2 starts","previous":null,
        "next":{"label":"Next month","token":"2026-09"},
        "bars":[{"tick":"31","text":"Mon 31 Aug 2026 · 1 start","height":32,"today":false}]
    }));
    assert_eq!(json["habits_note"], "");
    assert_eq!(json["habits"][1]["previous"], serde_json::Value::Null);
    assert_eq!(json["habits"][2]["bars"][0]["tick"], "Mon");
    let data = answer(cal, &[("2027-08-01", 1), ("2027-08-02", 1200), ("2027-08-03", 1200)]);
    let charts = view(6, cal, &data).habits;
    assert_eq!(charts[0].scale, "Full height · 1,200 starts");
    assert_eq!(charts[0].previous.as_ref().unwrap().label, "Previous month");
    assert_eq!(&charts[0].bars[..4].iter().map(|b| b.height).collect::<Vec<_>>(), &[1, 64, 64, 0]);
    let huge = answer(cal, &[("2027-08-02", u64::MAX)]);
    assert_eq!(view(6, cal, &huge).habits[0].bars[1].height, 64);
}

#[test]
fn habit_states() {
    let cal = calendar(0, "2026-12-20");
    let mut data = answer(cal, &[("2026-12-20", 1)]);
    data.fallback_local_plays = 1;
    data.unreadable_rows_scanned = 1;
    let early = view(0, cal, &data);
    assert_eq!(early.habits_note, "Some listening times are estimates. Some records couldn’t be read. These figures may be incomplete.");
    assert_eq!(early.habits.len(), 1);
    let first = lookback::FirstPlay {
        song_id: "1".into(), title: "One".into(), artist: "Artist".into(), album: "Album".into(),
        started_at_ms: 1_797_724_800_000, local_date: cal.today, local_hour: 0, local_minute: 0, local_estimated: true,
    };
    let completed = StatsData::Lookback { answer: Box::new(data), first_heard: Some(first) };
    let candidates = LibraryCandidates::default();
    let late = lookback::project_stats(0, &completed, &candidates, Some(cal));
    assert_eq!(late.habits, early.habits);
    assert!(late.first_song.is_some());
    // Page backwards between the machine's early publication and a failed
    // first-song call. Retry at the same change and recover on that same page.
    use lookback::{FetchDecision, FetchMachine, FetchReply, FetchStep, StatsReadTracker};
    let all = calendar(stats::ALL, "2026-12-20");
    let prior_month = Calendar { month: Some("2026-11"), ..all };
    let starts = answer(all, &[("2026-11-01", 1), ("2026-11-02", 2), ("2026-12-20", 3)]);
    let mut tracker = StatsReadTracker::default();
    let mut previous = None;
    for fail in [true, false] {
        assert!(tracker.should_fetch(7));
        let (mut machine, _) = FetchMachine::start(Some(all.query));
        let FetchDecision::PublishAndNext { data, next: FetchStep::AskLookback(q) } =
            machine.advance(FetchReply::Lookback(Box::new(starts.clone()))) else { panic!("expected early paint") };
        assert_eq!(q.rule, CountRule::Heard30s);
        let published = StatsData::merge_refresh(previous.as_ref(), data, true);
        let opening = lookback::project_stats(stats::ALL, &published, &candidates, Some(all));
        assert_eq!(opening.habits[0].previous.as_ref().unwrap().token, "2026-11");
        let selected = lookback::project_stats(stats::ALL, &published, &candidates, Some(prior_month));
        assert_eq!(selected.habits[0].range, "1–30 Nov 2026");
        assert_eq!(selected.habits[0].bars[0].height, 21);
        assert_eq!(selected.habits[0].bars[1].text, "Mon 2 Nov 2026 · 2 starts");
        assert_eq!(selected.habits[0].bars[1].height, 43);
        let reply = if fail {
            FetchReply::Unreachable
        } else {
            let mut heard = lookback::tally(&[], q, None, 0, None);
            heard.first_play = Some(lookback::FirstPlay {
                song_id: "1".into(), title: "One".into(), artist: "Artist".into(), album: "Album".into(),
                started_at_ms: 1_797_724_800_000, local_date: all.today, local_hour: 0, local_minute: 0, local_estimated: false,
            });
            FetchReply::Lookback(Box::new(heard))
        };
        let FetchDecision::Done { result, first_heard_failed } = machine.advance(reply)
            else { panic!("expected completion") };
        assert_eq!(first_heard_failed, fail);
        tracker.note_finished(true, &result, first_heard_failed);
        let merged = StatsData::merge_refresh(Some(&published), result.unwrap(), first_heard_failed);
        let done = lookback::project_stats(stats::ALL, &merged, &candidates, Some(prior_month));
        assert_eq!(done.habits, selected.habits);
        assert_eq!(done.first_song.is_some(), !fail);
        previous = Some(merged);
    }
    assert!(!tracker.should_fetch(7));

    let mut empty = answer(cal, &[]);
    assert_eq!(view(0, cal, &empty).habits_note, "");
    empty.unreadable_rows_scanned = 1;
    let blank = view(0, cal, &empty);
    assert_eq!(blank.empty, stats::empty(0));
    assert!(blank.habits.is_empty());
    assert_eq!(blank.habits_note, "Some records couldn’t be read. These figures may be incomplete.");
    for query in [None, Some(cal)] {
        let overview = StatsData::Overview(stats::Overview { starts: 1, partial: true, ..Default::default() });
        let old = lookback::project_stats(0, &overview, &candidates, query);
        assert_eq!(old.notice, stats::partial());
        assert!(old.habits.is_empty() && old.habits_note.is_empty());
    }
}
