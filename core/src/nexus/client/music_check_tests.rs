//! P89 oracles: schedule table, hard rate bounds, recovery, fences, and hostile orders.

use super::*;
use crate::nexus::account::{
    Device, DeviceId, MusicAddress, MusicLogin, MusicLoginResult, MusicSalt, MusicToken, Name,
    Receipt, Reply, Session, SessionId, SignOutNote, SignOutSecret, Stamp, StampTag,
};
use crate::nexus::proto::Hello;

const NEXUS: &str = "https://nexus.example.org";
const MUSIC: &str = "https://music.example.org/navidrome";
const START_MS: u64 = 1_800_000_000_000;

fn backend() -> BackendId { BackendId::from_bytes([7; 16]) }
fn account_id() -> AccountId { AccountId::new(21).unwrap() }
fn given(now_ms: u64) -> Given { Given { now_ms, local_offset_minutes: 600, random: Some(Random::new([0x42; 32])) } }

fn login(count: u64) -> MusicLogin {
    MusicLogin {
        address: MusicAddress::new(MUSIC).unwrap(),
        name: Name::new("wren").unwrap(),
        salt: MusicSalt::from_random([0x51; 32]),
        token: MusicToken::from_bytes([0xa0 | (count as u8 & 0x0f); 16]),
        count,
    }
}

fn kept_signed_in(count: u64) -> Kept {
    Kept {
        device_secret: Some(DeviceKey { secret: DeviceSecret::from_bytes([0xd5; 32]), backend_id: Some(backend().to_hex()) }),
        saved: Some(Saved {
            nexus: NEXUS.to_owned(),
            backend_id: backend().to_hex(),
            account: account_id(),
            email: "wren@example.org".to_owned(),
            name: "Wren".to_owned(),
            device: 3,
            restore: 1,
            life: 1,
            change: 1,
            notice: None,
            notice_version: 1,
            prior_notice_version: 0,
            session: Some(Session::from_bytes([0x5e; 32])),
            sign_out: Some(SignOutNote { session: SessionId::new(70).unwrap(), secret: SignOutSecret::from_bytes([0x50; 32]) }),
            music: Some(login(count)),
        }),
        ..Kept::default()
    }
}

fn music_reply(count: u64) -> Vec<u8> {
    let receipt = Receipt {
        stamp: Stamp { backend: backend(), restore: 1, account: account_id(), life: 1, change: 1, tag: StampTag::from_bytes([1; 32]) },
        music_login_count: count,
    };
    serde_json::to_vec(&Reply::Done { result: MusicLoginResult::Login(login(count)), receipt }).unwrap()
}

fn devices_reply(count: u64) -> Vec<u8> {
    let receipt = Receipt {
        stamp: Stamp { backend: backend(), restore: 1, account: account_id(), life: 1, change: 1, tag: StampTag::from_bytes([1; 32]) },
        music_login_count: count,
    };
    let dev = Device {
        id: DeviceId::new(3).unwrap(),
        name: Name::new("Phone").unwrap(),
        kind: DeviceKind::Phone,
        app_version: Version { major: 0, minor: 41, patch: 0 },
        last_seen_ms: START_MS,
        session: SessionId::new(70),
        this_device: true,
    };
    serde_json::to_vec(&Reply::Done { result: account::DevicePage::new(vec![dev], false).unwrap(), receipt }).unwrap()
}

fn check_music_effects(things: &[Do]) -> Vec<(u64, u64)> {
    things.iter().filter_map(|t| match t {
        Do::CheckMusic { count, generation } => Some((*count, *generation)),
        _ => None,
    }).collect()
}

fn hand_logins(things: &[Do]) -> Vec<u64> {
    things.iter().filter_map(|t| match t {
        Do::Hand(Hand::Login { login, .. }) => Some(login.count),
        _ => None,
    }).collect()
}

/// Start a verified signed-in Phone client at `t0`, optionally already in use.
fn start_verified(count: u64, in_use: bool) -> (Client, u64, u64) {
    start_verified_as(DeviceKind::Phone, count, in_use)
}

/// The same, as a device of this kind.
fn start_verified_as(kind: DeviceKind, count: u64, in_use: bool) -> (Client, u64, u64) {
    let mut client = Client::default();
    let app = App { version: Version { major: 0, minor: 41, patch: 0 }, kind, device_name: Name::new("Phone").unwrap() };
    let u0 = client.start_with_line_at(app, kept_signed_in(count), START_MS, &given(START_MS));
    let generation = u0.things.iter().find_map(|t| match t { Do::Hand(Hand::Login { generation, .. }) => Some(*generation), _ => None }).unwrap();
    let hello_id = u0.things.iter().find_map(|t| match t { Do::Ask(a) if a.url.ends_with(proto::HELLO) => Some(a.id), _ => None }).unwrap();
    let hello_body = Hello::new(Version { major: 0, minor: 2, patch: 0 }, backend(), SPEAKS, &["accounts"]).unwrap().to_json().into_bytes();
    let u1 = client.happened_with_line(Happened::Answered { ask: hello_id, status: 200, body: AnswerBody::new(hello_body) }, START_MS + 10, &given(START_MS + 10));
    if let Some(dev_id) = u1.things.iter().find_map(|t| match t { Do::Ask(a) if a.url.ends_with(account::LIST_DEVICES) => Some(a.id), _ => None }) {
        client.happened_with_line(Happened::Answered { ask: dev_id, status: 200, body: AnswerBody::new(devices_reply(count)) }, START_MS + 20, &given(START_MS + 20));
    }
    let mut now = START_MS + 100;
    if in_use {
        client.happened_with_line(Happened::InUse(true), now, &given(now));
        now += 10;
    }
    (client, generation, now)
}

/// Refuse `count` and answer the backend renewal with the same `count` (NoNewer).
fn refuse_and_settle_no_newer(client: &mut Client, count: u64, generation: u64, now: &mut u64) -> LineUpdate {
    let u = client.happened_with_line(Happened::MusicRefused { count, generation: generation }, *now, &given(*now));
    let ask_id = u.things.iter().find_map(|t| match t { Do::Ask(a) if a.url.ends_with(account::MUSIC_LOGIN) => Some(a.id), _ => None }).unwrap();
    *now += 50;
    client.happened_with_line(Happened::Answered { ask: ask_id, status: 200, body: AnswerBody::new(music_reply(count)) }, *now, &given(*now))
}

#[test]
fn p89_schedule_table_and_hard_bounds() {
    let table = [
        (0u8, 30_000u64),
        (1, 60_000),
        (2, 120_000),
        (3, 300_000),
        (4, 300_000),
        (255, 300_000),
    ];
    for (refusals, expected) in table {
        assert_eq!(music_check_delay_ms(refusals), expected, "refusals={refusals}");
        assert!(music_check_delay_ms(refusals) >= MUSIC_CHECK_FLOOR_MS, "never under 30s");
    }
    // Hard bound over adversarial rapid foreground/background toggles every 5 s for 10 minutes:
    // never more than 1 check per 30 s!
    let (mut client, generation, mut now) = start_verified(4, true);
    refuse_and_settle_no_newer(&mut client, 4, generation, &mut now);
    let mut fired_at = Vec::new();
    for step in 0..120 {
        now += 5_000;
        let ev = if step % 2 == 0 { Happened::InUse(false) } else { Happened::InUse(true) };
        let u = client.happened_with_line(ev, now, &given(now));
        if !check_music_effects(&u.things).is_empty() {
            fired_at.push(now);
            now += 100;
            client.happened_with_line(Happened::MusicChecked { count: 4, generation: generation, outcome: MusicCheckOutcome::Refused }, now, &given(now));
        }
    }
    assert!(fired_at.len() >= 5, "should fire checks while active: {fired_at:?}");
    for pair in fired_at.windows(2) {
        assert!(pair[1] - pair[0] >= MUSIC_CHECK_FLOOR_MS, "violated 30s floor: {pair:?}");
    }
}

#[test]
fn p89_one_40_no_newer_check_at_30s_accepted_clears_and_hands_login() {
    let (mut client, generation, mut now) = start_verified(4, true);
    let settled = refuse_and_settle_no_newer(&mut client, 4, generation, &mut now);
    let settled_at = now;
    assert!(check_music_effects(&settled.things).is_empty(), "no check before 30s");
    assert_eq!(settled.next_ms, Some(settled_at + 30_000));

    // At 29_999 ms: still no check
    let early = client.happened_with_line(Happened::Wake, settled_at + 29_999, &given(settled_at + 29_999));
    assert!(check_music_effects(&early.things).is_empty());

    // At 30_000 ms: one CheckMusic emitted
    let at_30 = settled_at + 30_000;
    let due = client.happened_with_line(Happened::Wake, at_30, &given(at_30));
    assert_eq!(check_music_effects(&due.things), vec![(4, generation)]);
    assert_eq!(due.next_ms, None, "no wake while check in flight");

    // Accepted -> clears refused & music_state, hands held login via Hand::Login
    let done = client.happened_with_line(
        Happened::MusicChecked { count: 4, generation: generation, outcome: MusicCheckOutcome::Accepted },
        at_30 + 200,
        &given(at_30 + 200),
    );
    assert_eq!(hand_logins(&done.things), vec![4]);
    let shown = done.things.iter().find_map(|t| match t { Do::Show(s) => Some(s), _ => None }).unwrap();
    assert!(shown.car.is_none() && shown.music.is_none(), "refusal words cleared: {shown:?}");
    assert_eq!(done.next_ms, None);
}

#[test]
fn p89_four_refusals_follow_30_60_120_300_300_and_steady_state_hour_bound() {
    let (mut client, generation, mut now) = start_verified(4, true);
    let settled = refuse_and_settle_no_newer(&mut client, 4, generation, &mut now);
    let mut expected_due = now + 30_000;
    assert_eq!(settled.next_ms, Some(expected_due));

    for expected_next_wait in [60_000u64, 120_000, 300_000, 300_000, 300_000] {
        now = expected_due;
        let wake = client.happened_with_line(Happened::Wake, now, &given(now));
        assert_eq!(check_music_effects(&wake.things), vec![(4, generation)]);
        now += 100;
        let res = client.happened_with_line(Happened::MusicChecked { count: 4, generation: generation, outcome: MusicCheckOutcome::Refused }, now, &given(now));
        expected_due = now + expected_next_wait;
        assert_eq!(res.next_ms, Some(expected_due), "next wait should be {expected_next_wait}");
    }

    // Hostile order #5: playing downloaded album locked for an hour (3_600_000 ms) with really wrong password:
    // exact schedule count over 1 hour from fresh refusal = 30s, +60s(90s), +120s(210s), +300s(510s..3510s) = 14 checks!
    let (mut c2, g2, mut t) = start_verified(4, true);
    let u = refuse_and_settle_no_newer(&mut c2, 4, g2, &mut t);
    let t_start = t;
    let mut next = u.next_ms;
    let mut times = Vec::new();
    while let Some(due) = next.filter(|&d| d <= t_start + 3_600_000) {
        let w = c2.happened_with_line(Happened::Wake, due, &given(due));
        assert_eq!(check_music_effects(&w.things), vec![(4, g2)]);
        times.push(due - t_start);
        let r = c2.happened_with_line(Happened::MusicChecked { count: 4, generation: g2, outcome: MusicCheckOutcome::Refused }, due, &given(due));
        next = r.next_ms;
    }
    assert_eq!(times, vec![30_000, 90_000, 210_000, 510_000, 810_000, 1_110_000, 1_410_000, 1_710_000, 2_010_000, 2_310_000, 2_610_000, 2_910_000, 3_210_000, 3_510_000]);
    for pair in times[3..].windows(2) {
        assert_eq!(pair[1] - pair[0], 300_000, "steady state strictly 300s");
    }
}

#[test]
fn p89_no_answer_repeats_same_step_after_30s() {
    let (mut client, generation, mut now) = start_verified(4, true);
    let u = refuse_and_settle_no_newer(&mut client, 4, generation, &mut now);
    // Check 1 -> Refused (now at step 1: 60s)
    now = u.next_ms.unwrap();
    client.happened_with_line(Happened::Wake, now, &given(now));
    let r1 = client.happened_with_line(Happened::MusicChecked { count: 4, generation: generation, outcome: MusicCheckOutcome::Refused }, now, &given(now));
    assert_eq!(r1.next_ms, Some(now + 60_000));

    // Check 2 -> NoAnswer: same step again after 30s!
    now = r1.next_ms.unwrap();
    client.happened_with_line(Happened::Wake, now, &given(now));
    let na = client.happened_with_line(Happened::MusicChecked { count: 4, generation: generation, outcome: MusicCheckOutcome::NoAnswer }, now, &given(now));
    assert_eq!(na.next_ms, Some(now + 30_000), "NoAnswer retries after 30s");

    // Retry -> Refused: advances from step 1 -> step 2 (120s), NOT 300s!
    now = na.next_ms.unwrap();
    let w = client.happened_with_line(Happened::Wake, now, &given(now));
    assert_eq!(check_music_effects(&w.things), vec![(4, generation)]);
    let r2 = client.happened_with_line(Happened::MusicChecked { count: 4, generation: generation, outcome: MusicCheckOutcome::Refused }, now, &given(now));
    assert_eq!(r2.next_ms, Some(now + 120_000), "NoAnswer did not advance refusal step");
}

#[test]
fn p89_inactive_zero_checks_over_hour_then_in_use_checks_at_once() {
    let (mut client, generation, mut now) = start_verified(4, false);
    let settled = refuse_and_settle_no_newer(&mut client, 4, generation, &mut now);
    assert_eq!(settled.next_ms, None, "inactive: no wake scheduled");

    // Advance 1 hour with ticks and wakes: ZERO checks
    for _ in 0..60 {
        now += 60_000;
        let u = client.happened_with_line(Happened::Tick, now, &given(now));
        assert!(check_music_effects(&u.things).is_empty());
        assert_eq!(u.next_ms, None);
    }

    // Become active (front / car / playing): check fires AT ONCE
    let active = client.happened_with_line(Happened::InUse(true), now, &given(now));
    assert_eq!(check_music_effects(&active.things), vec![(4, generation)]);
}

#[test]
fn p89_offline_mode_zero_checks_and_windows_unanswered_is_safe() {
    let (mut client, generation, mut now) = start_verified(4, true);
    client.happened_with_line(Happened::Offline(true), now, &given(now));
    now += 10;
    let u = client.happened_with_line(Happened::MusicRefused { count: 4, generation: generation }, now, &given(now));
    assert!(check_music_effects(&u.things).is_empty());
    assert_eq!(u.next_ms, None);
    for _ in 0..10 {
        now += 60_000;
        let t = client.happened_with_line(Happened::Tick, now, &given(now));
        assert!(check_music_effects(&t.things).is_empty());
        assert_eq!(t.next_ms, None);
    }

    // Windows safety: CheckMusic emitted and never answered -> stays refused, never spins or emits a second check
    let (mut win, g, mut t) = start_verified(4, true);
    let s = refuse_and_settle_no_newer(&mut win, 4, g, &mut t);
    t = s.next_ms.unwrap();
    let w1 = win.happened_with_line(Happened::Wake, t, &given(t));
    assert_eq!(check_music_effects(&w1.things), vec![(4, g)]);
    assert_eq!(w1.next_ms, None);
    for _ in 0..10 {
        t += 300_000;
        let w = win.happened_with_line(Happened::Wake, t, &given(t));
        assert!(check_music_effects(&w.things).is_empty(), "never emits second check while unanswered");
        assert_eq!(w.next_ms, None);
    }
}

#[test]
fn p89_fences_old_generation_old_count_sign_out_second_40_newer_login_and_hostile_orders() {
    // 1. Two 40s from two in-flight requests -> one refusal, one schedule; second 40 while check out -> ignored
    let (mut client, generation, mut now) = start_verified(4, true);
    let u1 = client.happened_with_line(Happened::MusicRefused { count: 4, generation: generation }, now, &given(now));
    let u2 = client.happened_with_line(Happened::MusicRefused { count: 4, generation: generation }, now + 5, &given(now + 5));
    assert!(u2.things.is_empty(), "second 40 produces no second refusal or schedule");
    let ask = u1.things.iter().find_map(|t| match t { Do::Ask(a) if a.url.ends_with(account::MUSIC_LOGIN) => Some(a.id), _ => None }).unwrap();
    now += 50;
    let settled = client.happened_with_line(Happened::Answered { ask, status: 200, body: AnswerBody::new(music_reply(4)) }, now, &given(now));
    now = settled.next_ms.unwrap();
    let w = client.happened_with_line(Happened::Wake, now, &given(now));
    assert_eq!(check_music_effects(&w.things), vec![(4, generation)]);
    // Second 40 while check is out: no effect
    let dup = client.happened_with_line(Happened::MusicRefused { count: 4, generation: generation }, now + 10, &given(now + 10));
    assert!(dup.things.is_empty());

    // Old generation & old count dropped
    let bad_gen = client.happened_with_line(Happened::MusicChecked { count: 4, generation: generation + 99, outcome: MusicCheckOutcome::Accepted }, now + 20, &given(now + 20));
    assert!(hand_logins(&bad_gen.things).is_empty());
    let bad_cnt = client.happened_with_line(Happened::MusicChecked { count: 3, generation: generation, outcome: MusicCheckOutcome::Accepted }, now + 30, &given(now + 30));
    assert!(hand_logins(&bad_cnt.things).is_empty());

    // Hostile order: car connects (InUse false->true) at the exact instant check ends with Refused -> waits 30s floor, no immediate double-fire
    client.happened_with_line(Happened::InUse(false), now + 40, &given(now + 40));
    let end_at = now + 50;
    let refused = client.happened_with_line(Happened::MusicChecked { count: 4, generation: generation, outcome: MusicCheckOutcome::Refused }, end_at, &given(end_at));
    assert_eq!(refused.next_ms, None);
    let car_on = client.happened_with_line(Happened::InUse(true), end_at, &given(end_at));
    assert!(check_music_effects(&car_on.things).is_empty(), "car connecting at check end respects 30s floor");
    assert_eq!(car_on.next_ms, Some(end_at + 30_000));

    // Sign-out with a check out -> nothing applied when late Accepted arrives
    now = car_on.next_ms.unwrap();
    let w2 = client.happened_with_line(Happened::Wake, now, &given(now));
    assert_eq!(check_music_effects(&w2.things), vec![(4, generation)]);
    client.happened_with_line(Happened::Pressed(Press::SignOut), now + 10, &given(now + 10));
    let late = client.happened_with_line(Happened::MusicChecked { count: 4, generation: generation, outcome: MusicCheckOutcome::Accepted }, now + 20, &given(now + 20));
    assert!(hand_logins(&late.things).is_empty());

    // Newer login from backend while a check is out -> newer login wins, check's 40/Accepted is dropped!
    let (mut c3, g3, mut t3) = start_verified(4, true);
    let s3 = refuse_and_settle_no_newer(&mut c3, 4, g3, &mut t3);
    t3 = s3.next_ms.unwrap();
    let w3 = c3.happened_with_line(Happened::Wake, t3, &given(t3));
    assert_eq!(check_music_effects(&w3.things), vec![(4, g3)]);
    // Network returns -> backend renewal returns count=5 while check for count=4 is still out!
    t3 += 10;
    let net = c3.happened_with_line(Happened::Network { up: true }, t3, &given(t3));
    let renew_ask = net.things.iter().find_map(|t| match t { Do::Ask(a) if a.url.ends_with(account::MUSIC_LOGIN) => Some(a.id), _ => None }).unwrap();
    if let Some(dev_ask) = net.things.iter().find_map(|t| match t { Do::Ask(a) if a.url.ends_with(account::LIST_DEVICES) => Some(a.id), _ => None }) {
        c3.happened_with_line(Happened::Answered { ask: dev_ask, status: 200, body: AnswerBody::new(devices_reply(4)) }, t3 + 5, &given(t3 + 5));
    }
    t3 += 10;
    let newer = c3.happened_with_line(Happened::Answered { ask: renew_ask, status: 200, body: AnswerBody::new(music_reply(5)) }, t3, &given(t3));
    assert_eq!(hand_logins(&newer.things), vec![5], "newer login handed immediately");
    assert_eq!(c3.music_check_due(), None);
    assert_eq!(newer.next_ms, None);
    // Late Refused from old check for count=4 is dropped
    let late_ref = c3.happened_with_line(Happened::MusicChecked { count: 4, generation: g3, outcome: MusicCheckOutcome::Refused }, t3 + 10, &given(t3 + 10));
    assert!(late_ref.things.is_empty() && late_ref.next_ms.is_none());

    // Hostile order: process frozen behind another app with a check out -> on thaw, Wake / InUse does NOT emit a second check;
    // the in-flight check settles first (NoAnswer on broken socket), then next check runs after 30s floor.
    let (mut c5, g5, mut t5) = start_verified(4, true);
    let s5 = refuse_and_settle_no_newer(&mut c5, 4, g5, &mut t5);
    t5 = s5.next_ms.unwrap();
    let w5 = c5.happened_with_line(Happened::Wake, t5, &given(t5));
    assert_eq!(check_music_effects(&w5.things), vec![(4, g5)]);
    // Frozen for 15 minutes while check is out, then thawed with Wake + InUse(true)
    t5 += 900_000;
    assert!(check_music_effects(&c5.happened_with_line(Happened::Wake, t5, &given(t5)).things).is_empty());
    assert!(check_music_effects(&c5.happened_with_line(Happened::InUse(true), t5 + 1, &given(t5 + 1)).things).is_empty());
    // Thawed socket reports NoAnswer -> schedules retry 30s later (same step)
    let thaw_na = c5.happened_with_line(Happened::MusicChecked { count: 4, generation: g5, outcome: MusicCheckOutcome::NoAnswer }, t5 + 50, &given(t5 + 50));
    assert_eq!(c5.music_check_due(), Some(t5 + 50 + 30_000));
    assert_eq!(thaw_na.next_ms, Some(t5 + 50 + 30_000));

    // JSON wire round-trip for phone JNI bridge
    let (mut c4, g4, mut t4) = start_verified(4, true);
    let s4 = refuse_and_settle_no_newer(&mut c4, 4, g4, &mut t4);
    t4 = s4.next_ms.unwrap();
    let wake_json = serde_json::json!({"happened":{"event":{"wake":{}},"given":{"now_ms":t4,"local_offset_minutes":600},"at_ms":t4}});
    let out_bytes = c4.call_json(wake_json.to_string().as_bytes());
    let out_val: serde_json::Value = serde_json::from_slice(&out_bytes).unwrap();
    assert_eq!(out_val["do"].as_array().unwrap().iter().filter(|d| d.get("check_music").is_some()).count(), 1);
    let checked_json = serde_json::json!({"happened":{"event":{"music_checked":{"count":4,"generation":g4,"outcome":"accepted"}},"given":{"now_ms":t4+50,"local_offset_minutes":600},"at_ms":t4+50}});
    let out2: serde_json::Value = serde_json::from_slice(&c4.call_json(checked_json.to_string().as_bytes())).unwrap();
    assert!(out2["do"].as_array().unwrap().iter().any(|d| d.get("hand").and_then(|h| h.get("login")).is_some()));
}

fn attention(client: &Client) -> bool { client.shown.as_ref().is_some_and(|s| s.music_needs_attention) }
fn music_words(client: &Client) -> Option<String> { client.shown.as_ref().and_then(|s| s.music.clone()) }
fn press_now(client: &mut Client, now: u64) -> Vec<(u64, u64)> {
    check_music_effects(&client.happened_with_line(Happened::Pressed(Press::CheckMusicNow), now, &given(now)).things)
}

/// C80: "Ask whoever runs your server" is raised only once core's own check of that login
/// came back refused: never for a false refusal that clears at the first check, never while
/// no check can run. Settings -> Account's words come at once, as before.
#[test]
fn c80_no_newer_raises_the_notice_only_after_cores_own_check_is_refused() {
    let (mut client, generation, mut now) = start_verified(4, true);
    let settled = refuse_and_settle_no_newer(&mut client, 4, generation, &mut now);
    let no_newer = music_words(&client).expect("the words come at once");
    assert!(no_newer.contains("Ask whoever runs your server"), "{no_newer}");
    assert!(!attention(&client), "not before core's own check");
    now = settled.next_ms.unwrap();
    client.happened_with_line(Happened::Wake, now, &given(now));
    assert!(!attention(&client), "not while the check is out");
    client.happened_with_line(Happened::MusicChecked { count: 4, generation, outcome: MusicCheckOutcome::Accepted }, now + 200, &given(now + 200));
    assert!(!attention(&client) && music_words(&client).is_none(), "a false refusal never raised it");

    let (mut client, generation, mut now) = start_verified(4, true);
    let settled = refuse_and_settle_no_newer(&mut client, 4, generation, &mut now);
    now = settled.next_ms.unwrap();
    client.happened_with_line(Happened::Wake, now, &given(now));
    let na = client.happened_with_line(Happened::MusicChecked { count: 4, generation, outcome: MusicCheckOutcome::NoAnswer }, now, &given(now));
    assert!(!attention(&client), "no answer is not a refusal");
    now = na.next_ms.unwrap();
    client.happened_with_line(Happened::Wake, now, &given(now));
    let refused = client.happened_with_line(Happened::MusicChecked { count: 4, generation, outcome: MusicCheckOutcome::Refused }, now, &given(now));
    assert!(attention(&client), "core's own check refused: raised");
    assert_eq!(music_words(&client), Some(no_newer), "the same words");
    now = refused.next_ms.unwrap();
    client.happened_with_line(Happened::Wake, now, &given(now));
    assert!(attention(&client), "stays on while the next check is out");
    client.happened_with_line(Happened::MusicChecked { count: 4, generation, outcome: MusicCheckOutcome::Refused }, now, &given(now));
    assert!(attention(&client), "and after it");

    let (mut client, generation, mut now) = start_verified(4, false);
    refuse_and_settle_no_newer(&mut client, 4, generation, &mut now);
    for _ in 0..60 {
        now += 60_000;
        client.happened_with_line(Happened::Tick, now, &given(now));
    }
    assert!(!attention(&client) && music_words(&client).is_some(), "no check could run: not raised");

    // The other states that raise it do so at once, as before: no music sign-in set yet.
    let (mut client, generation, mut now) = start_verified(4, true);
    let u = client.happened_with_line(Happened::MusicRefused { count: 4, generation }, now, &given(now));
    let ask = u.things.iter().find_map(|t| match t { Do::Ask(a) if a.url.ends_with(account::MUSIC_LOGIN) => Some(a.id), _ => None }).unwrap();
    let receipt = Receipt { stamp: Stamp { backend: backend(), restore: 1, account: account_id(), life: 1, change: 1, tag: StampTag::from_bytes([1; 32]) }, music_login_count: 4 };
    let none_set = serde_json::to_vec(&Reply::Done { result: MusicLoginResult::NoneSetYet, receipt }).unwrap();
    now += 50;
    client.happened_with_line(Happened::Answered { ask, status: 200, body: AnswerBody::new(none_set) }, now, &given(now));
    assert!(attention(&client), "no sign-in set: at once");
}

/// C80: the flag reaches the phone with what core shows.
#[test]
fn c80_the_notice_flag_is_sent_to_the_phone() {
    let (mut client, generation, mut now) = start_verified(4, true);
    let settled = refuse_and_settle_no_newer(&mut client, 4, generation, &mut now);
    now = settled.next_ms.unwrap();
    client.happened_with_line(Happened::Wake, now, &given(now));
    let input = serde_json::json!({"happened":{"event":{"music_checked":{"count":4,"generation":generation,"outcome":"refused"}},"given":{"now_ms":now,"local_offset_minutes":600},"at_ms":now}});
    let out: serde_json::Value = serde_json::from_slice(&client.call_json(input.to_string().as_bytes())).unwrap();
    let shown = out["do"].as_array().unwrap().iter().find_map(|d| d.get("show")).expect("shown again");
    assert_eq!(shown["music_needs_attention"], serde_json::json!(true), "{shown}");
}

/// C80: "Try again" checks now, under core's own limit: never two checks of any kind within
/// 30 s, only for a login set aside, never Offline, never with one out. A press that cannot
/// check gives no `CheckMusic`; one that can is the schedule's next step.
#[test]
fn c80_check_now_is_one_check_under_cores_limit() {
    let (mut client, generation, mut now) = start_verified(4, true);
    assert!(press_now(&mut client, now).is_empty(), "nothing set aside");
    let u = client.happened_with_line(Happened::MusicRefused { count: 4, generation }, now, &given(now));
    assert!(press_now(&mut client, now + 10).is_empty(), "still asking the Nexus server for a newer one");
    let ask = u.things.iter().find_map(|t| match t { Do::Ask(a) if a.url.ends_with(account::MUSIC_LOGIN) => Some(a.id), _ => None }).unwrap();
    now += 50;
    let settled = client.happened_with_line(Happened::Answered { ask, status: 200, body: AnswerBody::new(music_reply(4)) }, now, &given(now));
    let first = settled.next_ms.unwrap();
    assert!(press_now(&mut client, first - 1).is_empty(), "within 30 s of the refusal");
    assert_eq!(press_now(&mut client, first), vec![(4, generation)], "30 s on: checked now");
    assert!(press_now(&mut client, first + 5).is_empty(), "one out already");
    assert!(check_music_effects(&client.happened_with_line(Happened::Wake, first + 10, &given(first + 10)).things).is_empty(), "and no scheduled one beside it");
    now = first + 300;
    let r = client.happened_with_line(Happened::MusicChecked { count: 4, generation, outcome: MusicCheckOutcome::Refused }, now, &given(now));
    assert!(attention(&client), "a pressed check refused is core's own check refused");
    assert_eq!(r.next_ms, Some(now + 60_000), "the pressed check was the schedule's first step");
    assert!(press_now(&mut client, now + 29_999).is_empty(), "within 30 s of the last answer");
    now += 30_000;
    assert_eq!(press_now(&mut client, now), vec![(4, generation)], "before the scheduled one");
    now += 100;
    let r = client.happened_with_line(Happened::MusicChecked { count: 4, generation, outcome: MusicCheckOutcome::Refused }, now, &given(now));
    assert_eq!(r.next_ms, Some(now + 120_000), "the next step, from the pressed check's answer");
    client.happened_with_line(Happened::Offline(true), now + 30_000, &given(now + 30_000));
    assert!(press_now(&mut client, now + 31_000).is_empty(), "never Offline");
    let back = client.happened_with_line(Happened::Offline(false), now + 32_000, &given(now + 32_000));
    assert_eq!(check_music_effects(&back.things), vec![(4, generation)], "Offline off: the schedule's check at once, as before");
    now += 32_000;
    assert!(press_now(&mut client, now + 1_000).is_empty(), "one out already");
    let done = client.happened_with_line(Happened::MusicChecked { count: 4, generation, outcome: MusicCheckOutcome::Accepted }, now + 100, &given(now + 100));
    assert_eq!(hand_logins(&done.things), vec![4]);
    assert!(press_now(&mut client, now + 60_000).is_empty(), "taken back: nothing set aside");

    // Pressed every second for ten minutes, the app in and out of use: never two checks within 30 s.
    let (mut client, generation, mut now) = start_verified(4, true);
    refuse_and_settle_no_newer(&mut client, 4, generation, &mut now);
    let mut fired = Vec::new();
    for step in 0..600u64 {
        now += 1_000;
        let mut out = client.happened_with_line(Happened::InUse(step % 7 != 0), now, &given(now)).things;
        out.extend(client.happened_with_line(Happened::Pressed(Press::CheckMusicNow), now, &given(now)).things);
        if !check_music_effects(&out).is_empty() {
            fired.push(now);
            client.happened_with_line(Happened::MusicChecked { count: 4, generation, outcome: MusicCheckOutcome::Refused }, now, &given(now));
        }
    }
    assert!(fired.len() >= 15, "{fired:?}");
    assert!(fired.windows(2).all(|pair| pair[1] - pair[0] >= MUSIC_CHECK_FLOOR_MS), "{fired:?}");

    // The phone's press, by JSON: the answer holds the check when one went out.
    let (mut client, generation, mut now) = start_verified(4, true);
    let settled = refuse_and_settle_no_newer(&mut client, 4, generation, &mut now);
    let at = settled.next_ms.unwrap();
    let press = |client: &mut Client, at: u64| -> usize {
        let input = serde_json::json!({"happened":{"event":{"pressed":{"check_music_now":{}}},"given":{"now_ms":at,"local_offset_minutes":600},"at_ms":at}});
        let out: serde_json::Value = serde_json::from_slice(&client.call_json(input.to_string().as_bytes())).unwrap();
        out["do"].as_array().unwrap().iter().filter(|d| d.get("check_music").is_some()).count()
    };
    assert_eq!(press(&mut client, at - 1_000), 0);
    assert_eq!(press(&mut client, at), 1);
}

/// C82, the reader's second account in item 3 of 11 Dec: "after seeing the notice, lose Wi-Fi,
/// let the first renewal after reconnection fail, then let a retry return the same count: the
/// notice goes off and on again with the same words". On the phone it does: the network coming
/// back (`Network { up }`) renews a login the backend had nothing newer for, once more (6.3 step
/// 5). The Windows app never sends `Network`: a change of network path, or a wake from sleep, is
/// `TransportChanged`, which never renews it, so with the backend unreachable and then back the
/// notice stays on with the same words, and nothing could tell it twice.
#[test]
fn c82_only_the_network_coming_back_turns_the_no_newer_notice_off_and_on() {
    /// How the backend answers: not at all, or as it does (a music login: the same count, or
    /// for the first one asked, `fail_music`, not at all).
    struct Backend { up: bool, fail_music: bool, music_asks: usize }
    type Seen = Vec<(bool, Option<String>)>;
    fn drive(client: &mut Client, things: Vec<Do>, now: u64, server: &mut Backend, seen: &mut Seen) {
        let unreached = |ask| Happened::Failed { ask, failure: Failure { how: How::Connect, inside: None, permission: None } };
        let mut asks: Vec<Ask> = things.into_iter().filter_map(|t| match t { Do::Ask(a) => Some(a), _ => None }).collect();
        while let Some(a) = asks.pop() {
            let event = if !server.up {
                unreached(a.id)
            } else if a.url.ends_with(proto::HELLO) {
                let body = Hello::new(Version { major: 0, minor: 2, patch: 0 }, backend(), SPEAKS, &["accounts"]).unwrap().to_json().into_bytes();
                Happened::Answered { ask: a.id, status: 200, body: AnswerBody::new(body) }
            } else if a.url.ends_with(account::LIST_DEVICES) {
                Happened::Answered { ask: a.id, status: 200, body: AnswerBody::new(devices_reply(4)) }
            } else if a.url.ends_with(account::MUSIC_LOGIN) {
                server.music_asks += 1;
                if std::mem::take(&mut server.fail_music) {
                    unreached(a.id)
                } else {
                    Happened::Answered { ask: a.id, status: 200, body: AnswerBody::new(music_reply(4)) }
                }
            } else {
                unreached(a.id)
            };
            let u = client.happened_with_line(event, now, &given(now));
            seen.push((attention(client), music_words(client)));
            asks.extend(u.things.into_iter().filter_map(|t| match t { Do::Ask(a) => Some(a), _ => None }));
        }
    }
    fn raised(kind: DeviceKind) -> (Client, String, u64) {
        let (mut client, generation, mut now) = start_verified_as(kind, 4, true);
        let settled = refuse_and_settle_no_newer(&mut client, 4, generation, &mut now);
        now = settled.next_ms.unwrap();
        client.happened_with_line(Happened::Wake, now, &given(now));
        client.happened_with_line(Happened::MusicChecked { count: 4, generation, outcome: MusicCheckOutcome::Refused }, now, &given(now));
        assert!(attention(&client), "core's own check refused: raised");
        let words = music_words(&client).unwrap();
        (client, words, now)
    }
    /// The network goes for five minutes (nothing reaches the backend), with `gone` and `back`
    /// told as the device tells them, then comes back, the first renewal failing if one is
    /// asked; five minutes more.
    fn walk(kind: DeviceKind, gone: Happened, back: Happened) -> (String, Seen, usize) {
        let (mut client, no_newer, mut now) = raised(kind);
        let mut seen = vec![(attention(&client), music_words(&client))];
        let mut backend = Backend { up: false, fail_music: true, music_asks: 0 };
        let u = client.happened_with_line(gone, now, &given(now));
        drive(&mut client, u.things, now, &mut backend, &mut seen);
        for _ in 0..30 {
            now += 10_000;
            let u = client.happened_with_line(Happened::Tick, now, &given(now));
            drive(&mut client, u.things, now, &mut backend, &mut seen);
        }
        backend.up = true;
        now += 1_000;
        let u = client.happened_with_line(back, now, &given(now));
        drive(&mut client, u.things, now, &mut backend, &mut seen);
        for _ in 0..30 {
            now += 10_000;
            let u = client.happened_with_line(Happened::Tick, now, &given(now));
            drive(&mut client, u.things, now, &mut backend, &mut seen);
            if backend.music_asks == 1 {
                // The phone's retry: the network seen up again.
                let u = client.happened_with_line(Happened::Network { up: true }, now, &given(now));
                drive(&mut client, u.things, now, &mut backend, &mut seen);
            }
        }
        (no_newer, seen, backend.music_asks)
    }

    // The phone: off with other words, then on again with the same ones.
    let (no_newer, seen, asks) = walk(DeviceKind::Phone, Happened::Network { up: false }, Happened::Network { up: true });
    assert_eq!(asks, 2, "renewed once more as the network came back, and once again after that failed");
    let off = seen.iter().position(|(on, words)| !on && words.as_deref() != Some(no_newer.as_str())).expect("off, with other words");
    assert!(seen[off..].iter().any(|(on, words)| *on && words.as_deref() == Some(no_newer.as_str())), "then on again, the same words: {seen:?}");

    // Windows: the same network change is a change of path, then another.
    let (no_newer, seen, asks) = walk(DeviceKind::Pc, Happened::TransportChanged, Happened::TransportChanged);
    assert_eq!(asks, 0, "a login the backend had nothing newer for is not renewed again on Windows");
    assert!(seen.iter().all(|(on, words)| *on && words.as_deref() == Some(no_newer.as_str())), "the notice stays on, with the same words: {seen:?}");
}
