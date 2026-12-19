//! Display-ready listening history. The caller supplies the calendar that produced the read.
//! Month links reproject that same answer, without another trip to the server.

use chrono::Datelike;
use serde::Serialize;

use super::lookback::{CountRule, LocalDate, Lookback, Query, StatsData};
use super::stats;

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

pub fn project(_period: usize, _data: &StatsData, _calendar: Option<Calendar<'_>>) -> (Vec<HabitChart>, String) {
    (Vec::new(), String::new())
}

#[cfg(test)]
mod tests;
