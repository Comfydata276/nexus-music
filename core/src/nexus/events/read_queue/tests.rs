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

fn stats_want(period: usize) -> Option<Want> {
    let now = DateTime::parse_from_rfc3339("2026-12-09T09:00:00+10:00").unwrap();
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

fn summary(q: &mut ReadQueue, call: Call) -> Effects {
    let (path, body, limit) = call.post().unwrap();
    assert_eq!((path, limit), (events::STATS_PATH, events::STATS_REPLY_BYTES));
    let ask: events::StatsRequest = account::read(body.bytes()).unwrap();
    assert!(ask.after.is_some());
    assert!(q.grant(call));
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
    assert!(q.grant(call));
    let body = account::encode(&Reply::Done { result, receipt: receipt(call.scope) }).unwrap();
    q.finish(call.decode(Ok((200, body.bytes()))), 0)
}

fn busy(q: &mut ReadQueue, call: Call, now: u64) -> Effects {
    assert!(q.grant(call));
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
    assert!(q.may_send(a));
    let b = q.select(2, stats_want(1));
    assert_eq!(b.revoke, Some(a.id));
    assert!(b.prepare.is_none());
    assert!(q.select(3, stats_want(2)).prepare.is_none());
    assert!(!q.may_send(a));
    assert!(!q.grant(a));
    let c = prepared(q.unsent(a));
    assert!(q.unsent(a).prepare.is_none());
    only_c(&mut q, c);
}

#[test]
fn sent_a_drains_before_c_no_fallback() {
    let mut q = ReadQueue::default();
    let start = prepared(q.select(1, stats_want(stats::ALL)));
    let a = prepared(summary(&mut q, start));
    assert_eq!(query(a).rule, CountRule::AllStarts);
    assert!(q.grant(a));
    assert!(!q.grant(a));
    for generation in [2, 3] {
        let next = q.select(generation, stats_want(generation as usize - 1));
        assert!(next.revoke.is_none() && next.prepare.is_none());
    }
    assert!(q.unsent(a).prepare.is_none());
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
    assert!(q.grant(heard));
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
    assert!(q.wake(wait.token, 509).prepare.is_none());
    let retry = prepared(q.wake(wait.token, 510));
    assert_eq!(query(retry), query(all));
    assert_ne!(retry.id, all.id);
    let heard = prepared(answer(&mut q, retry, one(CountRule::AllStarts)));
    let second = busy(&mut q, heard, 600).wait.unwrap();
    assert!(q.wake(wait.token, 1_200).prepare.is_none());
    let retry = prepared(q.wake(second.token, 1_200));
    let done = busy(&mut q, retry, 1_300);
    assert!(done.wait.is_none() && done.prepare.is_none());
    assert_eq!(first(&q, done.show.unwrap(), Status::RetryNextTick), None);

    let start = prepared(q.select(2, access().december(december())));
    let dec = prepared(summary(&mut q, start));
    let old = busy(&mut q, dec, 2_000).wait.unwrap();
    let next = prepared(q.select(3, stats_want(1)));
    assert!(q.wake(old.token, 2_600).prepare.is_none());
    assert!(q.may_send(next));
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
    assert!(q.grant(heard));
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
    let retry = prepared(q.wake(wait.token, wait.due_ms));
    let overview = prepared(busy(&mut q, retry, 600));
    assert_eq!(overview.post().unwrap().0, stats::PATH);
    assert!(q.grant(overview));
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
    assert!(legacy.december(december()).is_none());
}

#[test]
fn december_shares_slot_rejects_wrong_answer() {
    let mut q = ReadQueue::default();
    let a = prepared(q.select(1, stats_want(0)));
    assert!(q.grant(a));
    assert!(q.select(2, access().december(december())).prepare.is_none());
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
    let retry = prepared(q.wake(wait.token, 510));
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
    assert!(q.grant(heard));
    let clear = q.select(2, None);
    assert!(matches!(q.view(clear.show.unwrap()), Some((Status::Cleared, None))));
    assert!(q.view(partial.show.unwrap()).is_none());
    let mut next = access();
    next.session.scope.life += 1;
    assert!(q.select(3, next.december(december())).prepare.is_none());
    let drained = q.finish(heard.decode(Err(TransportError::Stopped)), 0);
    assert!(drained.show.is_none());
    assert_eq!(prepared(drained).scope, next.session.scope);
    assert!(q.refresh(1, true).prepare.is_none());
    next.held = true;
    assert!(next.december(december()).is_none());
    next.held = false;
    next.session.offline = true;
    assert!(next.december(december()).is_none());
    next.session.offline = false;
    next.session.verified = false;
    assert!(next.december(december()).is_none());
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
    assert!(q.grant(start));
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
    assert!(q.grant(start));
    let failed = q.finish(start.decode(Ok((200, body.bytes()))), 0);
    assert!(failed.prepare.is_none());
    assert!(matches!(q.view(failed.show.unwrap()), Some((Status::Error(_), None))));
}
