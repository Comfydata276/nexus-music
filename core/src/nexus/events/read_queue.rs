//! One queue per backend and account, shared by the stats and December routes.
//! Serialise the short transitions, including selection and the driver's last
//! write grant. Run calls, decoding, timers and rendering outside that lock.

use chrono::{DateTime, TimeZone};

use super::lookback::{
    self, CountRule, FetchDecision, FetchMachine, FetchReply, FetchStep, Lookback, Query, StatsData,
};
use super::stats;
use crate::nexus::account::{self, BadMessage, Reply, WireBody};
use crate::nexus::client::{AppScope, AppSession};
use crate::nexus::requests::TransportError;

#[derive(Clone, Copy)]
pub struct Access {
    pub session: AppSession,
    pub held: bool,
    pub overview: bool,
    pub lookback: bool,
}

/// Compare the whole key on clock, session and capability changes, even when
/// the selected chip is unchanged. A missing want clears the selection.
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
    fn allowed(self) -> bool {
        self.session.verified && !self.session.offline && !self.held
    }

    /// The host resolves the overview boundaries with its zone's midnight rules.
    pub fn stats<T: TimeZone>(
        self, period: usize, now: &DateTime<T>, span: stats::Span,
    ) -> Option<Want> {
        if !self.allowed() || !self.overview {
            return None;
        }
        let query = self.lookback.then(|| lookback::query_for_period(period, now, CountRule::AllStarts));
        Some(Want { scope: self.session.scope, page: Page::Stats { period, span, query } })
    }

    /// The December entry policy and fixed dates belong to the caller.
    pub fn december(self, query: Query) -> Option<Want> {
        (self.allowed() && self.lookback && query.rule == CountRule::Heard30s
            && (-840..=840).contains(&query.fallback_offset_min)
            && matches!((query.from_date, query.through_date), (Some(a), Some(b)) if a <= b))
            .then_some(Want { scope: self.session.scope, page: Page::December(query) })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Call {
    id: u64,
    generation: u64,
    scope: AppScope,
    request: Request,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Request {
    Summary,
    Overview(stats::Span),
    Lookback(Query),
}

impl Call {
    pub fn id(self) -> u64 {
        self.id
    }

    pub fn generation(self) -> u64 {
        self.generation
    }

    pub fn scope(self) -> AppScope {
        self.scope
    }

    /// Authenticated POST using the session driver's usual checked origin.
    pub fn post(self) -> Result<(&'static str, WireBody, usize), BadMessage> {
        let head = self.scope.head();
        Ok(match self.request {
            Request::Summary => (
                super::STATS_PATH, account::encode(&super::StatsRequest::summary(head))?,
                super::STATS_REPLY_BYTES,
            ),
            Request::Overview(span) => (
                stats::PATH, account::encode(&stats::Request { head, span })?, stats::REPLY_BYTES,
            ),
            Request::Lookback(query) => (
                lookback::PATH, lookback::write_request(head, query)?, lookback::REPLY_BYTES,
            ),
        })
    }

    /// Decode off the UI thread. The driver's own session checks still apply.
    pub fn decode(self, reply: Result<(u16, &[u8]), TransportError>) -> Completion {
        let accepts = |receipt: &account::Receipt| self.scope.accepts_receipt(receipt);
        let mut failure = None;
        let answer = match self.request {
            Request::Summary => Answer::Summary(match reply {
                Err(_) => Err(stats::UNREACHABLE),
                Ok((status, body)) => match super::read_stats_reply(status, body) {
                    Ok(Reply::Done { receipt, .. }) if accepts(&receipt) => Ok(receipt.stamp.change),
                    _ => Err(stats::UNAVAILABLE),
                },
            }),
            Request::Overview(_) => Answer::Fetch(lookback::classify_overview_reply(reply, accepts)),
            Request::Lookback(query) => {
                let (mut result, reason) = lookback::classify_lookback_reply(reply, accepts);
                failure = reason.map(|reason| (query.rule, reason));
                // The shared classifier checks Done receipts. Busy can also
                // be stamped. Never schedule a retry from a foreign stamp.
                if matches!(result, FetchReply::Busy { .. })
                    && let Ok((status, body)) = reply
                    && let Ok(Reply::RefusedWithReceipt(refusal)) = lookback::read_reply(status, body)
                    && !accepts(refusal.receipt())
                {
                    result = FetchReply::Unavailable;
                    failure = Some((query.rule, "receipt scope mismatch".into()));
                }
                if let FetchReply::Lookback(data) = &result {
                    let within = |date| {
                        query.from_date.is_none_or(|from| date >= from)
                            && query.through_date.is_none_or(|through| date <= through)
                    };
                    if data.rule != query.rule || data.days.iter().any(|day| !within(day.date))
                        || data.first_play.as_ref().is_some_and(|first| !within(first.local_date))
                    {
                        result = FetchReply::Unavailable;
                        failure = Some((query.rule, "wrong rule or date".into()));
                    }
                }
                Answer::Fetch(result)
            }
        };
        Completion { call: self, answer, failure }
    }
}

pub struct Completion {
    call: Call,
    answer: Answer,
    failure: Option<(CountRule, String)>,
}

enum Answer {
    Summary(Result<u64, &'static str>),
    Fetch(FetchReply),
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Version {
    pub generation: u64,
    pub sequence: u64,
}

/// A partial publication can accompany the next request. Revoking a local
/// admission still requires an explicit terminal unsent acknowledgement.
#[derive(Debug, Default)]
#[must_use]
pub struct Effects {
    pub prepare: Option<Call>,
    pub revoke: Option<u64>,
    pub wait: Option<Wake>,
    pub show: Option<Version>,
    /// For the existing bounded, deduplicated look-back diagnostic log.
    pub failure: Option<(CountRule, String)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Wake {
    pub token: u64,
    pub due_ms: u64,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    #[default]
    Cleared,
    Loading,
    Partial,
    Ready,
    RetryNextTick,
    Error(&'static str),
}

#[derive(Debug, Clone)]
pub enum Data {
    Stats(StatsData),
    December(Box<Lookback>),
}

struct Flight {
    id: u64,
    generation: u64,
    scope: AppScope,
    granted: bool,
}

impl Flight {
    fn owns(&self, call: Call) -> bool {
        self.id == call.id && self.generation == call.generation && self.scope == call.scope
    }
}

#[derive(Default)]
pub struct ReadQueue {
    version: Version,
    selected: Option<Want>,
    status: Status,
    data: Option<Data>,
    change: Option<u64>,
    next_id: u64,
    flight: Option<Flight>,
    wait: Option<(Wake, Query)>,
    again: Option<bool>,
    stats: Option<FetchMachine>,
    december_retried: bool,
}

impl ReadQueue {
    pub fn selected(&self) -> Option<Want> {
        self.selected
    }

    /// Use increasing generations starting at one, including for leave/reset
    /// (None). Do this at selection time, before queuing any worker.
    pub fn select(&mut self, generation: u64, want: Option<Want>) -> Effects {
        if generation <= self.version.generation {
            return Effects::default();
        }
        let mut out = Effects::default();
        if let Some(old) = &self.flight {
            if old.generation == self.version.generation && !old.granted {
                out.revoke = Some(old.id);
            }
        }
        // Only the transport retains the old call. Keep its slot until it ends.
        self.selected = want;
        self.version = Version { generation, sequence: 0 };
        self.data = None;
        self.change = None;
        self.again = None;
        self.wait = None;
        self.stats = None;
        self.december_retried = false;
        if want.is_some() {
            self.publish(Status::Loading, &mut out);
            if self.flight.is_none() {
                self.prepare(Request::Summary, &mut out);
            }
        } else {
            self.publish(Status::Cleared, &mut out);
        }
        out
    }

    /// Visible tick or upload (false), explicit refresh (true). While an
    /// abandoned call drains, the new selection already has a fresh read due.
    pub fn refresh(&mut self, generation: u64, force: bool) -> Effects {
        let mut out = Effects::default();
        if self.selected.is_none() || generation != self.version.generation {
            return out;
        }
        if self.flight.as_ref().is_some_and(|f| f.generation != generation) {
            return out;
        }
        if self.flight.is_some() || self.wait.is_some() {
            self.again = Some(force || self.again.unwrap_or(false));
        } else {
            if force {
                self.change = None;
            }
            self.prepare(Request::Summary, &mut out);
        }
        out
    }

    /// Sample at local admission and on each retry for room.
    pub fn may_send(&self, call: Call) -> bool {
        self.flight.as_ref().is_some_and(|f| {
            !f.granted && f.owns(call) && f.generation == self.version.generation
        })
    }

    /// The final, one-use write permit. Once granted, even a superseded
    /// request must settle through finish, never through unsent.
    pub fn grant(&mut self, call: Call) -> bool {
        if !self.may_send(call) {
            return false;
        }
        self.flight.as_mut().unwrap().granted = true;
        true
    }

    /// The driver confirms that no write happened and none can still happen.
    pub fn unsent(&mut self, call: Call) -> Effects {
        self.settle(call.decode(Err(TransportError::Stopped)), false, 0)
    }

    pub fn finish(&mut self, completed: Completion, now_ms: u64) -> Effects {
        self.settle(completed, true, now_ms)
    }

    fn settle(&mut self, completed: Completion, granted: bool, now_ms: u64) -> Effects {
        let mut out = Effects::default();
        let Some(flight) = &self.flight else { return out };
        if !flight.owns(completed.call) || flight.granted != granted {
            return out;
        }
        self.flight = None;
        let Some(want) = self.selected else { return out };
        if completed.call.generation != self.version.generation {
            self.prepare(Request::Summary, &mut out);
            return out;
        }

        match completed.answer {
            // A summary error alone leaves the last successful mark intact.
            Answer::Summary(Err(error)) => self.end_pass(Status::Error(error), &mut out),
            Answer::Summary(Ok(change)) => {
                if self.change.is_some_and(|old| !stats::overview_changed(old, change)) {
                    self.end_pass(Status::Ready, &mut out);
                    return out;
                }
                self.change = Some(change);
                match want.page {
                    Page::Stats { query, .. } => {
                        let (machine, step) = FetchMachine::start(query);
                        self.stats = Some(machine);
                        self.step(step, now_ms, &mut out);
                    }
                    Page::December(query) => {
                        self.december_retried = false;
                        self.prepare(Request::Lookback(query), &mut out);
                    }
                }
            }
            Answer::Fetch(reply) => {
                match want.page {
                    Page::Stats { query, .. } => self.advance_stats(reply, query.is_some(), now_ms, &mut out),
                    Page::December(query) => match reply {
                        FetchReply::Busy { retry_after_ms } if !self.december_retried => {
                            self.december_retried = true;
                            self.delay(query, busy_delay_ms(retry_after_ms), now_ms, &mut out);
                        }
                        FetchReply::Lookback(answer) => {
                            self.data = Some(Data::December(answer));
                            self.done(Status::Ready, &mut out);
                        }
                        FetchReply::Unreachable => self.done(Status::Error(stats::UNREACHABLE), &mut out),
                        _ => self.done(Status::Error(stats::UNAVAILABLE), &mut out),
                    },
                }
                if out.wait.is_none() {
                    out.failure = completed.failure;
                }
            }
        }
        out
    }

    fn advance_stats(&mut self, reply: FetchReply, capable: bool, now_ms: u64, out: &mut Effects) {
        let decision = self.stats.as_mut().expect("stats query in progress").advance(reply);
        match decision {
            FetchDecision::Next(step) => self.step(step, now_ms, out),
            FetchDecision::PublishAndNext { data, next } => {
                self.merge(data, true);
                self.publish(Status::Partial, out);
                self.step(next, now_ms, out);
            }
            FetchDecision::Done { result, first_heard_failed } => {
                self.stats = None;
                match result {
                    Ok(data) => {
                        let fallback = capable && matches!(data, StatsData::Overview(_));
                        self.merge(data, first_heard_failed);
                        let retry = fallback || first_heard_failed;
                        self.done(if retry { Status::RetryNextTick } else { Status::Ready }, out);
                    }
                    Err(error) => self.done(Status::Error(error), out),
                }
            }
        }
    }

    fn merge(&mut self, data: StatsData, preserve_first: bool) {
        let previous = match &self.data {
            Some(Data::Stats(previous)) => Some(previous),
            _ => None,
        };
        self.data = Some(Data::Stats(StatsData::merge_refresh(previous, data, preserve_first)));
    }

    fn step(&mut self, step: FetchStep, now_ms: u64, out: &mut Effects) {
        match step {
            FetchStep::AskOverview => {
                let Some(Want { page: Page::Stats { span, .. }, .. }) = self.selected else {
                    unreachable!("overview is a stats step")
                };
                self.prepare(Request::Overview(span), out);
            }
            FetchStep::AskLookback(query) => self.prepare(Request::Lookback(query), out),
            FetchStep::WaitThenAskLookback { wait_ms, query } => self.delay(query, wait_ms, now_ms, out),
        }
    }

    fn prepare(&mut self, request: Request, out: &mut Effects) {
        debug_assert!(self.flight.is_none() && self.wait.is_none());
        let scope = self.selected.expect("selected read").scope;
        self.next_id += 1;
        let id = self.next_id;
        let generation = self.version.generation;
        self.flight = Some(Flight { id, generation, scope, granted: false });
        out.prepare = Some(Call { id, generation, scope, request });
    }

    fn delay(&mut self, query: Query, ms: u64, now_ms: u64, out: &mut Effects) {
        let wake = Wake { token: self.next_id, due_ms: now_ms.saturating_add(ms) };
        self.wait = Some((wake, query));
        out.wait = Some(wake);
    }

    /// A stale or duplicate wake has no effects. An early one re-arms the same timer.
    pub fn wake(&mut self, token: u64, now_ms: u64) -> Effects {
        let mut out = Effects::default();
        if let Some((wake, query)) = self.wait.filter(|(wake, _)| wake.token == token) {
            if now_ms < wake.due_ms {
                out.wait = Some(wake);
            } else {
                self.wait = None;
                self.prepare(Request::Lookback(query), &mut out);
            }
        }
        out
    }

    fn done(&mut self, status: Status, out: &mut Effects) {
        // Only a complete data read validates the selection at this mark.
        if status != Status::Ready {
            self.change = None;
        }
        self.end_pass(status, out);
    }

    fn end_pass(&mut self, status: Status, out: &mut Effects) {
        self.publish(status, out);
        if let Some(force) = self.again.take() {
            if force {
                self.change = None;
            }
            self.prepare(Request::Summary, out);
        }
    }

    fn publish(&mut self, status: Status, out: &mut Effects) {
        self.version.sequence += 1;
        self.status = status;
        out.show = Some(self.version);
    }

    /// Check again on the UI thread immediately before applying a projection.
    pub fn view(&self, version: Version) -> Option<(Status, Option<&Data>)> {
        (version == self.version).then_some((self.status, self.data.as_ref()))
    }
}

// Keep in step with FetchMachine until both can use one shared clamp.
fn busy_delay_ms(ms: u64) -> u64 {
    ms.clamp(250, 2_000)
}

#[cfg(test)]
mod tests;

#[derive(Default)]
pub struct Permission {
    pub allowed: bool,
    pub effects: Effects,
}

// Baseline adapters for the round-one regression run.
impl ReadQueue {
    pub fn admit(&mut self, call: Call, _: Option<Want>, _: u64) -> Permission {
        Permission { allowed: self.may_send(call), effects: Effects::default() }
    }
    pub fn claim(&mut self, call: Call, _: Option<Want>) -> Permission {
        Permission { allowed: self.grant(call), effects: Effects::default() }
    }
    pub fn driver_done(&mut self, c: Completion, _: Option<Want>, now: u64) -> Effects {
        self.finish(c, now)
    }
    pub fn transport_ended(&mut self, _: Call, _: Option<Want>, _: u64) -> Effects { Effects::default() }
    pub fn no_room(&mut self, call: Call, _: Option<Want>, _: u64) -> Effects { self.unsent(call) }
    pub fn timer(&mut self, token: u64, _: Option<Want>, now: u64) -> Effects { self.wake(token, now) }
    pub fn installable(&self, _: Wake) -> bool { true }
    pub fn hide(&mut self, _: u64) -> Effects { Effects::default() }
    pub fn restore(&mut self, generation: u64, fresh: Option<Want>) -> Effects { self.select(generation, fresh) }
    pub fn boundary(&mut self, _: u64, _: Option<Want>) -> Effects { Effects::default() }
}
