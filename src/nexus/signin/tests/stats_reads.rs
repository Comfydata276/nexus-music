//! The real session, Pending, grant_then, ask_ended and AppTaken. We stand in
//! for the bounded transport and the worker handing on the machine's results.
use super::*;
use crate::listening::queue_probe::Probe;
use nexus_core::nexus::events::{self, lookback::{self, CountRule::*}, stats};

fn open(page: &mut Probe, period: usize) {
    page.open(period);
}

fn grant(ask: &Ask) -> Option<Box<dyn FnOnce()>> {
    let stats = ask.app_request.and_then(app_calls::stats_attempt);
    let id = ask.id;
    let mut wrote = false;
    let allowed = grant_then(ask.id, ask.app_request, &ask.url, &mut || wrote = true);
    assert_eq!(wrote, allowed);
    allowed.then(|| {
        let attempt = stats.expect("Pending retained the stats attempt");
        Box::new(move || attempt.ended(id)) as Box<dyn FnOnce()>
    })
}

fn summary(rig: &CallsRig, who: core::AppScope) {
    let ask = next(rig, events::STATS_PATH);
    grant(&ask).expect("summary granted")();
    answer_summary(ask, who);
}

fn answer_summary(ask: Ask, who: core::AppScope) {
    let data = events::StatsPage { starts: 1, recent: vec![], next: None, account_revision: None };
    let body = account::encode(&account::Reply::Done { result: data, receipt: receipt(who) }).unwrap();
    respond(ask, 200, body.bytes());
}

// Stop at a machine batch. No quiet interval stands in for the next
// caller, the end of a transport or completion of the ordered worker.
fn batch(rig: &CallsRig) -> (Vec<Ask>, Vec<(u64, core::AppResult)>) {
    loop {
        let job = rig.jobs.recv_timeout(Duration::from_secs(10)).expect("session effect");
        let Job::Batch(batch) = job else { continue };
        let (mut asks, mut results) = (Vec::new(), Vec::new());
        for thing in batch.dos {
            match thing {
                Do::Ask(ask) if ask.app_request.is_some() => asks.push(ask),
                Do::AppResult { request, result } => results.push((request, result)),
                _ => {}
            }
        }
        if !asks.is_empty() || !results.is_empty() { return (asks, results); }
    }
}

fn next(rig: &CallsRig, path: &str) -> Ask {
    loop {
        let (asks, results) = batch(rig);
        CallsRig::deliver(&results);
        let mut app = asks.into_iter().filter(|a| a.app_request.is_some());
        if let Some(ask) = app.next() {
            assert!(app.next().is_none(), "overlapping reads");
            assert_eq!(ask.url, format!("{ORIGIN}{path}"), "unexpected extra step or fallback");
            assert!(registered(ask.id, ask.app_request), "driver registration before permission");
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
    let data = listening_answer(&ask);
    let body = account::encode(&account::Reply::Done { result: data, receipt: receipt(who) }).unwrap();
    respond(ask, 200, body.bytes());
}

fn listening_answer(ask: &Ask) -> lookback::Lookback {
    let q = query(ask);
    let mut data = lookback::tally(&[], q, None, 0, None);
    let date = q.through_date.unwrap_or_else(|| lookback::LocalDate::from_ymd(2026, 12, 9).unwrap());
    data.first_ms = Some(1_593_561_600_000); // July 2020 in every local zone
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
    data
}

fn deliver(rig: &CallsRig) {
    let (asks, results) = batch(rig);
    assert!(asks.iter().all(|ask| ask.app_request.is_none()), "a second request before settlement");
    assert_eq!(results.len(), 1);
    let done = app_calls::stats_attempt(results[0].0).map(|attempt| attempt.watch_retirement());
    CallsRig::deliver(&results);
    if let Some(done) = done {
        done.recv_timeout(Duration::from_secs(10)).expect("driver retired in the queue");
    }
}

fn complete(rig: &CallsRig, page: &mut Probe, who: core::AppScope, period: usize, busy: bool) {
    summary(rig, who);
    for rule in [AllStarts, Heard30s] {
        let mut ask = next(rig, lookback::PATH);
        let q = query(&ask);
        assert_eq!(q.rule, rule);
        let from = if period == stats::ALL { None } else {
            lookback::LocalDate::from_ymd(2026, 12, if period == 0 { page.day } else { 1 })
        };
        assert_eq!(q.from_date, from);
        if busy {
            grant(&ask).expect("first try")();
            let refusal = account::Reply::<lookback::Lookback>::Refused(account::Refusal::Busy { retry_after_seconds: None });
            respond(ask, refusal.status(), account::encode(&refusal).unwrap().bytes());
            ask = next(rig, lookback::PATH);
            assert_eq!(query(&ask), q, "retry the same rule and range once");
        }
        grant(&ask).expect("current chip")();
        success(ask, who);
        let before = page.counts().0;
        deliver(rig);
        assert_eq!(page.paints.recv_timeout(Duration::from_secs(5)).unwrap(), (period, 6, rule == Heard30s));
        assert_eq!(page.counts().0, before + usize::from(rule == AllStarts), "only the first-song read follows");
    }
    page.displayed = true;
    assert!(page.paints.try_recv().is_err());
}

fn run(name: &str, legacy: bool, test: impl FnOnce(&CallsRig, &mut Probe, core::AppScope)) {
    let (_one, dir, _) = profile(name);
    let mut features = vec![proto::HAS_ACCOUNTS, stats::CAPABILITY];
    if !legacy { features.push(lookback::CAPABILITY); }
    let rig = CallsRig::offering(&features);
    let session = machine().client.app_session().unwrap();
    app_calls::publish_for_stats_test(Some(session));
    let who = session.scope;
    let mut page = Probe::new();
    test(&rig, &mut page, who);
    page.leave();
    app_calls::publish_for_stats_test(None);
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
        // Hold A until the worker has actually selected C. Even a prepared
        // but unscheduled competing caller would increment this count.
        assert_eq!(page.counts().0, 2, "only A's summary and first request before release");
        wire();
        success(a, who);
        complete(rig, page, who, 2, false);
    });
}

#[test]
fn hidden_today_rekeys_before_restore_without_a_tick() {
    run("stats-hidden", false, |rig, page, who| {
        open(page, 2);
        complete(rig, page, who, 2, false);
        open(page, 0);
        assert_eq!(page.initial_first, Some(1_593_561_600_000), "year hint seeded before hide");
        complete(rig, page, who, 0, false);
        page.hide();
        page.day += 1;
        page.restore();
        assert_eq!(page.initial_first, None, "hide dropped the year hint");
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
        assert_eq!(page.counts().0, 2);
        page.leave();
        wire();
        success(a, who);
        // Both terminals have run. The late answer must not give the
        // machine any new app work, even if it also produced unrelated jobs.
        for job in rig.jobs.try_iter() {
            if let Job::Batch(batch) = job {
                for thing in batch.dos {
                    assert!(!matches!(thing, Do::AppResult { .. }));
                    if let Do::Ask(ask) = thing { assert!(ask.app_request.is_none()); }
                }
            }
        }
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
        assert_eq!(page.counts().0, 2, "no look-back or extra read");
    });
}

#[test]
fn local_no_room_after_summary_retries_lookback_instead_of_overview() {
    run("stats-room", false, |rig, page, who| {
        open(page, 2);
        summary(rig, who);
        let (asks, summary_result) = batch(rig);
        assert!(asks.iter().all(|a| a.app_request.is_none()));
        // Fill every place before handing on the checked summary.
        let mut others: Vec<_> = (0..4).map(|_| {
            let caller = CallsRig::caller();
            (caller, next(rig, events::STATS_PATH))
        }).collect();
        CallsRig::deliver(&summary_result);
        let (asks, full) = batch(rig);
        assert!(asks.iter().all(|a| a.app_request.is_none()));
        assert!(matches!(full[..], [(_, core::AppResult::NoRoom)]));
        let (result, occupied) = others.pop().unwrap();
        tell(Happened::AppCancelled { request: occupied.app_request.unwrap() });
        deliver(rig);
        assert!(result.recv_timeout(Duration::from_secs(5)).unwrap().is_err());
        CallsRig::deliver(&full);
        for rule in [AllStarts, Heard30s] {
            let ask = next(rig, lookback::PATH);
            assert_ne!(ask.app_request, Some(full[0].0), "new driver request on readmission");
            assert_eq!(query(&ask).rule, rule);
            grant(&ask).unwrap()();
            success(ask, who);
            deliver(rig);
            assert_eq!(page.paints.recv_timeout(Duration::from_secs(5)).unwrap(), (2, 6, rule == Heard30s));
        }
        CallsRig::end(others);
    });
}

#[test]
fn only_the_granted_asks_cleanup_releases_the_slot() {
    run("stats-wire", false, |rig, page, who| {
        open(page, stats::ALL);
        summary(rig, who);
        let ask = next(rig, lookback::PATH);
        let attempt = app_calls::stats_attempt(ask.app_request.unwrap()).unwrap();
        let wire = grant(&ask).unwrap();
        open(page, 2);
        // Model late cleanup from a denied ask of this same driver request.
        // Even the actual driver's result cannot free the slot until its own
        // granted transport ends.
        attempt.ended(ask.id.wrapping_sub(1));
        success(ask, who);
        deliver(rig);
        assert_eq!(page.counts().0, 2, "the real driver end still waits for A's wire");
        assert!(page.paints.try_recv().is_err());
        wire();
        complete(rig, page, who, 2, false);
    });
}

#[test]
fn all_time_keeps_the_years_while_the_next_summary_is_held() {
    run("stats-years", false, |rig, page, who| {
        open(page, 0);
        complete(rig, page, who, 0, false);
        assert_eq!(page.blanks.recv_timeout(Duration::from_secs(5)).unwrap().0, 0);
        open(page, stats::ALL);
        assert_eq!(page.initial_first, Some(1_593_561_600_000), "synchronous loading page");
        let (period, filters) = page.blanks.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(period, stats::ALL);
        assert!(filters.iter().any(|(_, code)| *code == 2020), "first year missing from {filters:?}");
        assert!(filters.iter().any(|(_, code)| *code == 2021));
        complete(rig, page, who, stats::ALL, false);
    });
}

#[test]
fn three_unchanged_ticks_skip_projection_but_candidates_and_recovery_paint() {
    run("stats-ticks", false, |rig, page, who| {
        open(page, 0);
        complete(rig, page, who, 0, false);
        let baseline = page.counts().1;
        for tick in 1..=3 {
            page.tick();
            if tick == 2 {
                // The driver's result may beat the transport's cleanup.
                let ask = next(rig, events::STATS_PATH);
                let wire = grant(&ask).unwrap();
                answer_summary(ask, who);
                deliver(rig);
                wire();
            } else {
                summary(rig, who);
                deliver(rig);
            }
            assert_eq!(page.counts().1, baseline, "unchanged healthy mark on tick {tick}");
        }
        assert!(page.paints.try_recv().is_err());
        page.candidates_changed();
        let painted = || {
            assert_eq!(page.paints.recv_timeout(Duration::from_secs(5)).unwrap(), (0, 6, true));
            page.counts().1
        };
        assert_eq!(painted(), baseline + 1);

        page.tick();
        let ask = next(rig, events::STATS_PATH);
        grant(&ask).unwrap()();
        let refusal = account::Reply::<events::StatsPage>::Refused(account::Refusal::Busy { retry_after_seconds: None });
        respond(ask, refusal.status(), account::encode(&refusal).unwrap().bytes());
        deliver(rig);
        assert_eq!(painted(), baseline + 2, "error on retained data");
        assert!(!page.notice().is_empty());
        page.tick();
        summary(rig, who);
        deliver(rig);
        assert_eq!(painted(), baseline + 3, "same mark clears the error");
        assert!(page.notice().is_empty());
    });
}

#[test]
fn unchanged_today_returns_after_a_window_only_offset_change() {
    run("stats-clock", false, |rig, page, who| {
        open(page, 0);
        complete(rig, page, who, 0, false);
        page.temporary_offset();
        page.tick();
        summary(rig, who);
        deliver(rig);
        let (prepared, projected) = page.counts();
        assert_eq!(prepared, 4, "only an unchanged summary after the clock correction");
        assert_eq!(page.paints.try_recv(), Ok((0, 6, true)), "Today is back");
        for _ in 0..3 {
            page.tick();
            summary(rig, who);
            deliver(rig);
            assert_eq!(page.counts().1, projected, "steady Today stays on screen");
        }
    });
}

#[test]
fn unchanged_tick_replaces_a_final_paint_rejected_by_the_window() {
    run("stats-rejected", false, |rig, page, who| {
        open(page, 0);
        summary(rig, who);
        for rule in [AllStarts, Heard30s] {
            let ask = next(rig, lookback::PATH);
            assert_eq!(query(&ask).rule, rule);
            grant(&ask).unwrap()();
            if rule == Heard30s { page.reject_next(); }
            success(ask, who);
            deliver(rig);
            if rule == AllStarts {
                assert_eq!(page.paints.recv_timeout(Duration::from_secs(5)).unwrap(), (0, 6, false));
            }
        }
        assert_eq!(page.counts().1, 3, "loading, partial and final projected");
        assert!(page.paints.try_recv().is_err(), "the final paint failed its window check");
        page.tick();
        summary(rig, who);
        deliver(rig);
        assert_eq!(page.counts().0, 4, "no extra fetch");
        assert_eq!(page.paints.try_recv(), Ok((0, 6, true)), "final figures and first song");
    });
}

#[test]
fn disk_library_matches_the_visible_stats_artist_before_renewal() {
    match_published_artist(true);
}

#[test]
fn renewed_library_matches_the_visible_stats_artist_before_starred() {
    match_published_artist(false);
}

fn match_published_artist(disk: bool) {
    use crate::controller::{Controller, test_loop};
    use crate::pages::{CardData, Kind};
    use crate::subsonic::{self, fake};

    crate::nexus::vault::take_turn();
    let events = test_loop::take();
    let (dir, paths) = reset_profile(if disk { "stats-disk" } else { "stats-online" });
    let rig = CallsRig::offering(&[proto::HAS_ACCOUNTS, stats::CAPABILITY, lookback::CAPABILITY]);
    let session = machine().client.app_session().unwrap();
    app_calls::publish_for_stats_test(Some(session));
    crate::search::set_current(None);

    // Hold the first call after publication. Neither completion of the load
    // nor another publication can be responsible for the new row target.
    let (reached, blocked) = mpsc::channel();
    let (resume, wait) = mpsc::channel();
    let wait = Mutex::new(wait);
    let server = fake::server(move |target, _, stream| {
        let scan = target.starts_with("/rest/getScanStatus");
        if (disk && scan) || (!disk && target.starts_with("/rest/getStarred2")) {
            reached.send(()).unwrap();
            wait.lock().unwrap().recv_timeout(Duration::from_secs(20)).unwrap();
        }
        let fields = if disk && scan {
            r#""scanStatus":{"scanning":true,"count":0}"#
        } else if scan {
            r#""scanStatus":{"scanning":false,"count":1}"#
        } else if target.starts_with("/rest/search3") && target.contains("artistOffset=0&") {
            r#""searchResult3":{"artist":[{"id":"pine","name":"Pine"}]}"#
        } else {
            r#""starred2":{}"#
        };
        fake::ok(stream, fields);
    });
    let ctl = Controller::test_window(paths);
    ctl.set_test_client(subsonic::Client::new(&server, "fixture", "fixture"));
    ctl.ui.show().unwrap();
    ctl.open_stats_fixture(stats::ALL);
    crate::listening::show(&ctl, stats::ALL, 0., false);
    summary(&rig, session.scope);
    for rule in [AllStarts, Heard30s] {
        let ask = next(&rig, lookback::PATH);
        assert_eq!(query(&ask).rule, rule);
        grant(&ask).unwrap()();
        let mut data = listening_answer(&ask);
        data.unique_artists = 1;
        data.artists.push(lookback::Rank {
            key: "pine".into(), name: "Pine".into(), detail: String::new(), album: String::new(), plays: 1, heard_ms: 30_000,
        });
        let body = account::encode(&account::Reply::Done { result: data, receipt: receipt(session.scope) }).unwrap();
        respond(ask, 200, body.bytes());
        deliver(&rig);
    }
    let pump = |until: &dyn Fn() -> bool| {
        let end = Instant::now() + Duration::from_secs(10);
        while !until() {
            events.jobs.recv_timeout(end.saturating_duration_since(Instant::now())).expect("window update")();
        }
    };
    pump(&|| !ctl.page.borrow().stats_note.is_empty());
    let artist = || ctl.page.borrow().lead[0].cards[0].clone();
    assert_eq!(artist().title, "Pine");
    assert!(artist().id.is_empty());

    let busy = ctl.load_stats_library_fixture(disk.then(|| crate::search::Library {
        artists: vec![CardData { kind: Kind::Artist, id: "pine".into(), title: "Pine".into(), ..Default::default() }],
        ..Default::default()
    }));
    blocked.recv_timeout(Duration::from_secs(10)).expect("library published");
    pump(&|| artist().id == "pine");
    assert!(busy());
    resume.send(()).unwrap();
    pump(&|| !busy());
    crate::listening::leave();
    ctl.ui.hide().unwrap();
    ctl.release_test_window();
    crate::search::set_current(None);
    app_calls::publish_for_stats_test(None);
    *WORKER.lock().unwrap() = None;
    let _ = std::fs::remove_dir_all(dir);
}

mod december {
    use super::*;
    use crate::listening::queue_probe::Delivery;
    use events::{december::{self, PageStatus, RecordingState}, recap};

    const OPEN: &str = "2027-01-02T12:00:00+10:00";
    const FEATURES: &[&str] = &[proto::HAS_ACCOUNTS, stats::CAPABILITY, lookback::CAPABILITY,
        recap::CAPABILITY, recap::NOTICE_CAPABILITY, recap::CHOICE_CAPABILITY];

    // An unstamped 503 clears confirmation. Drive the session's wake and
    // answer its check before taking the read held for that same server.
    fn reconfirm(rig: &CallsRig) {
        let started = Instant::now();
        loop {
            let (asks, results) = rig.take();
            assert!(results.is_empty() && asks.iter().all(|a| a.app_request.is_none()),
                "the read must wait for confirmation");
            if let Some(hello) = asks.iter().find(|a| a.url.ends_with(proto::HELLO)) {
                rig.hello_with(hello.id, FEATURES);
                return;
            }
            assert!(started.elapsed() < Duration::from_secs(10), "expected a server check");
            tell(Happened::Wake);
        }
    }

    fn choice(rig: &CallsRig, who: core::AppScope, recording: recap::Recording) {
        let ask = rig.take().0.into_iter().find(|a| a.url.ends_with(recap::CHOICE_PATH)).expect("choice");
        let result = recap::RecapState { version: 0, account_full: false, recording, in_comparisons: true };
        let body = account::encode(&account::Reply::Done { result, receipt: receipt(who) }).unwrap();
        respond(ask, 200, body.bytes());
    }

    fn exercise(test: impl FnOnce(&CallsRig, &mut Probe, core::AppScope)) {
        let (_one, dir, _) = profile("december");
        let rig = CallsRig::offering(FEATURES);
        let session = machine().client.app_session().unwrap();
        app_calls::publish_for_stats_test(Some(session));
        tell(Happened::Recap(RecapInput::Enable));
        choice(&rig, session.scope, recap::Recording::On);
        assert_eq!(machine().client.december_recording(), RecordingState::On);
        let mut page = Probe::new();
        test(&rig, &mut page, session.scope);
        page.leave();
        app_calls::publish_for_stats_test(None);
        *WORKER.lock().unwrap() = None;
        machine().client = Client::default();
        let _ = std::fs::remove_dir_all(dir);
    }

    fn receive(inbox: &Receiver<Delivery>) -> Delivery {
        inbox.recv_timeout(Duration::from_secs(5)).expect("page delivered")
    }

    fn shown(inbox: &Receiver<Delivery>, status: PageStatus) -> december::DecemberView {
        let paint = receive(inbox);
        assert!(paint.accept());
        let view = paint.view().expect("December projection");
        assert_eq!(view.status, status);
        if status == PageStatus::Ready { assert!(view.accessible_summary.contains("Lantern")); }
        if status == PageStatus::Error {
            assert!(view.blocks.is_empty());
            assert_eq!(view.status_message.as_deref(), Some(december::ERROR_MESSAGE));
            assert_eq!(view.refresh_label, december::REFRESH_LABEL);
            assert!(view.notices.is_empty());
        }
        view.clone()
    }

    #[test]
    fn december_posts_only_heard_query() {
        exercise(|rig, page, who| {
            let inbox = page.december(OPEN);
            summary(rig, who);
            let ask = next(rig, lookback::PATH);
            assert_eq!(query(&ask), december::query(600), "fixed month and viewer offset");
            assert_eq!(ask.body.as_ref().unwrap().expose().as_bytes(),
                lookback::write_request(who.head(), december::query(600)).unwrap().bytes());
            shown(&inbox, PageStatus::Loading);
            tell(Happened::Recap(RecapInput::Choose(RecapPress::LeaveComparisons)));
            assert!(machine().client.recap_choice().unwrap().working);
            grant(&ask).expect("comparison keeps the write")();
            success(ask, who);
            deliver(rig);
            shown(&inbox, PageStatus::Ready);
            assert_eq!(page.counts().0, 2, "no separate first song");
            page.tick();
            summary(rig, who);
            deliver(rig);
            assert_eq!(page.counts(), (3, 2), "unchanged mark needs no projection");
            page.candidates_changed();
            shown(&inbox, PageStatus::Ready);
            assert_eq!(page.counts().0, 3, "local projection");
        });
    }

    #[test]
    fn december_switch_off_blocks_grant() {
        exercise(|rig, page, who| {
            let _inbox = page.december(OPEN);
            summary(rig, who);
            let ask = next(rig, lookback::PATH);
            tell(Happened::Recap(RecapInput::Choose(RecapPress::SwitchOff)));
            assert_eq!(machine().client.december_recording(), RecordingState::SwitchingOff);
            assert!(grant(&ask).is_none(), "off before first byte");
            cancel_ask(ask.id, ask.app_request);
            deliver(rig);
            page.tick();
            assert_eq!(page.counts().0, 2, "no restart while confirming");
        });
    }

    #[test]
    fn december_switch_off_discards_the_wire_and_waiting_paint() {
        exercise(|rig, page, who| {
            let inbox = page.december(OPEN);
            summary(rig, who);
            let ask = next(rig, lookback::PATH);
            let wire = grant(&ask).unwrap();
            let queued = receive(&inbox);
            tell(Happened::Recap(RecapInput::Choose(RecapPress::SwitchOff)));
            assert!(!queued.accept(), "queued paint must sample live consent");
            success(ask, who);
            deliver(rig);
            wire();
            page.counts();
            assert!(inbox.try_iter().all(|p| p.view().is_none()), "no December reply after off");
            assert_eq!(page.counts().0, 2);
        });
    }

    #[test]
    fn december_off_then_on_does_not_revive_the_old_grant() {
        exercise(|rig, page, who| {
            let _inbox = page.december(OPEN);
            summary(rig, who);
            let ask = next(rig, lookback::PATH);
            tell(Happened::Recap(RecapInput::Choose(RecapPress::SwitchOff)));
            choice(rig, who, recap::Recording::Off);
            tell(Happened::Recap(RecapInput::Choose(RecapPress::SwitchOn)));
            choice(rig, who, recap::Recording::On);
            assert_eq!(machine().client.december_recording(), RecordingState::On);
            assert!(grant(&ask).is_none(), "the old visit ended at Off");
            cancel_ask(ask.id, ask.app_request);
            deliver(rig);
            page.tick();
            assert_eq!(page.counts().0, 2, "must enter again");
        });
    }

    #[test]
    fn december_and_parent_share_one_slot_across_back_and_reopen() {
        exercise(|rig, page, who| {
            open(page, 0);
            let parent = next(rig, events::STATS_PATH);
            let wire = grant(&parent).unwrap();
            let first = page.december(OPEN);
            answer_summary(parent, who);
            deliver(rig);
            assert_eq!(page.counts().0, 1, "parent transport still owns the slot");
            wire();
            summary(rig, who);
            let ask = next(rig, lookback::PATH);
            let end = grant(&ask).unwrap();
            let stale = receive(&first);
            open(page, 0);
            let reopened = page.december(OPEN);
            assert!(!stale.accept());
            end();
            assert_eq!(page.counts().0, 3, "December driver still owns the slot");
            success(ask, who);
            deliver(rig);
            shown(&reopened, PageStatus::Loading);
            assert!(first.try_recv().is_err(), "old December did not paint");
            summary(rig, who);
            let ask = next(rig, lookback::PATH);
            grant(&ask).unwrap()();
            success(ask, who);
            deliver(rig);
            shown(&reopened, PageStatus::Ready);
            assert_eq!(page.counts().0, 5);
        });
    }

    #[test]
    fn december_hidden_before_local_noon() {
        exercise(|_, page, _| {
            let _inbox = page.december("2027-01-02T11:59:59+10:00");
            assert_eq!(page.counts().0, 0, "no summary before the entry opens");
        });
    }

    #[test]
    fn december_busy_once_then_rejects_bad_answers_and_recovers() {
        exercise(|rig, page, who| {
            let inbox = page.december(OPEN);
            let _loading = receive(&inbox);
            summary(rig, who);
            let busy = account::Reply::<lookback::Lookback>::Refused(account::Refusal::Busy { retry_after_seconds: None });
            for _ in 0..2 {
                let ask = next(rig, lookback::PATH);
                grant(&ask).unwrap()();
                respond(ask, busy.status(), account::encode(&busy).unwrap().bytes());
                deliver(rig);
            }
            assert_eq!(page.counts().0, 3, "no fallback after two Busy answers");
            shown(&inbox, PageStatus::Error);
            let mut last_good = None;
            for bad in ["rule", "day", "first", "receipt", "valid"] {
                page.tick();
                summary(rig, who);
                let ask = next(rig, lookback::PATH);
                grant(&ask).unwrap()();
                let mut result = listening_answer(&ask);
                let mut receipt = receipt(who);
                let outside = lookback::LocalDate::from_ymd(2027, 1, 1).unwrap();
                match bad {
                    "rule" => result.rule = AllStarts,
                    "day" => result.days[0].date = outside,
                    "first" => result.first_play.as_mut().unwrap().local_date = outside,
                    "receipt" => receipt.stamp.account = AccountId::new(8).unwrap(),
                    _ => {}
                }
                let body = account::encode(&account::Reply::Done { result, receipt }).unwrap();
                respond(ask, 200, body.bytes());
                deliver(rig);
                let view = shown(&inbox, if bad == "valid" { PageStatus::Ready } else { PageStatus::Error });
                if bad == "valid" { last_good = Some(view); }
            }
            page.refresh();
            summary(rig, who);
            let ask = next(rig, lookback::PATH);
            grant(&ask).unwrap()();
            respond(ask, 500, b"");
            deliver(rig);
            let kept = shown(&inbox, PageStatus::Ready);
            assert!(kept.blocks == last_good.unwrap().blocks);
            assert_eq!(kept.notices, [december::ERROR_MESSAGE]);
        });
    }

    #[test]
    fn december_rejected_refresh_keeps_last_answer_and_coverage_until_recovery() {
        exercise(|rig, page, who| {
            let inbox = page.december(OPEN);
            shown(&inbox, PageStatus::Loading);
            let read = || {
                summary(rig, who);
                let ask = next(rig, lookback::PATH);
                grant(&ask).unwrap()();
                ask
            };
            let ask = read();
            let mut result = listening_answer(&ask);
            result.unreadable_rows_scanned = 1;
            let body = account::encode(&account::Reply::Done { result, receipt: receipt(who) }).unwrap();
            respond(ask, 200, body.bytes());
            deliver(rig);
            let mut expected = shown(&inbox, PageStatus::Ready);
            assert_eq!(expected.notices, [december::UNREADABLE_HISTORY_NOTICE]);
            expected.notices.insert(0, december::ERROR_MESSAGE.to_owned());

            page.refresh();
            let ask = read();
            let mut result = listening_answer(&ask);
            result.first_play.as_mut().unwrap().title = "Rejected answer".into();
            result.rule = AllStarts;
            let body = account::encode(&account::Reply::Done { result, receipt: receipt(who) }).unwrap();
            respond(ask, 200, body.bytes());
            deliver(rig);
            assert_eq!(shown(&inbox, PageStatus::Ready), expected);

            page.refresh();
            let ask = read();
            let refused = account::Reply::<lookback::Lookback>::Refused(account::Refusal::NotDealtWith);
            respond(ask, refused.status(), account::encode(&refused).unwrap().bytes());
            deliver(rig);
            assert_eq!(shown(&inbox, PageStatus::Ready), expected);

            page.refresh();
            reconfirm(rig);
            let ask = read();
            let mut result = listening_answer(&ask);
            result.first_play.as_mut().unwrap().title = "Lantern II".into();
            let body = account::encode(&account::Reply::Done { result, receipt: receipt(who) }).unwrap();
            respond(ask, 200, body.bytes());
            deliver(rig);
            let recovered = shown(&inbox, PageStatus::Ready);
            assert!(recovered.accessible_summary.contains("Lantern II"));
            assert!(recovered.notices.is_empty());
        });
    }

    #[test]
    fn december_unchanged_summary_clears_tick_failure_without_another_lookback() {
        exercise(|rig, page, who| {
            let inbox = page.december(OPEN);
            shown(&inbox, PageStatus::Loading);
            summary(rig, who);
            let ask = next(rig, lookback::PATH);
            grant(&ask).unwrap()();
            success(ask, who);
            deliver(rig);
            let original = shown(&inbox, PageStatus::Ready);
            assert!(original.notices.is_empty());

            page.tick();
            let ask = next(rig, events::STATS_PATH);
            grant(&ask).unwrap()();
            let refused = account::Reply::<events::StatsPage>::Refused(account::Refusal::NotDealtWith);
            respond(ask, refused.status(), account::encode(&refused).unwrap().bytes());
            deliver(rig);
            let failed = shown(&inbox, PageStatus::Ready);
            assert!(failed.blocks == original.blocks);
            assert_eq!(failed.notices, [december::ERROR_MESSAGE]);

            page.tick();
            reconfirm(rig);
            summary(rig, who);
            deliver(rig);
            assert_eq!(page.counts().0, 4, "one lookback and three summaries");
            assert_eq!(shown(&inbox, PageStatus::Ready), original);
        });
    }

    #[test]
    fn december_empty_refresh_failure_preserves_the_empty_message() {
        exercise(|rig, page, who| {
            let inbox = page.december(OPEN);
            shown(&inbox, PageStatus::Loading);
            summary(rig, who);
            let ask = next(rig, lookback::PATH);
            grant(&ask).unwrap()();
            let result = lookback::tally(&[], query(&ask), None, 0, None);
            let body = account::encode(&account::Reply::Done { result, receipt: receipt(who) }).unwrap();
            respond(ask, 200, body.bytes());
            deliver(rig);
            let mut expected = shown(&inbox, PageStatus::Empty);
            assert_eq!(expected.empty_message.as_deref(), Some(december::EMPTY_NO_STARTS));
            assert!(expected.blocks.is_empty() && expected.notices.is_empty());

            page.refresh();
            summary(rig, who);
            let ask = next(rig, lookback::PATH);
            grant(&ask).unwrap()();
            respond(ask, 500, b"");
            deliver(rig);
            expected.notices.push(december::ERROR_MESSAGE.into());
            assert_eq!(shown(&inbox, PageStatus::Empty), expected);
        });
    }

    #[test]
    fn december_switch_off_discards_figures_waiting_after_summary_failure() {
        exercise(|rig, page, who| {
            let inbox = page.december(OPEN);
            shown(&inbox, PageStatus::Loading);
            summary(rig, who);
            let ask = next(rig, lookback::PATH);
            grant(&ask).unwrap()();
            success(ask, who);
            deliver(rig);
            let original = shown(&inbox, PageStatus::Ready);
            page.refresh();
            let ask = next(rig, events::STATS_PATH);
            grant(&ask).unwrap()();
            // A full server desk refuses the summary but leaves the server
            // confirmed, so the following Switch off can actually be sent.
            let busy = account::Reply::<events::StatsPage>::Refused(account::Refusal::Busy {
                retry_after_seconds: account::Wait::new(1),
            });
            respond(ask, busy.status(), account::encode(&busy).unwrap().bytes());
            deliver(rig);
            let queued = receive(&inbox);
            let view = queued.view().unwrap();
            assert!(view.blocks == original.blocks && !view.blocks.is_empty());
            assert_eq!(view.notices, [december::ERROR_MESSAGE]);
            tell(Happened::Recap(RecapInput::Choose(RecapPress::SwitchOff)));
            assert_eq!(machine().client.december_recording(), RecordingState::SwitchingOff);
            assert!(!queued.accept(), "the failed refresh cannot restore a withdrawn page");
        });
    }

    /// WIN-FIX2 C: the page in the app's window, scrolled to its end, with the real reads.
    struct Page<'a> { win: crate::keyboard::tests::Shown, events: &'a crate::controller::test_loop::Loop, rig: CallsRig, who: core::AppScope, december: bool,
        /// A refusal came last: the sign-in checks the server again before the next read goes.
        unsure: std::cell::Cell<bool> }

    impl Page<'_> {
        /// What the reads have begun is on the page.
        fn arrive(&self) {
            crate::listening::fixture_reads_settled();
            while let Ok(job) = self.events.jobs.try_recv() { job(); }
            self.win.settle();
        }

        fn sure(&self) { if self.unsure.replace(false) { reconfirm(&self.rig); } }

        fn answered(&self) {
            self.sure();
            summary(&self.rig, self.who);
            for _ in 0..if self.december { 1 } else { 2 } {
                let ask = next(&self.rig, lookback::PATH);
                grant(&ask).unwrap()();
                success(ask, self.who);
            }
            deliver(&self.rig);
            self.arrive();
        }

        /// The look asked for is out.
        fn out(&self) -> Ask {
            self.sure();
            let ask = next(&self.rig, events::STATS_PATH);
            grant(&ask).unwrap()();
            ask
        }

        /// It is refused by a server that is otherwise well.
        fn refuse(&self, ask: Ask) {
            let refused = account::Reply::<events::StatsPage>::Refused(account::Refusal::NotDealtWith);
            respond(ask, refused.status(), account::encode(&refused).unwrap().bytes());
            deliver(&self.rig);
            self.unsure.set(true);
            self.arrive();
        }

        fn refused(&self) { self.refuse(self.out()); }

        fn figures_stand(&self) -> bool {
            let page = self.win.ctl.page.borrow();
            page.december.as_ref().map_or(!page.stats.is_empty(), |page| !page.view.blocks.is_empty())
        }

        /// The page's own words of the failure, where it says them (its top).
        fn notice(&self) -> String {
            let page = self.win.ctl.page.borrow();
            page.december.as_ref().map_or_else(|| page.notice.clone(), |page| page.view.notices.first().cloned().unwrap_or_default())
        }

        /// The message at the foot, if there is one; it is put away.
        fn said(&self) -> Option<String> {
            let toast = self.win.ctl.ui.global::<ui::Toast>();
            let said = toast.get_visible().then(|| toast.get_text().to_string());
            toast.set_visible(false);
            said
        }

        fn scroll(&self) -> f32 { self.win.ctl.ui.global::<ui::View>().get_scroll_y() }
    }

    fn refresh_page(events: &crate::controller::test_loop::Loop, december: bool, test: impl FnOnce(&Page<'_>)) {
        use crate::{keyboard::tests::Shown, listening};
        use slint::platform::Key;
        let (dir, _) = reset_profile("refresh-said");
        let rig = CallsRig::offering(FEATURES);
        let session = machine().client.app_session().unwrap();
        app_calls::publish_for_stats_test(Some(session));
        tell(Happened::Recap(RecapInput::Enable));
        choice(&rig, session.scope, recap::Recording::On);
        let win = Shown::new("refresh-said", 820., 560.);
        win.ctl.wire();
        win.ctl.open_stats_fixture(stats::ALL);
        let page = Page { win, events, rig, who: session.scope, december, unsure: std::cell::Cell::new(false) };
        let ctl = &page.win.ctl;
        if december {
            let live = crate::nexus::with_stats_access(|live| live.unwrap());
            let time = chrono::DateTime::parse_from_rfc3339(OPEN).unwrap();
            listening::TEST_DECEMBER.set(Some((live, chrono::DateTime::from_naive_utc_and_offset(time.naive_utc(), *time.offset()))));
            ctl.navigate(listening::december_route(live));
        } else {
            listening::show(ctl, stats::ALL, 0., false);
        }
        page.answered();
        assert!(page.figures_stand() && page.notice().is_empty());
        ctl.ui.invoke_keys_to_window();
        page.win.key(Key::End);
        assert!(page.scroll() < -40., "the page is no longer than the window: this shows nothing");
        page.said();
        test(&page);
        listening::TEST_DECEMBER.set(None);
        listening::end_window_thread();
        drop(page);
        app_calls::publish_for_stats_test(None);
        *WORKER.lock().unwrap() = None;
        machine().client = Client::default();
        let _ = std::fs::remove_dir_all(dir);
    }

    fn a_failed_refresh_is_said_at_the_foot(december: bool) {
        crate::nexus::vault::take_turn();
        refresh_page(&crate::controller::test_loop::take(), december, |page| {
            let ctl = &page.win.ctl;
            let at = page.scroll();
            page.win.key(slint::platform::Key::F5);
            page.refused();
            page.win.picture(if december { "win-fix2-refresh-december" } else { "win-fix2-refresh-stats" });
            assert!(page.figures_stand());
            assert_eq!(page.scroll(), at, "the page moved");
            let notice = page.notice();
            assert!(!notice.is_empty());
            if december { assert_eq!(notice, december::ERROR_MESSAGE); }
            assert_eq!(page.said(), Some(notice), "the message at the foot, in the page's own words");
            // The look that comes by itself fails too: nothing more is said, and nothing moves.
            crate::listening::refresh_visible(ctl);
            page.refused();
            assert_eq!((page.said(), page.scroll()), (None, at));
            // Pressed again, it says so again.
            page.win.key(slint::platform::Key::F5);
            page.refused();
            assert_eq!((page.said(), page.scroll()), (Some(page.notice()), at));
            // One that works says nothing.
            page.win.key(slint::platform::Key::F5);
            page.answered();
            assert_eq!((page.said(), page.notice(), page.scroll()), (None, String::new(), at));
        });
    }

    #[test]
    fn december_a_failed_refresh_is_said_at_the_foot_of_the_window() { a_failed_refresh_is_said_at_the_foot(true); }

    #[test]
    fn stats_a_failed_refresh_is_said_at_the_foot_of_the_window() { a_failed_refresh_is_said_at_the_foot(false); }

    /// Green before and after: a look nobody pressed for never raises a message, also when a
    /// press comes while it is out; that press's own look then speaks for itself.
    #[test]
    fn only_a_look_pressed_for_is_said_at_the_foot() {
        crate::nexus::vault::take_turn();
        let events = crate::controller::test_loop::take();
        for december in [true, false] {
            refresh_page(&events, december, |page| {
                let ctl = &page.win.ctl;
                let at = page.scroll();
                crate::listening::refresh_visible(ctl);
                page.refused();
                assert!(!page.notice().is_empty() && page.figures_stand());
                assert_eq!((page.said(), page.scroll()), (None, at), "december: {december}");
                crate::listening::refresh_visible(ctl);
                let ask = page.out();
                page.win.key(slint::platform::Key::F5);
                page.arrive();
                page.refuse(ask);
                assert_eq!(page.said(), None, "the press's own look is still out, december: {december}");
                page.answered();
                assert_eq!((page.said(), page.notice(), page.scroll()), (None, String::new(), at), "december: {december}");
            });
        }
    }
}
