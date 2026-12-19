use super::*;
use crate::nexus::account::{self, AccountId, Receipt, Refusal, Reply, SessionId, Stamp, StampTag};
use crate::nexus::events::{self, StatsPage};
use crate::nexus::events::lookback::{
    DayTotal, FetchDecision, FetchMachine, FetchReply, FetchStep, FirstPlay, LocalDate,
};
use crate::nexus::proto::BackendId;

fn access() -> Access {
    let scope = AppScope {
        generation: 1,
        backend: BackendId::from_bytes([7; 16]),
        account: AccountId::new(1).unwrap(),
        session: SessionId::new(2).unwrap(),
        restore: 0,
        life: 1,
    };
    Access {
        session: AppSession { scope, verified: true, offline: false, checking: false },
        held: false, overview: true, lookback: true,
    }
}

fn clock() -> DateTime<chrono::FixedOffset> {
    DateTime::parse_from_rfc3339("2026-12-09T09:00:00+10:00").unwrap()
}

fn stats_want(period: usize) -> Option<Want> {
    let now = clock();
    access().stats(period, &now, stats::span(period, &now))
}

fn december() -> Query {
    Query {
        from_date: LocalDate::from_ymd(2026, 12, 1),
        through_date: LocalDate::from_ymd(2026, 12, 31),
        rule: CountRule::Heard30s,
        fallback_offset_min: 600,
    }
}

fn receipt(scope: AppScope) -> Receipt {
    Receipt {
        stamp: Stamp {
            backend: scope.backend, account: scope.account, restore: scope.restore,
            life: scope.life, change: 5, tag: StampTag::from_bytes([1; 32]),
        },
        music_login_count: 1,
    }
}

#[track_caller]
fn prepared(effects: Effects) -> Call {
    assert!(effects.prepare.is_some(), "expected a single prepared request");
    effects.prepare.unwrap()
}

// Ordinary driver order for the original fetch tests. The race tests
// deliver the two signals independently, in both orders.
impl ReadQueue {
    fn finish(&mut self, result: Completion, now: u64) -> Effects {
        let ended = self.transport_ended(result.call, self.selected(), now);
        assert!(ended.prepare.is_none());
        self.driver_done(result, self.selected(), now)
    }
}

fn summary(q: &mut ReadQueue, call: Call) -> Effects {
    let (path, body, limit) = call.post().unwrap();
    assert_eq!((path, limit), (events::STATS_PATH, events::STATS_REPLY_BYTES));
    let ask: events::StatsRequest = account::read(body.bytes()).unwrap();
    assert!(ask.after.is_some());
    assert!(q.claim(call, q.selected()).allowed);
    let result = StatsPage { starts: 1, recent: vec![], next: None, account_revision: None };
    let body = account::encode(&Reply::Done { result, receipt: receipt(call.scope) }).unwrap();
    q.finish(call.decode(Ok((200, body.bytes()))), 0)
}

fn query(call: Call) -> Query {
    let (path, body, limit) = call.post().unwrap();
    assert_eq!((path, limit), (lookback::PATH, 512 * 1024));
    account::read::<lookback::Request>(body.bytes()).unwrap().query
}

fn one(rule: CountRule) -> Lookback {
    let mut answer = lookback::tally(&[], Query { rule, ..december() }, None, 0, None);
    let date = LocalDate::from_ymd(2026, 12, 9).unwrap();
    answer.starts = 1;
    answer.plays = 1;
    answer.heard_ms = 30_000;
    answer.first_play = Some(FirstPlay {
        song_id: "s".into(), title: "Copper Rain".into(), artist: "Juniper Static".into(),
        album: "Glasswork".into(), started_at_ms: 1_796_770_800_000, local_date: date,
        local_hour: 9, local_minute: 0, local_estimated: false,
    });
    answer.days.push(DayTotal { date, plays: 1, heard_ms: 30_000 });
    answer.by_hour_plays[9] = 1;
    answer.by_hour_heard_ms[9] = 30_000;
    answer.by_weekday_plays[2] = 1;
    answer.by_weekday_heard_ms[2] = 30_000;
    answer
}

fn answer(q: &mut ReadQueue, call: Call, result: Lookback) -> Effects {
    assert!(q.claim(call, q.selected()).allowed);
    let body = account::encode(&Reply::Done { result, receipt: receipt(call.scope) }).unwrap();
    q.finish(call.decode(Ok((200, body.bytes()))), 0)
}

fn busy(q: &mut ReadQueue, call: Call, now: u64) -> Effects {
    assert!(q.claim(call, q.selected()).allowed);
    let body = account::encode(&Reply::<Lookback>::Refused(Refusal::Busy {
        retry_after_seconds: None,
    })).unwrap();
    q.finish(call.decode(Ok((429, body.bytes()))), now)
}

fn figures(q: &mut ReadQueue, start: Call) -> Effects {
    let all = prepared(summary(q, start));
    assert_eq!(query(all).rule, CountRule::AllStarts);
    let partial = answer(q, all, one(CountRule::AllStarts));
    assert_eq!(q.view(partial.show.unwrap()).unwrap().0, Status::Partial);
    assert_eq!(query(partial.prepare.unwrap()).rule, CountRule::Heard30s);
    partial
}

fn first(q: &ReadQueue, version: Version, status: Status) -> Option<&str> {
    let (actual, data) = q.view(version).unwrap();
    assert_eq!(actual, status);
    let Some(Data::Stats(StatsData::Lookback { answer, first_heard })) = data else {
        panic!("expected the six figures");
    };
    assert_eq!(answer.starts, 1);
    first_heard.as_ref().map(|play| play.title.as_str())
}

fn only_c(q: &mut ReadQueue, start: Call) {
    assert_eq!(start.generation, 3);
    let all = prepared(summary(q, start));
    assert_eq!(query(all).from_date, LocalDate::from_ymd(2026, 12, 1));
    assert_eq!(query(all).rule, CountRule::AllStarts);
    let partial = answer(q, all, one(CountRule::AllStarts));
    assert_eq!(partial.show.unwrap().generation, 3);
    let heard = prepared(partial);
    assert_eq!(query(heard).rule, CountRule::Heard30s);
    let done = answer(q, heard, one(CountRule::Heard30s));
    assert_eq!(first(q, done.show.unwrap(), Status::Ready), Some("Copper Rain"));
    assert!(done.prepare.is_none());
}

#[test]
fn held_before_grant_only_c_sends_and_paints() {
    let mut q = ReadQueue::default();
    let start = prepared(q.select(1, stats_want(stats::ALL)));
    let a = prepared(summary(&mut q, start));
    assert!(q.admit(a, q.selected(), 0).allowed);
    let b = q.select(2, stats_want(1));
    assert_eq!(b.revoke, Some(a.id));
    assert!(b.prepare.is_none());
    assert!(q.select(3, stats_want(2)).prepare.is_none());
    assert!(!q.admit(a, q.selected(), 0).allowed);
    assert!(!q.claim(a, q.selected()).allowed);
    let c = prepared(q.driver_done(stopped(a), q.selected(), 0));
    assert!(q.driver_done(stopped(a), q.selected(), 0).prepare.is_none());
    only_c(&mut q, c);
}

#[test]
fn sent_a_drains_before_c_no_fallback() {
    let mut q = ReadQueue::default();
    let start = prepared(q.select(1, stats_want(stats::ALL)));
    let a = prepared(summary(&mut q, start));
    assert_eq!(query(a).rule, CountRule::AllStarts);
    assert!(q.claim(a, q.selected()).allowed);
    assert!(!q.claim(a, q.selected()).allowed);
    for generation in [2, 3] {
        let next = q.select(generation, stats_want(generation as usize - 1));
        assert!(next.revoke.is_none() && next.prepare.is_none());
    }
    assert!(q.transport_ended(a, q.selected(), 800).prepare.is_none());
    assert!(q.finish(start.decode(Err(TransportError::Stopped)), 900).prepare.is_none());
    let drained = q.finish(a.decode(Err(TransportError::Unreachable)), 1_200);
    assert!(drained.show.is_none() && drained.wait.is_none());
    only_c(&mut q, prepared(drained));
}

#[test]
fn aba_rejects_late_partial() {
    let mut q = ReadQueue::default();
    let start = prepared(q.select(1, stats_want(0)));
    let partial = figures(&mut q, start);
    let heard = partial.prepare.unwrap();
    assert!(q.claim(heard, q.selected()).allowed);
    assert!(q.select(2, stats_want(1)).prepare.is_none());
    assert!(q.select(3, stats_want(0)).prepare.is_none());
    assert!(q.select(2, stats_want(1)).show.is_none());
    assert!(q.view(partial.show.unwrap()).is_none());
    let result = one(CountRule::Heard30s);
    let body = account::encode(&Reply::Done { result, receipt: receipt(heard.scope) }).unwrap();
    let next = q.finish(heard.decode(Ok((200, body.bytes()))), 1);
    assert!(next.show.is_none());
    assert_eq!(prepared(next).generation, 3);
}

#[test]
fn busy_once_per_rule_stale_wake_drops() {
    let mut q = ReadQueue::default();
    let start = prepared(q.select(1, stats_want(0)));
    let all = prepared(summary(&mut q, start));
    let wait = busy(&mut q, all, 10).wait.unwrap();
    assert_eq!(wait.due_ms, 510);
    assert!(q.timer(wait.token, q.selected(), 509).prepare.is_none());
    let retry = prepared(q.timer(wait.token, q.selected(), 510));
    assert_eq!(query(retry), query(all));
    assert_ne!(retry.id, all.id);
    let heard = prepared(answer(&mut q, retry, one(CountRule::AllStarts)));
    let second = busy(&mut q, heard, 600).wait.unwrap();
    assert!(q.timer(wait.token, q.selected(), 1_200).prepare.is_none());
    let retry = prepared(q.timer(second.token, q.selected(), 1_200));
    let done = busy(&mut q, retry, 1_300);
    assert!(done.wait.is_none() && done.prepare.is_none());
    assert_eq!(first(&q, done.show.unwrap(), Status::RetryNextTick), None);

    let start = prepared(q.select(2, access().december(december(), &clock())));
    let dec = prepared(summary(&mut q, start));
    let old = busy(&mut q, dec, 2_000).wait.unwrap();
    let next = prepared(q.select(3, stats_want(1)));
    assert!(q.timer(old.token, q.selected(), 2_600).prepare.is_none());
    assert!(q.admit(next, q.selected(), 0).allowed);
}

#[test]
fn december_delay_matches_fetch_machine() {
    for ms in [0, 249, 250, 500, 1_000, 2_000, 2_001, u64::MAX] {
        let (mut machine, _) = FetchMachine::start(Some(december()));
        let decision = machine.advance(FetchReply::Busy { retry_after_ms: ms });
        let FetchDecision::Next(FetchStep::WaitThenAskLookback { wait_ms, .. }) = decision else {
            panic!("expected a delayed retry");
        };
        assert_eq!(busy_delay_ms(ms), wait_ms);
    }
}

#[test]
fn failed_first_recovers_at_mark_5() {
    let mut q = ReadQueue::default();
    let start = prepared(q.select(1, stats_want(0)));
    let heard = prepared(figures(&mut q, start));
    let done = answer(&mut q, heard, one(CountRule::Heard30s));
    let start = prepared(q.refresh(1, true));
    let partial = figures(&mut q, start);
    assert_eq!(first(&q, partial.show.unwrap(), Status::Partial), Some("Copper Rain"));
    let heard = prepared(partial);
    assert!(q.claim(heard, q.selected()).allowed);
    let failed = q.finish(heard.decode(Err(TransportError::Unreachable)), 0);
    assert_eq!(first(&q, failed.show.unwrap(), Status::RetryNextTick), Some("Copper Rain"));
    assert!(q.view(done.show.unwrap()).is_none());
    let start = prepared(q.refresh(1, false));
    let heard = prepared(figures(&mut q, start));
    let mut recovered = one(CountRule::Heard30s);
    recovered.first_play.as_mut().unwrap().title = "Glass Lantern".into();
    let done = answer(&mut q, heard, recovered);
    assert_eq!(first(&q, done.show.unwrap(), Status::Ready), Some("Glass Lantern"));
}

#[test]
fn empty_first_skips_at_mark_5() {
    let mut q = ReadQueue::default();
    let start = prepared(q.select(1, stats_want(0)));
    let heard = prepared(figures(&mut q, start));
    let _ = answer(&mut q, heard, one(CountRule::Heard30s));
    let start = prepared(q.refresh(1, true));
    let heard = prepared(figures(&mut q, start));
    let mut empty = lookback::tally(&[], december(), None, 0, None);
    empty.starts = 1;
    empty.short_heard = 1;
    let done = answer(&mut q, heard, empty);
    assert_eq!(first(&q, done.show.unwrap(), Status::Ready), None);
    let start = prepared(q.refresh(1, false));
    assert!(summary(&mut q, start).prepare.is_none());
}

#[test]
fn fallback_retries_at_mark_5() {
    let mut q = ReadQueue::default();
    let start = prepared(q.select(1, stats_want(0)));
    let all = prepared(summary(&mut q, start));
    let wait = busy(&mut q, all, 0).wait.unwrap();
    let retry = prepared(q.timer(wait.token, q.selected(), wait.due_ms));
    let overview = prepared(busy(&mut q, retry, 600));
    assert_eq!(overview.post().unwrap().0, stats::PATH);
    assert!(q.claim(overview, q.selected()).allowed);
    let result = stats::Overview::default();
    let body = account::encode(&Reply::Done { result, receipt: receipt(overview.scope) }).unwrap();
    let done = q.finish(overview.decode(Ok((200, body.bytes()))), 700);
    assert!(matches!(q.view(done.show.unwrap()), Some((Status::RetryNextTick, Some(Data::Stats(StatsData::Overview(_)))))));
    let start = prepared(q.refresh(1, false));
    let all = prepared(summary(&mut q, start));
    assert_eq!(query(all).rule, CountRule::AllStarts);
}

#[test]
fn zero_skips_second_legacy_skips_lookback() {
    let mut q = ReadQueue::default();
    let start = prepared(q.select(1, stats_want(0)));
    let all = prepared(summary(&mut q, start));
    let zero = lookback::tally(&[], query(all), None, 0, None);
    let done = answer(&mut q, all, zero);
    assert!(done.prepare.is_none());
    assert_eq!(q.view(done.show.unwrap()).unwrap().0, Status::Ready);
    let legacy = Access { lookback: false, ..access() };
    let now = DateTime::parse_from_rfc3339("2026-12-09T09:00:00+10:00").unwrap();
    let start = prepared(q.select(2, legacy.stats(0, &now, stats::span(0, &now))));
    let overview = prepared(summary(&mut q, start));
    assert_eq!(overview.post().unwrap().0, stats::PATH);
    assert!(legacy.december(december(), &clock()).is_none());
}

#[test]
fn december_shares_slot_rejects_wrong_answer() {
    let mut q = ReadQueue::default();
    let a = prepared(q.select(1, stats_want(0)));
    assert!(q.claim(a, q.selected()).allowed);
    assert!(q.select(2, access().december(december(), &clock())).prepare.is_none());
    let start = prepared(q.finish(a.decode(Err(TransportError::Stopped)), 0));
    let mut bad_date = one(CountRule::Heard30s);
    bad_date.days[0].date = LocalDate::from_ymd(2027, 1, 1).unwrap();
    let mut bad_first = one(CountRule::Heard30s);
    bad_first.first_play.as_mut().unwrap().local_date = LocalDate::from_ymd(2026, 11, 30).unwrap();
    let mut start = start;
    for wrong in [one(CountRule::AllStarts), bad_date, bad_first] {
        let call = prepared(summary(&mut q, start));
        assert_eq!(query(call), december());
        let failed = answer(&mut q, call, wrong);
        assert!(failed.prepare.is_none());
        assert!(matches!(q.view(failed.show.unwrap()), Some((Status::Error(_), None))));
        start = prepared(q.refresh(2, false));
    }
    let call = prepared(summary(&mut q, start));
    let wait = busy(&mut q, call, 10).wait.unwrap();
    let retry = prepared(q.timer(wait.token, q.selected(), 510));
    let expected = one(CountRule::Heard30s);
    let done = answer(&mut q, retry, expected.clone());
    assert!(done.prepare.is_none());
    let Some((Status::Ready, Some(Data::December(full)))) = q.view(done.show.unwrap()) else {
        panic!("expected the full December answer");
    };
    assert_eq!(**full, expected);
}

#[test]
fn reset_drains_without_paint() {
    let mut q = ReadQueue::default();
    let start = prepared(q.select(1, stats_want(0)));
    let partial = figures(&mut q, start);
    let heard = partial.prepare.unwrap();
    assert!(q.claim(heard, q.selected()).allowed);
    let clear = q.select(2, None);
    assert!(matches!(q.view(clear.show.unwrap()), Some((Status::Cleared, None))));
    assert!(q.view(partial.show.unwrap()).is_none());
    let mut next = access();
    next.session.scope.life += 1;
    assert!(q.select(3, next.december(december(), &clock())).prepare.is_none());
    let drained = q.finish(heard.decode(Err(TransportError::Stopped)), 0);
    assert!(drained.show.is_none());
    assert_eq!(prepared(drained).scope, next.session.scope);
    assert!(q.refresh(1, true).prepare.is_none());
    next.held = true;
    assert!(next.december(december(), &clock()).is_none());
    next.held = false;
    next.session.offline = true;
    assert!(next.december(december(), &clock()).is_none());
    next.session.offline = false;
    next.session.verified = false;
    assert!(next.december(december(), &clock()).is_none());
}

#[test]
fn midnight_rekeys_today() {
    let mut q = ReadQueue::default();
    let start = prepared(q.select(1, stats_want(0)));
    let heard = prepared(figures(&mut q, start));
    let done = answer(&mut q, heard, one(CountRule::Heard30s));
    let now = DateTime::parse_from_rfc3339("2026-12-10T00:00:00+10:00").unwrap();
    let today = access().stats(0, &now, stats::span(0, &now));
    assert_ne!(stats_want(0), today);
    let next = q.select(2, today);
    assert!(q.view(done.show.unwrap()).is_none());
    assert!(matches!(q.view(next.show.unwrap()), Some((Status::Loading, None))));
    let call = prepared(summary(&mut q, prepared(next)));
    assert_eq!(query(call).from_date, LocalDate::from_ymd(2026, 12, 10));
}

#[test]
fn refreshes_coalesce_without_losing_a_forced_read() {
    let mut q = ReadQueue::default();
    let start = prepared(q.select(1, stats_want(0)));
    let heard = prepared(figures(&mut q, start));
    for force in [false, true, false] {
        assert!(q.refresh(1, force).prepare.is_none());
    }
    let start = prepared(answer(&mut q, heard, one(CountRule::Heard30s)));
    let heard = prepared(figures(&mut q, start));
    let done = answer(&mut q, heard, one(CountRule::Heard30s));
    assert!(done.prepare.is_none());
    let start = prepared(q.refresh(1, false));
    assert!(q.claim(start, q.selected()).allowed);
    let failed = q.finish(start.decode(Err(TransportError::Unreachable)), 0);
    assert_eq!(first(&q, failed.show.unwrap(), Status::Error(stats::UNREACHABLE)), Some("Copper Rain"));
    let start = prepared(q.refresh(1, false));
    let recovered = summary(&mut q, start);
    assert!(recovered.prepare.is_none());
    assert_eq!(first(&q, recovered.show.unwrap(), Status::Ready), Some("Copper Rain"));
}

#[test]
fn foreign_summary_cannot_start_a_read() {
    let mut q = ReadQueue::default();
    let start = prepared(q.select(1, stats_want(0)));
    let mut foreign = receipt(start.scope);
    foreign.stamp.life += 1;
    let result = StatsPage { starts: 1, recent: vec![], next: None, account_revision: None };
    let body = account::encode(&Reply::Done { result, receipt: foreign }).unwrap();
    assert!(q.claim(start, q.selected()).allowed);
    let failed = q.finish(start.decode(Ok((200, body.bytes()))), 0);
    assert!(failed.prepare.is_none());
    assert!(matches!(q.view(failed.show.unwrap()), Some((Status::Error(_), None))));
}

fn tomorrow() -> Option<Want> {
    let now = DateTime::parse_from_rfc3339("2026-12-10T00:00:01+10:00").unwrap();
    access().stats(0, &now, stats::span(0, &now))
}

fn stopped(call: Call) -> Completion {
    call.decode(Err(TransportError::Stopped))
}

#[test]
fn midnight_before_grant_reselects_before_local_retirement() {
    let mut q = ReadQueue::default();
    let start = prepared(q.select(1, stats_want(0)));
    let all = prepared(summary(&mut q, start));
    assert!(q.admit(all, stats_want(0), 1).allowed);
    let denied = q.claim(all, tomorrow());
    assert!(!denied.allowed, "yesterday cannot be written");
    assert_eq!(denied.effects.revoke, Some(all.id));
    assert_eq!(q.selected(), tomorrow());
    assert!(q.view(denied.effects.show.unwrap()).unwrap().1.is_none());
    let next = prepared(q.driver_done(stopped(all), tomorrow(), 10));
    assert_eq!(next.post().unwrap().0, events::STATS_PATH);
    assert!(next.generation > all.generation);
    assert!(!q.claim(all, stats_want(0)).allowed);
    assert_eq!(q.selected(), tomorrow());
}

#[test]
fn new_life_denies_old_admission_and_grant_without_a_tick() {
    for at_grant in [true, false] {
        let mut q = ReadQueue::default();
        let start = prepared(q.select(1, stats_want(0)));
        let partial = figures(&mut q, start);
        let heard = partial.prepare.unwrap();
        let mut fresh = stats_want(0).unwrap();
        fresh.scope.life += 1;
        let permission = if at_grant {
            q.claim(heard, Some(fresh))
        } else {
            q.admit(heard, Some(fresh), 12)
        };
        assert!(!permission.allowed, "driver life has already moved");
        assert!(q.view(partial.show.unwrap()).is_none());
        let next = prepared(q.driver_done(stopped(heard), Some(fresh), 13));
        assert_eq!(next.scope, fresh.scope);
        assert_eq!(next.post().unwrap().0, events::STATS_PATH);
    }
}

#[test]
fn grant_then_retirement_joins_wire_end_once_across_reentry() {
    let mut q = ReadQueue::default();
    let a = prepared(q.select(1, stats_want(0)));
    assert!(q.claim(a, stats_want(0)).allowed);
    // Pause the sender immediately after the Rust claim. The worker retires
    // the session before the sender observes that its claim succeeded.
    let _ = q.select(2, None);
    let retired = q.driver_done(stopped(a), None, 10);
    assert!(retired.prepare.is_none());
    assert!(!q.claim(a, stats_want(0)).allowed);
    let next = q.select(3, stats_want(1));
    assert!(next.prepare.is_none(), "the old transport still owns the slot");
    let b = prepared(q.transport_ended(a, stats_want(1), 20));
    assert_eq!(b.generation, 3);
    assert!(q.transport_ended(a, stats_want(1), 21).prepare.is_none());
    assert!(q.driver_done(stopped(a), None, 22).prepare.is_none());
    assert!(q.claim(b, stats_want(1)).allowed);
}

#[test]
fn no_room_preserves_call_and_busy_budget() {
    let mut q = ReadQueue::default();
    let start = prepared(q.select(1, stats_want(0)));
    let all = prepared(summary(&mut q, start));
    assert!(q.admit(all, stats_want(0), 10).allowed);
    let full = q.no_room(all, stats_want(0), 12);
    assert!(full.wait.is_some() && full.prepare.is_none(), "wait locally, no overview");
    let wake = full.wait.unwrap();
    assert_eq!(wake.due_ms, 112);
    assert!(!q.claim(all, stats_want(0)).allowed);
    let retry = prepared(q.timer(wake.token, stats_want(0), wake.due_ms));
    assert_eq!(retry.id, all.id);
    assert_eq!(query(retry), query(all));
    assert!(!q.claim(all, stats_want(0)).allowed);
    assert!(q.admit(retry, stats_want(0), 112).allowed);
    let server = busy(&mut q, retry, 120).wait.unwrap();
    assert_eq!(server.due_ms, 620);
    let retry = prepared(q.timer(server.token, stats_want(0), 620));
    assert_ne!(retry.id, all.id);
    assert!(q.claim(retry, stats_want(0)).allowed);
    let ignored = q.no_room(retry, stats_want(0), 622);
    assert!(ignored.wait.is_none() && ignored.prepare.is_none());
}

#[test]
fn no_room_withdrawal_wakes_newest_selection() {
    let mut q = ReadQueue::default();
    let start = prepared(q.select(1, stats_want(0)));
    let all = prepared(summary(&mut q, start));
    let full = q.no_room(all, stats_want(0), 10);
    assert!(full.wait.is_some(), "local room wait required");
    let wake = full.wait.unwrap();
    let next = prepared(q.select(2, stats_want(1)));
    assert_eq!(next.generation, 2);
    assert!(q.timer(wake.token, stats_want(0), 120).prepare.is_none());
    assert!(q.driver_done(stopped(all), stats_want(0), 125).prepare.is_none());
    assert!(q.claim(next, stats_want(1)).allowed);
}

#[test]
fn room_retry_rechecks_clock_and_exhaustion_never_falls_back() {
    for expired in [false, true] {
        let mut q = ReadQueue::default();
        let start = prepared(q.select(1, stats_want(0)));
        let all = prepared(summary(&mut q, start));
        assert!(q.admit(all, stats_want(0), 0).allowed);
        let full = q.no_room(all, stats_want(0), 10);
        assert!(full.wait.is_some(), "must retain the room budget");
        let wake = full.wait.unwrap();
        if expired {
            let out = q.timer(wake.token, stats_want(0), 60_000);
            assert!(out.prepare.is_none() && out.wait.is_none());
            assert!(matches!(q.view(out.show.unwrap()), Some((Status::Error(_), None))));
            let start = prepared(q.refresh(1, false));
            assert_eq!(query(prepared(summary(&mut q, start))).rule, CountRule::AllStarts);
        } else {
            let out = q.timer(wake.token, tomorrow(), 110);
            assert_eq!(prepared(out).post().unwrap().0, events::STATS_PATH);
            assert_eq!(q.selected(), tomorrow());
        }
    }
}

#[test]
fn restore_before_tick_rekeys_hidden_today() {
    for outstanding in [false, true] {
        let mut q = ReadQueue::default();
        let start = prepared(q.select(1, stats_want(0)));
        let heard = prepared(figures(&mut q, start));
        let done = answer(&mut q, heard, one(CountRule::Heard30s));
        let old = outstanding.then(|| {
            let call = prepared(q.refresh(1, true));
            assert!(q.claim(call, stats_want(0)).allowed);
            call
        });
        let _ = q.hide(2);
        assert!(q.view(done.show.unwrap()).is_none(), "tray must invalidate yesterday");
        assert!(q.refresh(2, false).prepare.is_none());
        assert!(q.boundary(2, tomorrow()).prepare.is_none());
        let restored = q.restore(3, tomorrow());
        assert!(matches!(q.view(restored.show.unwrap()), Some((Status::Loading, None))));
        let next = if let Some(call) = old {
            assert!(restored.prepare.is_none());
            assert!(q.transport_ended(call, tomorrow(), 0).prepare.is_none());
            prepared(q.driver_done(stopped(call), tomorrow(), 1))
        } else {
            prepared(restored)
        };
        assert_eq!(query(prepared(summary(&mut q, next))).from_date, LocalDate::from_ymd(2026, 12, 10));
    }
}

#[test]
fn visible_midnight_needs_no_reply() {
    let mut q = ReadQueue::default();
    let start = prepared(q.select(1, stats_want(0)));
    let heard = prepared(figures(&mut q, start));
    let done = answer(&mut q, heard, one(CountRule::Heard30s));
    let new = q.boundary(1, tomorrow());
    assert!(q.view(done.show.unwrap()).is_none(), "date boundary invalidates the painted version");
    assert_eq!(prepared(new).post().unwrap().0, events::STATS_PATH);
}

#[test]
fn reversed_timer_handoffs_cannot_displace_current_wait() {
    let mut q = ReadQueue::default();
    let a = prepared(q.select(1, stats_want(0)));
    let all = prepared(summary(&mut q, a));
    let old = busy(&mut q, all, 0).wait.unwrap();
    let early = q.timer(old.token, stats_want(0), 10).wait.unwrap();
    let b = prepared(q.select(2, stats_want(1)));
    let all = prepared(summary(&mut q, b));
    let new = busy(&mut q, all, 100).wait.unwrap();
    let mut installed = None;
    for handoff in [new, early, old] {
        if q.installable(handoff) {
            installed = Some(handoff);
        }
    }
    assert_eq!(installed, Some(new));
    assert!(q.timer(old.token, stats_want(0), old.due_ms).prepare.is_none());
    let retry = prepared(q.timer(new.token, stats_want(1), new.due_ms));
    assert_eq!(query(retry), query(all));
    assert_eq!(retry.generation, 2);
    assert!(!q.installable(new));
}

fn visible_takeover(outstanding: bool) {
    let mut q = ReadQueue::default();
    let start = prepared(q.select(1, stats_want(0)));
    let heard = prepared(figures(&mut q, start));
    let painted = answer(&mut q, heard, one(CountRule::Heard30s)).show.unwrap();
    let old = outstanding.then(|| {
        let call = prepared(q.refresh(1, true));
        assert!(q.claim(call, stats_want(0)).allowed);
        call
    });

    let _ = q.hide(2);
    let _ = q.select(3, None); // dispose the source, resume on another page
    assert!(q.boundary(3, tomorrow()).show.is_none());
    assert!(q.select(1, stats_want(0)).show.is_none());
    let opened = q.select(4, tomorrow()); // new visible source, same retained owner
    assert!(opened.show.is_some(), "visible takeover must publish Loading");
    let loading = opened.show.unwrap();
    assert!(matches!(q.view(loading), Some((Status::Loading, None))));
    assert!(q.view(painted).is_none());
    let next = if let Some(call) = old {
        assert!(opened.prepare.is_none());
        let retired = q.driver_done(stopped(call), None, 10);
        assert!(retired.show.is_none() && retired.prepare.is_none());
        let drained = q.transport_ended(call, None, 20);
        assert!(drained.show.is_none());
        assert!(q.driver_done(stopped(call), None, 21).prepare.is_none());
        assert!(q.transport_ended(call, None, 22).prepare.is_none());
        prepared(drained)
    } else {
        prepared(opened)
    };
    assert_eq!(next.generation, 4);
    assert_eq!(next.post().unwrap().0, events::STATS_PATH);
    assert!(q.view(loading).is_some());
    assert_eq!(q.selected(), tomorrow());
}

#[test]
fn visible_takeover_of_hidden_draining_owner() {
    visible_takeover(true);
}

#[test]
fn visible_takeover_of_hidden_idle_owner() {
    visible_takeover(false);
}
