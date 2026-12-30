use super::*;
use crate::nexus::{
    kept::{Position, StampKey},
    line::{self, ClientFrame, Kind, ServerFrame, SharingPost},
};
use serde_json::{Value, json};

macro_rules! fixture {
    ($name:literal) => { include_bytes!(concat!("../../../tests/fixtures/line/", $name)) };
}

const READY: &[u8] = fixture!("ready.json");
const HEARTBEAT: &[u8] = fixture!("heartbeat.json");
const END: &[u8] = fixture!("end.json");

fn given() -> Given {
    Given { now_ms: 1_800_000_000_000, local_offset_minutes: 0, random: None }
}

fn start_saved(client: &mut Client, account: u64) -> Vec<Do> {
    start_saved_as(client, account, DeviceKind::Phone)
}

fn start_saved_as(client: &mut Client, account: u64, kind: DeviceKind) -> Vec<Do> {
    let backend = BackendId::from_bytes([8; 16]);
    let app = App { version: Version::parse("0.41.1").unwrap(), kind, device_name: Name::new("Fixture phone").unwrap() };
    let kept = Kept {
        saved: Some(Saved {
            nexus: "https://fixture.invalid:8443".to_owned(),
            backend_id: backend.to_hex(),
            account: AccountId::new(account).unwrap(),
            email: "fiction@example.invalid".to_owned(),
            name: "Fixture".to_owned(),
            device: 3,
            restore: 41,
            life: 1,
            change: 1,
            notice: None,
            notice_version: 1,
            prior_notice_version: 0,
            session: Some(Session::from_bytes([if account == 10 { 7 } else { 9 }; 32])),
            sign_out: Some(SignOutNote { session: SessionId::new(account + 20).unwrap(), secret: account::SignOutSecret::from_bytes([8; 32]) }),
            music: None,
        }),
        ..Kept::default()
    };
    client.start(app, kept, &given())
}

fn start(client: &mut Client, account: u64, supports_live: bool) -> AppScope {
    start_as(client, account, supports_live, DeviceKind::Phone)
}

fn start_as(client: &mut Client, account: u64, supports_live: bool, kind: DeviceKind) -> AppScope {
    // This fixture stands for a completed sign-in. Pace before asking its hello;
    // the start_saved fixture exercises an actual unverified cold start.
    for state in client.origins.values_mut() {
        state.next_hello = 0;
    }
    let mut effects = start_saved_as(client, account, kind);
    if !client.app_session().unwrap().verified && !effects.iter().any(|thing| matches!(thing, Do::Ask(ask) if ask.url.ends_with(proto::HELLO))) {
        effects.extend(client.happened_with_line(Happened::Wake, client.line_clock(), &given()).things);
    }
    if let Some(ask) = effects.iter().find_map(|effect| match effect {
        Do::Ask(ask) if ask.url.ends_with(proto::HELLO) => Some(ask.id),
        _ => None,
    }) {
        let has = if supports_live { &[proto::HAS_ACCOUNTS, proto::HAS_LIVE][..] } else { &[proto::HAS_ACCOUNTS][..] };
        let hello = proto::Hello::new(Version::parse("0.41.1").unwrap(), client.app_session().unwrap().scope.backend, SPEAKS, has).unwrap();
        let replied = client.happened(Happened::Answered { ask, status: 200, body: AnswerBody::new(hello.to_json().into_bytes()) }, &given());
        // This fixture is about the line. Its ordinary startup reads finish at the
        // same time so their request deadlines do not age into a simulated outage.
        let scope = client.app_session().unwrap().scope;
        let receipt = || Receipt {
            stamp: account::Stamp { backend: scope.backend, account: scope.account, restore: scope.restore,
                life: scope.life, change: 1, tag: account::StampTag::from_bytes([1; 32]) },
            music_login_count: 0,
        };
        for effect in replied {
            let Do::Ask(ask) = effect else { continue };
            let (status, bytes) = if ask.url.ends_with(account::LIST_DEVICES) {
                let reply = Reply::Done { result: DevicePage::new(Vec::new(), false).unwrap(), receipt: receipt() };
                (reply.status(), serde_json::to_vec(&reply).unwrap())
            } else if ask.url.ends_with(account::MUSIC_LOGIN) {
                let reply = Reply::Done { result: MusicLoginResult::NoneSetYet, receipt: receipt() };
                (reply.status(), serde_json::to_vec(&reply).unwrap())
            } else {
                continue;
            };
            client.happened(Happened::Answered { ask: ask.id, status, body: AnswerBody::new(bytes).with_backend(Some(scope.backend)) }, &given());
        }
    }
    let origin = client.active_origin().unwrap().to_owned();
    client.origins.get_mut(&origin).unwrap().next_hello = 0;
    let session = client.app_session().unwrap();
    assert!(session.verified);
    session.scope
}

fn drive(client: &mut Client, at_ms: u64, event: LineEvent) -> LineUpdate {
    let mut update = client.line_happened(event, at_ms, &given());
    answer_checks(client, at_ms, &mut update);
    update
}

/// C37: after a failure the line's opening waits for a hello that names our backend. In these
/// tests (about the line's own schedule) our server answers it at once, as it did when the
/// opening went at once; C37's own tests answer, fail or hold it by hand with `drive_raw`.
fn answer_checks(client: &mut Client, at_ms: u64, update: &mut LineUpdate) {
    let owed = |client: &Client, id: u64| !client.active_confirmed() && client.live.as_ref().is_some_and(|live| live.flight.iter().any(|flight| flight.id == id && matches!(flight.what, Purpose::Verify { .. })));
    while let Some(ask) = update.things.iter().find_map(|thing| match thing {
        Do::Ask(ask) if owed(client, ask.id) => Some(ask.id),
        _ => None,
    }) {
        update.things.retain(|thing| !matches!(thing, Do::Ask(asked) if asked.id == ask));
        let Some(session) = client.app_session() else { return };
        let has = if client.line_supported() { &[proto::HAS_ACCOUNTS, proto::HAS_LIVE][..] } else { &[proto::HAS_ACCOUNTS][..] };
        let hello = proto::Hello::new(Version::parse("0.41.1").unwrap(), session.scope.backend, SPEAKS, has).unwrap();
        let more = client.happened_with_line(Happened::Answered { ask, status: 200, body: AnswerBody::new(hello.to_json().into_bytes()) }, at_ms, &given());
        update.effects.extend(more.effects);
        update.things.extend(more.things);
        update.next_ms = more.next_ms;
    }
}

/// C37 (the review's M3): our server answers, at once, the hello owed after Offline or the
/// network coming back; what that answer makes (the line's opening) is in the update.
fn confirm(client: &mut Client, at_ms: u64, mut update: LineUpdate) -> LineUpdate {
    answer_checks(client, at_ms, &mut update);
    update
}

#[allow(dead_code)]
fn drive_raw(client: &mut Client, at_ms: u64, event: LineEvent) -> LineUpdate {
    client.line_happened(event, at_ms, &given())
}

fn configure(client: &mut Client, scope: AppScope, sharing: bool, until: u64) -> LineUpdate {
    drive(client, 0, LineEvent::Configure {
        scope, steering: true, sharing, eligible_until_ms: Some(until),
        cursors: LineCursors { record: Some(1), queue: Some(0), recent: None },
    })
}

fn opening(update: &LineUpdate) -> LinePermit {
    update.effects.iter().find_map(|effect| match effect {
        LineEffect::Open { permit, .. } => Some(*permit),
        _ => None,
    }).expect("opening")
}

fn opens(update: &LineUpdate) -> bool {
    update.effects.iter().any(|effect| matches!(effect, LineEffect::Open { .. }))
}

fn text(client: &mut Client, line: LineId, at_ms: u64, bytes: &[u8]) -> LineUpdate {
    drive(client, at_ms, LineEvent::Text { line, body: AnswerBody::new(bytes.to_vec()) })
}

fn upgrade(client: &mut Client, permit: LinePermit, at_ms: u64) {
    assert!(matches!(client.waits_for_line(permit, at_ms), Some(LineSend::Upgrade(_))));
    let backend = client.app_session().unwrap().scope.backend;
    drive(client, at_ms, LineEvent::IdentifiedUpgrade { line: permit.line, backend });
}

fn ready(client: &mut Client, permit: LinePermit, at_ms: u64) -> LineUpdate {
    upgrade(client, permit, at_ms);
    let place = line::PlaceId::from_bytes([3 + permit.line.line_generation.min(250) as u8; 16]);
    let mut ready = std::str::from_utf8(READY).unwrap().to_owned();
    if permit.line.line_generation != 1 {
        ready = ready.replace("01010101010101010101010101010101", &place.to_hex());
    }
    let update = text(client, permit.line, at_ms, ready.as_bytes());
    assert!(update.effects.iter().any(|effect| matches!(effect, LineEffect::Ready { line, .. } if *line == permit.line)));
    assert!(client.line_is_live(permit.line, at_ms));
    update
}

fn fetches(update: &LineUpdate) -> Vec<(Kind, u64, Option<u64>)> {
    update.effects.iter().filter_map(|effect| match effect {
        LineEffect::Fetch { kind, fetch, cursor, .. } => Some((*kind, *fetch, *cursor)),
        _ => None,
    }).collect()
}

fn fetched(client: &mut Client, scope: AppScope, at_ms: u64, fetch: u64, cursor: u64) -> LineUpdate {
    drive(client, at_ms, LineEvent::Fetched { scope, fetch, page: Some(LinePage { cursor, more: false }) })
}

fn cancelled(update: &LineUpdate, expected: LineId) -> bool {
    matches!(update.effects.first(), Some(LineEffect::Cancel { line }) if *line == expected)
}

#[test]
fn opening_is_exact_and_the_bearer_is_released_once() {
    let mut client = Client::default();
    let scope = start(&mut client, 10, true);
    let out = configure(&mut client, scope, false, u64::MAX);
    let permit = opening(&out);
    assert!(!format!("{out:?}").contains("Bearer"));
    let Some(LineSend::Upgrade(open)) = client.waits_for_line(permit, 1) else { panic!("opening grant") };
    assert_eq!(open.url, "wss://fixture.invalid:8443/nexus/api/live");
    assert_eq!(open.deadline_ms, line::OPEN_WITHIN_MS);
    let head = std::str::from_utf8(fixture!("open.http")).unwrap();
    assert!(head.starts_with(&format!("{} {} HTTP/1.1\n", open.method, line::LIVE)));
    assert!(head.contains(&format!("Authorization: {}\n", open.authorization.expose())));
    assert!(head.ends_with("\n\n"));
    for (key, val) in open.headers {
        assert!(head.contains(&format!("{key}: {val}\n")));
    }
    assert_eq!(line::read_head("2,2", "41"), Some(scope.head()));
    assert!(client.waits_for_line(permit, 1).is_none());
    assert!(text(&mut client, permit.line, 2, READY).effects.is_empty(), "101 comes first");
    for (speaks, restore) in [("2, 2", "41"), ("02,2", "41"), ("2,1", "41"), ("2,2", "+41"), ("2,2", "041")] {
        assert!(line::read_head(speaks, restore).is_none());
    }
}

#[test]
fn ready_and_a_later_notice_extend_the_target_while_pages_are_in_flight() {
    let mut client = Client::default();
    let scope = start(&mut client, 10, true);
    let out = configure(&mut client, scope, true, u64::MAX);
    let permit = opening(&out);
    let initially = fetches(&out);
    assert_eq!(initially.iter().map(|(kind, _, cursor)| (*kind, *cursor)).collect::<Vec<_>>(),
        [(Kind::Record, Some(1)), (Kind::Queue, Some(0)), (Kind::Recent, None)]);
    assert!(fetches(&ready(&mut client, permit, 1)).is_empty());

    // The ready watermark arrived before the first record page came back.
    let following = fetched(&mut client, scope, 2, initially[0].1, 2);
    let [(Kind::Record, second, Some(2))] = fetches(&following)[..] else { panic!("ready catch-up") };
    assert!(fetches(&text(&mut client, permit.line, 3, fixture!("notice.json"))).is_empty());
    let following = fetched(&mut client, scope, 4, second, 4);
    let [(Kind::Record, third, Some(4))] = fetches(&following)[..] else { panic!("notice catch-up") };
    assert!(fetches(&fetched(&mut client, scope, 5, third, 6)).is_empty());
    assert!(fetches(&text(&mut client, permit.line, 6, fixture!("notice.json"))).is_empty());
}

#[test]
fn overflow_resweeps_every_kind_even_if_its_page_was_already_in_flight() {
    let mut client = Client::default();
    let scope = start(&mut client, 10, true);
    let out = configure(&mut client, scope, true, u64::MAX);
    let permit = opening(&out);
    let initial = fetches(&out);
    ready(&mut client, permit, 1);
    assert!(fetches(&text(&mut client, permit.line, 2, fixture!("fetch-all.json"))).is_empty());
    assert!(fetches(&text(&mut client, permit.line, 3, fixture!("fetch-all.json"))).is_empty());
    for ((kind, old, _), cursor) in initial.into_iter().zip([4, 2, 8]) {
        let again = fetches(&fetched(&mut client, scope, 4, old, cursor));
        assert_eq!(again.len(), 1);
        assert_eq!((again[0].0, again[0].2), (kind, Some(cursor)));
        assert!(fetches(&fetched(&mut client, scope, 5, old, cursor + 1)).is_empty(), "stale page");
        assert!(fetches(&fetched(&mut client, scope, 6, again[0].1, cursor)).is_empty());
    }
}

#[test]
fn five_minute_reads_heal_a_missed_notice_over_a_quiet_line() {
    let mut client = Client::default();
    let scope = start(&mut client, 10, true);
    let out = configure(&mut client, scope, true, u64::MAX);
    let permit = opening(&out);
    ready(&mut client, permit, 1);
    for ((_, fetch, _), cursor) in fetches(&out).into_iter().zip([4, 2, 8]) {
        assert!(fetches(&fetched(&mut client, scope, 2, fetch, cursor)).is_empty());
    }
    for at in (30_000..300_000).step_by(30_000) {
        let update = text(&mut client, permit.line, at, HEARTBEAT);
        assert!(fetches(&update).is_empty());
        for effect in update.effects {
            if let LineEffect::Send { permit } = effect {
                assert!(matches!(client.waits_for_line(permit, at), Some(LineSend::Text(text)) if text.expose() == "{\"heartbeat\":{}}"));
            }
        }
    }
    let update = drive(&mut client, line::RECONCILE_MS, LineEvent::Tick { scope });
    let reads = fetches(&update);
    assert_eq!(reads.iter().map(|(kind, _, cursor)| (*kind, *cursor)).collect::<Vec<_>>(),
        [(Kind::Record, Some(4)), (Kind::Queue, Some(2)), (Kind::Recent, Some(8))]);
    assert!(fetches(&fetched(&mut client, scope, 300_010, reads[0].1, 11)).is_empty());
    assert!(client.line_is_live(permit.line, 300_010));
}

#[test]
fn malformed_line_retires_a_peer_send_and_reopens_with_fresh_permits_only() {
    let mut client = Client::default();
    let scope = start(&mut client, 10, true);
    let first = opening(&configure(&mut client, scope, false, u64::MAX));
    ready(&mut client, first, 1);
    let ClientFrame::Peer(peer) = ClientFrame::read(fixture!("peer-out.json")).unwrap() else { panic!("peer") };
    let staged = drive(&mut client, 2, LineEvent::Peer { line: first.line, peer, until_ms: None });
    let [LineEffect::Send { permit: frame }] = staged.effects[..] else { panic!("peer permit") };
    let drop = text(&mut client, first.line, 3, fixture!("malformed.json"));
    assert!(cancelled(&drop, first.line));
    assert!(client.waits_for_line(frame, 3).is_none());
    assert_eq!(drop.next_ms, Some(1_003));
    assert!(!opens(&drive(&mut client, 1_002, LineEvent::Tick { scope })));

    let second = opening(&drive(&mut client, 1_003, LineEvent::Tick { scope }));
    assert_ne!(first.line, second.line);
    upgrade(&mut client, second, 1_003);
    drive(&mut client, 1_004, LineEvent::Closed { line: second.line });
    // (The line's next wake may be Connect's hold ending first, W28: the reopen's own due.)
    assert_eq!(client.line_look().reopen_at, Some(3_004));
    let third = opening(&drive(&mut client, 3_004, LineEvent::Tick { scope }));
    assert!(matches!(client.waits_for_line(third, 3_004), Some(LineSend::Upgrade(_))));
    let busy = serde_json::to_vec(&Reply::<SignedOut>::Refused(Refusal::Busy { retry_after_seconds: account::Wait::new(9) })).unwrap();
    let throttled = drive(&mut client, 3_005, LineEvent::Rejected { line: third.line, status: 429, body: AnswerBody::new(busy) });
    assert!(cancelled(&throttled, third.line));
    // C28: the server's nine seconds are honoured (the series alone would wait four).
    assert_eq!(throttled.next_ms, Some(12_005));
    let mut next = 12_005;
    for (status, delay) in [(502, 8_000), (408, 16_000), (503, 32_000), (429, 60_000), (500, 60_000)] {
        let retry = opening(&drive(&mut client, next, LineEvent::Tick { scope }));
        assert!(matches!(client.waits_for_line(retry, next), Some(LineSend::Upgrade(_))));
        let result = drive(&mut client, next + 1, LineEvent::Rejected { line: retry.line, status, body: AnswerBody::new(Vec::new()) });
        assert!(cancelled(&result, retry.line));
        assert!(result.things.is_empty());
        assert!(!result.effects.iter().any(|effect| matches!(effect, LineEffect::Send { .. })));
        next += 1 + delay;
        assert_eq!(result.next_ms, Some(next));
    }
    let retry = opening(&drive(&mut client, next, LineEvent::Tick { scope }));
    assert!(matches!(client.waits_for_line(retry, next), Some(LineSend::Upgrade(_))));
    // (Raw: the hello it asks is also the check owed after the losses above, C37.)
    let unavailable = drive_raw(&mut client, next + 1, LineEvent::Rejected { line: retry.line, status: 404, body: AnswerBody::new(Vec::new()) });
    assert!(cancelled(&unavailable, retry.line));
    assert!(unavailable.things.is_empty());
    let check_due = unavailable.next_ms.expect("the paced hello");
    assert_eq!(check_due, next + HELLO_FLOOR_MS);
    let check = drive_raw(&mut client, check_due, LineEvent::Tick { scope });
    assert!(matches!(check.things.as_slice(), [Do::Ask(ask)] if ask.url.ends_with(proto::HELLO) && ask.authorization.is_none()), "{:?}", check.things);
    // C27: the retry remains due until the hello says the server no longer links.
    assert!(client.line_look().reopen_at.is_some());
}

#[test]
fn ordinary_replies_pass_through_below_the_ceiling_and_keep_ready_order_when_queued() {
    use crate::link::message::LiveAnswer;
    use line::{Nonce, PeerKind};

    let mut client = Client::default();
    let scope = start(&mut client, 10, true);
    let open = opening(&configure(&mut client, scope, false, u64::MAX));
    ready(&mut client, open, 1);
    let ClientFrame::Peer(ask) = ClientFrame::read(fixture!("peer-out.json")).unwrap() else { panic!("peer") };
    let reply = |tag, answer: LiveAnswer| {
        let mut frame = ask.clone();
        frame.nonce = Nonce::from_bytes([tag; 16]);
        frame.kind = PeerKind::Answer;
        frame.payload = answer.payload().unwrap();
        frame
    };
    let first_ready = reply(5, LiveAnswer::AlreadySo);
    let second_ready = reply(4, LiveAnswer::Changed);
    let input = |client: &mut Client, at, frame| drive(client, at, LineEvent::Peer { line: open.line, peer: frame, until_ms: None });
    let write = |client: &mut Client, at, permit, frame| {
        let Some(LineSend::Text(body)) = client.waits_for_line(permit, at) else { panic!("peer write") };
        assert_eq!(body.expose().as_bytes(), ClientFrame::Peer(frame).encode().unwrap().bytes());
    };
    for (at, frame) in [(2, first_ready.clone()), (3, second_ready.clone())] {
        let effects = input(&mut client, at, frame.clone());
        let [LineEffect::Send { permit }] = effects.effects[..] else { panic!("passes through on the same turn") };
        write(&mut client, at, permit, frame);
    }
    for _ in 0..7 {
        let effects = input(&mut client, 1_100, ask.clone());
        let [LineEffect::Send { permit }] = effects.effects[..] else { panic!("seven ordinary places") };
        write(&mut client, 1_100, permit, ask.clone());
    }
    for frame in [ask.clone(), first_ready.clone(), second_ready.clone()] {
        let update = input(&mut client, 1_101, frame);
        assert!(update.effects.is_empty());
        assert_eq!(update.next_ms, Some(2_100));
    }
    let mut old_state = ask.clone();
    old_state.kind = PeerKind::State;
    old_state.number = None;
    old_state.nonce = Nonce::from_bytes([6; 16]);
    let mut new_state = old_state.clone();
    new_state.nonce = Nonce::from_bytes([7; 16]);
    for frame in [old_state, new_state.clone()] {
        assert!(input(&mut client, 1_102, frame).effects.is_empty());
    }
    assert!(drive(&mut client, 2_099, LineEvent::Tick { scope }).effects.is_empty());
    for (at, frame) in [2_100, 2_243, 2_386, 2_529].into_iter().zip([first_ready, second_ready, ask, new_state]) {
        let released = drive(&mut client, at, LineEvent::Tick { scope });
        let [LineEffect::Send { permit }] = released.effects[..] else { panic!("one paced send is due") };
        write(&mut client, at, permit, frame);
    }
    assert!(drive(&mut client, 2_700, LineEvent::Tick { scope }).effects.is_empty());
}

#[test]
fn the_paced_writer_answers_one_or_two_controllers_within_their_slot_timeout() {
    use crate::link::message::LiveAnswer;
    use crate::nexus::account::RequestId;
    use line::{Nonce, PeerKind, PlaceId};
    use std::collections::BTreeMap;

    for controllers in 1..=2 {
        let mut client = Client::default();
        let scope = start(&mut client, 10, true);
        let open = opening(&configure(&mut client, scope, false, u64::MAX));
        upgrade(&mut client, open, 1);
        let mut ready: Value = serde_json::from_slice(READY).unwrap();
        ready["ready"]["places"].as_array_mut().unwrap().push(json!({
            "place": PlaceId::from_bytes([8; 16]).to_hex(), "device": 8, "name": "Third PC",
            "kind": "pc", "speaks": [2,2],
        }));
        text(&mut client, open.line, 1, ready.to_string().as_bytes());
        let ClientFrame::Peer(ask) = ClientFrame::read(fixture!("peer-out.json")).unwrap() else { panic!("peer") };
        for _ in 0..7 {
            let update = drive(&mut client, 2, LineEvent::Peer { line: open.line, peer: ask.clone(), until_ms: None });
            let [LineEffect::Send { permit }] = update.effects[..] else { panic!("initial credit") };
            client.waits_for_line(permit, 2).unwrap();
        }
        let mut expected = BTreeMap::new();
        let mut serial = 0_u64;
        let mut arrived = Vec::new();
        let mut queued: Vec<_> = [ask.to, PlaceId::from_bytes([8; 16])][..controllers]
            .iter().flat_map(|&place| [(place, false), (place, true)]).collect();
        let mut delay = [0, 0];
        for at in 3..=7_000 {
            let mut events = drive(&mut client, at, LineEvent::Tick { scope }).effects;
            for (place, is_look) in std::mem::take(&mut queued) {
                serial += 1;
                let mut bytes = [0; 16];
                bytes[..8].copy_from_slice(&serial.to_be_bytes());
                let nonce = Nonce::from_bytes(bytes);
                let mut answer = ask.clone();
                (answer.to, answer.kind, answer.nonce, answer.number) =
                    (place, PeerKind::Answer, nonce, RequestId::new(serial));
                answer.payload = LiveAnswer::AlreadySo.payload().unwrap();
                expected.insert(nonce, (at, place, is_look));
                arrived.push(nonce);
                events.extend(drive(&mut client, at, LineEvent::Peer { line: open.line, peer: answer, until_ms: None }).effects);
            }
            for event in events {
                let LineEffect::Send { permit } = event else { panic!("no frame is refused: {event:?}") };
                let Some(LineSend::Text(body)) = client.waits_for_line(permit, at) else { panic!("reserved reply writes") };
                let ClientFrame::Peer(peer) = ClientFrame::read(body.expose().as_bytes()).unwrap() else { panic!("reply") };
                let (since, place, is_look) = expected.remove(&peer.nonce).unwrap();
                assert_eq!(Some(peer.nonce), arrived.first().copied());
                arrived.remove(0);
                let which = usize::from(is_look);
                delay[which] = delay[which].max(at - since);
                if at < 5_000 {
                    queued.push((place, is_look));
                }
            }
        }
        assert!(expected.is_empty());
        assert!(delay.iter().all(|delay| *delay < crate::link::WAIT_MS / 4), "{delay:?}");
        eprintln!("C49 {controllers} saturated controller(s), worst command and Full ready-to-write delay {delay:?} ms");
    }
}

#[test]
fn stale_ready_close_and_force_out_cannot_cross_account_or_line_generations() {
    let mut client = Client::default();
    let a = start(&mut client, 10, true);
    let first = opening(&configure(&mut client, a, false, u64::MAX));
    ready(&mut client, first, 1);
    let marked = text(&mut client, first.line, 2, fixture!("peer-in.json"));
    assert!(matches!(marked.effects.as_slice(), [LineEffect::Dispatch { line, peer }] if *line == first.line && peer.device.get() == 4));
    drive(&mut client, 3, LineEvent::Closed { line: first.line });
    let second = opening(&drive(&mut client, 1_003, LineEvent::Tick { scope: a }));
    ready(&mut client, second, 1_004);
    assert!(text(&mut client, first.line, u64::MAX, READY).effects.is_empty());
    assert!(drive(&mut client, 1_005, LineEvent::Closed { line: first.line }).effects.is_empty());
    assert!(!client.line_is_live(first.line, 1_005));
    assert!(client.line_is_live(second.line, 1_005));

    let b = start(&mut client, 11, true);
    assert_eq!(client.take_line_cancellation(), Some(second.line));
    let third = opening(&configure(&mut client, b, false, u64::MAX));
    assert_ne!(second.line.account_generation, third.line.account_generation);
    ready(&mut client, third, 1_006);
    let old_end = text(&mut client, second.line, 1_007, END);
    assert!(old_end.things.is_empty() && old_end.effects.is_empty());
    assert_eq!(client.app_session().unwrap().scope, b);
    let current_end = text(&mut client, third.line, 1_008, END);
    assert!(cancelled(&current_end, third.line));
    assert!(current_end.things.iter().any(|effect| matches!(effect, Do::Forget(Forget::Saved))));
    assert!(client.app_session().is_none());
}

#[test]
fn expires_and_offline_stop_revoke_an_open_and_even_an_unsent_heartbeat() {
    let mut client = Client::default();
    let scope = start(&mut client, 10, true);
    let first = opening(&configure(&mut client, scope, false, 100));
    assert!(client.waits_for_line(first, 100).is_none());
    let expired = drive(&mut client, 100, LineEvent::Tick { scope });
    assert!(cancelled(&expired, first.line));
    let second = opening(&configure(&mut client, scope, false, u64::MAX));
    ready(&mut client, second, 101);
    let due = drive(&mut client, 30_101, LineEvent::Tick { scope });
    let [LineEffect::Send { permit: pulse }] = due.effects[..] else { panic!("heartbeat") };
    client.happened(Happened::Offline(true), &given());
    assert!(!client.line_is_live(second.line, 30_101));
    assert!(client.waits_for_line(pulse, 30_101).is_none());
    assert_eq!(client.take_line_cancellation(), Some(second.line));
    let back = client.happened(Happened::Offline(false), &given());
    confirm(&mut client, 30_101, LineUpdate { things: back, ..LineUpdate::default() });
    let third = opening(&drive(&mut client, 30_101, LineEvent::Reconnect { scope }));
    client.stop();
    assert!(client.waits_for_line(third, 30_101).is_none());
    assert_eq!(client.take_line_cancellation(), Some(third.line));
}

#[test]
fn departed_peer_loses_its_staged_send_and_server_delivery_does_not_mean_execution() {
    let mut client = Client::default();
    let scope = start(&mut client, 10, true);
    let open = opening(&configure(&mut client, scope, false, u64::MAX));
    ready(&mut client, open, 1);
    let ClientFrame::Peer(peer) = ClientFrame::read(fixture!("peer-out.json")).unwrap() else { panic!("peer") };
    let staged = drive(&mut client, 2, LineEvent::Peer { line: open.line, peer: peer.clone(), until_ms: None });
    let [LineEffect::Send { permit }] = staged.effects[..] else { panic!("peer permit") };
    let Some(LineSend::Text(text_body)) = client.waits_for_line(permit, 2) else { panic!("peer text") };
    assert_eq!(text_body.expose().as_bytes(), fixture!("peer-out.json").trim_ascii_end());
    assert!(client.waits_for_line(permit, 2).is_none());
    let reply = text(&mut client, open.line, 3, fixture!("reply.json"));
    assert!(matches!(reply.effects.as_slice(), [LineEffect::Delivery { reply, .. }] if reply.delivery == line::Delivery::NotDelivered));
    let staged = drive(&mut client, 4, LineEvent::Peer { line: open.line, peer, until_ms: None });
    let [LineEffect::Send { permit }] = staged.effects[..] else { panic!("another peer permit") };
    assert!(matches!(text(&mut client, open.line, 5, fixture!("places.json")).effects.as_slice(),
        [LineEffect::Places { .. }, LineEffect::Delivery { reply, .. }] if reply.delivery == line::Delivery::NotDelivered));
    assert!(client.waits_for_line(permit, 5).is_none());
    assert!(text(&mut client, open.line, 5, fixture!("peer-in.json")).effects.is_empty());
}

#[test]
fn unsupported_backends_issue_nothing_and_an_unestablished_line_is_asked_for_again() {
    let mut unsupported = Client::default();
    let scope = start(&mut unsupported, 10, false);
    let out = configure(&mut unsupported, scope, true, u64::MAX);
    assert!(matches!(out.effects.as_slice(), [LineEffect::Show { status: LineStatus::Unsupported, .. }]));
    assert_eq!(out.next_ms, None);

    let mut client = Client::default();
    let scope = start(&mut client, 10, true);
    let first = opening(&configure(&mut client, scope, true, u64::MAX));
    assert!(matches!(client.waits_for_line(first, 0), Some(LineSend::Upgrade(_))));
    let out = drive(&mut client, 1, LineEvent::Closed { line: first.line });
    assert!(cancelled(&out, first.line));
    // C27: it was never asked for again (only a Reconnect from the app opened it).
    assert_eq!(out.next_ms, Some(1 + line::REOPEN_FIRST_MS));
    assert!(!opens(&drive(&mut client, line::REOPEN_FIRST_MS, LineEvent::Tick { scope })));
    let again = opening(&drive(&mut client, 1 + line::REOPEN_FIRST_MS, LineEvent::Tick { scope }));
    drive(&mut client, 1_002, LineEvent::Closed { line: again.line });
    let at = 1_001 + HELLO_FLOOR_MS;
    let reconnect = drive_raw(&mut client, at, LineEvent::Reconnect { scope });
    assert!(!opens(&reconnect));
    assert!(reconnect.things.iter().any(|effect| matches!(effect, Do::Ask(ask) if ask.url.ends_with(proto::HELLO))));
    assert!(opens(&confirm(&mut client, at, reconnect)));
}

#[test]
fn wire_messages_are_closed_bounded_and_directional() {
    for bytes in [READY, HEARTBEAT, END, fixture!("notice.json"), fixture!("peer-in.json"), fixture!("places.json"), fixture!("reply.json"), fixture!("fetch-all.json")] {
        let reencoded = ServerFrame::read(bytes).unwrap().encode().unwrap();
        assert_eq!(reencoded.bytes(), bytes.trim_ascii_end());
    }
    assert!(ServerFrame::read(fixture!("peer-out.json")).is_err());
    assert!(ClientFrame::read(fixture!("peer-in.json")).is_err());
    for bytes in [
        fixture!("malformed.json").as_slice(),
        br#"{"heartbeat":{},"notice":{"kind":"record","revision":0}}"#,
        br#"{"notice":{"kind":"record","revision":0,"extra":true}}"#,
        br#"{"notice":{"kind":"other","revision":0}}"#,
        br#"{"end":"replaced"}"#,
        br#"{"fetch_all":{"other":0}}"#,
        br#"{"peer":{"from":"02020202020202020202020202020202","device":4,"nonce":"03030303030303030303030303030303","kind":"answer","number":0,"payload":{}}}"#,
        b"{\"end\":\"\xff\"}",
    ] {
        assert!(ServerFrame::read(bytes).is_err());
    }
    let over = [b' '; line::MAX_TEXT_BYTES + 1];
    assert!(matches!(ServerFrame::read(&over), Err(account::BadMessage::TooLarge)));
    let deep = format!(r#"{{"tree":{}null{}}}"#, "[".repeat(line::MAX_DEPTH - 1), "]".repeat(line::MAX_DEPTH - 1));
    let mut frame = match ClientFrame::read(fixture!("peer-out.json")).unwrap() { ClientFrame::Peer(peer) => peer, _ => unreachable!() };
    frame.payload = line::Payload::read(deep.as_bytes()).unwrap();
    assert!(ClientFrame::Peer(frame).encode().is_err(), "the depth includes the envelope");
}

#[test]
fn scope_and_signature_validation_bind_reserved_post_receipts() {
    let mut client = Client::default();
    let scope = start(&mut client, 10, true);
    let key = StampKey::new([2; 32]);
    let position = Position { backend: scope.backend, restore: scope.restore, account: scope.account, life: scope.life, change: 11 };
    let mut receipt = Receipt {
        stamp: account::Stamp { backend: position.backend, restore: position.restore, account: position.account, life: position.life, change: position.change, tag: key.stamp(&position) },
        music_login_count: 0,
    };
    assert!(scope.accepts_receipt(&receipt));
    assert!(line::authentic_receipt(&key, &receipt));
    assert!(!line::authentic_receipt(&StampKey::new([1; 32]), &receipt));
    receipt.stamp.life += 1;
    assert!(!scope.accepts_receipt(&receipt));
    assert!(!line::authentic_receipt(&key, &receipt));
    for slot in [SharingPost::Read(Kind::Record), SharingPost::Read(Kind::Queue), SharingPost::Read(Kind::Recent), SharingPost::RecordWrite, SharingPost::QueueSave] {
        assert!(proto::plain(slot.path()).is_ok());
        let request = Happened::AppPost { request: 1, scope, path: slot.path().to_owned(), body: Typed::new("{}") };
        assert!(matches!(client.happened(request, &given()).first(), Some(Do::AppResult { result: AppResult::Invalid, .. })));
    }
}

#[test]
fn json_authorizes_the_upgrade_only_at_the_wire_and_cancels_it_in_stop() {
    let mut client = Client::default();
    start(&mut client, 10, true);
    let sample: Value = serde_json::from_slice(fixture!("open-driver.json")).unwrap();
    let call = |client: &mut Client, value: &Value| -> Value {
        serde_json::from_slice(&client.call_json(&serde_json::to_vec(value).unwrap())).unwrap()
    };
    let out = call(&mut client, &sample["configure"]);
    assert_eq!(out["line"]["effects"][0], sample["opening_effect"]);
    assert_eq!(out["live_supported"], true);
    assert!(!out.to_string().contains("authorization"));
    let sent = call(&mut client, &sample["check"]);
    assert_eq!(sent["waits"], true);
    assert_eq!(sent["line_send"], sample["grant"]);
    assert_eq!(call(&mut client, &sample["check"])["waits"], false);
    let stopped = call(&mut client, &json!({"stop":{}}));
    assert_eq!(stopped["line"]["effects"][0], sample["cancel_effect"]);
    assert_eq!(stopped["line"]["effects"][1]["show"]["status"], "disabled");
    assert_eq!(stopped["line"]["next_ms"], Value::Null);
}

#[test]
fn retry_is_jittered_capped_and_cancelled_at_grace() {
    let mut client = Client::default();
    let scope = start(&mut client, 10, true);
    let open = opening(&configure(&mut client, scope, false, 200_000));
    ready(&mut client, open, 1);
    let with_random = Given { random: Some(Random::new([0xff; 32])), ..given() };
    let mut time = 2;
    let mut current = open.line;
    for nominal in [1_000, 2_000, 4_000, 8_000, 16_000, 32_000, 60_000, 60_000] {
        client.line_happened(LineEvent::Closed { line: current }, time, &with_random);
        let due = client.line_look().reopen_at.unwrap();
        assert!((nominal * 3 / 4..nominal).contains(&(due - time)));
        assert!(!opens(&drive(&mut client, due - 1, LineEvent::Tick { scope })));
        let retry = opening(&drive(&mut client, due, LineEvent::Tick { scope }));
        assert!(matches!(client.waits_for_line(retry, due), Some(LineSend::Upgrade(_))));
        current = retry.line;
        time = due + 1;
    }
    let end = drive(&mut client, 200_000, LineEvent::Tick { scope });
    assert!(cancelled(&end, current));
    assert_eq!(end.next_ms, None);
}

#[test]
fn upgrade_refusals_follow_the_account_machine_and_end_a_reopen_series() {
    for refusal in [
        Refusal::NotSignedIn(NotSignedIn::SessionEnded),
        Refusal::NotAllowed(NotAllowed::Incompatible { speaks: Speaks::new(3, 4).unwrap() }),
    ] {
        let mut client = Client::default();
        let scope = start(&mut client, 10, true);
        let open = opening(&configure(&mut client, scope, false, u64::MAX));
        ready(&mut client, open, 1);
        drive(&mut client, 2, LineEvent::Closed { line: open.line });
        let retry = opening(&drive(&mut client, 1_002, LineEvent::Tick { scope }));
        assert!(matches!(client.waits_for_line(retry, 1_002), Some(LineSend::Upgrade(_))));
        let status = refusal.status();
        let body = AnswerBody::new(serde_json::to_vec(&Reply::<SignedOut>::Refused(refusal)).unwrap()).with_backend(Some(scope.backend));
        let update = drive(&mut client, 1_003, LineEvent::Rejected { line: retry.line, status, body });
        assert!(cancelled(&update, retry.line));
        assert_eq!(update.next_ms, None);
        if status == 401 {
            assert!(update.things.iter().any(|effect| matches!(effect, Do::Forget(Forget::Saved))));
            assert!(client.app_session().is_none());
        } else {
            assert!(!client.app_session().unwrap().verified);
        }
        assert!(!opens(&drive(&mut client, 90_000, LineEvent::Tick { scope })));
    }
}

#[test]
fn sharing_without_steering_uses_http_and_no_live_place() {
    let mut client = Client::default();
    let scope = start(&mut client, 10, true);
    let update = drive(&mut client, 0, LineEvent::Configure {
        scope, steering: false, sharing: true, eligible_until_ms: Some(u64::MAX), cursors: LineCursors::default(),
    });
    assert!(!opens(&update));
    assert_eq!(fetches(&update).len(), 3);
    assert_eq!(update.next_ms, Some(line::RECONCILE_MS));
    assert!(!opens(&drive(&mut client, 1, LineEvent::Reconnect { scope })));
}

#[test]
fn quiet_line_dies_on_the_boundary_before_its_pending_heartbeat_can_send() {
    let mut client = Client::default();
    let scope = start(&mut client, 10, true);
    let first = opening(&configure(&mut client, scope, false, u64::MAX));
    ready(&mut client, first, 1);
    let update = drive(&mut client, line::SILENCE_MS - 1, LineEvent::Tick { scope });
    let [LineEffect::Send { permit }] = update.effects[..] else { panic!("heartbeat") };
    assert!(client.line_is_live(first.line, line::SILENCE_MS));
    assert!(!client.line_is_live(first.line, 1 + line::SILENCE_MS));
    assert!(client.waits_for_line(permit, 1 + line::SILENCE_MS).is_none());
    let expired = text(&mut client, first.line, 1 + line::SILENCE_MS, HEARTBEAT);
    assert!(cancelled(&expired, first.line));
    assert_eq!(expired.next_ms, Some(1 + line::SILENCE_MS + line::REOPEN_FIRST_MS));
}

#[test]
fn every_unsent_peer_has_one_local_outcome_at_expiry_or_refusal() {
    let mut client = Client::default();
    let scope = start(&mut client, 10, true);
    let open = opening(&configure(&mut client, scope, false, u64::MAX));
    ready(&mut client, open, 1);
    let ClientFrame::Peer(peer) = ClientFrame::read(fixture!("peer-out.json")).unwrap() else { panic!("peer") };
    let reports_drop = |effect: &LineEffect| matches!(effect, LineEffect::Delivery { line, reply }
        if *line == open.line && reply.to == peer.to && reply.nonce == peer.nonce && reply.delivery == line::Delivery::NotDelivered);

    let first = drive(&mut client, 2, LineEvent::Peer { line: open.line, peer: peer.clone(), until_ms: None });
    let [LineEffect::Send { permit }] = first.effects[..] else { panic!("peer permit") };
    let due = 2 + line::SEND_WITHIN_MS;
    assert_eq!(first.next_ms, Some(due));
    assert!(drive(&mut client, due - 1, LineEvent::Tick { scope }).effects.is_empty());
    let expired = drive(&mut client, due, LineEvent::Tick { scope });
    assert!(expired.effects.iter().any(reports_drop));
    assert!(client.waits_for_line(permit, due).is_none());
    assert!(client.take_line_deliveries().is_empty());

    let second = drive(&mut client, due + 1, LineEvent::Peer { line: open.line, peer: peer.clone(), until_ms: None });
    let [LineEffect::Send { permit: refused }] = second.effects[..] else { panic!("peer permit") };
    let rejected_at = due + 1 + line::SEND_WITHIN_MS;
    assert!(client.waits_for_line(refused, rejected_at).is_none());
    assert!(client.waits_for_line(refused, rejected_at).is_none());
    let rejected = client.take_line_deliveries();
    assert_eq!(rejected.len(), 1);
    assert!(reports_drop(&rejected[0]));

    drive(&mut client, rejected_at, LineEvent::Closed { line: open.line });
    let stale = drive(&mut client, rejected_at, LineEvent::Peer { line: open.line, peer: peer.clone(), until_ms: None });
    assert_eq!(stale.effects.len(), 1);
    assert!(reports_drop(&stale.effects[0]));
}

#[test]
fn a_refused_upgrade_leaves_ordinary_nexus_reachability_alone() {
    let mut client = Client::default();
    let scope = start(&mut client, 10, true);
    let baseline = client.shown.clone().unwrap();
    assert!(matches!(client.live.as_ref().unwrap().reach, Reach::Up));
    let mut request = opening(&configure(&mut client, scope, false, u64::MAX));
    let proxy = (200, b"ordinary HTTP response".to_vec());
    let refusals = [Refusal::Malformed, Refusal::NotDealtWith].map(|refusal| {
        (refusal.status(), serde_json::to_vec(&Reply::<SignedOut>::Refused(refusal)).unwrap())
    });
    let mut at = 1;
    for (status, body) in [proxy].into_iter().chain(refusals) {
        assert!(matches!(client.waits_for_line(request, at), Some(LineSend::Upgrade(_))));
        let result = drive(&mut client, at + 1, LineEvent::Rejected { line: request.line, status, body: AnswerBody::new(body) });
        assert!(cancelled(&result, request.line));
        assert!(result.things.is_empty());
        // C27: asked for again. C28: a refusal that will not change by itself is shown
        // "unavailable" (its long back-off), a 503 "reopening"; the same words.
        let shown = if status >= 500 { LineStatus::Reopening } else { LineStatus::Unavailable };
        assert!(result.effects.iter().any(|effect| matches!(effect, LineEffect::Show { status, .. } if *status == shown)), "{status}");
        assert!(client.line_look().reopen_at.is_some());
        assert!(matches!(client.live.as_ref().unwrap().reach, Reach::Up));
        assert_eq!(client.shown.as_ref(), Some(&baseline));
        at += HELLO_FLOOR_MS;
        let reconnect = drive(&mut client, at, LineEvent::Reconnect { scope });
        request = if opens(&reconnect) { opening(&reconnect) } else {
            at = reconnect.next_ms.unwrap();
            opening(&drive(&mut client, at, LineEvent::Tick { scope }))
        };
    }
}

#[test]
fn a_running_session_can_gain_lose_and_regain_linking() {
    let mut client = Client::default();
    let scope = start(&mut client, 10, false);
    let initial = configure(&mut client, scope, true, u64::MAX);
    assert!(!opens(&initial) && fetches(&initial).is_empty());

    fn hello_ask(update: LineUpdate) -> u64 {
        let [Do::Ask(ask)] = update.things.as_slice() else { panic!("one verification ask: {:?}", update.things) };
        assert!(ask.url.ends_with(proto::HELLO) && ask.authorization.is_none());
        ask.id
    }
    let answer = |client: &mut Client, ask, at, has_live| {
        let mut has = vec![proto::HAS_ACCOUNTS];
        if has_live { has.push(proto::HAS_LIVE); }
        let hello = proto::Hello::new(Version::parse("0.1.0").unwrap(), scope.backend, SPEAKS, &has).unwrap();
        client.happened_with_line(Happened::Answered { ask, status: 200, body: AnswerBody::new(hello.to_json().into_bytes()) }, at, &given())
    };

    let ask = hello_ask(drive_raw(&mut client, 1, LineEvent::CheckHello { scope }));
    assert!(drive(&mut client, 2, LineEvent::CheckHello { scope }).things.is_empty());
    let gained = answer(&mut client, ask, 3, true);
    let permit = opening(&gained);
    assert_eq!(fetches(&gained).len(), 3);
    assert!(matches!(client.waits_for_line(permit, 4), Some(LineSend::Upgrade(_))));

    let refused = drive(&mut client, 5, LineEvent::Rejected { line: permit.line, status: 404, body: AnswerBody::new(Vec::new()) });
    assert!(cancelled(&refused, permit.line));
    assert!(refused.things.is_empty(), "an upgrade and sharing 404 share the budget");
    let reconcile = 1 + line::RECONCILE_MS;
    // A due reopen and the periodic capability check can both want a hello.
    // Neither gets a second slot while the other is out.
    let mut next_check = reconcile - 1;
    let mut due = drive_raw(&mut client, next_check, LineEvent::Tick { scope });
    if due.things.is_empty() {
        next_check = reconcile;
        due = drive_raw(&mut client, next_check, LineEvent::Tick { scope });
    }
    let lost = answer(&mut client, hello_ask(due), next_check + 2, false);
    assert!(lost.effects.iter().any(|effect| matches!(effect, LineEffect::Show { status: LineStatus::Unsupported, .. })));
    assert_eq!(lost.next_ms, None);
    let retry = drive(&mut client, next_check + 3, LineEvent::Refresh { scope });
    assert!(!opens(&retry) && fetches(&retry).is_empty());
    let idle = drive(&mut client, 2 * line::RECONCILE_MS, LineEvent::Tick { scope });
    assert!(idle.things.is_empty());
    assert_eq!(idle.next_ms, None);

    let waiting_at = 2 * line::RECONCILE_MS + 1;
    let waiting = LineEvent::SharingWaiting { scope, waiting: true };
    let started = drive(&mut client, waiting_at, waiting);
    let first_due = waiting_at + line::RECONCILE_MS;
    assert!(started.things.is_empty());
    assert_eq!(started.next_ms, Some(first_due));
    assert!(drive(&mut client, first_due - 1, LineEvent::Refresh { scope }).things.is_empty());
    let first_check = drive_raw(&mut client, first_due, LineEvent::Tick { scope });
    let second_due = first_due + line::RECONCILE_MS;
    assert_eq!(first_check.next_ms, Some(first_due + HELLO_WITHIN_MS + DISPATCH_ROOM_MS));
    let still_missing = answer(&mut client, hello_ask(first_check), first_due + 1, false);
    assert_eq!(still_missing.next_ms, Some(second_due));
    assert!(drive(&mut client, second_due - 1, LineEvent::Tick { scope }).things.is_empty());
    let ask = hello_ask(drive_raw(&mut client, second_due, LineEvent::Tick { scope }));
    let regained = answer(&mut client, ask, second_due + 1, true);
    assert_ne!(opening(&regained).line, permit.line);
    assert_eq!(fetches(&regained).len(), 3);
    assert_eq!(client.app_session().unwrap().scope, scope);
}

#[test]
fn only_an_idle_pc_with_steering_keeps_checking_for_linking_without_waiting_edits() {
    for (kind, steering, checks) in [(DeviceKind::Pc, true, true), (DeviceKind::Pc, false, false), (DeviceKind::Phone, true, false)] {
        let mut client = Client::default();
        let scope = start_as(&mut client, 10, false, kind);
        let answer = |client: &mut Client, ask, at, has: &[&str]| {
            let hello = proto::Hello::new(Version::parse("0.1.0").unwrap(), scope.backend, SPEAKS, has).unwrap();
            client.happened_with_line(Happened::Answered {
                ask, status: 200, body: AnswerBody::new(hello.to_json().into_bytes()),
            }, at, &given())
        };
        let unavailable = drive(&mut client, 0, LineEvent::Configure {
            scope, steering, sharing: false, eligible_until_ms: Some(u64::MAX), cursors: Default::default(),
        });
        assert_eq!(unavailable.next_ms, checks.then_some(line::RECONCILE_MS));
        assert!(drive(&mut client, line::RECONCILE_MS - 1, LineEvent::Tick { scope }).things.is_empty());
        let first = drive_raw(&mut client, line::RECONCILE_MS, LineEvent::Tick { scope });
        if !checks {
            assert!(first.things.is_empty());
            continue;
        }
        let [Do::Ask(ask)] = first.things.as_slice() else { panic!("one scoped hello") };
        let still_off = answer(&mut client, ask.id, line::RECONCILE_MS + 1, &[proto::HAS_ACCOUNTS]);
        assert_eq!(still_off.next_ms, Some(2 * line::RECONCILE_MS));
        let next = drive_raw(&mut client, 2 * line::RECONCILE_MS, LineEvent::Tick { scope });
        let [Do::Ask(ask)] = next.things.as_slice() else { panic!("one scoped hello") };
        let regained = answer(&mut client, ask.id, 2 * line::RECONCILE_MS + 1, &[proto::HAS_ACCOUNTS, proto::HAS_LIVE]);
        assert!(opens(&regained));
    }
}

#[test]
fn ordinary_hello_offline_and_network_calls_drive_status_and_the_next_wake() {
    let mut client = Client::default();
    let start = start_saved(&mut client, 10);
    let scope = client.app_session().unwrap().scope;
    let ask = start.iter().find_map(|effect| match effect {
        Do::Ask(ask) if ask.url.ends_with(proto::HELLO) => Some(ask.id),
        _ => None,
    }).unwrap();
    assert!(!opens(&configure(&mut client, scope, true, u64::MAX)));

    let hello = proto::Hello::new(Version::parse("0.41.1").unwrap(), scope.backend, SPEAKS, &[proto::HAS_ACCOUNTS, proto::HAS_LIVE]).unwrap();
    let verified = client.happened_with_line(Happened::Answered { ask, status: 200, body: AnswerBody::new(hello.to_json().into_bytes()) }, 20, &given());
    let first = opening(&verified);
    assert_eq!(verified.next_ms, Some(20 + line::OPEN_WITHIN_MS));
    assert_eq!(fetches(&verified).len(), 3);
    ready(&mut client, first, 21);

    let ordinary = |client: &mut Client, event: Value, at_ms: u64| -> Value {
        let call = json!({"happened":{"event":event,"at_ms":at_ms,"given":{"now_ms":0}}});
        serde_json::from_slice(&client.call_json(&serde_json::to_vec(&call).unwrap())).unwrap()
    };
    let offline = ordinary(&mut client, json!({"offline":true}), 30);
    assert_eq!(offline["line"]["effects"][0]["cancel"]["line"], json!(first.line));
    assert_eq!(offline["line"]["effects"][1]["show"]["status"], "offline");
    assert!(offline["line"]["next_ms"].is_null());
    assert!(!client.line_is_live(first.line, 30));

    // C37 (M3): after Offline, the hello first (no secret), then the line on its answer.
    let online = ordinary(&mut client, json!({"offline":false}), 1_020);
    assert!(online["line"]["effects"].as_array().unwrap().iter().all(|effect| effect.get("open").is_none()));
    let check = online["line"]["things"].as_array().or(online["do"].as_array()).unwrap().iter()
        .find_map(|thing| thing.get("ask").filter(|ask| ask["url"].as_str().unwrap().ends_with(proto::HELLO))).expect("the hello")["id"].as_u64().unwrap();
    let hello = proto::Hello::new(Version::parse("0.41.1").unwrap(), scope.backend, SPEAKS, &[proto::HAS_ACCOUNTS, proto::HAS_LIVE]).unwrap();
    let answered = client.happened_with_line(Happened::Answered { ask: check, status: 200, body: AnswerBody::new(hello.to_json().into_bytes()) }, 1_021, &given());
    let second = opening(&answered);
    assert_ne!(first.line, second.line);
    assert_eq!(answered.next_ms, Some(1_021 + line::OPEN_WITHIN_MS));
    assert_eq!(fetches(&answered).len(), 3);

    let down = client.happened_with_line(Happened::Network { up: false }, 1_030, &given());
    assert!(cancelled(&down, second.line));
    // Any previously sent HTTP request retains its finite collection deadline.
    assert_eq!(down.next_ms, Some(1_021 + CALL_WITHIN_MS + DISPATCH_ROOM_MS));
    // C37 (M3): the network back after a real loss: the hello first, the line on its answer.
    let up = client.happened_with_line(Happened::Network { up: true }, 2_021, &given());
    assert!(!opens(&up));
    let up = confirm(&mut client, 2_021, up);
    assert_ne!(opening(&up).line, second.line);
    assert_eq!(up.next_ms, Some(2_021 + line::OPEN_WITHIN_MS));
}

#[test]
fn sharing_only_refreshes_at_start_foreground_write_and_timer() {
    let mut client = Client::default();
    let scope = start(&mut client, 10, true);
    let initial = drive(&mut client, 0, LineEvent::Configure {
        scope, steering: false, sharing: true, eligible_until_ms: Some(u64::MAX), cursors: LineCursors::default(),
    });
    assert!(!opens(&initial));
    assert_eq!(fetches(&initial).len(), 3);
    for (_, fetch, _) in fetches(&initial) {
        fetched(&mut client, scope, 1, fetch, 2);
    }

    let foreground = drive(&mut client, 10, LineEvent::Refresh { scope });
    assert!(!opens(&foreground));
    let pages = fetches(&foreground);
    assert_eq!(pages.len(), 3);
    assert!(pages.iter().all(|(_, _, cursor)| *cursor == Some(2)));
    let own_write = drive(&mut client, 11, LineEvent::Refresh { scope });
    assert!(!opens(&own_write));
    assert!(fetches(&own_write).is_empty(), "each kind already has a read");
    for (kind, fetch, _) in pages {
        let next = fetches(&fetched(&mut client, scope, 12, fetch, 3));
        assert_eq!(next.len(), 1);
        assert_eq!((next[0].0, next[0].2), (kind, Some(3)));
        fetched(&mut client, scope, 13, next[0].1, 4);
    }

    let timer = drive(&mut client, line::RECONCILE_MS, LineEvent::Tick { scope });
    assert!(!opens(&timer));
    let reads = fetches(&timer);
    assert_eq!(reads.len(), 3);
    assert!(reads.iter().all(|(_, _, cursor)| *cursor == Some(4)));
}

#[test]
fn short_ready_lines_keep_backing_off_and_a_minute_ready_resets_it() {
    let mut client = Client::default();
    let scope = start(&mut client, 10, true);
    let mut permit = opening(&configure(&mut client, scope, false, u64::MAX));
    let mut now = 1;
    for delay in [1_000, 2_000, 4_000] {
        ready(&mut client, permit, now);
        let drop = drive(&mut client, now + 20, LineEvent::Closed { line: permit.line });
        assert!(cancelled(&drop, permit.line));
        assert_eq!(client.line_look().reopen_at, Some(now + 20 + delay));
        now = client.line_look().reopen_at.unwrap();
        permit = opening(&drive(&mut client, now, LineEvent::Tick { scope }));
    }

    ready(&mut client, permit, now);
    text(&mut client, permit.line, now + line::HEARTBEAT_MS, HEARTBEAT);
    let stable_drop = now + line::REOPEN_STABLE_MS;
    let drop = drive(&mut client, stable_drop, LineEvent::Closed { line: permit.line });
    assert_eq!(drop.next_ms, Some(stable_drop + line::REOPEN_FIRST_MS));
}

/// C25 (X6 fault 5), steer mode: after a long outage has grown the back-off, a line that comes
/// back and holds (here twenty seconds, as in the walk) resets it, so a later short drop is
/// followed by a reopen in about a second, not about a minute.
#[test]
fn a_line_that_came_back_and_held_resets_the_back_off() {
    let mut client = Client::default();
    let scope = start(&mut client, 10, true);
    let mut permit = opening(&configure(&mut client, scope, false, u64::MAX));
    let mut now = 1;
    // A long outage: the line drops at once, again and again, and the delay grows.
    for delay in [1_000, 2_000, 4_000, 8_000, 16_000, 32_000] {
        ready(&mut client, permit, now);
        drive(&mut client, now + 20, LineEvent::Closed { line: permit.line });
        assert_eq!(client.line_look().reopen_at, Some(now + 20 + delay));
        now = client.line_look().reopen_at.unwrap();
        permit = opening(&drive(&mut client, now, LineEvent::Tick { scope }));
    }
    // It comes back and holds twenty seconds, then a short cut.
    ready(&mut client, permit, now);
    let cut = now + 20_000;
    let drop = drive(&mut client, cut, LineEvent::Closed { line: permit.line });
    assert_eq!(drop.next_ms, Some(cut + line::REOPEN_FIRST_MS), "back in a second, not after the grown delay");
}

#[test]
fn membership_fences_a_departed_sender_before_the_player_consumes_places() {
    let mut client = Client::default();
    let scope = start(&mut client, 10, true);
    let permit = opening(&configure(&mut client, scope, false, u64::MAX));
    ready(&mut client, permit, 1);
    let place = line::PlaceId::from_bytes([2; 16]);
    let device = DeviceId::new(4).unwrap();
    assert!(client.line_has_peer(permit.line, place, device, 1));
    assert!(!client.line_has_peer(permit.line, place, DeviceId::new(3).unwrap(), 1));
    assert!(!client.line_has_peer(permit.line, line::PlaceId::from_bytes([1; 16]), DeviceId::new(3).unwrap(), 1));

    // The player has not consumed this output. Its pending turn can still ask core.
    let pending_places = text(&mut client, permit.line, 2, fixture!("places.json"));
    assert!(matches!(pending_places.effects.as_slice(), [LineEffect::Places { .. }]));
    assert!(client.line_is_live(permit.line, 2));
    assert!(!client.line_has_peer(permit.line, place, device, 2));

    drive(&mut client, 3, LineEvent::Closed { line: permit.line });
    let replacement = opening(&drive(&mut client, 1_003, LineEvent::Tick { scope }));
    ready(&mut client, replacement, 1_004);
    assert!(!client.line_has_peer(permit.line, place, device, 1_004));
    assert!(client.line_has_peer(replacement.line, place, device, 1_004));
}

#[test]
fn recent_reads_and_accepts_replacements_at_lower_watermarks() {
    let mut client = Client::default();
    let scope = start(&mut client, 10, true);
    let initial = configure(&mut client, scope, true, u64::MAX);
    for (_, fetch, _) in fetches(&initial) {
        assert!(fetches(&fetched(&mut client, scope, 1, fetch, 12)).is_empty());
    }

    // All three Ready values are lower. Only Recent treats them as a change.
    let open = opening(&initial);
    let next = ready(&mut client, open, 2);
    let [(Kind::Recent, fetch, Some(12))] = fetches(&next)[..] else { panic!("Recent catch-up") };
    assert!(fetches(&fetched(&mut client, scope, 3, fetch, 8)).is_empty());

    let same = br#"{"notice":{"kind":"recent","revision":8}}"#;
    assert!(fetches(&text(&mut client, open.line, 4, same)).is_empty());
    let lower = br#"{"notice":{"kind":"recent","revision":6}}"#;
    let next = text(&mut client, open.line, 5, lower);
    let [(Kind::Recent, fetch, Some(8))] = fetches(&next)[..] else { panic!("Recent notice catch-up") };
    assert!(fetches(&text(&mut client, open.line, 6, lower)).is_empty());
    assert!(fetches(&fetched(&mut client, scope, 7, fetch, 6)).is_empty());
    assert!(fetches(&text(&mut client, open.line, 8, lower)).is_empty());
}

#[test]
fn authenticated_session_end_before_ready_signs_out_only_the_current_line() {
    let mut client = Client::default();
    let scope = start(&mut client, 10, true);
    let permit = opening(&configure(&mut client, scope, true, 9_000));

    let premature = text(&mut client, permit.line, 1_000, END);
    assert!(premature.things.is_empty());
    assert!(client.app_session().is_some());

    upgrade(&mut client, permit, 1_001);
    let ended = text(&mut client, permit.line, 1_002, END);
    assert!(ended.things.iter().any(|step| matches!(step, Do::Forget(Forget::Saved))));
    assert!(ended.things.iter().any(|step| matches!(step, Do::Show(shown) if shown.sign_in.state == SignInState::ForcedOut)));
    assert!(client.app_session().is_none());
    assert!(text(&mut client, permit.line, 1_003, END).things.is_empty());
}

/// BA8: an ending over the live line, said by its last frame or to its opening, keeps the note
/// before what signing in left is forgotten, and wakes the app for nothing.
#[test]
fn an_ending_over_the_live_line_keeps_a_note_before_forgetting() {
    for refused in [false, true] {
        let mut client = Client::default();
        let scope = start(&mut client, 10, true);
        let permit = opening(&configure(&mut client, scope, true, 9_000));
        let ended = if refused {
            assert!(matches!(client.waits_for_line(permit, 1_001), Some(LineSend::Upgrade(_))));
            let refusal = Refusal::NotSignedIn(NotSignedIn::SessionEnded);
            let status = refusal.status();
            let body = AnswerBody::new(serde_json::to_vec(&Reply::<SignedOut>::Refused(refusal)).unwrap()).with_backend(Some(scope.backend));
            drive(&mut client, 1_002, LineEvent::Rejected { line: permit.line, status, body })
        } else {
            upgrade(&mut client, permit, 1_001);
            text(&mut client, permit.line, 1_002, END)
        };
        let keep_at = ended.things.iter().position(|thing| matches!(thing, Do::Keep(Keep::Note(_)))).expect("a note is kept");
        let forget_at = ended.things.iter().position(|thing| matches!(thing, Do::Forget(Forget::Saved))).unwrap();
        assert!(keep_at < forget_at, "refused {refused}");
        let Do::Keep(Keep::Note(note)) = &ended.things[keep_at] else { unreachable!() };
        assert_eq!((note.session(), note.made_ms), (30, given().now_ms), "refused {refused}");
        assert_eq!(ended.next_ms, None, "refused {refused}");
        assert!(client.app_session().is_none());
    }
}

#[path = "host_line_tests.rs"]
mod host_line_tests;

#[path = "reopen_tests.rs"]
mod reopen_tests;

#[path = "connect_shows_tests.rs"]
mod connect_shows_tests;

#[path = "recheck_tests.rs"]
mod recheck_tests;

/// C37: after the line is lost, its reopening first asks a hello (no secret) and opens only when
/// that names our backend, in the same step as the answer; a check that fails counts as the
/// opening's failure, on the same back-off; another backend: no opening at all.
#[test]
fn c37_a_lost_line_reopens_only_after_a_fresh_check() {
    let hello_in = |update: &LineUpdate| update.things.iter().find_map(|thing| match thing {
        Do::Ask(ask) if ask.url.ends_with(proto::HELLO) => Some((ask.id, ask.authorization.is_none())),
        _ => None,
    });
    let answer = |client: &mut Client, ask: u64, at: u64, backend: BackendId| {
        let hello = proto::Hello::new(Version::parse("0.41.1").unwrap(), backend, SPEAKS, &[proto::HAS_ACCOUNTS, proto::HAS_LIVE]).unwrap();
        client.happened_with_line(Happened::Answered { ask, status: 200, body: AnswerBody::new(hello.to_json().into_bytes()) }, at, &given())
    };
    let mut client = Client::default();
    let scope = start(&mut client, 10, true);
    let open = opening(&configure(&mut client, scope, false, u64::MAX));
    ready(&mut client, open, 1);
    drive_raw(&mut client, 2, LineEvent::Closed { line: open.line });
    let due = client.line_look().reopen_at.unwrap();
    // Due: the check, not the opening.
    let at_due = drive_raw(&mut client, due, LineEvent::Tick { scope });
    assert!(!opens(&at_due));
    let (check, plain) = hello_in(&at_due).expect("the check in the opening's place");
    assert!(plain, "the check carries nothing");
    assert!(client.line_look().checking);
    // The passed due time is not a wake while the check is out (C37's walk: the app's clock
    // spun on it).
    assert!(at_due.next_ms.is_none_or(|next| next > due), "{:?} at {due}", at_due.next_ms);
    assert!(drive_raw(&mut client, due + 1, LineEvent::Tick { scope }).next_ms.is_none_or(|next| next > due + 1));
    // Its failure: the opening's failure, on the line's back-off (as a failed open would be).
    client.happened_with_line(Happened::Failed { ask: check, failure: Failure { how: How::Connect, inside: None, permission: None } }, due + 5, &given());
    let next = client.line_look().reopen_at.expect("the back-off goes on");
    assert_eq!(next, due + 5 + 2 * line::REOPEN_FIRST_MS);
    // Next time: ours answers, and the line opens in that same step.
    let again = drive_raw(&mut client, next, LineEvent::Tick { scope });
    let (check, _) = hello_in(&again).expect("asked again");
    let confirmed = answer(&mut client, check, next + 3, scope.backend);
    assert!(opens(&confirmed), "opened on the answer: {:?}", confirmed.effects);

    // Another backend answers the check: no opening, now or later.
    let mut client = Client::default();
    let scope = start(&mut client, 10, true);
    let open = opening(&configure(&mut client, scope, false, u64::MAX));
    ready(&mut client, open, 1);
    drive_raw(&mut client, 2, LineEvent::Closed { line: open.line });
    let due = client.line_look().reopen_at.unwrap();
    let (check, _) = hello_in(&drive_raw(&mut client, due, LineEvent::Tick { scope })).unwrap();
    let other = answer(&mut client, check, due + 3, BackendId::from_bytes([0x5a; 16]));
    assert!(!opens(&other));
    for at in [due + 10_000, due + 120_000, due + 1_000_000] {
        assert!(!opens(&drive_raw(&mut client, at, LineEvent::Tick { scope })), "no opening to another server");
    }
}

/// C37 R5: a refusal that will not change by itself (C28) shows its reason in Connect at once
/// (an answer, not a loss: no hold), until the line opens again; the app's record gets its status
/// and whether it was the Nexus server's own refusal or something in front of it.
#[test]
fn c37_a_refused_line_says_so_in_connect_and_is_recorded() {
    let mut client = Client::default();
    let scope = start(&mut client, 10, true);
    let first = opening(&configure(&mut client, scope, false, u64::MAX));
    // A front's 403 page (Cloudflare, a proxy): not the server's own answer.
    assert!(client.waits_for_line(first, 5).is_some());
    drive(&mut client, 5, LineEvent::Rejected { line: first.line, status: 403, body: AnswerBody::new(b"<html>403 Forbidden</html>".to_vec()) });
    assert_eq!(client.connect_shows(false), ConnectShows::Reason(ConnectReason::Refused), "at once, not held");
    assert_eq!(ConnectReason::Refused.words(), "The linking connection was refused by your server or something in front of it. Nexus Music keeps trying, less often each time, up to every 15 minutes.");
    let refusal = client.line_refusal().unwrap();
    assert_eq!((refusal.status, refusal.from_server), (403, false));
    // It keeps trying: a reopen is scheduled; the retry is refused by the server itself.
    let due = client.line_look().reopen_at.expect("it keeps trying");
    let retry = opening(&drive(&mut client, due, LineEvent::Tick { scope }));
    assert_eq!(client.connect_shows(false), ConnectShows::Reason(ConnectReason::Refused), "said while the retry opens");
    assert!(client.waits_for_line(retry, due + 1).is_some());
    let ours = serde_json::to_vec(&Reply::<SignedOut>::Refused(Refusal::NotAllowed(account::NotAllowed::Denied))).unwrap();
    drive(&mut client, due + 1, LineEvent::Rejected { line: retry.line, status: 403, body: AnswerBody::new(ours) });
    let refusal2 = client.line_refusal().unwrap();
    assert_eq!((refusal2.status, refusal2.from_server, refusal2.serial), (403, true, refusal.serial + 1));
    // It opens again: the reason goes.
    let due = client.line_look().reopen_at.expect("still trying");
    let third = opening(&drive(&mut client, due, LineEvent::Tick { scope }));
    ready(&mut client, third, due + 1);
    assert_eq!(client.connect_shows(false), ConnectShows::Linking);
    // A 503 is not this kind: it is a loss, retried within a minute, and never this reason.
    drive(&mut client, due + 2, LineEvent::Closed { line: third.line });
    let next = client.line_look().reopen_at.unwrap();
    let fourth = opening(&drive(&mut client, next, LineEvent::Tick { scope }));
    assert!(client.waits_for_line(fourth, next + 1).is_some());
    drive(&mut client, next + 1, LineEvent::Rejected { line: fourth.line, status: 503, body: AnswerBody::new(Vec::new()) });
    assert_ne!(client.connect_shows(false), ConnectShows::Reason(ConnectReason::Refused));
    assert_eq!(client.line_refusal().unwrap().serial, refusal2.serial, "not recorded as a refusal");
    // It belongs to the session it was made under, and goes with it (the re-check's note).
    assert!(client.line_refusal().unwrap().scope.same_session(scope));
    client.happened(Happened::Pressed(Press::SignOut), &given());
    assert!(client.line_refusal().is_none(), "not given once signed out, nor to the next account");
}

/// C37 R4: switching Offline off is the person's act: the line opens at once, and the damping
/// of young losses from before is reset, so a line that then dies young is back in a second, not
/// after the old count's 2 to 60 seconds.
#[test]
fn offline_off_opens_the_line_at_once_with_the_damping_reset() {
    let mut client = Client::default();
    let scope = start(&mut client, 10, true);
    let mut permit = opening(&configure(&mut client, scope, false, u64::MAX));
    let mut at = 1;
    // Three lines that came back whole (Ready over 5 s) and died within the minute: damped.
    for _ in 0..3 {
        ready(&mut client, permit, at);
        at += line::REOPEN_SETTLED_MS + 1_000;
        drive(&mut client, at, LineEvent::Closed { line: permit.line });
        let due = client.line_look().reopen_at.unwrap();
        at = due;
        permit = opening(&drive(&mut client, at, LineEvent::Tick { scope }));
    }
    ready(&mut client, permit, at);
    // Offline on, then off: the line at once.
    at += 1_000;
    client.happened_with_line(Happened::Offline(true), at, &given());
    at += 2_000;
    // The hello at once (M3), no opening before its answer; the line the moment it answers.
    let back = client.happened_with_line(Happened::Offline(false), at, &given());
    assert!(!opens(&back), "no secret before the hello");
    assert!(back.things.iter().any(|thing| matches!(thing, Do::Ask(ask) if ask.url.ends_with(proto::HELLO) && ask.authorization.is_none())));
    let back = confirm(&mut client, at, back);
    let again = opening(&back);
    // It comes back whole and dies young: back in a second, as a first young loss is.
    ready(&mut client, again, at);
    at += line::REOPEN_SETTLED_MS + 1_000;
    drive(&mut client, at, LineEvent::Closed { line: again.line });
    let due = client.line_look().reopen_at.unwrap();
    assert!(due - at <= line::REOPEN_FIRST_MS, "the damping from before Offline is gone: {} ms", due - at);
}

/// C37 (the review's M4): the upgrade is checked against the hold as it is written: a call that
/// fails while the connection is being made owes a check, and the upgrade with the session does
/// not go.
#[test]
fn m4_a_failure_during_the_connect_stops_the_upgrade() {
    let mut client = Client::default();
    let scope = start(&mut client, 10, true);
    let permit = opening(&configure(&mut client, scope, false, u64::MAX));
    let list = a_call_out(&mut client);
    client.happened(Happened::Failed { ask: list, failure: Failure { how: How::Connect, inside: None, permission: None } }, &given());
    assert!(client.waits_for_line(permit, 5).is_none(), "no upgrade with the session after the failure");
}

/// C37 (the review's M3): after a real loss of the network (a sleep), a call carrying the
/// session waits for a fresh hello, as after a failure.
#[test]
fn m3_the_network_back_owes_a_check() {
    let mut client = Client::default();
    let _scope = start(&mut client, 10, true);
    assert!(client.active_confirmed(), "confirmed at the start");
    // The list the start asked is answered, so it can be asked again.
    let out = a_call_out(&mut client);
    client.happened(Happened::Answered { ask: out, status: 503, body: AnswerBody::new(Vec::new()) }, &given());
    let check = client.live.as_ref().unwrap().flight.iter().find(|flight| matches!(flight.what, Purpose::Verify { .. })).map(|flight| flight.id);
    let hello = proto::Hello::new(Version::parse("0.41.1").unwrap(), client.app_session().unwrap().scope.backend, SPEAKS, &[proto::HAS_ACCOUNTS, proto::HAS_LIVE]).unwrap();
    if let Some(check) = check {
        client.happened(Happened::Answered { ask: check, status: 200, body: AnswerBody::new(hello.to_json().into_bytes()) }, &given());
    }
    let origin = client.active_origin().unwrap().to_owned();
    let backend = client.app_session().unwrap().scope.backend;
    client.observed_hello(&origin, backend);
    client.happened(Happened::Network { up: false }, &given());
    client.happened(Happened::Network { up: true }, &given());
    assert!(!client.active_confirmed(), "a real loss of the network owes a check");
    let out = client.happened(Happened::Pressed(Press::OpenDevices), &given());
    assert!(!out.iter().any(|thing| matches!(thing, Do::Ask(ask) if ask.url.ends_with(account::LIST_DEVICES))), "held: {out:?}");
}

/// A call the client has out now (asking the devices list if none is).
fn a_call_out(client: &mut Client) -> u64 {
    let out = |client: &Client| client.live.as_ref().unwrap().flight.iter()
        .find(|flight| flight.held.is_none() && !matches!(flight.what, Purpose::Verify { .. } | Purpose::Hello(_))).map(|flight| flight.id);
    if let Some(id) = out(client) {
        return id;
    }
    client.happened(Happened::Pressed(Press::OpenDevices), &given());
    out(client).expect("a call out")
}

/// A long idle period owes a check before the first authenticated call.
#[test]
fn m3_after_a_sleep_the_first_press_waits_for_a_check() {
    let mut client = Client::default();
    let scope = start(&mut client, 10, true);
    let open = opening(&configure(&mut client, scope, false, u64::MAX));
    ready(&mut client, open, 1);
    // Whatever the start asked has ended, so the press below asks the list again.
    let out: Vec<u64> = client.live.as_ref().unwrap().flight.iter().map(|flight| flight.id).collect();
    for ask in out {
        client.happened_with_line(Happened::Failed { ask, failure: Failure { how: How::Connect, inside: None, permission: None } }, 2, &given());
    }
    let origin = client.active_origin().unwrap().to_owned();
    let backend = client.app_session().unwrap().scope.backend;
    client.observed_hello(&origin, backend);
    client.live.as_mut().unwrap().flight.clear();
    // Asleep for an hour: nothing at all happens. Then the person opens the devices list.
    let woke = 2 + 3_600_000;
    let out = client.happened_with_line(Happened::Pressed(Press::OpenDevices), woke, &given());
    assert!(!out.things.iter().any(|thing| matches!(thing, Do::Ask(ask) if ask.authorization.is_some())), "no session before the check: {:?}", out.things);
    assert!(out.things.iter().any(|thing| matches!(thing, Do::Ask(ask) if ask.url.ends_with(proto::HELLO))), "{:?} {:?}", out.things, client.live.as_ref().unwrap().flight.iter().map(|f| (f.id, f.held.is_some())).collect::<Vec<_>>());
}

#[test]
fn c49_an_ask_never_leaves_the_writer_after_its_request_deadline() {
    let mut client = Client::default();
    let scope = start(&mut client, 10, true);
    let open = opening(&configure(&mut client, scope, false, u64::MAX));
    ready(&mut client, open, 1);
    let ClientFrame::Peer(mut ask) = ClientFrame::read(fixture!("peer-out.json")).unwrap() else { panic!("peer") };
    let mut reply = ask.clone();
    reply.kind = line::PeerKind::Answer;
    for _ in 0..7 {
        let update = drive(&mut client, 2, LineEvent::Peer { line: open.line, peer: reply.clone(), until_ms: None });
        let [LineEffect::Send { permit }] = update.effects[..] else { panic!("ordinary credit") };
        assert!(matches!(client.waits_for_line(permit, 2), Some(LineSend::Text(_))));
    }
    ask.nonce = line::Nonce::from_bytes([99; 16]);
    let until = 12_003;
    let pending = drive(&mut client, 3, LineEvent::Peer { line: open.line, peer: ask.clone(), until_ms: Some(until) });
    assert!(pending.effects.is_empty());
    let mut expired = 0;
    for at in 4..=until + 500 {
        let input = if at % 143 == 4 {
            LineEvent::Peer { line: open.line, peer: reply.clone(), until_ms: None }
        } else {
            LineEvent::Tick { scope }
        };
        for effect in drive(&mut client, at, input).effects {
            match effect {
                LineEffect::Send { permit } => {
                    let Some(LineSend::Text(body)) = client.waits_for_line(permit, at) else { panic!("writer grant") };
                    let ClientFrame::Peer(frame) = ClientFrame::read(body.expose().as_bytes()).unwrap() else { panic!("peer") };
                    assert_eq!(frame.kind, line::PeerKind::Answer, "the Ask stayed behind queued replies");
                }
                LineEffect::Delivery { reply, .. } if reply.nonce == ask.nonce => {
                    assert_eq!(at, until);
                    expired += 1;
                }
                _ => {}
            }
        }
    }
    assert_eq!(expired, 1);
    let accepted = drive(&mut client, until + 501, LineEvent::Peer {
        line: open.line, peer: ask.clone(), until_ms: Some(until),
    });
    assert!(matches!(&accepted.effects[..], [LineEffect::Delivery { reply, .. }] if reply.nonce == ask.nonce));
}

#[test]
fn c49_the_ask_grant_preserves_the_frame_and_its_local_write_deadline() {
    let mut client = Client::default();
    let scope = start(&mut client, 10, true);
    let open = opening(&configure(&mut client, scope, false, u64::MAX));
    ready(&mut client, open, 1);
    let ClientFrame::Peer(ask) = ClientFrame::read(fixture!("peer-out.json")).unwrap() else { panic!("peer") };
    let update = drive(&mut client, 4, LineEvent::Peer {
        line: open.line, peer: ask.clone(), until_ms: Some(5),
    });
    let [LineEffect::Send { permit }] = update.effects[..] else { panic!("quiet line sends on the same turn"); };
    let grant = client.waits_for_line(permit, 4).unwrap();
    assert!(matches!(&grant, LineSend::Ask { write_by_ms: 5, .. }));
    let json = serde_json::to_value(&grant).unwrap();
    assert_eq!(json["text"], std::str::from_utf8(ClientFrame::Peer(ask).encode().unwrap().bytes()).unwrap());
    assert_eq!(json["write_by_ms"], 5);
}

fn real_state_payload(queue_number: u64, title: &str) -> line::Payload {
    use crate::link::message::{Against, At, LiveState, SPEAKS};
    let state = LiveState {
        speaks: SPEAKS,
        against: Against { at: At { generation: 1, minute: 0 }, queue_number },
        busy: false,
        playing: true,
        title: title.into(),
        artist: "Artist".into(),
        steering: String::new(),
        can_set_volume: true,
        full: None,
        queue: None,
        can_start: None,
        intends: None,
        clock: None,
        applied: None,
        player_applied: None,
    };
    let payload = state.payload().expect("valid LiveState");
    assert!(LiveState::read(&payload).is_some(), "must be a real decodable LiveState notice");
    payload
}

#[test]
fn c70_like_hint_and_real_playback_state_notice_both_go_with_state_first() {
    use crate::link::message::{LikeHint, LiveState};
    use line::{Nonce, PeerKind};

    let mut client = Client::default();
    let scope = start(&mut client, 10, true);
    let open = opening(&configure(&mut client, scope, false, u64::MAX));
    ready(&mut client, open, 1);
    let ClientFrame::Peer(ask) = ClientFrame::read(fixture!("peer-out.json")).unwrap() else { panic!("peer") };
    let input = |client: &mut Client, at, frame| drive(client, at, LineEvent::Peer { line: open.line, peer: frame, until_ms: None });

    // Fill the 7-frame window so subsequent frames queue unsent in `self.line.frames`.
    for _ in 0..7 {
        let effects = input(&mut client, 1_100, ask.clone());
        let [LineEffect::Send { permit }] = effects.effects[..] else { panic!("seven ordinary places") };
        client.waits_for_line(permit, 1_100).unwrap();
    }

    let state = |nonce: u8, queue_number: u64, title: &str| {
        let mut f = ask.clone();
        f.kind = PeerKind::State;
        f.number = None;
        f.nonce = Nonce::from_bytes([nonce; 16]);
        f.payload = real_state_payload(queue_number, title);
        f
    };
    let like = |nonce: u8, hint: LikeHint| {
        let mut f = ask.clone();
        f.kind = PeerKind::State;
        f.number = None;
        f.nonce = Nonce::from_bytes([nonce; 16]);
        f.payload = hint.payload().unwrap();
        f
    };

    // Order 1: real playback State notice first, then two Like hints -> State written first, merged Like second.
    let playback = state(10, 1, "Track One");
    let hint1 = like(11, LikeHint::Songs(vec!["a".into(), "b".into()]));
    let hint2 = like(12, LikeHint::Songs(vec!["b".into(), "c".into()]));
    for f in [playback.clone(), hint1, hint2] {
        assert!(input(&mut client, 1_101, f).effects.is_empty());
    }
    let mut sent = Vec::new();
    for at in [2_100, 2_243] {
        let released = drive(&mut client, at, LineEvent::Tick { scope });
        let [LineEffect::Send { permit }] = released.effects[..] else { panic!("expected one paced send at {at}") };
        let Some(LineSend::Text(body)) = client.waits_for_line(permit, at) else { panic!("text") };
        let ClientFrame::Peer(frame) = ClientFrame::read(body.expose().as_bytes()).unwrap() else { panic!("peer") };
        sent.push(frame);
    }
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0].nonce, playback.nonce, "real LiveState written first");
    assert_eq!(LiveState::read(&sent[0].payload).unwrap().title, "Track One");
    assert_eq!(LikeHint::read(&sent[1].payload), Some(LikeHint::Songs(vec!["a".into(), "b".into(), "c".into()])));
    assert!(drive(&mut client, 2_400, LineEvent::Tick { scope }).effects.is_empty());

    // Order 2 (hostile ordering b): Like staged FIRST, then real playback State before writer's next turn -> State written FIRST.
    for _ in 0..5 {
        let effects = input(&mut client, 2_400, ask.clone());
        let [LineEffect::Send { permit }] = effects.effects[..] else { panic!("fill window") };
        client.waits_for_line(permit, 2_400).unwrap();
    }
    let h_a = like(21, LikeHint::Songs(vec!["s1".into(), "s2".into(), "s3".into()]));
    let h_b = like(22, LikeHint::Songs(vec!["s4".into(), "s5".into()]));
    let playback2 = state(23, 2, "Track Two");
    for f in [h_a, h_b, playback2.clone()] {
        assert!(input(&mut client, 2_401, f).effects.is_empty());
    }
    let mut sent2 = Vec::new();
    for at in [3_400, 3_543] {
        let released = drive(&mut client, at, LineEvent::Tick { scope });
        let [LineEffect::Send { permit }] = released.effects[..] else { panic!("expected paced send at {at}") };
        let Some(LineSend::Text(body)) = client.waits_for_line(permit, at) else { panic!("text") };
        let ClientFrame::Peer(frame) = ClientFrame::read(body.expose().as_bytes()).unwrap() else { panic!("peer") };
        sent2.push(frame);
    }
    assert_eq!(sent2[0].nonce, playback2.nonce, "State must beat earlier-staged Like");
    assert_eq!(LiveState::read(&sent2[0].payload).unwrap().title, "Track Two");
    assert_eq!(LikeHint::read(&sent2[1].payload), Some(LikeHint::All), "merged Like written strictly after State");
}

#[test]
fn c70_staging_half_full_of_state_notices_drops_like_quietly_and_writes_states_in_order() {
    use crate::link::message::{LikeHint, LiveState};
    use line::{Nonce, PeerKind, PlaceId};

    let mut client = Client::default();
    let scope = start(&mut client, 10, true);
    let open = opening(&configure(&mut client, scope, false, u64::MAX));
    // Ready frame with self (1) plus 9 distinct peers (2..=10) so State notices to distinct peers do not coalesce.
    let mut places = vec![json!({"place": "01010101010101010101010101010101", "device": 3, "name": "Self", "kind": "phone", "speaks": [2, 2]})];
    for p in 2u8..=10 {
        places.push(json!({"place": format!("{p:02x}").repeat(16), "device": u64::from(p) + 10, "name": format!("Peer {p}"), "kind": "pc", "speaks": [2, 2]}));
    }
    let ready_json = json!({"ready": {"place": "01010101010101010101010101010101", "places": places, "revisions": {"record": 4, "queue": 2, "recent": 8}}});
    upgrade(&mut client, open, 1);
    text(&mut client, open.line, 1, ready_json.to_string().as_bytes());

    let ClientFrame::Peer(ask) = ClientFrame::read(fixture!("peer-out.json")).unwrap() else { panic!("peer") };
    let input = |client: &mut Client, at, frame| drive(client, at, LineEvent::Peer { line: open.line, peer: frame, until_ms: None });

    // Fill the 7-frame window so subsequent frames enter staging.
    for _ in 0..7 {
        let effects = input(&mut client, 1_100, ask.clone());
        let [LineEffect::Send { permit }] = effects.effects[..] else { panic!("fill window") };
        client.waits_for_line(permit, 1_100).unwrap();
    }

    let make_state = |peer: u8, queue_number: u64| {
        let mut f = ask.clone();
        f.to = PlaceId::from_bytes([peer; 16]);
        f.kind = PeerKind::State;
        f.number = None;
        f.nonce = Nonce::from_bytes([peer; 16]);
        f.payload = real_state_payload(queue_number, &format!("State {peer}"));
        f
    };

    // Stage 7 real State notices (half of the 15-slot ordinary staging budget).
    for peer in 2u8..=8 {
        assert!(input(&mut client, 1_101, make_state(peer, u64::from(peer))).effects.is_empty());
    }
    // Hostile ordering (a): Like arrives at half full -> dropped quietly (no Delivery::NotDelivered).
    let mut like_frame = ask.clone();
    like_frame.to = PlaceId::from_bytes([9; 16]);
    like_frame.kind = PeerKind::State;
    like_frame.number = None;
    like_frame.nonce = Nonce::from_bytes([99; 16]);
    like_frame.payload = LikeHint::Songs(vec!["s1".into()]).payload().unwrap();
    let dropped = input(&mut client, 1_101, like_frame);
    assert!(dropped.effects.is_empty(), "dropped Like must be quiet (no NotDelivered)");

    // One more real State notice arrives -> still admitted (staging is under full cap).
    assert!(input(&mut client, 1_101, make_state(9, 9)).effects.is_empty());

    // Drain every staged frame: all 8 State notices written in order, zero Like frames.
    let mut titles = Vec::new();
    let mut at = 2_100;
    for _ in 0..10 {
        let released = drive(&mut client, at, LineEvent::Tick { scope });
        for effect in released.effects {
            if let LineEffect::Send { permit } = effect {
                let Some(LineSend::Text(body)) = client.waits_for_line(permit, at) else { panic!("text") };
                let ClientFrame::Peer(frame) = ClientFrame::read(body.expose().as_bytes()).unwrap() else { panic!("peer") };
                assert_eq!(LikeHint::read(&frame.payload), None, "Like must have been dropped");
                titles.push(LiveState::read(&frame.payload).unwrap().title);
            }
        }
        at += 200;
    }
    assert_eq!(titles, (2..=9).map(|p| format!("State {p}")).collect::<Vec<_>>());
}

#[test]
fn staging_keeps_playlist_hint_strictly_after_state_and_independent_of_like_hint() {
    use crate::link::message::{LikeHint, LiveState, PlaylistHint};
    use line::{Nonce, PeerKind};

    let mut client = Client::default();
    let scope = start(&mut client, 10, true);
    let open = opening(&configure(&mut client, scope, false, u64::MAX));
    upgrade(&mut client, open, 1);
    text(&mut client, open.line, 1, fixture!("ready.json"));

    let ClientFrame::Peer(ask) = ClientFrame::read(fixture!("peer-out.json")).unwrap() else { panic!("peer") };
    let input = |client: &mut Client, at, frame| drive(client, at, LineEvent::Peer { line: open.line, peer: frame, until_ms: None });

    for _ in 0..7 {
        let effects = input(&mut client, 1_100, ask.clone());
        let [LineEffect::Send { permit }] = effects.effects[..] else { panic!("fill window") };
        client.waits_for_line(permit, 1_100).unwrap();
    }

    let make = |nonce: u8, payload| {
        let mut f = ask.clone();
        f.kind = PeerKind::State;
        f.number = None;
        f.nonce = Nonce::from_bytes([nonce; 16]);
        f.payload = payload;
        f
    };

    // Stage two playlist hints (should coalesce), one like hint (must stay separate), then a real State notice.
    assert!(input(&mut client, 1_101, make(11, PlaylistHint::Ids(vec!["p1".into(), "p2".into()]).payload().unwrap())).effects.is_empty());
    assert!(input(&mut client, 1_101, make(12, LikeHint::Songs(vec!["s1".into()]).payload().unwrap())).effects.is_empty());
    assert!(input(&mut client, 1_101, make(13, PlaylistHint::Ids(vec!["p2".into(), "p3".into()]).payload().unwrap())).effects.is_empty());
    assert!(input(&mut client, 1_101, make(14, real_state_payload(4, "Playing"))).effects.is_empty());

    let mut sent = Vec::new();
    for step in 0..5 {
        let at = 2_100 + step * 200;
        for effect in drive(&mut client, at, LineEvent::Tick { scope }).effects {
            if let LineEffect::Send { permit } = effect {
                let Some(LineSend::Text(body)) = client.waits_for_line(permit, at) else { panic!("text") };
                let ClientFrame::Peer(frame) = ClientFrame::read(body.expose().as_bytes()).unwrap() else { panic!("peer") };
                sent.push(frame);
            }
        }
    }
    assert_eq!(sent.len(), 3, "State + LikeHint + coalesced PlaylistHint must all survive independently");
    assert_eq!(LiveState::read(&sent[0].payload).map(|s| s.title), Some("Playing".into()), "State written strictly first");
    assert_eq!(LikeHint::read(&sent[1].payload), Some(LikeHint::Songs(vec!["s1".into()])), "LikeHint strictly before PlaylistHint");
    assert_eq!(
        PlaylistHint::read(&sent[2].payload),
        Some(PlaylistHint::Ids(vec!["p1".into(), "p2".into(), "p3".into()])),
        "coalesced PlaylistHint strictly last"
    );
}

#[test]
fn staging_drops_playlist_hint_silently_when_half_full() {
    use crate::link::message::{LiveState, PlaylistHint};
    use line::{Nonce, PeerKind, PlaceId};

    let mut client = Client::default();
    let scope = start(&mut client, 10, true);
    let open = opening(&configure(&mut client, scope, false, u64::MAX));
    let mut places = vec![json!({"place": "01010101010101010101010101010101", "device": 3, "name": "Self", "kind": "phone", "speaks": [2, 2]})];
    for p in 2u8..=10 {
        places.push(json!({"place": format!("{p:02x}").repeat(16), "device": u64::from(p) + 10, "name": format!("Peer {p}"), "kind": "pc", "speaks": [2, 2]}));
    }
    let ready_json = json!({"ready": {"place": "01010101010101010101010101010101", "places": places, "revisions": {"record": 4, "queue": 2, "recent": 8}}});
    upgrade(&mut client, open, 1);
    text(&mut client, open.line, 1, ready_json.to_string().as_bytes());

    let ClientFrame::Peer(ask) = ClientFrame::read(fixture!("peer-out.json")).unwrap() else { panic!("peer") };
    let input = |client: &mut Client, at, frame| drive(client, at, LineEvent::Peer { line: open.line, peer: frame, until_ms: None });

    for _ in 0..7 {
        let effects = input(&mut client, 1_100, ask.clone());
        let [LineEffect::Send { permit }] = effects.effects[..] else { panic!("fill window") };
        client.waits_for_line(permit, 1_100).unwrap();
    }
    let make_state = |peer: u8| {
        let mut f = ask.clone();
        f.to = PlaceId::from_bytes([peer; 16]);
        f.kind = PeerKind::State;
        f.number = None;
        f.nonce = Nonce::from_bytes([peer; 16]);
        f.payload = real_state_payload(u64::from(peer), &format!("State {peer}"));
        f
    };
    for peer in 2u8..=8 {
        assert!(input(&mut client, 1_101, make_state(peer)).effects.is_empty());
    }
    let mut pl_frame = ask.clone();
    pl_frame.to = PlaceId::from_bytes([9; 16]);
    pl_frame.kind = PeerKind::State;
    pl_frame.number = None;
    pl_frame.nonce = Nonce::from_bytes([88; 16]);
    pl_frame.payload = PlaylistHint::Ids(vec!["p1".into()]).payload().unwrap();
    assert!(input(&mut client, 1_101, pl_frame).effects.is_empty(), "dropped PlaylistHint must be quiet");
    assert!(input(&mut client, 1_101, make_state(9)).effects.is_empty());

    let mut titles = Vec::new();
    for step in 0..10 {
        let at = 2_100 + step * 200;
        for effect in drive(&mut client, at, LineEvent::Tick { scope }).effects {
            if let LineEffect::Send { permit } = effect {
                let Some(LineSend::Text(body)) = client.waits_for_line(permit, at) else { panic!("text") };
                let ClientFrame::Peer(frame) = ClientFrame::read(body.expose().as_bytes()).unwrap() else { panic!("peer") };
                assert_eq!(PlaylistHint::read(&frame.payload), None, "PlaylistHint must have been dropped");
                titles.push(LiveState::read(&frame.payload).unwrap().title);
            }
        }
    }
    assert_eq!(titles, (2..=9).map(|p| format!("State {p}")).collect::<Vec<_>>());
}
