//! Display-ready listening history. The caller supplies the calendar that produced the read.
//! Month links reproject that same answer, without another trip to the server.

use chrono::{Datelike, Months, NaiveDate};
use serde::Serialize;

use super::lookback::{CountRule, LocalDate, Lookback, Query, StatsData};
use super::stats;

/// Full bar height in shared chart steps; zero is reserved for no starts or plays.
pub const HEIGHT_MAX: u8 = 64;

pub(super) const WEEKDAY_NAMES: [&str; 7] = [
    "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday",
];

#[derive(Clone, Copy, Debug)]
pub struct Calendar<'a> {
    pub query: Query,
    pub today: LocalDate,
    pub month: Option<&'a str>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct MonthLink {
    pub label: String,
    pub token: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct HabitBar {
    pub tick: String,
    pub text: String,
    /// Height in 64 steps. Zero is reserved for no starts.
    pub height: u8,
    pub today: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct HabitChart {
    pub title: String,
    pub range: String,
    pub scale: String,
    pub previous: Option<MonthLink>,
    pub next: Option<MonthLink>,
    pub bars: Vec<HabitBar>,
}

/// Only the all-starts answer contributes. The supplementary first-song read can
/// finish, fail or retry without changing any chart or its selected month.
pub fn project(period: usize, data: &StatsData, calendar: Option<Calendar<'_>>) -> (Vec<HabitChart>, String) {
    let StatsData::Lookback { answer, .. } = data else { return Default::default() };
    if answer.rule != CountRule::AllStarts {
        return Default::default();
    }
    let mut notes = Vec::new();
    if answer.fallback_local_plays > 0 {
        notes.push("Some listening times are estimates.");
    }
    // The scan extends past the calendar bounds, so missing rows may be unrelated.
    if answer.unreadable_rows_scanned > 0 {
        notes.push("Some records couldn’t be read. These figures may be incomplete.");
    }
    let note = notes.join(" ");
    let Some(cal) = calendar else { return (Vec::new(), note) };
    if answer.starts == 0 || cal.query.rule != CountRule::AllStarts {
        return (Vec::new(), note);
    }

    let mut charts = Vec::new();
    if period != 0 && let Some(days) = daily(period, answer, cal) {
        charts.push(days);
    }
    charts.push(distribution("Song starts by hour", &answer.by_hour_plays, |hour| {
        let label = format!("{} to {}", clock(hour), clock((hour + 1) % 24));
        (hour_tick(hour), label)
    }));
    if period >= 2 {
        charts.push(distribution("Song starts by weekday", &answer.by_weekday_plays, |index| {
            (weekday_tick(index), WEEKDAY_NAMES[index].to_owned())
        }));
    }
    (charts, note)
}

pub(super) fn clock(hour: usize) -> String {
    let number = (hour + 11) % 12 + 1;
    format!("{number} {}", if hour < 12 { "am" } else { "pm" })
}

pub(super) fn hour_tick(hour: usize) -> String {
    if hour % 6 == 0 { clock(hour) } else { String::new() }
}

pub(super) fn weekday_tick(index: usize) -> String {
    WEEKDAY_NAMES[index][..3].to_owned()
}

pub(super) fn month_day_tick(day: NaiveDate, first: NaiveDate, last: NaiveDate) -> String {
    if day == first
        || day == last
        || (matches!(day.day(), 8 | 15 | 22 | 29)
            && (day - first).num_days() >= 4
            && (last - day).num_days() >= 4)
    {
        day.day().to_string()
    } else {
        String::new()
    }
}

pub(super) fn height(count: u64, peak: u64) -> u8 {
    if count == 0 || peak == 0 {
        return 0;
    }
    let scale = u128::from(HEIGHT_MAX);
    let peak = u128::from(peak);
    ((u128::from(count) * scale + peak / 2) / peak).clamp(1, scale) as u8
}

fn chart(title: &str, peak: u64) -> HabitChart {
    HabitChart {
        title: title.into(),
        range: String::new(),
        scale: format!("Full height · {}", stats::starts(peak)),
        previous: None,
        next: None,
        bars: Vec::new(),
    }
}

fn distribution(title: &str, counts: &[u64], labels: impl Fn(usize) -> (String, String)) -> HabitChart {
    let peak = counts.iter().copied().max().unwrap_or(0);
    let mut result = chart(title, peak);
    for (index, &count) in counts.iter().enumerate() {
        let (tick, label) = labels(index);
        result.bars.push(HabitBar {
            tick,
            text: format!("{label} · {}", stats::starts(count)),
            height: height(count, peak),
            today: false,
        });
    }
    result
}

fn month_start(day: NaiveDate) -> NaiveDate {
    day.with_day(1).expect("every month has a first day")
}

fn month_token(month: NaiveDate) -> String {
    month.format("%Y-%m").to_string()
}

fn month_link(label: &str, month: NaiveDate) -> MonthLink {
    MonthLink { label: label.into(), token: month_token(month) }
}

fn range(first: NaiveDate, last: NaiveDate) -> String {
    if first == last {
        last.format("%-d %b %Y").to_string()
    } else if first.year() != last.year() {
        format!("{} – {}", first.format("%-d %b %Y"), last.format("%-d %b %Y"))
    } else if first.month() != last.month() {
        format!("{} – {}", first.format("%-d %b"), last.format("%-d %b %Y"))
    } else {
        format!("{}–{}", first.day(), last.format("%-d %b %Y"))
    }
}

// Work in civil dates throughout. A local week may cross a month, a year or a
// clock change. Never expand an unbounded history into one slot per elapsed day.
fn daily(period: usize, answer: &Lookback, cal: Calendar<'_>) -> Option<HabitChart> {
    let earliest = answer.days.first()?.date.date();
    let latest = answer.days.last()?.date.date();
    let today = cal.today.date();
    let lower = cal.query.from_date.map_or(earliest, LocalDate::date);
    // A year query ends on 31 Dec. Suppress future padding without dropping
    // starts recorded ahead of the viewer (for example, while travelling).
    let end = today.max(latest);
    let upper = cal.query.through_date.map_or(end, |d| d.date().min(end));
    if earliest < lower || latest > upper {
        return None;
    }

    let peak = answer.days.iter().map(|d| d.plays).max()?;
    let mut result = chart("Song starts by day", peak);
    let (first, last) = if period >= stats::ALL {
        let month = cal.month
            .filter(|s| s.is_ascii() && s.len() == 7)
            .and_then(|token| {
                let parsed = LocalDate::parse(&format!("{token}-01"))?.date();
                (month_token(parsed) == token).then_some(parsed)
            })
            .filter(|&m| m >= month_start(lower) && m <= upper)
            .unwrap_or_else(|| month_start(latest));
        let next = month.checked_add_months(Months::new(1))?;
        if month > lower {
            result.previous = Some(month_link("Previous month", month.checked_sub_months(Months::new(1))?));
        }
        if next <= upper {
            result.next = Some(month_link("Next month", next));
        }
        (month.max(lower), next.pred_opt()?.min(upper))
    } else {
        (lower, upper)
    };
    if !(0..31).contains(&(last - first).num_days()) {
        return None;
    }

    result.range = range(first, last);
    let mut days = answer.days.iter().skip_while(|d| d.date.date() < first).peekable();
    for day in first.iter_days().take_while(|&d| d <= last) {
        let count = days.next_if(|d| d.date.date() == day).map_or(0, |d| d.plays);
        let tick = if period == 1 {
            day.format("%a").to_string()
        } else {
            month_day_tick(day, first, last)
        };
        let lead = if day == today { "Today, " } else { "" };
        result.bars.push(HabitBar {
            tick,
            text: format!("{lead}{} · {}", day.format("%a %-d %b %Y"), stats::starts(count)),
            height: height(count, peak),
            today: day == today,
        });
    }
    if result.bars.iter().all(|b| b.height == 0) {
        result.scale = "No starts this month.".into();
    }
    Some(result)
}

#[cfg(test)]
mod tests;
