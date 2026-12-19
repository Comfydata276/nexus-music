//! The real session, Pending, grant_then, ask_ended and AppTaken. We stand in
//! for the bounded transport and the worker handing on the machine's results.
use super::*;
use crate::listening::queue_probe::Probe;
use nexus_core::nexus::events::{self, lookback::{self, CountRule::*}, stats};

fn open(page: &mut Probe, period: usize) {
    let who = app_nexus_calls::Context::from(machine().client.app_session().unwrap());
    page.open(who, period, |who, path, body| app_calls::post(who, path, body, None).map(|r| r.reply));
}

fn grant(ask: &Ask) -> Option<Box<dyn FnOnce()>> {
    let mut wrote = false;
    let allowed = grant_then(ask.id, ask.app_request, &ask.url, &mut || wrote = true);
    assert_eq!(wrote, allowed);
    allowed.then(|| Box::new(|| {}) as Box<dyn FnOnce()>)
}

fn summary(rig: &CallsRig, who: core::AppScope) {
    let ask = next(rig, events::STATS_PATH);
    let wire = grant(&ask).expect("summary granted");
    let data = events::StatsPage { starts: 1, recent: vec![], next: None, account_revision: None };
    let body = account::encode(&account::Reply::Done { result: data, receipt: receipt(who) }).unwrap();
    wire();
    respond(ask, 200, body.bytes());
}

fn next(rig: &CallsRig, path: &str) -> Ask {
    loop {
        let (asks, results) = rig.take_next();
        CallsRig::deliver(&results);
        let mut app = asks.into_iter().filter(|a| a.app_request.is_some());
        if let Some(ask) = app.next() {
            assert!(app.next().is_none(), "overlapping reads");
            assert_eq!(ask.url, format!("{ORIGIN}{path}"), "unexpected extra step or fallback");
            assert!(call::allowed(false, &ask.url, ask.authorization.as_ref().map(|a| a.expose())));
            return ask;
        }
        assert!(!results.is_empty(), "no {path} after the previous step");
    }
}

fn receipt(who: core::AppScope) -> account::Receipt {
    account::Receipt {
        stamp: account::Stamp {
            backend: who.backend, account: who.account, restore: who.restore,
            life: who.life, change: 5, tag: account::StampTag::from_bytes([1; 32]),
        },
        music_login_count: 1,
    }
}

fn respond(ask: Ask, status: u16, bytes: &[u8]) {
    let now = crate::nexus::clock::Point::now();
    let answer = call::Reply { status, body: Zeroizing::new(bytes.to_vec()), server_ms: None, backend: None };
    ask_ended(ask.id, ask.app_request, ask.url.clone(), Ok(answer), now, now);
}

fn query(ask: &Ask) -> lookback::Query {
    account::read::<lookback::Request>(ask.body.as_ref().unwrap().expose().as_bytes()).unwrap().query
}

fn success(ask: Ask, who: core::AppScope) {
    let q = query(&ask);
    let mut data = lookback::tally(&[], q, None, 0, None);
    let date = q.through_date.unwrap_or_else(|| lookback::LocalDate::from_ymd(2026, 12, 9).unwrap());
    data.starts = 1;
    data.plays = 1;
    data.heard_ms = 30_000;
    data.first_play = Some(lookback::FirstPlay {
        song_id: "s".into(), title: "Lantern".into(), artist: "Pine".into(), album: "Coast".into(),
        started_at_ms: 1_796_770_800_000, local_date: date, local_hour: 9, local_minute: 0, local_estimated: false,
    });
    data.days.push(lookback::DayTotal { date, plays: 1, heard_ms: 30_000 });
    data.by_hour_plays[9] = 1;
    data.by_hour_heard_ms[9] = 30_000;
    data.by_weekday_plays[2] = 1;
    data.by_weekday_heard_ms[2] = 30_000;
    let body = account::encode(&account::Reply::Done { result: data, receipt: receipt(who) }).unwrap();
    respond(ask, 200, body.bytes());
}

fn deliver(rig: &CallsRig) {
    let (asks, results) = rig.take_next();
    assert!(asks.iter().all(|ask| ask.app_request.is_none()), "a second request before settlement");
    assert_eq!(results.len(), 1);
    CallsRig::deliver(&results);
}

fn complete(rig: &CallsRig, page: &mut Probe, who: core::AppScope, period: usize, busy: bool) {
    summary(rig, who);
    for rule in [AllStarts, Heard30s] {
        let mut ask = next(rig, lookback::PATH);
        let q = query(&ask);
        assert_eq!(q.rule, rule);
        assert_eq!(q.from_date, lookback::LocalDate::from_ymd(2026, 12, if period == 0 { page.day } else { 1 }));
        if busy {
            grant(&ask).expect("first try")();
            let refusal = account::Reply::<lookback::Lookback>::Refused(account::Refusal::Busy { retry_after_seconds: None });
            respond(ask, refusal.status(), account::encode(&refusal).unwrap().bytes());
            ask = next(rig, lookback::PATH);
            assert_eq!(query(&ask), q, "retry the same rule and range once");
        }
        grant(&ask).expect("current chip")();
        success(ask, who);
        deliver(rig);
        assert_eq!(page.paints.recv_timeout(Duration::from_secs(5)).unwrap(), (period, 6, rule == Heard30s));
    }
    page.displayed = true;
    assert!(page.paints.try_recv().is_err());
    assert!(rig.take().0.iter().all(|a| a.app_request.is_none()));
}

fn run(name: &str, legacy: bool, test: impl FnOnce(&CallsRig, &mut Probe, core::AppScope)) {
    let (_one, dir, _) = profile(name);
    let mut features = vec![proto::HAS_ACCOUNTS, stats::CAPABILITY];
    if !legacy { features.push(lookback::CAPABILITY); }
    let rig = CallsRig::offering(&features);
    let who = machine().client.app_session().unwrap().scope;
    let mut page = Probe::new();
    test(&rig, &mut page, who);
    page.leave();
    *WORKER.lock().unwrap() = None;
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn chip_a_waiting_at_the_real_grant_only_c_writes() {
    run("stats-queued", false, |rig, page, who| {
        open(page, stats::ALL);
        summary(rig, who);
        let a = next(rig, lookback::PATH);
        assert_eq!(query(&a).from_date, None);
        open(page, 1);
        open(page, 2);
        assert!(grant(&a).is_none(), "abandoned A must not write");
        let now = crate::nexus::clock::Point::now();
        ask_ended(a.id, a.app_request, a.url.clone(), Err(call::Unsent::Refused), now, now);
        complete(rig, page, who, 2, false);
    });
}

#[test]
fn chip_a_on_wire_drains_before_c_without_overview_or_stale_paint() {
    run("stats-drain", false, |rig, page, who| {
        open(page, stats::ALL);
        summary(rig, who);
        let a = next(rig, lookback::PATH);
        let wire = grant(&a).expect("A already on the wire");
        open(page, 1);
        open(page, 2);
        std::thread::sleep(Duration::from_millis(1_200));
        assert!(rig.take().0.iter().all(|a| a.app_request.is_none()), "nothing competes with A");
        wire();
        success(a, who);
        complete(rig, page, who, 2, false);
    });
}

#[test]
fn hidden_today_rekeys_before_restore_without_a_tick() {
    run("stats-hidden", false, |rig, page, who| {
        open(page, 0);
        complete(rig, page, who, 0, false);
        page.hide();
        page.day += 1;
        page.restore();
        assert!(!page.displayed, "restore must clear yesterday before exposure");
        complete(rig, page, who, 0, false);
    });
}

#[test]
fn busy_on_each_rule_retries_each_once_through_the_grant() {
    run("stats-busy", false, |rig, page, who| {
        open(page, 2);
        complete(rig, page, who, 2, true);
    });
}

#[test]
fn sign_out_while_granted_never_paints_or_restarts() {
    run("stats-signout", false, |rig, page, who| {
        open(page, 2);
        summary(rig, who);
        let a = next(rig, lookback::PATH);
        let request = a.app_request.unwrap();
        let wire = grant(&a).unwrap();
        tell(Happened::Pressed(Press::SignOut));
        deliver(rig);
        page.leave();
        wire();
        success(a, who);
        let (asks, results) = rig.take();
        assert!(asks.iter().all(|a| a.app_request.is_none()) && results.is_empty());
        assert!(page.paints.try_recv().is_err());
        assert_eq!(machine().client.app_call_result(request), None, "AppTaken survives sign-out");
    });
}

#[test]
fn overview_only_server_never_receives_lookback() {
    run("stats-legacy", true, |rig, page, who| {
        open(page, 0);
        summary(rig, who);
        let ask = next(rig, stats::PATH);
        grant(&ask).unwrap()();
        let data = stats::Overview { starts: 1, ..Default::default() };
        let body = account::encode(&account::Reply::Done { result: data, receipt: receipt(who) }).unwrap();
        respond(ask, 200, body.bytes());
        deliver(rig);
        assert_eq!(page.paints.recv_timeout(Duration::from_secs(5)).unwrap(), (0, 4, false));
        assert!(rig.take().0.iter().all(|a| a.app_request.is_none()));
    });
}
