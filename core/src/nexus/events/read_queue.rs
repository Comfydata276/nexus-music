//! One queue per backend and account, shared by the stats and December routes.
//! Serialise the short transitions, including selection and the driver's last
//! write grant. Run calls, decoding, timers and rendering outside that lock.

use chrono::{DateTime, NaiveDate, Offset, TimeZone};

use super::lookback::{
    self, CountRule, FetchDecision, FetchMachine, FetchReply, FetchStep, Lookback, Query, StatsData,
};
use super::stats;
use crate::nexus::account::{self, BadMessage, Reply, WireBody};
use crate::nexus::client::{AppScope, AppSession, app_room_wait_ms};
use crate::nexus::transport::TransportError;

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
    day: NaiveDate,
    offset_min: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Stats { period: usize, span: stats::Span, query: Option<Query> },
    December(Query),
}

impl Want {
    pub fn page(self) -> Page {
        self.page
    }

    pub fn scope(self) -> AppScope {
        self.scope
    }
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
        Some(self.want(Page::Stats { period, span, query }, now))
    }

    fn want<T: TimeZone>(self, page: Page, now: &DateTime<T>) -> Want {
        Want {
            scope: self.session.scope,
            page,
            day: now.date_naive(),
            offset_min: now.offset().fix().local_minus_utc() / 60,
        }
    }

    /// The December entry policy and fixed dates belong to the caller.
    pub fn december<T: TimeZone>(self, query: Query, now: &DateTime<T>) -> Option<Want> {
        (self.allowed() && self.lookback && query.rule == CountRule::Heard30s
            && (-840..=840).contains(&query.fallback_offset_min)
            && i32::from(query.fallback_offset_min) == now.offset().fix().local_minus_utc() / 60
            && matches!((query.from_date, query.through_date), (Some(a), Some(b)) if a <= b))
            .then(|| self.want(Page::December(query), now))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Call {
    id: u64,
    attempt: u64,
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

    /// Changes only on local re-admission of this same logical call.
    pub fn attempt(self) -> u64 {
        self.attempt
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
/// admission still requires the final driver outcome.
#[derive(Debug, Default)]
#[must_use]
pub struct Effects {
    pub prepare: Option<Call>,
    pub revoke: Option<u64>,
    pub wait: Option<Wake>,
    pub cancel_timer: Option<u64>,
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

#[derive(Clone, Copy)]
enum Retry {
    Busy(Query),
    Room { call: Call, began: u64 },
}

struct Flight {
    id: u64,
    attempt: u64,
    generation: u64,
    scope: AppScope,
    granted: bool,
    began: Option<u64>,
    awaiting_readmission: bool,
    wire_ended: bool,
    retired: Option<Completion>,
}

impl Flight {
    fn owns(&self, call: Call) -> bool {
        self.id == call.id && self.attempt == call.attempt
            && self.generation == call.generation && self.scope == call.scope
    }
}

#[derive(Default)]
pub struct ReadQueue {
    version: Version,
    hidden: bool,
    selected: Option<Want>,
    status: Status,
    data: Option<Data>,
    change: Option<u64>,
    next_id: u64,
    flight: Option<Flight>,
    wait: Option<(Wake, Retry)>,
    again: Option<bool>,
    stats: Option<FetchMachine>,
    december_retried: bool,
}

impl ReadQueue {
    pub fn selected(&self) -> Option<Want> {
        self.selected
    }

    pub fn generation(&self) -> u64 {
        self.version.generation
    }

    /// Hide invalidates the displayed version immediately. Retain the owner
    /// for any outstanding terminal callback, even with no visible route.
    pub fn hide(&mut self, generation: u64) -> Effects {
        if generation > self.generation() {
            self.hidden = true;
        }
        self.select(generation, None)
    }

    /// Apply the new selection before making the window/screen visible.
    pub fn restore(&mut self, generation: u64, fresh: Option<Want>) -> Effects {
        if generation > self.generation() {
            self.hidden = false;
        }
        self.select(generation, fresh)
    }

    /// Sample live state under the same serialization as select. A callback
    /// from an older source cannot select over a later tap.
    pub fn boundary(&mut self, generation: u64, fresh: Option<Want>) -> Effects {
        let Some(current) = self.selected else { return Effects::default() };
        if generation != self.generation() || self.selected == fresh {
            return Effects::default();
        }
        let same_owner = fresh.filter(|w| w.scope.backend == current.scope.backend
            && w.scope.account == current.scope.account);
        self.select(generation + 1, same_owner)
    }

    /// Only the attached visible source can select Some. A newer visible
    /// source can inherit a hidden owner after the old source was disposed.
    /// Workers use boundary, which cannot revive a cleared selection.
    /// Use increasing generations starting at one, including for leave/reset.
    pub fn select(&mut self, generation: u64, want: Option<Want>) -> Effects {
        if generation <= self.version.generation {
            return Effects::default();
        }
        if self.hidden && want.is_some() {
            self.hidden = false;
        }
        let mut out = Effects::default();
        if let Some(old) = &mut self.flight {
            if let Some(retired) = &mut old.retired {
                *retired = retired.call.decode(Err(TransportError::Stopped));
            }
            if old.generation == self.version.generation && !old.granted {
                out.revoke = Some(old.id);
            }
        }
        // Keep the old slot until both the driver and any granted transport end.
        self.selected = want;
        self.version = Version { generation, sequence: 0 };
        self.data = None;
        self.change = None;
        self.again = None;
        out.cancel_timer = self.wait.take().map(|(wake, _)| wake.token);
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
    fn may_send(&self, call: Call) -> bool {
        self.flight.as_ref().is_some_and(|f| {
            !f.granted && f.owns(call) && f.generation == self.version.generation
        })
    }

    /// Called at admission and each room retry with freshly sampled facts.
    pub fn admit(&mut self, call: Call, fresh: Option<Want>, now_ms: u64) -> Permission {
        if !self.may_send(call) {
            return Permission::default();
        }
        let mut effects = self.boundary(call.generation, fresh);
        let allowed = self.may_send(call);
        if allowed {
            let flight = self.flight.as_mut().unwrap();
            let began = *flight.began.get_or_insert(now_ms);
            // Once admitted, later pending checks cannot time out a live driver.
            if flight.awaiting_readmission && app_room_wait_ms(now_ms.saturating_sub(began)).is_none() {
                self.flight = None;
                self.exhausted(&mut effects);
                return Permission { allowed: false, effects };
            }
            flight.awaiting_readmission = false;
        }
        Permission { allowed, effects }
    }

    /// One-use claim immediately before writing, under the same lock as
    /// selection and driver retirement. A failed check can itself reselect.
    pub fn claim(&mut self, call: Call, fresh: Option<Want>) -> Permission {
        if !self.may_send(call) {
            return Permission::default();
        }
        let effects = self.boundary(call.generation, fresh);
        let allowed = self.may_send(call);
        if allowed {
            self.flight.as_mut().unwrap().granted = true;
        }
        Permission { allowed, effects }
    }

    /// The session driver submits its final result once, regardless of
    /// whether it believes a write occurred. Only the queue knows the claim.
    pub fn driver_done(&mut self, completed: Completion, fresh: Option<Want>, now_ms: u64) -> Effects {
        let call = completed.call;
        let Some(f) = &self.flight else { return Effects::default() };
        if !f.owns(call) || f.retired.is_some() {
            return Effects::default();
        }
        let mut out = self.boundary(call.generation, fresh);
        out.revoke = None; // driver already retired
        let current = self.generation() == call.generation;
        let f = self.flight.as_mut().unwrap();
        let result = if f.granted && current {
            completed
        } else {
            call.decode(Err(TransportError::Stopped))
        };
        if f.granted && !f.wire_ended {
            f.retired = Some(result);
            return out;
        }
        self.settle(result, now_ms, out)
    }

    /// Signal from the transport's finally path, even if the session has
    /// already removed the corresponding app request. Either end can win.
    pub fn transport_ended(&mut self, call: Call, fresh: Option<Want>, now_ms: u64) -> Effects {
        let Some(f) = &self.flight else { return Effects::default() };
        if !f.owns(call) || !f.granted || f.wire_ended {
            return Effects::default();
        }
        let out = self.boundary(call.generation, fresh);
        let f = self.flight.as_mut().unwrap();
        f.wire_ended = true;
        let Some(completed) = f.retired.take() else { return out };
        self.settle(completed, now_ms, out)
    }

    fn settle(&mut self, completed: Completion, now_ms: u64, mut out: Effects) -> Effects {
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
                            self.arm(Retry::Busy(query), busy_delay_ms(retry_after_ms), now_ms, &mut out);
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
            FetchStep::WaitThenAskLookback { wait_ms, query } => self.arm(Retry::Busy(query), wait_ms, now_ms, out),
        }
    }

    fn prepare(&mut self, request: Request, out: &mut Effects) {
        debug_assert!(self.flight.is_none() && self.wait.is_none());
        let scope = self.selected.expect("selected read").scope;
        self.next_id += 1;
        let id = self.next_id;
        let generation = self.version.generation;
        self.reserve(Call { id, attempt: 0, generation, scope, request }, None, out);
    }

    fn reserve(&mut self, call: Call, began: Option<u64>, out: &mut Effects) {
        self.flight = Some(Flight {
            id: call.id,
            attempt: call.attempt,
            generation: call.generation,
            scope: call.scope,
            granted: false,
            began,
            awaiting_readmission: began.is_some(),
            wire_ended: false,
            retired: None,
        });
        out.prepare = Some(call);
    }

    fn arm(&mut self, retry: Retry, ms: u64, now_ms: u64, out: &mut Effects) {
        self.next_id += 1;
        let wake = Wake { token: self.next_id, due_ms: now_ms.saturating_add(ms) };
        self.wait = Some((wake, retry));
        out.wait = Some(wake);
    }

    /// A terminal NoRoom is local to this driver attempt. Its place is
    /// released already, so a new selection can cancel the wait immediately.
    pub fn no_room(&mut self, call: Call, fresh: Option<Want>, now_ms: u64) -> Effects {
        let Some(f) = &self.flight else { return Effects::default() };
        if !f.owns(call) || f.granted {
            return Effects::default();
        }
        if f.generation != self.generation() || self.selected != fresh {
            return self.driver_done(call.decode(Err(TransportError::Stopped)), fresh, now_ms);
        }
        let began = f.began.unwrap_or(now_ms);
        self.flight = None;
        let mut out = Effects::default();
        if let Some(ms) = app_room_wait_ms(now_ms.saturating_sub(began)) {
            self.arm(Retry::Room { call, began }, ms, now_ms, &mut out);
        } else {
            self.exhausted(&mut out);
        }
        out
    }

    fn exhausted(&mut self, out: &mut Effects) {
        self.stats = None;
        self.done(Status::Error(stats::UNREACHABLE), out);
    }

    /// Validate and install under the owner's lock. Cancel by token only.
    pub fn installable(&self, wake: Wake) -> bool {
        self.wait.is_some_and(|(current, _)| current == wake)
    }

    /// Use the same monotonic clock as admission and driver completion.
    pub fn timer(&mut self, token: u64, fresh: Option<Want>, now_ms: u64) -> Effects {
        let Some((wake, retry)) = self.wait.filter(|(w, _)| w.token == token) else {
            return Effects::default();
        };
        if self.selected != fresh {
            return self.boundary(self.generation(), fresh);
        }
        let mut out = Effects::default();
        if now_ms < wake.due_ms {
            out.wait = Some(wake);
            return out;
        }
        self.wait = None;
        match retry {
            Retry::Busy(query) => self.prepare(Request::Lookback(query), &mut out),
            Retry::Room { mut call, began } => {
                if app_room_wait_ms(now_ms.saturating_sub(began)).is_none() {
                    self.exhausted(&mut out);
                } else {
                    call.attempt += 1;
                    self.reserve(call, Some(began), &mut out);
                }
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

#[derive(Default)]
#[must_use]
pub struct Permission {
    pub allowed: bool,
    pub effects: Effects,
}

#[cfg(test)]
mod tests;
