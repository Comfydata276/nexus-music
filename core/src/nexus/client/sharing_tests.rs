use super::*;
use crate::nexus::line::{Kind, SharingPost};
use serde_json::{Value, json};

struct Sample {
    endpoint: SharingPost,
    request_file: &'static str,
    reply_file: &'static str,
    request: &'static str,
    reply: &'static str,
    max_body: usize,
}

macro_rules! sample {
    ($endpoint:expr, $request:literal, $reply:literal, $max_body:expr) => {
        Sample {
            endpoint: $endpoint,
            request_file: concat!("../", $request),
            reply_file: concat!("../", $reply),
            request: include_str!(concat!("../../../tests/fixtures/", $request)),
            reply: include_str!(concat!("../../../tests/fixtures/", $reply)),
            max_body: $max_body,
        }
    };
}

const SAMPLES: [Sample; 5] = [
    sample!(SharingPost::Read(Kind::Record), "record/record-read.json", "record/record-read.reply.json", 1024 * 1024),
    sample!(SharingPost::RecordWrite, "record/record-write.json", "record/record-write.reply.json", 4096),
    sample!(SharingPost::Read(Kind::Queue), "queue/queue-read.json", "queue/queue-read-done.json", 1024 * 1024),
    sample!(SharingPost::QueueSave, "queue/queue-save.json", "queue/queue-save-done.json", 4096),
    sample!(SharingPost::Read(Kind::Recent), "record/recent-starts.json", "record/recent-starts.reply.json", 1024 * 1024),
];

impl Sample {
    fn post(&self, rig: &mut Rig, scope: AppScope, request: u64) -> Vec<Do> {
        rig.happen(Happened::AppPost { request, scope, path: self.endpoint.path().into(), body: Typed::new(self.request) })
    }

    fn ask(&self, rig: &mut Rig, scope: AppScope, request: u64) -> u64 {
        let out = self.post(rig, scope, request);
        let ask = only_ask(&out);
        assert_eq!(ask.app_request, Some(request));
        assert!(rig.client.waits_for(ask.id));
        ask.id
    }
}

fn kept_for_sharing() -> Kept {
    let mut kept = kept_signed_in(1);
    let saved = kept.saved.as_mut().unwrap();
    saved.backend_id = BackendId::from_bytes([0x11; 16]).to_hex();
    saved.account = AccountId::new(7).unwrap();
    saved.restore = 2;
    kept
}

fn sharing_rig(hello_caps: &[&str]) -> (Rig, AppScope) {
    let mut rig = Rig::new(DeviceKind::Pc);
    let out = rig.start(kept_for_sharing());
    let scope = rig.client.app_session().unwrap().scope;
    rig.reply(ask_to(&out, proto::HELLO).id, hello_from(scope.backend, hello_caps));
    (rig, scope)
}

fn capable() -> (Rig, AppScope) {
    sharing_rig(&[proto::HAS_ACCOUNTS, proto::HAS_LIVE])
}

#[test]
fn four_slow_feature_calls_leave_room_for_music_login_renewal() {
    let (mut rig, scope) = capable();
    let mut flights: Vec<_> = SAMPLES[..3].iter().enumerate()
        .map(|(i, sample)| sample.ask(&mut rig, scope, (i + 1) as u64))
        .collect();
    let stats = account::encode(&events::StatsRequest { head: scope.head(), after: None }).unwrap();
    let out = feature_post(&mut rig, 4, scope, events::STATS_PATH, &stats);
    flights.push(only_ask(&out).id);

    let full = SAMPLES[3].post(&mut rig, scope, 5);
    assert_eq!(app_result(&full, 5), Some(AppResult::NoRoom));
    assert!(asks(&full).is_empty());
    let full = feature_post(&mut rig, 6, scope, events::STATS_PATH, &stats);
    assert_eq!(app_result(&full, 6), Some(AppResult::NoRoom));
    assert!(asks(&full).is_empty());

    let out = rig.refuse(1);
    let renewal = ask_to(&out, account::MUSIC_LOGIN);
    assert!(rig.client.waits_for(renewal.id));
    assert!(flights.into_iter().all(|ask| rig.client.waits_for(ask)));
}

/// Four calls out: every place for an app call is taken.
fn full() -> (Rig, AppScope, Vec<u64>) {
    let (mut rig, scope) = capable();
    let out = (1..=4).map(|number| only_ask(&stats_post(&mut rig, scope, number)).id).collect();
    (rig, scope, out)
}

fn stats_post(rig: &mut Rig, scope: AppScope, number: u64) -> Vec<Do> {
    let stats = account::encode(&events::StatsRequest { head: scope.head(), after: None }).unwrap();
    feature_post(rig, number, scope, events::STATS_PATH, &stats)
}

/// C86: a call with no room was never sent, and is told apart from a server that can't be
/// reached. Asked again once a place comes free it is sent, once.
#[test]
fn a_call_with_no_room_says_so_and_is_sent_once_when_a_place_comes_free() {
    let (mut rig, scope, out) = full();
    let mut sent = 0;
    for number in 5..8 {
        let again = stats_post(&mut rig, scope, number);
        sent += asks(&again).len();
        assert_eq!(app_result(&again, number), Some(AppResult::NoRoom));
        assert!(!rig.client.app_call_waiting(number), "core holds nothing of it: no line of calls grows");
        rig.happen(Happened::AppTaken { request: number });
    }
    rig.reply(out[0], (500, Vec::new()));
    let room = stats_post(&mut rig, scope, 8);
    sent += asks(&room).iter().filter(|ask| ask.app_request.is_some()).count();
    assert_eq!((app_result(&room, 8), sent), (None, 1));
    // Today's phone reads the JSON: it sees what it saw before.
    assert_eq!(serde_json::to_value(AppResult::NoRoom).unwrap(), serde_json::json!("unreachable"));
}

/// C86: with every place taken, a server that can't be reached is still said at once, and so
/// is Offline, a server not checked, and an ended session: none is called "no room".
#[test]
fn a_server_out_of_reach_is_never_called_no_room() {
    let (mut rig, scope, _) = full();
    rig.happen(Happened::Network { up: false });
    assert_eq!(app_result(&stats_post(&mut rig, scope, 5), 5), Some(AppResult::Unreachable), "the network is down");

    // A call that could not connect: the server is to be checked again, and the place that
    // came free is taken by a call held for that check.
    let (mut rig, scope, out) = full();
    rig.confirm = false;
    rig.fail(out[0], How::Connect);
    stats_post(&mut rig, scope, 5);
    assert!(rig.client.app_call_waiting(5) && !rig.client.active_confirmed());
    assert_eq!(app_result(&stats_post(&mut rig, scope, 6), 6), Some(AppResult::Unreachable), "the server did not answer");

    let (mut rig, scope, _) = full();
    rig.happen(Happened::Offline(true));
    assert_eq!(app_result(&stats_post(&mut rig, scope, 5), 5), Some(AppResult::Stopped), "Offline is on");

    let (mut rig, scope, _) = full();
    rig.happen(Happened::Pressed(Press::SignOut));
    assert_eq!(app_result(&stats_post(&mut rig, scope, 5), 5), Some(AppResult::Stopped), "signed out");
}

/// C86: the wait for room is short, never nothing, and ends.
#[test]
fn the_wait_for_room_is_short_and_ends() {
    let (mut waited, mut tries) = (0, 0);
    while let Some(wait) = app_room_wait_ms(waited) {
        assert!((100..=500).contains(&wait), "neither a spin nor a long silence");
        waited += wait;
        tries += 1;
    }
    assert!((APP_ROOM_WITHIN_MS..=APP_ROOM_WITHIN_MS + 500).contains(&waited), "{waited}");
    assert!((10..=50).contains(&tries), "{tries}");
    assert_eq!(app_room_wait_ms(u64::MAX), None);
}

#[test]
fn all_sharing_posts_send_the_original_typed_bytes_and_release_checked_replies() {
    let (mut rig, scope) = capable();
    for (i, sample) in SAMPLES.iter().enumerate() {
        let number = (i + 1) as u64;
        let out = sample.post(&mut rig, scope, number);
        let ask = only_ask(&out);
        assert_eq!(ask.method, Method::Post);
        assert_eq!(ask.url, format!("{NEXUS}{}", sample.endpoint.path()));
        assert_eq!(ask.generation, scope.generation);
        assert_eq!(ask.app_request, Some(number));
        assert_eq!(ask.body.as_ref().unwrap().expose(), sample.request);
        assert_eq!(ask.authorization.as_ref().unwrap().expose(), Session::from_bytes(SESSION).authorization().as_str());
        assert_eq!(ask.max_body, sample.max_body);
        assert!(rig.client.waits_for(ask.id));
        let out = rig.reply(ask.id, (200, sample.reply.as_bytes().to_vec()));
        assert_eq!(app_result(&out, number), Some(AppResult::Checked));
        assert!(!rig.client.waits_for(ask.id));
    }
}

#[test]
fn missing_sharing_routes_check_hello_on_pc_with_steering_on_or_off() {
    for steering in [false, true] {
        let (mut rig, scope) = capable();
        let given = rig.given();
        rig.client.line_happened(LineEvent::Configure {
            scope, steering, sharing: true,
            eligible_until_ms: Some(u64::MAX), cursors: Default::default(),
        }, 0, &given);
        let absent = |rig: &mut Rig, ask, status, at| rig.client.happened_with_line(
            Happened::Answered { ask, status, body: AnswerBody::new(Vec::new()) }, at, &given,
        );
        let read = SAMPLES[0].ask(&mut rig, scope, 11);
        let at = rig.client.line_clock() + HELLO_FLOOR_MS;
        let first = absent(&mut rig, read, 404, at);
        let check = ask_to(&first.things, proto::HELLO);
        assert!(check.authorization.is_none());
        rig.reply(check.id, hello_from(scope.backend, &[proto::HAS_ACCOUNTS, proto::HAS_LIVE]));
        let write = SAMPLES[1].ask(&mut rig, scope, 12);
        let retry_at = rig.client.line_clock() + 1;
        let retry = absent(&mut rig, write, 405, retry_at);
        assert_eq!(asks_to(&retry.things, proto::HELLO), 0);

        let due = at + crate::nexus::line::RECONCILE_MS;
        let early = rig.client.line_happened(LineEvent::Tick { scope }, due - 1, &given);
        let check_id = if let Some(check) = asks(&early.things).into_iter().find(|ask| ask.url.ends_with(proto::HELLO)) {
            // Reconciliation and the open also see the epoch invalidated by the proxy
            // response. They share the slot with the scoped hello.
            assert!(check.authorization.is_none());
            let tick = rig.client.line_happened(LineEvent::Tick { scope }, due, &given);
            assert_eq!(asks_to(&tick.things, proto::HELLO), 0);
            check.id
        } else {
            let tick = rig.client.line_happened(LineEvent::Tick { scope }, due, &given);
            only_ask(&tick.things).id
        };
        let (status, body) = hello_from(scope.backend, &[proto::HAS_ACCOUNTS]);
        rig.client.happened_with_line(
            Happened::Answered { ask: check_id, status, body: AnswerBody::new(body) }, due + 1, &given,
        );
        assert!(!rig.client.line_supported());
        assert!(asks(&SAMPLES[0].post(&mut rig, scope, 13)).is_empty());
        assert!(asks(&SAMPLES[1].post(&mut rig, scope, 14)).is_empty());
    }
}

#[test]
fn each_sharing_reply_is_bound_to_backend_account_restore_and_life() {
    for sample in SAMPLES {
        for (field, wrong) in [
            ("backend", json!(stranger().to_hex())), ("account", json!(19)),
            ("restore", json!(1)), ("life", json!(0)),
        ] {
            let (mut rig, scope) = capable();
            let ask = sample.ask(&mut rig, scope, 1);
            let mut reply: Value = serde_json::from_str(sample.reply).unwrap();
            reply["done"]["receipt"]["stamp"][field] = wrong.clone();
            if field != "life" && reply["done"]["result"].get("identity").is_some() {
                reply["done"]["result"]["identity"]["scope"][field] = wrong;
            }
            let out = rig.reply(ask, (200, serde_json::to_vec(&reply).unwrap()));
            assert_ne!(app_result(&out, 1), Some(AppResult::Checked), "{} {field}", sample.endpoint.path());
            assert!(kept_saved(&out).is_empty());
            let session = rig.client.app_session().unwrap();
            assert_eq!(session.scope, scope);
            assert_eq!(session.verified, field != "backend");
        }
        let (mut rig, scope) = capable();
        let ask = sample.ask(&mut rig, scope, 1);
        let queued = sample.ask(&mut rig, scope, 2);
        let mut reply: Value = serde_json::from_str(sample.reply).unwrap();
        reply["done"]["receipt"]["stamp"]["life"] = json!(scope.life + 1);
        let out = rig.reply(ask, (200, serde_json::to_vec(&reply).unwrap()));
        let journal = index_of(&out, |item| matches!(item, Do::Journal(JournalDo::LifeMoved { life, .. }) if *life == scope.life + 1));
        assert!(journal < index_of(&out, |item| matches!(item, Do::AppResult { result: AppResult::Stopped, .. })));
        assert!(!rig.client.waits_for(queued));
        let late = rig.reply(queued, (200, sample.reply.as_bytes().to_vec()));
        assert!(app_result(&late, 2).is_none());
        assert_eq!(app_result(&sample.post(&mut rig, scope, 3), 3), Some(AppResult::Stopped));
    }
}

#[test]
fn sharing_terminal_refusals_reach_the_account_machine_before_completion() {
    for sample in SAMPLES {
        for (reason, effect) in [
            (Refusal::NotSignedIn(NotSignedIn::SessionEnded), "ended"),
            (Refusal::NotSignedIn(NotSignedIn::DataPutBack), "restored"),
            (Refusal::NotAllowed(NotAllowed::AccountOff), "off"),
            (Refusal::NotAllowed(NotAllowed::Incompatible { speaks: Speaks::new(2, 2).unwrap() }), "old"),
        ] {
            let (mut rig, scope) = capable();
            let ask = sample.ask(&mut rig, scope, 1);
            let queued = sample.ask(&mut rig, scope, 2);
            let answer = if effect == "off" {
                let mut receipt = receipt_full(scope.backend, scope.account, scope.restore, scope.life, 1);
                receipt.stamp.change = 14;
                refused_stamped(reason, receipt)
            } else {
                refused(reason)
            };
            let out = rig.reply(ask, answer);
            let completion = index_of(&out, |item| matches!(item, Do::AppResult { request: 1, result: AppResult::Stopped }));
            match effect {
                // C37: the call completes stopped at once; the sign-out follows once the fresh
                // check names our backend (answered at once here), never before it.
                "ended" => {
                    assert!(completion < index_of(&out, |item| matches!(item, Do::Forget(Forget::Saved))));
                    assert!(rig.client.app_session().is_none());
                }
                "restored" => {
                    assert!(completion < index_of(&out, |item| matches!(item, Do::Journal(JournalDo::ResendAll { .. }))));
                    assert!(rig.client.app_session().is_none());
                }
                "off" => {
                    assert!(index_of(&out, |item| matches!(item, Do::Keep(Keep::Saved(saved)) if saved.change == 14)) < completion);
                    assert!(rig.client.app_session().is_some());
                }
                "old" => assert!(!rig.client.app_session().unwrap().verified),
                _ => unreachable!(),
            }
            if effect != "off" {
                assert!(!rig.client.waits_for(queued));
            }
            assert!(asks(&out).iter().all(|ask| ask.app_request.is_none()));
        }
    }
}

#[test]
fn dropping_pending_sharing_calls_completes_them_in_the_account_turn() {
    for transition in ["life", "signout", "ended", "restored", "old", "stranger"] {
        let (mut rig, scope) = capable();
        let trigger = SAMPLES[0].ask(&mut rig, scope, 1);
        let pending = SAMPLES[3].ask(&mut rig, scope, 2);
        let out = match transition {
            "life" | "stranger" => {
                let mut body: Value = serde_json::from_str(SAMPLES[0].reply).unwrap();
                if transition == "life" {
                    body["done"]["receipt"]["stamp"]["life"] = json!(scope.life + 1);
                } else {
                    body["done"]["receipt"]["stamp"]["backend"] = json!(stranger().to_hex());
                }
                rig.reply(trigger, (200, serde_json::to_vec(&body).unwrap()))
            }
            "signout" => rig.press(Press::SignOut),
            "ended" => rig.reply(trigger, session_ended()),
            "restored" => rig.reply(trigger, refused(Refusal::NotSignedIn(NotSignedIn::DataPutBack))),
            "old" => rig.reply(trigger, refused(Refusal::NotAllowed(NotAllowed::Incompatible {
                speaks: Speaks::new(2, 2).unwrap(),
            }))),
            _ => unreachable!(),
        };
        let completions: Vec<_> = out.iter().filter_map(|effect| match effect {
            Do::AppResult { request: 2, result } => Some(*result),
            _ => None,
        }).collect();
        assert_eq!(completions, [AppResult::Stopped], "{transition}");
        let stopped = index_of(&out, |effect| matches!(effect, Do::AppResult { request: 2, .. }));
        match transition {
            "life" => assert!(index_of(&out, |effect| matches!(effect, Do::Journal(JournalDo::LifeMoved { .. }))) < stopped),
            "signout" | "ended" => assert!(index_of(&out, |effect| matches!(effect, Do::Forget(Forget::Saved))) < stopped),
            "restored" => assert!(index_of(&out, |effect| matches!(effect, Do::Keep(Keep::Saved(saved)) if saved.session.is_none())) < stopped),
            _ => assert!(!rig.client.app_session().unwrap().verified),
        }
        assert!(!rig.client.waits_for(pending));
        assert!(app_result(&rig.reply(pending, (200, SAMPLES[3].reply.as_bytes().to_vec())), 2).is_none());
        assert!(app_result(&rig.fail(pending, How::Cut), 2).is_none());
    }
}

#[test]
fn sharing_asks_lose_send_and_reply_authority_on_offline_sign_out_cancel_and_replacement() {
    for sample in SAMPLES {
        for fence in ["offline", "signout", "cancel", "replace"] {
            let (mut rig, scope) = capable();
            let ask = sample.ask(&mut rig, scope, 1);
            match fence {
                "offline" => { rig.happen(Happened::Offline(true)); }
                "signout" => { rig.press(Press::SignOut); }
                "cancel" => { rig.happen(Happened::AppCancelled { request: 1 }); }
                "replace" => {
                    let mut kept = kept_for_sharing();
                    kept.saved.as_mut().unwrap().sign_out.as_mut().unwrap().session = SessionId::new(71).unwrap();
                    rig.start(kept);
                    assert_eq!(rig.client.app_session().unwrap().scope.session.get(), 71);
                }
                _ => unreachable!(),
            }
            assert!(!rig.client.waits_for(ask), "{} {fence}", sample.endpoint.path());
            let late = rig.reply(ask, (200, sample.reply.as_bytes().to_vec()));
            assert!(app_result(&late, 1).is_none());
            assert!(kept_saved(&late).is_empty());
            let out = rig.reply(ask, session_ended());
            assert!(app_result(&out, 1).is_none());
            assert!(forgets(&out).is_empty());
            if fence != "cancel" {
                let blocked = sample.post(&mut rig, scope, 2);
                assert!(asks(&blocked).is_empty());
                assert_eq!(app_result(&blocked, 2), Some(AppResult::Stopped));
            }
        }
    }
}

#[test]
fn sharing_without_the_verified_hello_offer_is_locally_unavailable() {
    let (mut rig, scope) = sharing_rig(&[proto::HAS_ACCOUNTS]);
    for sample in SAMPLES {
        let out = sample.post(&mut rig, scope, 1);
        assert!(asks(&out).is_empty());
        assert_eq!(app_result(&out, 1), Some(AppResult::NotAvailable));
    }
}

#[test]
fn sharing_reports_hello_pending_until_the_backend_is_verified() {
    let mut rig = Rig::new(DeviceKind::Phone);
    let opening = rig.start(kept_for_sharing());
    let scope = rig.client.app_session().unwrap().scope;
    for sample in SAMPLES {
        let out = sample.post(&mut rig, scope, 1);
        assert!(asks(&out).is_empty());
        assert_eq!(app_result(&out, 1), Some(AppResult::HelloPending));
    }

    let sample = &SAMPLES[0];
    let post = json!({"happened":{"given":{"now_ms":START_MS},"event":{
        "app_post":{"request":2,"scope":scope,"path":sample.endpoint.path(),"body":sample.request}
    }}});
    let out: Value = serde_json::from_slice(&rig.client.call_json(&serde_json::to_vec(&post).unwrap())).unwrap();
    assert_eq!(out["do"], json!([{"app_result":{"request":2,"result":"hello_pending"}}]));

    let out = rig.reply(ask_to(&opening, proto::HELLO).id, hello_from(scope.backend, &[proto::HAS_ACCOUNTS, proto::HAS_LIVE]));
    assert!(asks(&out).iter().all(|ask| ask.app_request.is_none()));
    assert!(rig.client.line_supported());
    sample.ask(&mut rig, scope, 3);
}

#[test]
fn oversized_sharing_replies_never_release_a_body_or_retry() {
    let (mut rig, scope) = capable();
    for sample in SAMPLES {
        let ask = sample.ask(&mut rig, scope, 1);
        let mut oversized = sample.reply.as_bytes().to_vec();
        oversized.resize(sample.max_body + 1, b' ');
        let out = rig.reply(ask, (200, oversized));
        assert!(app_result(&out, 1).is_none());
        assert!(rig.client.waits_for(ask));
        let out = rig.fail(ask, How::Cut);
        assert_eq!(app_result(&out, 1), Some(AppResult::Unreachable));
        assert!(asks(&out).iter().all(|ask| ask.app_request.is_none()));
        assert!(!rig.client.waits_for(ask));
    }
}

#[test]
fn sharing_write_request_device_and_full_reply_identity_are_checked() {
    let (mut rig, scope) = capable();
    for sample in SAMPLES.into_iter().filter(|sample| !matches!(sample.endpoint, SharingPost::Read(_))) {
        let mut request: Value = serde_json::from_str(sample.request).unwrap();
        request["write"]["scope"]["device"] = json!(12);
        let out = rig.happen(Happened::AppPost {
            request: 1, scope, path: sample.endpoint.path().into(), body: Typed::new(&request.to_string()),
        });
        assert!(asks(&out).is_empty());
        assert_eq!(app_result(&out, 1), Some(AppResult::Invalid));
        let ask = sample.ask(&mut rig, scope, 2);
        let mut reply: Value = serde_json::from_str(sample.reply).unwrap();
        reply["done"]["result"]["identity"]["digest"][0] = json!(0);
        let out = rig.reply(ask, (200, serde_json::to_vec(&reply).unwrap()));
        assert_eq!(app_result(&out, 2), Some(AppResult::Invalid));
        assert!(kept_saved(&out).is_empty());
    }
}

#[test]
fn sharing_fixture_pairs_round_trip_through_the_phone_json_entry() {
    let (mut rig, scope) = capable();
    let fixtures: Value = serde_json::from_str(include_str!("../../../tests/fixtures/line/sharing-posts.json")).unwrap();
    assert_eq!(fixtures["scope"], json!(scope));
    assert_eq!(fixtures["device"], 3);
    assert_eq!(fixtures["calls"].as_array().unwrap().len(), SAMPLES.len());
    let call = |client: &mut Client, input: Value| -> Value {
        serde_json::from_slice(&client.call_json(&serde_json::to_vec(&input).unwrap())).unwrap()
    };
    for (i, sample) in SAMPLES.iter().enumerate() {
        let fixture = &fixtures["calls"][i];
        assert_eq!(fixture["path"], sample.endpoint.path());
        assert_eq!(fixture["request"], sample.request_file);
        assert_eq!(fixture["reply"], sample.reply_file);
        assert_eq!(fixture["max_body"], sample.max_body);
        let out = call(&mut rig.client, json!({"happened": {"given": {"now_ms": START_MS}, "event": {
            "app_post": {"request": 7, "scope": scope, "path": fixture["path"], "body": sample.request}
        }}}));
        let ask = &out["do"][0]["ask"];
        assert_eq!(ask["app_request"], 7);
        assert_eq!(ask["body"], sample.request);
        assert_eq!(call(&mut rig.client, json!({"waits_for":{"ask":ask["id"]}}))["waits"], true);
        let out = call(&mut rig.client, json!({"happened": {"given": {"now_ms": START_MS}, "event": {
            "answered": {"ask": ask["id"], "status": 200, "body": sample.reply}
        }}}));
        assert!(out["do"].as_array().unwrap().contains(&json!({"app_result":{"request":7,"result":"checked"}})));
    }
}

#[test]
fn stale_sharing_refusals_cannot_displace_a_current_session() {
    for sample in SAMPLES {
        let (mut rig, scope) = capable();
        let ask = sample.ask(&mut rig, scope, 1);
        let queued = sample.ask(&mut rig, scope, 2);
        let out = rig.reply(ask, refused_stamped(
            Refusal::NotAllowed(NotAllowed::Incompatible { speaks: Speaks::new(2, 2).unwrap() }),
            receipt_full(scope.backend, scope.account, scope.restore - 1, scope.life, 1),
        ));
        assert_eq!(app_result(&out, 1), Some(AppResult::Stopped));
        assert!(rig.client.waits_for(queued));
        assert!(rig.client.app_session().unwrap().verified);
    }
}

#[test]
fn sharing_reads_keep_the_small_typed_refusal_limit() {
    let (mut rig, scope) = capable();
    for sample in SAMPLES.into_iter().filter(|sample| matches!(sample.endpoint, SharingPost::Read(_))) {
        let ask = sample.ask(&mut rig, scope, 1);
        let (status, mut oversized) = session_ended();
        oversized.resize(account::SMALL_REPLY_MAX_BYTES + 1, b' ');
        let out = rig.reply(ask, (status, oversized));
        assert_eq!(app_result(&out, 1), Some(AppResult::Invalid));
        assert!(rig.client.app_session().unwrap().verified);
    }
}

#[test]
fn each_sharing_path_finishes_a_foreign_reply_without_publishing_it() {
    for (i, sample) in SAMPLES.iter().enumerate() {
        let (mut rig, scope) = capable();
        let request = i as u64 + 1;
        let id = sample.ask(&mut rig, scope, request);
        assert!(rig.client.grant_ask(id, rig.client.line_clock()));
        let (status, body) = session_ended();
        let out = rig.happen(Happened::Answered { ask: id, status, body: AnswerBody::new(body).with_backend(Some(stranger())) });
        assert_eq!(app_result(&out, request), Some(AppResult::Stopped));
        assert!(forgets(&out).is_empty());
        assert!(!rig.client.knows_ask(id));
        assert!(rig.client.app_session().is_some());
    }
}
