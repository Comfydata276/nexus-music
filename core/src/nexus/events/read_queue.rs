//! One serial queue per backend and account, shared by the stats and December routes.

use chrono::{DateTime, TimeZone};

use super::lookback::{self, CountRule, Lookback, Query, StatsData};
use super::stats;
use crate::nexus::account::{BadMessage, WireBody};
use crate::nexus::client::{AppScope, AppSession};
use crate::nexus::requests::TransportError;

#[derive(Clone, Copy)]
pub struct Access {
    pub session: AppSession,
    pub held: bool,
    pub overview: bool,
    pub lookback: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Want {
    scope: AppScope,
    page: Page,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Page {
    Stats { period: usize, span: stats::Span, query: Option<Query> },
    December(Query),
}

impl Access {
    pub fn stats<T: TimeZone>(
        self, period: usize, now: &DateTime<T>, span: stats::Span,
    ) -> Option<Want> {
        None
    }

    pub fn december(self, query: Query) -> Option<Want> {
        None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Call {
    pub id: u64,
    pub generation: u64,
    pub scope: AppScope,
    request: Request,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Request {
    Summary,
    Overview(stats::Span),
    Lookback(Query),
}

impl Call {
    pub fn post(self) -> Result<(&'static str, WireBody, usize), BadMessage> {
        Err(BadMessage::Form)
    }

    pub fn decode(self, reply: Result<(u16, &[u8]), TransportError>) -> Completion {
        Completion
    }
}

pub struct Completion;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Version {
    pub generation: u64,
    pub sequence: u64,
}

#[derive(Debug, Default)]
#[must_use]
pub struct Effects {
    pub prepare: Option<Call>,
    pub revoke: Option<u64>,
    pub wait: Option<Wake>,
    pub show: Option<Version>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Wake {
    pub token: u64,
    pub due_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Cleared,
    Loading,
    Partial,
    Ready,
    RetryNextTick,
    Error(&'static str),
}

#[derive(Debug)]
pub enum Data {
    Stats(StatsData),
    December(Box<Lookback>),
}

#[derive(Default)]
pub struct ReadQueue;

impl ReadQueue {
    pub fn select(&mut self, generation: u64, want: Option<Want>) -> Effects {
        Effects::default()
    }

    pub fn refresh(&mut self, generation: u64, force: bool) -> Effects {
        Effects::default()
    }

    pub fn may_send(&self, call: Call) -> bool {
        false
    }

    pub fn grant(&mut self, call: Call) -> bool {
        false
    }

    pub fn unsent(&mut self, call: Call) -> Effects {
        Effects::default()
    }

    pub fn finish(&mut self, completed: Completion, now_ms: u64) -> Effects {
        Effects::default()
    }

    pub fn wake(&mut self, token: u64, now_ms: u64) -> Effects {
        Effects::default()
    }

    pub fn view(&self, version: Version) -> Option<(Status, Option<&Data>)> {
        None
    }
}

fn busy_delay_ms(ms: u64) -> u64 {
    ms
}

#[cfg(test)]
mod tests;
