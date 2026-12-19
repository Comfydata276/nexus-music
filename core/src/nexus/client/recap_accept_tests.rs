//! C53: Accept on the recap notice after a cut call. A cut call clears the server's
//! confirmation and leaves its backend seen; the press must still end in something the person
//! sees, ask the server at once, and switch nothing without the server's yes, for that account,
//! that sign-in, that life and the notice status that was on screen, once.

use super::*;
use super::super::recap_recording::RECAP_HOLD_MS;

fn failed(ask: u64) -> Happened {
    Happened::Failed { ask, failure: Failure { how: How::Timeout, inside: None, permission: None } }
}

fn answered(ask: u64, (status, body): (u16, Vec<u8>)) -> Happened {
    Happened::Answered { ask, status, body: AnswerBody::new(body) }
}

fn accept() -> Happened {
    Happened::Recap(RecapInput::Accept)
}

/// The notice's status as the server gives it, for `who` in `life`.
fn notice_for(version: u64, who: AccountId, life: u64) -> (u16, Vec<u8>) {
    done(ev::recap::NoticeStatus { version, account_full: false }, receipt_full(backend(), who, 1, life, 4))
}

/// The recap notice asks in `out`: (id, carries an Accept).
fn notice_asks(out: &[Do]) -> Vec<(u64, bool)> {
    asks(out).into_iter().filter(|ask| ask.url.ends_with(ev::recap::NOTICE_PATH)).map(|ask| {
        let request: ev::recap::NoticeRequest = account::read(ask.body.as_ref().unwrap().expose().as_bytes()).unwrap();
        (ask.id, request.version.is_some())
    }).collect()
}

fn accepts(out: &[Do]) -> usize {
    notice_asks(out).iter().filter(|(_, accept)| *accept).count()
}

fn check(out: &[Do]) -> u64 {
    let found = notice_asks(out);
    assert!(matches!(found.as_slice(), [(_, false)]), "one check of the notice's status, no Accept: {found:?}");
    found[0].0
}

impl Rig {
    /// As the apps drive core: on the line's clock, `ms` after the last.
    fn after(&mut self, ms: u64, event: Happened) -> Vec<Do> {
        self.now += ms;
        self.happen_lined(event)
    }

    fn view(&self) -> RecapStatus {
        self.client.recap_status().expect("the notice's status")
    }
}

/// The notice's status answered (`version`), the server confirmed, 20 s on. From here the rig
/// answers nothing by itself.
fn offered(version: u64) -> Rig {
    offered_skewed(version, 0)
}

/// `offered`, the wall clock `wall_skew` ms from the line's throughout.
fn offered_skewed(version: u64, wall_skew: i64) -> Rig {
    let mut rig = Rig::new(DeviceKind::Pc);
    rig.wall_skew = wall_skew;
    // The line's clock and the rig's together from the start, as the apps drive core.
    rig.client.advance_line_clock(rig.now);
    let start = rig.start(Kept { saved: Some(saved(4)), device_secret: Some(our_key()), ..Kept::default() });
    rig.happen(Happened::Recap(RecapInput::Enable));
    let out = rig.reply(ask_to(&start, proto::HELLO).id, recap_hello());
    let notice = ask_to(&out, ev::recap::NOTICE_PATH).id;
    if let Some(devices) = asks(&out).iter().find(|ask| ask.url.ends_with(account::LIST_DEVICES)).map(|ask| ask.id) {
        rig.reply(devices, devices_body(4, vec![this_device()]));
    }
    rig.reply(notice, recap_notice(version, 1));
    assert!(rig.client.live.as_ref().unwrap().flight.is_empty(), "nothing left out");
    // Past C32's 15 s since the start's own check.
    rig.now = rig.now.max(rig.client.line_clock()) + 20_000;
    rig.confirm = false;
    rig
}

/// The notice offered (the account's status 0), then a call cut: the server's confirmation is
/// gone and its backend is still the one seen. From here the rig answers nothing by itself.
fn cut() -> Rig {
    let mut rig = offered(0);
    assert!(rig.view().notice.is_some());
    let refresh = rig.after(1_000, Happened::Recap(RecapInput::Refresh));
    let refresh = check(&refresh);
    let out = rig.after(1_000, failed(refresh));
    assert_eq!(asks_to(&out, proto::HELLO), 0, "nothing asks the server by itself here");
    assert!(!rig.client.active_confirmed() && rig.client.seen(NEXUS) == Some(backend()));
    rig
}

/// Rules 1, 2 and 4: after a cut call, Accept asks the server at once and says "Accepting…";
/// with the server still away the dialog says so and the next press asks again (within 15 s
/// of the last ask); nothing is accepted during the cut; the server back, the Accept goes once.
/// Red before C53: the press asked nothing (`accept_recap_notice` returned without authority,
/// and the waiting press returned for a backend seen).
#[test]
fn accept_after_a_cut_call_asks_at_once_says_so_and_goes_once_the_server_is_back() {
    let mut rig = cut();
    let mut sent = 0;
    let out = rig.after(1_000, accept());
    sent += accepts(&out);
    let hello = ask_to(&out, proto::HELLO).id;
    let asked = rig.now;
    let view = rig.view();
    assert!(view.accepting && !view.confirmed && view.notice.is_some());
    assert_eq!(view.words, Some(words::RECAP_ACCEPTING));
    // More presses while it is out: nothing more is asked, and nothing is accepted.
    let out = rig.after(2_000, accept());
    assert_eq!((asks_to(&out, proto::HELLO), accepts(&out)), (0, 0));

    // Still away: the check fails, the dialog says so plainly and takes the next press.
    let out = rig.after(8_000, failed(hello));
    sent += accepts(&out);
    let view = rig.view();
    assert!(!view.accepting && view.unreachable && !view.confirmed);
    assert_eq!(view.words, Some(words::RECAP_UNREACHED));

    // Pressed again 11 s after the last ask: not asked now (C32's 15 s), but due by then.
    let out = rig.after(1_000, accept());
    sent += accepts(&out);
    assert_eq!(asks_to(&out, proto::HELLO), 0);
    assert!(rig.view().accepting);
    assert!(rig.client.next_line_ms().is_some_and(|wake| wake <= asked + RECHECK_QUICK_MS), "woken for the due check");
    rig.now = asked + RECHECK_QUICK_MS;
    let out = rig.happen_lined(Happened::Wake);
    sent += accepts(&out);
    let hello = ask_to(&out, proto::HELLO).id;
    assert!(!rig.view().confirmed);

    // The server back: its hello, then a check of the status in this epoch, then the Accept.
    let out = rig.after(500, answered(hello, recap_hello()));
    sent += accepts(&out);
    let status = check(&out);
    assert!(rig.view().accepting && !rig.view().confirmed);
    let out = rig.after(200, answered(status, recap_notice(0, 1)));
    let found = notice_asks(&out);
    assert!(matches!(found.as_slice(), [(_, true)]), "the held Accept, sent: {found:?}");
    sent += 1;
    assert!(!rig.view().confirmed, "not before the server's yes");
    let out = rig.after(200, answered(found[0].0, recap_notice(ev::recap::NOTICE_VERSION, 1)));
    sent += accepts(&out);
    let view = rig.view();
    assert!(view.confirmed && view.notice.is_none() && view.words.is_none());
    // And never again.
    for _ in 0..3 {
        sent += accepts(&rig.after(20_000, Happened::Tick));
    }
    assert_eq!(sent, 1, "the Accept is sent exactly once");
}

/// Rule 4: the server back with a different notice status from the one on screen at the press
/// (3: it changed meanwhile): no Accept; the notice is offered again and the next press works.
/// The server back saying it is already accepted (4): switched on the server's own yes, and no
/// Accept is sent. Red before C53 only for the press asking nothing.
#[test]
fn a_held_accept_is_not_sent_under_a_different_notice_status() {
    for (back, confirmed) in [(3, false), (ev::recap::NOTICE_VERSION, true)] {
        let mut rig = cut();
        let out = rig.after(1_000, accept());
        let hello = ask_to(&out, proto::HELLO).id;
        let out = rig.after(500, answered(hello, recap_hello()));
        let status = check(&out);
        let out = rig.after(200, answered(status, recap_notice(back, 1)));
        assert_eq!(accepts(&out), 0, "status {back}: nothing sent");
        let view = rig.view();
        assert_eq!(view.confirmed, confirmed);
        assert!(!view.accepting && !view.unreachable);
        if confirmed {
            assert!(view.notice.is_none());
            continue;
        }
        assert!(view.notice.is_some() && view.words.is_none(), "the notice offered again");
        let out = rig.after(1_000, accept());
        let found = notice_asks(&out);
        assert!(matches!(found.as_slice(), [(_, true)]), "the next press accepts at once");
        assert_eq!(rig.view().words, Some(words::RECAP_ACCEPTING));
        // That Accept cut too: said plainly, and the press after it works.
        rig.after(15_000, failed(found[0].0));
        let view = rig.view();
        assert!(view.unreachable && !view.accepting && !view.confirmed);
        assert_eq!(view.words, Some(words::RECAP_UNREACHED));
    }
}

/// Rule 3: Later drops a held Accept: the server back, nothing is sent.
#[test]
fn later_drops_a_held_accept() {
    let mut rig = cut();
    let out = rig.after(1_000, accept());
    let hello = ask_to(&out, proto::HELLO).id;
    rig.after(1_000, Happened::Recap(RecapInput::Later));
    let view = rig.view();
    assert!(!view.accepting && view.words.is_none());
    let out = rig.after(500, answered(hello, recap_hello()));
    let status = check(&out);
    let out = rig.after(200, answered(status, recap_notice(0, 1)));
    assert_eq!(accepts(&out), 0);
    assert!(!rig.view().confirmed && rig.view().notice.is_some());
}

/// Rule 3: Offline drops a held Accept, and while Offline a press asks nothing and says Offline
/// mode is on (S3: "Try again" cannot help).
#[test]
fn offline_drops_a_held_accept_and_a_press_while_offline_asks_nothing() {
    let mut rig = cut();
    let out = rig.after(1_000, accept());
    ask_to(&out, proto::HELLO);
    rig.after(1_000, Happened::Offline(true));
    assert!(!rig.view().accepting);
    assert_eq!(rig.view().words, Some(words::RECAP_OFFLINE), "the person's own switch, said so (S3)");
    let out = rig.after(1_000, accept());
    assert!(asks(&out).is_empty());
    let view = rig.view();
    assert!(view.unreachable && !view.accepting && !view.confirmed);
    assert_eq!(view.words, Some(words::RECAP_OFFLINE));
    let mut sent = 0;
    let mut out = rig.after(20_000, Happened::Offline(false));
    for _ in 0..4 {
        sent += accepts(&out);
        let Some(next) = asks(&out).first().map(|ask| (ask.id, ask.url.clone())) else { break };
        out = if next.1.ends_with(proto::HELLO) {
            rig.after(100, answered(next.0, recap_hello()))
        } else if next.1.ends_with(ev::recap::NOTICE_PATH) {
            rig.after(100, answered(next.0, recap_notice(0, 1)))
        } else {
            break;
        };
    }
    assert_eq!(sent, 0);
    assert!(!rig.view().confirmed && rig.view().notice.is_some());
}

/// Rule 4: the person's history deleted elsewhere (a new life) between the press and the
/// server's return: nothing is sent for the new life; its notice is offered.
#[test]
fn a_held_accept_never_becomes_a_yes_for_a_new_life() {
    let mut rig = cut();
    let out = rig.after(1_000, accept());
    let hello = ask_to(&out, proto::HELLO).id;
    let mut sent = 0;
    let out = rig.after(500, answered(hello, recap_hello()));
    let status = check(&out);
    let mut out = rig.after(200, answered(status, notice_for(0, account(), 2)));
    for _ in 0..4 {
        sent += accepts(&out);
        let Some(next) = asks(&out).first().map(|ask| (ask.id, ask.url.clone())) else { break };
        out = if next.1.ends_with(proto::HELLO) {
            rig.after(100, answered(next.0, recap_hello()))
        } else if next.1.ends_with(ev::recap::NOTICE_PATH) {
            rig.after(100, answered(next.0, notice_for(0, account(), 2)))
        } else {
            break;
        };
    }
    sent += accepts(&out);
    assert_eq!(sent, 0, "no Accept for the new life");
    let view = rig.view();
    assert_eq!(view.life, 2);
    assert!(!view.confirmed && !view.accepting && view.notice.is_some());
}

fn other_account() -> AccountId {
    AccountId::new(ACCOUNT + 1).unwrap()
}

fn signed_in_other() -> (u16, Vec<u8>) {
    done(
        SignedIn {
            session: Session::from_bytes([0x6f; 32]),
            session_id: SessionId::new(SESSION_ID + 1).unwrap(),
            sign_out: SignOutNote { session: SessionId::new(SESSION_ID + 1).unwrap(), secret: SignOutSecret::from_bytes([0x51; 32]) },
            person: Person { id: other_account(), revision: 1, email: Email::new("bo@example.org").unwrap(), name: Name::new("Bo").unwrap(), admin: false },
            device: DeviceId::new(3).unwrap(),
            restore: 1,
            music: MusicLoginResult::Login(login(4)),
            notice: Notice::new("What you play is recorded.").unwrap(),
        },
        receipt_full(backend(), other_account(), 1, 1, 4),
    )
}

/// Rule 4: signed out and in as another account between the press and the server's return:
/// nothing is sent for the second account; its notice is offered with nothing held.
#[test]
fn a_held_accept_never_reaches_another_account() {
    let mut rig = cut();
    let out = rig.after(1_000, accept());
    let mut pending: Vec<(u64, String)> = Vec::new();
    let mut sent = 0;
    let mut note = |out: &[Do], pending: &mut Vec<(u64, String)>| {
        sent += accepts(out);
        pending.extend(asks(out).iter().map(|ask| (ask.id, ask.url.clone())));
    };
    note(&out, &mut pending);
    let out = rig.after(1_000, Happened::Pressed(Press::SignOut));
    note(&out, &mut pending);
    assert!(rig.client.recap_status().is_none());
    // The server back, and another person signs in on this PC: every hello, sign-in and status
    // asked from here is answered by it, the status for the second account.
    let out = rig.after(1_000, Happened::Pressed(sign_in("nexus.example.org", "bo@example.org")));
    note(&out, &mut pending);
    let mut statuses = 0;
    for _ in 0..40 {
        let Some(at) = pending.iter().position(|(_, url)| {
            [proto::HELLO, account::SIGN_IN, ev::recap::NOTICE_PATH].iter().any(|path| url.ends_with(path))
        }) else {
            let out = rig.after(1_000, Happened::Wake);
            if asks(&out).is_empty() { break }
            note(&out, &mut pending);
            continue;
        };
        let (id, url) = pending.remove(at);
        let out = if url.ends_with(proto::HELLO) {
            rig.after(100, answered(id, recap_hello()))
        } else if url.ends_with(account::SIGN_IN) {
            rig.after(100, answered(id, signed_in_other()))
        } else {
            statuses += 1;
            rig.after(100, answered(id, notice_for(0, other_account(), 1)))
        };
        note(&out, &mut pending);
    }
    assert_eq!(sent, 0, "nothing for the second account");
    assert!(statuses >= 1, "the second account's status was asked");
    let view = rig.view();
    assert_eq!(view.account.account, other_account());
    assert!(!view.confirmed && !view.accepting && !view.unreachable && view.notice.is_some());
}

/// Signed in and verified (the session's check answered), the line's clock with the rig's.
fn running_synced() -> Rig {
    let mut rig = Rig::new(DeviceKind::Phone);
    rig.client.advance_line_clock(rig.now);
    let out = rig.start_verified(kept_signed_in(4));
    let check = only_ask(&out).id;
    rig.reply(check, devices_body(4, vec![this_device()]));
    // Past C32's 15 s since the start's own check.
    rig.now = rig.now.max(rig.client.line_clock()) + 20_000;
    rig
}

/// Rule 2, for C32's other callers: a backend seen whose confirmation a cut call cleared is
/// asked at once when the person waits; again within 15 s asks nothing now but has the check
/// due by 15 s after the last; Offline asks nothing. Red before C53: nothing was asked.
#[test]
fn the_person_waiting_asks_for_a_seen_backend_whose_confirmation_a_cut_call_cleared() {
    let mut rig = running_synced();
    rig.confirm = false;
    let out = rig.after(1_000, Happened::Pressed(Press::OpenDevices));
    let devices = ask_to(&out, account::LIST_DEVICES).id;
    let out = rig.after(1_000, failed(devices));
    assert_eq!(asks_to(&out, proto::HELLO), 0);
    assert!(!rig.client.active_confirmed() && rig.client.seen(NEXUS) == Some(backend()));

    let out = rig.after(1_000, Happened::Pressed(Press::WaitingForServer));
    let first = ask_to(&out, proto::HELLO).id;
    let asked = rig.now;
    rig.after(10_000, failed(first));
    let out = rig.after(1_000, Happened::Pressed(Press::WaitingForServer));
    assert_eq!(asks_to(&out, proto::HELLO), 0, "not again within 15 s");
    assert!(rig.client.next_line_ms().is_some_and(|wake| wake <= asked + RECHECK_QUICK_MS));
    rig.now = asked + RECHECK_QUICK_MS;
    let out = rig.happen_lined(Happened::Wake);
    let check = ask_to(&out, proto::HELLO).id;
    let out = rig.after(100, answered(check, hello()));
    assert!(rig.client.active_confirmed(), "the server back: confirmed again: {out:?}");

    // Confirmed: waiting asks nothing. Offline: nothing either.
    assert!(asks(&rig.after(20_000, Happened::Pressed(Press::WaitingForServer))).is_empty());
    rig.after(1_000, Happened::Offline(true));
    assert!(asks(&rig.after(20_000, Happened::Pressed(Press::WaitingForServer))).is_empty());
}

/// Rule 2: the person waiting every second for three minutes, the server away (every check
/// fails at once): at most one check per 15 s, as C32 says, also for a backend seen.
#[test]
fn waiting_on_a_seen_backend_adds_at_most_one_check_per_15_s() {
    let mut rig = running_synced();
    rig.confirm = false;
    let out = rig.after(1_000, Happened::Pressed(Press::OpenDevices));
    let devices = ask_to(&out, account::LIST_DEVICES).id;
    rig.after(1_000, failed(devices));
    let start = rig.now;
    let mut checks = 0;
    while rig.now < start + 180_000 {
        let mut out = rig.after(1_000, Happened::Pressed(Press::WaitingForServer));
        out.extend(rig.happen_lined(Happened::Wake));
        let hellos: Vec<u64> = asks(&out).iter().filter(|ask| ask.url.ends_with(proto::HELLO)).map(|ask| ask.id).collect();
        checks += hellos.len();
        for hello in hellos {
            rig.happen_lined(failed(hello));
        }
    }
    assert!(checks >= 6, "the person waiting is heard: {checks}");
    assert!(checks <= 180 / 15 + 1, "{checks} checks in three minutes");
}


/// Rule 4: the new life told by another call's receipt while the status check for the held
/// Accept is out: the check for the old life is dropped, and nothing is sent for the new one.
/// (Red only when the hold outlives its session: kept over `clear_scope`, unscoped checks.)
#[test]
fn a_held_accept_never_becomes_a_yes_for_a_new_life_told_by_another_call() {
    let mut rig = cut();
    let out = rig.after(1_000, accept());
    let hello = ask_to(&out, proto::HELLO).id;
    let mut pending: Vec<(u64, String)> = asks(&rig.after(1_000, Happened::Pressed(Press::OpenDevices)))
        .iter().map(|ask| (ask.id, ask.url.clone())).collect();
    let out = rig.after(500, answered(hello, recap_hello()));
    let mut sent = accepts(&out);
    let status = check(&out);
    pending.extend(asks(&out).iter().map(|ask| (ask.id, ask.url.clone())));
    let devices = pending.iter().find(|(_, url)| url.ends_with(account::LIST_DEVICES)).expect("the devices list, released").0;
    let life_two = done(DevicePage::new(vec![this_device()], false).unwrap(), receipt_full(backend(), account(), 1, 2, 4));
    let out = rig.after(100, answered(devices, life_two));
    assert_eq!(rig.view().life, 2);
    let mut asked: Vec<(u64, bool)> = notice_asks(&out);
    sent += accepts(&out);
    // The old life's check, if it is answered at all, and then the new life's.
    rig.after(100, answered(status, notice_for(0, account(), 1)));
    for _ in 0..4 {
        let Some((id, _)) = asked.pop() else { break };
        let out = rig.after(100, answered(id, notice_for(0, account(), 2)));
        sent += accepts(&out);
        asked.extend(notice_asks(&out));
    }
    assert_eq!(sent, 0, "no Accept for the new life");
    let view = rig.view();
    assert!(!view.confirmed && !view.accepting && view.notice.is_some());
}

// ---------------------------------------------------------------------------------------
// C53 closing round
// ---------------------------------------------------------------------------------------

/// What a proxy, a busy server or a confused one answers instead of the notice's status.
fn not_a_status() -> Vec<(&'static str, (u16, Vec<u8>))> {
    vec![
        ("502 from the proxy", (502, b"<html><body>502 Bad Gateway</body></html>".to_vec())),
        ("504 from the proxy", (504, b"<html><body>504 Gateway Time-out</body></html>".to_vec())),
        ("429 from the proxy", (429, Vec::new())),
        ("429 from the server", refused(Refusal::Busy { retry_after_seconds: None })),
        ("unreadable", (200, b"{\"version\":".to_vec())),
        ("an older-form status", (200, br#"{"version":0,"account_full":false}"#.to_vec())),
    ]
}

fn says_unreached(rig: &Rig, case: &str) {
    let view = rig.view();
    assert!(!view.accepting && view.unreachable && !view.confirmed && view.notice.is_some(), "{case}: {view:?}");
    assert_eq!(view.words, Some(words::RECAP_UNREACHED), "{case}");
}

/// M1: the check a held Accept waits for, answered with anything but a status (a proxy's 502
/// with its page while the backend is down, a 504, a 429, unreadable, an older form): the
/// hold is taken, nothing is sent, and the dialog says it couldn't reach the server. Red
/// before: the hold was taken silently and the dialog showed a plain Accept with no line.
#[test]
fn a_held_accept_whose_check_is_answered_with_no_status_says_couldnt_reach() {
    for (case, answer) in not_a_status() {
        let mut rig = cut();
        let out = rig.after(1_000, accept());
        let hello = ask_to(&out, proto::HELLO).id;
        let out = rig.after(500, answered(hello, recap_hello()));
        let status = check(&out);
        let out = rig.after(200, answered(status, answer));
        assert_eq!(accepts(&out), 0, "{case}");
        says_unreached(&rig, case);
        assert!(!rig.client.recap_holding_for_test(), "{case}");
        // The next press is taken.
        rig.after(1_000, accept());
        assert!(rig.view().accepting, "{case}");
    }
}

/// M1: the Accept call itself answered with anything but a status, or answered after the
/// connection changed: the dialog says it couldn't reach the server, and the next press asks
/// again. Red before: a plain Accept button with no line.
#[test]
fn an_accept_call_answered_with_no_status_or_after_the_connection_changed_says_couldnt_reach() {
    for (case, answer) in not_a_status() {
        let mut rig = offered(0);
        let out = rig.after(1_000, accept());
        let found = notice_asks(&out);
        assert!(matches!(found.as_slice(), [(_, true)]), "{case}: sent at once: {found:?}");
        assert_eq!(rig.view().words, Some(words::RECAP_ACCEPTING));
        rig.after(300, answered(found[0].0, answer));
        says_unreached(&rig, case);
        rig.after(1_000, accept());
        assert!(rig.view().accepting, "{case}");
    }
    let case = "after the connection changed";
    let mut rig = offered(0);
    let out = rig.after(1_000, accept());
    let found = notice_asks(&out);
    assert!(matches!(found.as_slice(), [(_, true)]));
    let out = rig.after(100, Happened::Pressed(Press::OpenDevices));
    let devices = ask_to(&out, account::LIST_DEVICES).id;
    rig.after(100, failed(devices));
    assert!(!rig.client.active_confirmed(), "the connection changed");
    rig.after(300, answered(found[0].0, recap_notice(0, 1)));
    says_unreached(&rig, case);
}

/// S1: a held Accept not sent within 60 s of the press is dropped with the "couldn't reach"
/// words, though the hello it waits for is still out; core wakes for it; the server back
/// later, nothing is sent. Red before: held for as long as a check stayed out or due.
#[test]
fn a_held_accept_not_sent_within_60_s_is_dropped_and_says_so() {
    let mut rig = cut();
    let out = rig.after(1_000, accept());
    let pressed = rig.now;
    let hello = ask_to(&out, proto::HELLO).id;
    assert!(rig.client.next_line_ms().is_some_and(|wake| wake <= pressed + RECAP_HOLD_MS), "woken for the limit");
    // The rig's line ends a call unanswered long before 60 s; the press is put back to 59 s
    // ago with the hello it waits for still out.
    let scope = scope_now(&rig);
    rig.now += 1_000;
    rig.client.recap_hold_for_test(scope, 0, rig.now - (RECAP_HOLD_MS - 1_000));
    let pressed = rig.now - (RECAP_HOLD_MS - 1_000);
    rig.happen_lined(Happened::Tick);
    assert!(rig.view().accepting, "held up to the limit");
    assert!(rig.client.next_line_ms().is_some_and(|wake| wake <= pressed + RECAP_HOLD_MS), "woken for the limit");
    rig.now = pressed + RECAP_HOLD_MS;
    let mut sent = accepts(&rig.happen_lined(Happened::Wake));
    says_unreached(&rig, "60 s");
    let out = rig.after(500, answered(hello, recap_hello()));
    sent += accepts(&out);
    if let Some((status, _)) = notice_asks(&out).first().copied() {
        sent += accepts(&rig.after(200, answered(status, recap_notice(0, 1))));
    }
    assert_eq!(sent, 0, "nothing sent after the limit");
    assert!(!rig.view().confirmed && rig.view().notice.is_some());
}

/// S2: the dialog hidden (another notice over it) while an Accept is held: the hold is
/// dropped, and the dialog, shown again, says Accept was not sent; the server back, nothing
/// is sent; the next press, seen, is sent. Red before: the yes went with the dialog hidden.
#[test]
fn a_hidden_dialog_drops_a_held_accept_and_says_so_when_shown_again() {
    let mut rig = cut();
    let out = rig.after(1_000, accept());
    let hello = ask_to(&out, proto::HELLO).id;
    rig.after(500, Happened::Recap(RecapInput::Hidden));
    let view = rig.view();
    assert!(!view.accepting && view.unreachable);
    assert_eq!(view.words, Some(words::RECAP_NOT_SENT));
    let out = rig.after(500, answered(hello, recap_hello()));
    let status = check(&out);
    let out = rig.after(200, answered(status, recap_notice(0, 1)));
    assert_eq!(accepts(&out), 0, "no yes for a dialog not on screen");
    rig.after(100, Happened::Recap(RecapInput::Shown));
    assert_eq!(rig.view().words, Some(words::RECAP_NOT_SENT), "still said when shown again");
    let out = rig.after(1_000, accept());
    assert!(matches!(notice_asks(&out).as_slice(), [(_, true)]), "the press seen is sent");
}

/// S3: the server is a stranger, or this copy too old for it: the press ends in something true
/// for that (no dialog at a stranger; the too-old words).
#[test]
fn a_press_for_a_stranger_or_a_server_too_new_says_so() {
    let mut rig = cut();
    let out = rig.after(1_000, accept());
    let hello = ask_to(&out, proto::HELLO).id;
    rig.after(500, answered(hello, hello_from(stranger(), &[proto::HAS_ACCOUNTS, ev::recap::CAPABILITY, ev::recap::NOTICE_CAPABILITY])));
    // Nothing is offered at a stranger: the dialog closes (the Connect row says why), and
    // nothing was sent. RECAP_STRANGER covers a stranger told while the notice still shows.
    assert!(rig.client.recap_status().is_none());
    assert!(!rig.client.recap_holding_for_test());

    let mut rig = cut();
    let out = rig.after(1_000, accept());
    let hello = ask_to(&out, proto::HELLO).id;
    let out = rig.after(500, answered(hello, recap_hello()));
    let status = check(&out);
    rig.after(200, answered(status, refused(Refusal::NotAllowed(NotAllowed::Incompatible { speaks: Speaks::new(7, 9).unwrap() }))));
    let view = rig.view();
    assert!(!view.accepting && view.unreachable);
    assert_eq!(view.words, Some(words::RECAP_TOO_OLD));
}

/// S5: Later leaves no line: not after a failed press, and not for an Accept call that ends
/// after Later. Reopened from Settings, the notice shows no words before any press. Red
/// before: an Accept cut after Later set "couldn't reach".
#[test]
fn later_leaves_no_line_for_the_notice_reopened() {
    let mut rig = cut();
    let out = rig.after(1_000, accept());
    rig.after(1_000, failed(ask_to(&out, proto::HELLO).id));
    assert_eq!(rig.view().words, Some(words::RECAP_UNREACHED));
    rig.after(500, Happened::Recap(RecapInput::Later));
    assert!(rig.view().words.is_none() && !rig.view().unreachable);

    let mut rig = offered(0);
    let out = rig.after(1_000, accept());
    let found = notice_asks(&out);
    assert!(matches!(found.as_slice(), [(_, true)]));
    rig.after(500, Happened::Recap(RecapInput::Later));
    rig.after(5_000, failed(found[0].0));
    let view = rig.view();
    assert!(view.words.is_none() && !view.unreachable && view.notice.is_some(), "{view:?}");

    let mut rig = offered(0);
    let out = rig.after(1_000, accept());
    let found = notice_asks(&out);
    rig.after(500, Happened::Recap(RecapInput::Later));
    rig.after(300, answered(found[0].0, (502, b"<html>".to_vec())));
    assert!(rig.view().words.is_none());
}

/// Rule 7 (b): the status check a held Accept waits for fails as a cut call: said, nothing
/// held, nothing sent after.
#[test]
fn a_held_accept_whose_check_is_cut_says_couldnt_reach() {
    let mut rig = cut();
    let out = rig.after(1_000, accept());
    let hello = ask_to(&out, proto::HELLO).id;
    let out = rig.after(500, answered(hello, recap_hello()));
    let status = check(&out);
    let mut sent = accepts(&rig.after(8_000, failed(status)));
    says_unreached(&rig, "cut check");
    assert!(!rig.client.recap_holding_for_test());
    for _ in 0..3 {
        sent += accepts(&rig.after(20_000, Happened::Tick));
    }
    assert_eq!(sent, 0);
}

fn scope_now(rig: &Rig) -> AppScope {
    rig.client.app_session().expect("signed in").scope
}

/// Rule 7 (c): a hold from an earlier sign-in of the same person (same account and life,
/// another session) is never sent in this one, though the server's yes can be asked and the
/// status matches. Red with the hold's scope compared on account and life only.
#[test]
fn a_held_accept_from_another_sign_in_of_the_same_person_is_not_sent() {
    let mut rig = offered(0);
    let now = scope_now(&rig);
    let before = AppScope { session: SessionId::new(SESSION_ID + 1).unwrap(), ..now };
    assert_eq!((before.account, before.life), (now.account, now.life));
    rig.client.recap_hold_for_test(before, 0, rig.client.line_clock());
    let out = rig.after(100, Happened::Tick);
    assert_eq!(accepts(&out), 0, "not sent in another sign-in");
    assert!(!rig.client.recap_holding_for_test());
}

/// Rule 7 (d), `offered`: a hold for this sign-in and the status now shown, but with the
/// notice no longer offered (accepted, the hold made under that same status: only a hold that
/// outlived its offer looks like this), is never sent though the server's yes can be asked. A
/// stale click on Accept holds nothing either. Red without that guard alone.
#[test]
fn a_held_accept_with_the_notice_not_offered_is_not_sent() {
    let mut rig = offered(ev::recap::NOTICE_VERSION);
    assert!(rig.view().notice.is_none() && rig.view().confirmed);
    let out = rig.after(1_000, accept());
    assert_eq!(accepts(&out), 0);
    assert!(!rig.client.recap_holding_for_test());
    let scope = scope_now(&rig);
    rig.client.recap_hold_for_test(scope, ev::recap::NOTICE_VERSION, rig.client.line_clock());
    let out = rig.after(100, Happened::Tick);
    assert_eq!(accepts(&out), 0, "nothing sent with the notice not offered");
    assert!(!rig.client.recap_holding_for_test());
    assert!(rig.view().words.is_none());
}

/// Rule 7 (d), `shown`: a hold made under another status version from the one now shown is
/// never sent, though the server's yes can be asked. Red without that guard alone.
#[test]
fn a_held_accept_under_another_status_version_is_not_sent() {
    let mut rig = offered(0);
    let scope = scope_now(&rig);
    rig.client.recap_hold_for_test(scope, 3, rig.client.line_clock());
    let out = rig.after(100, Happened::Tick);
    assert_eq!(accepts(&out), 0, "not under status 0");
    assert!(!rig.client.recap_holding_for_test());
}

// ---------------------------------------------------------------------------------------
// C53 final round
// ---------------------------------------------------------------------------------------

/// R1: the 60 s limit also holds at the answer: a status answer for a hold past the limit,
/// handled before the step that would drop it, sends nothing and says so. Red before: the
/// answer path sent the Accept late.
#[test]
fn a_status_answer_for_a_hold_past_the_limit_sends_nothing() {
    let mut rig = cut();
    let out = rig.after(1_000, accept());
    let hello = ask_to(&out, proto::HELLO).id;
    let out = rig.after(500, answered(hello, recap_hello()));
    let status = check(&out);
    // The press put back to just under the limit; the answer comes after it.
    let scope = scope_now(&rig);
    rig.client.recap_hold_for_test(scope, 0, rig.client.line_clock() - (RECAP_HOLD_MS - 500));
    let out = rig.after(1_000, answered(status, recap_notice(0, 1)));
    assert_eq!(accepts(&out), 0, "no yes past the limit");
    says_unreached(&rig, "past the limit at the answer");
}

/// R2: off screen is a state: a hold that reaches the answer while the dialog is off screen
/// is not sent. Red before: Hidden only dropped the hold it found, and the answer path did
/// not look.
#[test]
fn a_hold_is_never_sent_while_the_dialog_is_off_screen() {
    let mut rig = cut();
    let out = rig.after(1_000, accept());
    let hello = ask_to(&out, proto::HELLO).id;
    let out = rig.after(500, answered(hello, recap_hello()));
    let status = check(&out);
    rig.after(100, Happened::Recap(RecapInput::Hidden));
    // A hold that reaches the step after Hidden (a press told late).
    let scope = scope_now(&rig);
    rig.client.recap_hold_for_test(scope, 0, rig.client.line_clock());
    let mut sent = accepts(&rig.after(200, answered(status, recap_notice(0, 1))));
    for _ in 0..3 {
        sent += accepts(&rig.after(5_000, Happened::Tick));
    }
    assert_eq!(sent, 0, "no yes while off screen");
    assert_eq!(rig.view().words, Some(words::RECAP_NOT_SENT));
}

/// R2: a press while the dialog is off screen (a key reaching a covered Accept) is refused,
/// asks nothing, and the dialog says so when it shows again; shown again, a press works.
/// Red before: the press was held and asked the server.
#[test]
fn a_press_while_off_screen_is_refused_and_a_press_once_shown_again_works() {
    let mut rig = cut();
    rig.after(500, Happened::Recap(RecapInput::Hidden));
    let out = rig.after(1_000, accept());
    assert!(asks(&out).is_empty(), "nothing asked for a press off screen");
    assert!(!rig.client.recap_holding_for_test());
    let view = rig.view();
    assert!(!view.accepting && view.unreachable);
    assert_eq!(view.words, Some(words::RECAP_NOT_SENT));
    rig.after(500, Happened::Recap(RecapInput::Shown));
    assert_eq!(rig.view().words, Some(words::RECAP_NOT_SENT), "said when shown again");
    let out = rig.after(1_000, accept());
    let hello = ask_to(&out, proto::HELLO).id;
    assert_eq!(rig.view().words, Some(words::RECAP_ACCEPTING));
    let out = rig.after(500, answered(hello, recap_hello()));
    let status = check(&out);
    let out = rig.after(200, answered(status, recap_notice(0, 1)));
    assert!(matches!(notice_asks(&out).as_slice(), [(_, true)]), "the press once shown is sent");
}

// ---------------------------------------------------------------------------------------
// C54 closing round: the Settings row's state is asked when wanted, and "checking" ends
// ---------------------------------------------------------------------------------------

use super::super::recap_recording::{RecapRow, RECAP_WANTED_MS};

fn wanted() -> Happened {
    Happened::Recap(RecapInput::Wanted)
}

/// Signed in, the server confirmed, the first check of the notice's state out and not yet
/// answered. Returns the check's id.
fn unanswered() -> (Rig, u64) {
    let mut rig = Rig::new(DeviceKind::Pc);
    rig.client.advance_line_clock(rig.now);
    let start = rig.start(Kept { saved: Some(saved(4)), device_secret: Some(our_key()), ..Kept::default() });
    rig.happen(Happened::Recap(RecapInput::Enable));
    let out = rig.reply(ask_to(&start, proto::HELLO).id, recap_hello());
    let notice = ask_to(&out, ev::recap::NOTICE_PATH).id;
    if let Some(devices) = asks(&out).iter().find(|ask| ask.url.ends_with(account::LIST_DEVICES)).map(|ask| ask.id) {
        rig.reply(devices, devices_body(4, vec![this_device()]));
    }
    rig.confirm = false;
    rig.now = rig.now.max(rig.client.line_clock());
    (rig, notice)
}

fn row(rig: &Rig) -> RecapRow {
    let view = rig.view();
    assert_eq!(view.row, view.row(), "one row");
    view.row.expect("an old server's row")
}

/// Rule 1: "wanted" asks the notice's state at most once per 15 s of the last ask, never
/// beside an ask already out, never while signed out or Offline. Red without the change:
/// "wanted" asked nothing at all (no such input), so the first assertion fails.
#[test]
fn the_row_wanted_asks_at_most_once_per_15_s_and_never_beside_an_ask_out() {
    let mut rig = offered(0);
    // 20 s after the start's check: asked now.
    let first = check(&rig.after(0, wanted()));
    let asked = rig.now;
    assert_eq!(row(&rig), RecapRow::Offered, "what is known stays while it is asked");
    // Wanted again while that ask is out: nothing beside it.
    assert!(notice_asks(&rig.after(1_000, wanted())).is_empty(), "never beside an ask already out");
    rig.after(500, answered(first, recap_notice(0, 1)));
    // Within 15 s of the last ask: nothing, however often the row comes into view.
    for _ in 0..6 {
        assert!(notice_asks(&rig.after(2_000, wanted())).is_empty(), "paced: at most once per 15 s");
    }
    rig.now = asked + RECAP_WANTED_MS - 1;
    assert!(notice_asks(&rig.happen_lined(wanted())).is_empty(), "1 ms short of 15 s");
    rig.now = asked + RECAP_WANTED_MS;
    let second = check(&rig.happen_lined(wanted()));
    rig.after(200, answered(second, recap_notice(0, 1)));
    // No timer of its own: with the row out of view (C64), nothing is asked over minutes.
    rig.after(0, Happened::Recap(RecapInput::Unwanted));
    for _ in 0..12 {
        assert!(notice_asks(&rig.after(20_000, Happened::Tick)).is_empty(), "core runs no poll of its own");
    }
    // Offline: nothing asked, whatever is wanted.
    rig.after(1_000, Happened::Offline(true));
    for _ in 0..3 {
        assert!(asks(&rig.after(20_000, wanted())).is_empty(), "never while Offline");
    }
    // Signed out: nothing asked.
    let mut rig = offered(0);
    rig.press(Press::SignOut);
    for _ in 0..3 {
        assert!(notice_asks(&rig.after(20_000, wanted())).is_empty(), "never while signed out");
    }
}

/// Rule 3: accepted on another device while this one says "New recording notice…": the row
/// says accepted within one ask of coming into view, on the server's yes. Red without the
/// change: the row stayed offered (nothing asked) until Read or a reconnect.
#[test]
fn accepted_on_another_device_shows_within_one_ask_of_the_row_coming_into_view() {
    let mut rig = offered(0);
    assert_eq!((row(&rig), row(&rig).words()), (RecapRow::Offered, words::RECAP_ROW_OFFERED));
    let ask = check(&rig.after(0, wanted()));
    rig.after(300, answered(ask, recap_notice(ev::recap::NOTICE_VERSION, 1)));
    let view = rig.view();
    assert!(view.confirmed && view.notice.is_none());
    assert_eq!((view.row.unwrap(), view.row.unwrap().words()), (RecapRow::Accepted, words::RECAP_ROW_ACCEPTED));
}

/// Rule 2: "checking" always ends, in core's words: no answer, any answer core cannot use,
/// Offline switched on before the first answer, a server too new. Each re-asks the next time
/// the row comes into view, and only Offered and Accepted have anything to read. Red without
/// the change: each stayed "Checking for a recording notice…" with Read greyed.
#[test]
fn checking_ends_in_cores_words_for_each_way_the_first_check_can_end() {
    let (rig, _) = unanswered();
    assert_eq!(row(&rig), RecapRow::Checking, "an ask out: checking");
    assert!(!row(&rig).readable());

    let mut endings: Vec<(String, Rig)> = Vec::new();
    for (case, answer) in not_a_status().into_iter()
        .chain([("a refusal passed through", refused(Refusal::NotAllowed(NotAllowed::NoSuchDevice)))])
        .chain([("another account's status", notice_for(0, other_account(), 1))])
    {
        let (mut rig, ask) = unanswered();
        rig.after(300, answered(ask, answer));
        endings.push((case.to_owned(), rig));
    }
    let (mut rig, ask) = unanswered();
    rig.after(15_000, failed(ask));
    endings.push(("no answer".to_owned(), rig));
    for (case, mut rig) in endings {
        let view = rig.view();
        assert_eq!((view.row.unwrap(), view.row.unwrap().words()), (RecapRow::Unreached, words::RECAP_ROW_UNREACHED), "{case}: {view:?}");
        assert!(!view.row.unwrap().readable() && !view.confirmed && view.notice.is_none(), "{case}");
        // Re-asked the next time the row comes into view (15 s after the last ask): the
        // notice's state, or the server's own check first if its yes went with the answer.
        let out = rig.after(RECAP_WANTED_MS, wanted());
        let out = match asks(&out).iter().find(|ask| ask.url.ends_with(proto::HELLO)).map(|ask| ask.id) {
            Some(hello) => {
                assert_eq!(row(&rig), RecapRow::Checking, "{case}: the server's check out");
                rig.after(300, answered(hello, recap_hello()))
            }
            None => out,
        };
        let again = check(&out);
        assert_eq!(row(&rig), RecapRow::Checking, "{case}: asked again");
        rig.after(300, answered(again, recap_notice(0, 1)));
        assert_eq!(row(&rig), RecapRow::Offered, "{case}: then known");
    }

    // Offline switched on before the first answer: says so, asks nothing, and checks again
    // when it is off.
    let (mut rig, _) = unanswered();
    rig.after(500, Happened::Offline(true));
    assert_eq!((row(&rig), row(&rig).words()), (RecapRow::Offline, words::RECAP_ROW_OFFLINE));
    assert!(asks(&rig.after(20_000, wanted())).is_empty());
    assert_eq!(row(&rig), RecapRow::Offline);

    // A server too new for this copy: said so.
    let (mut rig, ask) = unanswered();
    rig.after(300, answered(ask, refused(Refusal::NotAllowed(NotAllowed::Incompatible { speaks: Speaks::new(7, 9).unwrap() }))));
    assert_eq!((row(&rig), row(&rig).words()), (RecapRow::TooOld, words::RECAP_TOO_OLD));
}

/// Rule 4: an answer core cannot use never moves the row, least of all towards accepted:
/// offered stays offered and accepted stays accepted; another life's or account's yes is no
/// yes. Red if an unusable answer cleared or set the state.
#[test]
fn an_unusable_answer_leaves_the_rows_state_as_it_was() {
    for known in [0, ev::recap::NOTICE_VERSION] {
        let cases = not_a_status().into_iter()
            .chain([("a refusal passed through", refused(Refusal::NotAllowed(NotAllowed::NoSuchDevice)))])
            .chain([("another account's yes", notice_for(ev::recap::NOTICE_VERSION, other_account(), 1))]);
        for (case, answer) in cases {
            let mut rig = offered(known);
            let before = rig.view();
            let ask = check(&rig.after(0, wanted()));
            rig.after(300, answered(ask, answer));
            let after = rig.view();
            assert_eq!((after.row, after.confirmed, after.notice), (before.row, before.confirmed, before.notice), "{case}, known {known}");
        }
        // A yes stamped with a later life moves the account to that life: the earlier life's
        // state goes with it and the new life's is asked; it is no yes for either.
        let mut rig = offered(known);
        let ask = check(&rig.after(0, wanted()));
        rig.after(300, answered(ask, notice_for(ev::recap::NOTICE_VERSION, account(), 2)));
        let view = rig.view();
        assert!(!view.confirmed && view.row != Some(RecapRow::Accepted), "a later life's yes, known {known}: {view:?}");
        // And by no answer at all.
        let mut rig = offered(known);
        let before = rig.view().row;
        let ask = check(&rig.after(0, wanted()));
        rig.after(15_000, failed(ask));
        assert_eq!(rig.view().row, before, "no answer, known {known}");
    }
}

/// The phone reads the row from the status sent to it: its state and words.
#[test]
fn the_row_goes_to_the_phone_with_the_status() {
    let rig = offered(0);
    let sent = serde_json::to_value(rig.view()).unwrap();
    assert_eq!(sent["row"], "offered");
    assert_eq!(sent["row_words"], words::RECAP_ROW_OFFERED);
}

/// C61: another call out at the same time (the stats), answered with a 404 page: the origin's
/// epoch moves and the server is no longer confirmed.
fn another_answer_unreadable(rig: &mut Rig) {
    let scope = rig.client.app_session().unwrap().scope;
    let stats = account::encode(&ev::StatsRequest::summary(scope.head())).unwrap();
    let other = ask_to(&feature_post(rig, 9, scope, ev::STATS_PATH, &stats), ev::STATS_PATH).id;
    rig.after(100, answered(other, (404, b"<html><body>Not Found</body></html>".to_vec())));
    assert!(!rig.client.active_confirmed());
}

/// The Accept press, sent: its ask.
fn accept_sent(rig: &mut Rig) -> u64 {
    let out = rig.after(1_000, accept());
    notice_asks(&out).into_iter().find(|(_, accept)| *accept).expect("the Accept, sent").0
}

/// C61 (C4), under the owner's rule: nothing is recorded without a known yes from that person,
/// for that account, that life and that notice. An Accept written before another call's answer
/// could not be read, its yes coming late: taken only when stamped by our server and naming
/// this account, this life and exactly this notice version; any one not so, the dialog does not
/// say accepted, and says it was not sent (one more press).
#[test]
fn a_late_yes_is_taken_only_naming_this_account_this_life_and_this_notice() {
    let version = ev::recap::NOTICE_VERSION;
    for (case, reply, stamp, taken) in [
        ("ours", notice_for(version, account(), 1), Some(backend()), true),
        ("no stamp", notice_for(version, account(), 1), None, false),
        ("another account", notice_for(version, AccountId::new(999).unwrap(), 1), Some(backend()), false),
        ("an older life", notice_for(version, account(), 0), Some(backend()), false),
        ("an older notice", notice_for(version - 1, account(), 1), Some(backend()), false),
    ] {
        assert!(account::read_reply::<ev::recap::NoticeStatus>(reply.0, &reply.1).is_ok(), "{case}: a readable answer");
        let mut rig = offered(0);
        let sent = accept_sent(&mut rig);
        assert!(rig.client.grant_ask(sent, rig.now), "{case}: written");
        another_answer_unreadable(&mut rig);
        rig.after(100, Happened::Answered { ask: sent, status: reply.0, body: AnswerBody::new(reply.1).with_backend(stamp) });
        let view = rig.view();
        assert_eq!(view.confirmed, taken, "{case}");
        if taken {
            assert!(view.notice.is_none() && !view.unreachable, "{case}");
        } else {
            assert!(view.notice.is_some() && view.unreachable && !view.accepting, "{case}: not accepted, and said so");
        }
    }
}

/// C61 (R2): an Accept not yet written when another call's answer could not be read is not
/// failed at once: it is held as C53 holds a press made while the server is not confirmed. The
/// server checked, the status checked in the new epoch, then the Accept goes, once.
#[test]
fn an_accept_not_yet_written_is_held_and_goes_once_the_server_is_checked() {
    let mut rig = offered(0);
    let sent = accept_sent(&mut rig);
    another_answer_unreadable(&mut rig);
    assert!(!rig.client.grant_ask(sent, rig.now), "refused at the write: the epoch moved");
    assert!(rig.view().accepting, "still accepting, not failed");
    let out = rig.after(1_500, Happened::AskCancelled { ask: sent });
    assert!(rig.view().accepting && !rig.view().unreachable);
    assert_eq!(accepts(&out), 0, "nothing sent before the server is checked");
    let hello = ask_to(&out, proto::HELLO).id;
    let out = rig.after(200, answered(hello, recap_hello()));
    let status = check(&out);
    let out = rig.after(200, answered(status, recap_notice(0, 1)));
    let found = notice_asks(&out);
    assert!(matches!(found.as_slice(), [(_, true)]), "the held Accept, sent once: {found:?}");
    assert!(!rig.view().confirmed, "not before the server's yes");
    rig.after(200, answered(found[0].0, recap_notice(ev::recap::NOTICE_VERSION, 1)));
    assert!(rig.view().confirmed);
}

/// The replacement Accept a held press sends once the server and the status are checked again.
fn replacement_after_check(rig: &mut Rig, out: &[Do], check_after: u64, status_after: u64) -> u64 {
    let hello = ask_to(out, proto::HELLO).id;
    let out = rig.after(check_after, answered(hello, recap_hello()));
    let status = check(&out);
    let out = rig.after(status_after, answered(status, recap_notice(0, 1)));
    notice_asks(&out).into_iter().find(|(_, accept)| *accept).expect("the replacement Accept").0
}

/// C61 (K4), the owner's rule: an Accept is written only while the press that asked for it is
/// live. Accept, then Later (or the dialog gone) while it works: the replacement the press had
/// asked for is refused at its write, nothing is accepted, and nothing goes later.
#[test]
fn an_accept_replacement_requested_after_later_is_refused_and_nothing_is_written() {
    for end in ["Later", "Hidden"] {
        let mut rig = offered(0);
        let sent = accept_sent(&mut rig);
        another_answer_unreadable(&mut rig);
        assert!(!rig.client.grant_ask(sent, rig.now));
        let out = rig.after(1_500, Happened::AskCancelled { ask: sent });
        let replacement = replacement_after_check(&mut rig, &out, 200, 200);
        rig.after(100, Happened::Recap(if end == "Later" { RecapInput::Later } else { RecapInput::Hidden }));
        assert!(!rig.client.grant_ask(replacement, rig.now), "{end}: the replacement is never written");
        let out = rig.after(100, Happened::AskCancelled { ask: replacement });
        assert_eq!(accepts(&out), 0, "{end}");
        assert!(!rig.view().confirmed && !rig.view().accepting, "{end}");
        if end == "Hidden" {
            rig.after(100, Happened::Recap(RecapInput::Shown));
            assert!(rig.view().unreachable, "shown again, it says the Accept was not sent");
            assert_eq!(rig.view().words, Some(words::RECAP_NOT_SENT));
        }
        let out = rig.after(RECAP_HOLD_MS + 10_000, Happened::Wake);
        assert_eq!(accepts(&out), 0, "{end}: nothing goes later");
        assert!(!rig.view().confirmed);
    }
}

/// C61 (K3): the two-re-hold limit holds for the recap Accept as for the other deeds: the press's
/// count survives the status round trip, and when it is spent the press ends in words.
#[test]
fn an_accept_goes_back_to_wait_at_most_twice_then_ends_in_words() {
    let mut rig = offered(0);
    let mut ask = accept_sent(&mut rig);
    for round in 0..=super::super::confirmation::REHOLD_MAX {
        another_answer_unreadable(&mut rig);
        assert!(!rig.client.grant_ask(ask, rig.now), "round {round}");
        let out = rig.after(1_500, Happened::AskCancelled { ask });
        if round == super::super::confirmation::REHOLD_MAX {
            assert_eq!(accepts(&out), 0);
            assert!(!rig.view().accepting && rig.view().unreachable, "the press's budget is spent: said");
            return;
        }
        assert!(rig.view().accepting, "round {round}: held again");
        ask = replacement_after_check(&mut rig, &out, 200, 200);
    }
    unreachable!();
}

/// C61 (K3): the press's own deadline (a minute from the press) survives the round trip: a hold
/// again after the Accept was asked does not start a new minute from the ask. Red before: the
/// replacement was granted 61 s after the press.
#[test]
fn an_accept_held_again_keeps_the_deadline_of_its_press() {
    let mut rig = cut();
    let pressed = rig.now + 1_000;
    let out = rig.after(1_000, accept());
    let first = replacement_after_check(&mut rig, &out, 1_000, 18_000);
    another_answer_unreadable(&mut rig);
    assert!(!rig.client.grant_ask(first, rig.now));
    let out = rig.after(1_500, Happened::AskCancelled { ask: first });
    assert!(rig.view().accepting);
    let replacement = replacement_after_check(&mut rig, &out, 9_000, 20_000);
    assert!(rig.now < pressed + RECAP_HOLD_MS, "asked within the press's minute");
    rig.now = pressed + RECAP_HOLD_MS + 1;
    assert!(!rig.client.grant_ask(replacement, rig.now), "past the press's own minute");
    rig.after(100, Happened::AskCancelled { ask: replacement });
    assert!(!rig.view().accepting && rig.view().unreachable && !rig.view().confirmed, "ended, and said");
}

/// C61 (L4, MUST 2): an Accept the status check released, handed to the app and not yet granted
/// its write (held in dispatch, or connecting), ends at its press's own minute: core wakes for
/// it, retires it, and the notice says so then, with nothing from the transport. Its grant
/// afterwards is refused. Red before: "Accepting…" for the transport's longer wait.
#[test]
fn a_released_accept_not_yet_granted_ends_at_its_press_deadline() {
    let mut rig = cut();
    let pressed = rig.now + 1_000;
    let out = rig.after(1_000, accept());
    // Released late in the minute (after one hold again), so the transport's own limit falls
    // well past the press's.
    let first = replacement_after_check(&mut rig, &out, 1_000, 18_000);
    another_answer_unreadable(&mut rig);
    assert!(!rig.client.grant_ask(first, rig.now));
    let out = rig.after(1_500, Happened::AskCancelled { ask: first });
    let replacement = replacement_after_check(&mut rig, &out, 9_000, 20_000);
    assert!(flight_until_of(&rig, replacement) > pressed + RECAP_HOLD_MS, "the transport would wait past the minute");
    assert!(rig.view().accepting, "released, connecting");
    let wake = rig.client.next_line_ms().expect("a wake is set");
    assert!(wake <= pressed + RECAP_HOLD_MS, "woken for the press's minute, not the transport's: {wake} vs {}", pressed + RECAP_HOLD_MS);
    rig.now = pressed + RECAP_HOLD_MS;
    let out = rig.happen_lined(Happened::Wake);
    assert_eq!(accepts(&out), 0);
    assert!(!rig.view().accepting && rig.view().unreachable && !rig.view().confirmed, "ended at the press's minute, and said");
    assert!(!rig.client.grant_ask(replacement, rig.now), "never written after it");
    assert_eq!(rig.client.orphan_deed(), None);
}

fn flight_until_of(rig: &Rig, ask: u64) -> u64 {
    rig.client.live.as_ref().unwrap().flight.iter().find(|flight| flight.id == ask).and_then(|flight| flight.until).unwrap()
}

/// C63: what a test server at the session's address answers while the server behind its proxy
/// is away.
fn proxy_page() -> (u16, Vec<u8>) {
    (502, b"<html><body>Bad Gateway</body></html>".to_vec())
}

/// C61 (F2): a proxy's complete JSON error: readable, and still no answer of the server's.
fn json_404() -> (u16, Vec<u8>) {
    (404, br#"{"error":"Not Found","status":404}"#.to_vec())
}

/// C63: answers everything `out` asks, as the server does at this time: the proxy's page until
/// `back`, then the server. Rows are read from either journal as asked. Gives the time a batch
/// of rows was sent, if one was.
fn serve(rig: &mut Rig, page: fn() -> (u16, Vec<u8>), out: Vec<Do>, back: u64, checks: &mut Vec<u64>) -> Option<u64> {
    let mut todo = out;
    for _ in 0..64 {
        let mut next = Vec::new();
        for thing in &todo {
            match thing {
                Do::Ask(ask) if ask.url.ends_with(proto::HELLO) => {
                    checks.push(rig.now);
                    let reply = if rig.now >= back { recap_hello() } else { page() };
                    next.extend(rig.after(50, answered(ask.id, reply)));
                }
                Do::Ask(ask) if ask.url.ends_with(ev::recap::NOTICE_PATH) => {
                    let reply = if rig.now >= back { recap_notice(4, 1) } else { page() };
                    next.extend(rig.after(50, answered(ask.id, reply)));
                }
                Do::Ask(ask) if ask.url.ends_with(ev::recap::PATH) || ask.url.ends_with(ev::SEND_PATH) => return Some(rig.now),
                Do::Journal(JournalDo::ReadEvents { read, life, .. }) => {
                    let (read, life) = (*read, *life);
                    next.extend(rig.after(0, Happened::EventsRead { read, account: ours(), life, events: vec![placed(1)] }));
                }
                _ => {}
            }
        }
        for effect in rig.client.take_recap_journal() {
            if let RecapJournalDo::Read { read, .. } = effect {
                next.extend(rig.after(0, Happened::Recap(RecapInput::Read { read, account: ours(), life: 1, rows: vec![recap_row()] })));
            }
        }
        if next.is_empty() {
            return None;
        }
        todo = next;
    }
    None
}

/// C63: after an unreadable answer (a proxy's page for the rows' own batch), listening rows
/// waiting ask core's check themselves, never two within 15 s, so the rows are on the server
/// within about half a minute of it being reachable again, with nothing pressed and only the
/// line's own wake driving core. Either journal's rows (the play log, and the recap form's),
/// the server back at once, within the 30 s retry, after it, and after a long time away. Red
/// before: nothing asked the server by itself, and the rows waited for a press.
#[test]
fn waiting_rows_reach_the_server_within_half_a_minute_of_its_return_with_nothing_pressed() {
    rows_reach_the_server_after(proxy_page, 0);
}

/// C61 (F2): the same after a complete JSON error from a proxy for the rows' own batch (HTTP 404
/// with a JSON error object): core rejects it and takes the confirmation away, and the rows ask
/// the check themselves within the pace. Red before: only an unreadable page or a cut call made
/// them ask, and they waited for unrelated work.
#[test]
fn waiting_rows_ask_the_check_themselves_after_a_json_error_for_their_batch() {
    rows_reach_the_server_after(json_404, 0);
}

/// C61 (F3): the recap rows' retry is kept on the wall clock (as it is taken) and wakes core on
/// the line's. Their batch answered "busy" with the server still confirmed (nothing else wakes
/// core), and the two clocks the same or an hour apart either way: the rows go again at their
/// retry, 30 s on. Red before: the wall time was handed out as a line time, an hour late (wall
/// ahead) or never (wall behind). The rows' return after a proxy's page holds with them apart.
#[test]
fn the_recap_rows_retry_wakes_core_on_the_lines_clock_when_the_wall_clock_differs() {
    for skew in [-3_600_000, 0, 3_600_000] {
        let case = format!("wall {skew:+} ms");
        let mut rig = offered_skewed(4, skew);
        rig.after(1_000, Happened::EventsWaiting { account: ours(), life: 1, pending: 0, from_sequence: 1 });
        rig.after(0, recap_waiting());
        let first = send_recap_row(&mut rig);
        let out = rig.after(100, answered(first, refused(Refusal::Busy { retry_after_seconds: None })));
        assert!(rig.client.active_confirmed(), "{case}: busy is the server answering");
        let busy = rig.now;
        let mut checks = Vec::new();
        let mut sent = serve(&mut rig, proxy_page, out, 0, &mut checks);
        while sent.is_none() && rig.now < busy + 2 * 3_600_000 {
            let Some(wake) = rig.client.next_line_ms().filter(|wake| *wake > rig.now) else { break };
            let out = rig.after(wake - rig.now, Happened::Wake);
            sent = serve(&mut rig, proxy_page, out, 0, &mut checks);
        }
        let sent = sent.unwrap_or_else(|| panic!("{case}: the rows never went again (now +{} ms)", rig.now - busy));
        assert!((busy + 30_000..=busy + 31_000).contains(&sent), "{case}: sent again {} ms after busy", sent - busy);
        assert!(checks.is_empty(), "{case}: no check was owed: {checks:?}");
    }
    for skew in [3_600_000, -3_600_000] {
        rows_reach_the_server_after(proxy_page, skew);
    }
}

fn rows_reach_the_server_after(page: fn() -> (u16, Vec<u8>), wall_skew: i64) {
    for legacy in [false, true] {
        for away_ms in [0, 12_000, 47_000, 200_000, 20 * 60_000] {
            let case = format!("legacy {legacy}, away {away_ms} ms, wall {wall_skew:+} ms");
            let mut rig = offered_skewed(4, wall_skew);
            let first = if legacy {
                let out = rig.after(1_000, Happened::EventsWaiting { account: ours(), life: 1, pending: 1, from_sequence: 1 });
                let (read, _, life) = read_asked(&out).expect("a read");
                let out = rig.after(0, Happened::EventsRead { read, account: ours(), life, events: vec![placed(1)] });
                ask_to(&out, ev::SEND_PATH).id
            } else {
                rig.after(1_000, Happened::EventsWaiting { account: ours(), life: 1, pending: 0, from_sequence: 1 });
                rig.after(0, recap_waiting());
                send_recap_row(&mut rig)
            };
            let mut checks = Vec::new();
            let out = rig.after(100, answered(first, page()));
            assert!(!rig.client.active_confirmed(), "{case}: the page cleared the server's confirmation");
            let paged = rig.now;
            let back = paged + away_ms;
            let mut sent = serve(&mut rig, page, out, back, &mut checks);
            while sent.is_none() && rig.now < back + 120_000 {
                let Some(wake) = rig.client.next_line_ms().filter(|wake| *wake > rig.now) else { break };
                let out = rig.after(wake - rig.now, Happened::Wake);
                sent = serve(&mut rig, page, out, back, &mut checks);
            }
            let sent = sent.unwrap_or_else(|| panic!("{case}: the rows never went (checks at {checks:?}, now {})", rig.now));
            assert!(sent <= back + 31_000, "{case}: sent {} ms after the server was back", sent - back);
            assert!(checks.windows(2).all(|pair| pair[1] - pair[0] >= RECHECK_QUICK_MS), "{case}: at most one check per 15 s: {checks:?}");
            if away_ms > 30_000 {
                assert!(checks.len() >= 2, "{case}: asked again while away: {checks:?}");
            }
        }
    }
}

// ---------------------------------------------------------------------------------------
// C64: while the row is in view, what it shows is no older than about 15 s behind the server
// ---------------------------------------------------------------------------------------

fn unwanted() -> Happened {
    Happened::Recap(RecapInput::Unwanted)
}

/// Runs the line's own wakes (and nothing else) for `for_ms`, answering each ask with
/// `answer` 200 ms later. Returns when each ask went (the line's clock) and its url.
fn wakes_for(rig: &mut Rig, for_ms: u64, answer: &mut dyn FnMut(&str) -> Option<Happened>) -> Vec<(u64, String)> {
    let until = rig.now + for_ms;
    let mut went = Vec::new();
    let mut note = |rig: &mut Rig, out: Vec<Do>, went: &mut Vec<(u64, String)>| {
        let mut pending: Vec<(u64, String)> = asks(&out).iter().map(|ask| (ask.id, ask.url.clone())).collect();
        while let Some((id, url)) = pending.pop() {
            went.push((rig.now, url.clone()));
            if let Some(event) = answer(&url) {
                let event = match event {
                    Happened::Answered { status, body, .. } => Happened::Answered { ask: id, status, body },
                    Happened::Failed { failure, .. } => Happened::Failed { ask: id, failure },
                    other => other,
                };
                let out = rig.after(200, event);
                pending.extend(asks(&out).iter().map(|ask| (ask.id, ask.url.clone())));
            }
        }
    };
    loop {
        let Some(wake) = rig.client.next_line_ms().filter(|wake| *wake > rig.now && *wake <= until) else {
            rig.now = until;
            return went;
        };
        let out = rig.after(wake - rig.now, Happened::Wake);
        note(rig, out, &mut went);
    }
}

fn answer_status(version: u64) -> impl FnMut(&str) -> Option<Happened> {
    move |url: &str| {
        let body = if url.ends_with(proto::HELLO) { recap_hello() } else { recap_notice(version, 1) };
        Some(answered(0, body))
    }
}

fn notice_times(went: &[(u64, String)]) -> Vec<u64> {
    went.iter().filter(|(_, url)| url.ends_with(ev::recap::NOTICE_PATH)).map(|(at, _)| *at).collect()
}

/// In view, the notice's state is asked again 15 s after each ask, on the line's own wake,
/// with nothing pressed and no timer in the app; out of view, nothing at all. Red without the
/// change: nothing was asked after the first "wanted" however long the row stayed in view.
#[test]
fn the_row_in_view_is_asked_again_every_15_s_and_never_out_of_view() {
    let mut rig = offered(0);
    let first = check(&rig.after(0, wanted()));
    let asked = rig.now;
    rig.after(200, answered(first, recap_notice(0, 1)));
    let went = wakes_for(&mut rig, 61_000, &mut answer_status(0));
    let step = RECAP_WANTED_MS;
    assert_eq!(notice_times(&went), vec![asked + step, asked + 2 * step, asked + 3 * step, asked + 4 * step], "{went:?}");
    assert_eq!(went.len(), 4, "reads of the notice's state only: {went:?}");
    assert_eq!(row(&rig), RecapRow::Offered);
    // Out of view: no wake for it and nothing asked over minutes.
    rig.after(1_000, unwanted());
    assert!(wakes_for(&mut rig, 180_000, &mut answer_status(0)).is_empty());
    for _ in 0..6 {
        assert!(notice_asks(&rig.after(20_000, Happened::Tick)).is_empty(), "out of view: nothing");
    }
    // In view again, long after the last ask: asked at once (the server's own check first if
    // its yes lapsed meanwhile), then each 15 s again.
    let out = rig.after(1_000, wanted());
    let out = match asks(&out).iter().find(|ask| ask.url.ends_with(proto::HELLO)).map(|ask| ask.id) {
        Some(hello) => rig.after(200, answered(hello, recap_hello())),
        None => out,
    };
    let again = check(&out);
    let asked = rig.now;
    rig.after(200, answered(again, recap_notice(0, 1)));
    let went = wakes_for(&mut rig, 16_000, &mut answer_status(0));
    assert_eq!(notice_times(&went), vec![asked + step]);
}

/// Hostile order: in view, out, in again inside 15 s: one ask, and the next 15 s after it,
/// not 15 s after coming back. Red if coming back into view started its own ask or its own
/// 15 s.
#[test]
fn in_view_out_and_in_again_inside_15_s_asks_once() {
    let mut rig = offered(0);
    let first = check(&rig.after(0, wanted()));
    let asked = rig.now;
    rig.after(200, answered(first, recap_notice(0, 1)));
    assert!(notice_asks(&rig.after(2_800, unwanted())).is_empty());
    assert!(notice_asks(&rig.after(3_000, wanted())).is_empty(), "in again inside 15 s: nothing");
    assert!(notice_asks(&rig.after(1_000, unwanted())).is_empty());
    assert!(notice_asks(&rig.after(1_000, wanted())).is_empty());
    assert!(rig.client.next_line_ms().is_some_and(|wake| wake == asked + RECAP_WANTED_MS), "due 15 s after the one ask");
    let left = asked + RECAP_WANTED_MS + 1_000 - rig.now;
    let went = wakes_for(&mut rig, left, &mut answer_status(0));
    assert_eq!(notice_times(&went), vec![asked + RECAP_WANTED_MS], "{went:?}");
}

/// In view but Offline, or signed out: nothing asked and no wake for it; Offline off again
/// with the row still in view, asked at once.
#[test]
fn the_row_in_view_asks_nothing_offline_or_signed_out() {
    let mut rig = offered(0);
    let first = check(&rig.after(0, wanted()));
    rig.after(200, answered(first, recap_notice(0, 1)));
    rig.after(1_000, Happened::Offline(true));
    assert!(rig.client.recap_view_due().is_none());
    assert!(wakes_for(&mut rig, 120_000, &mut answer_status(0)).is_empty(), "never while Offline");
    for _ in 0..3 {
        assert!(asks(&rig.after(20_000, Happened::Tick)).is_empty(), "never while Offline");
    }

    let mut rig = offered(0);
    let first = check(&rig.after(0, wanted()));
    rig.after(200, answered(first, recap_notice(0, 1)));
    rig.after(1_000, Happened::Pressed(Press::SignOut));
    assert!(rig.client.recap_view_due().is_none());
    let went = wakes_for(&mut rig, 120_000, &mut |_| None);
    assert!(notice_times(&went).is_empty(), "never while signed out: {went:?}");
}

/// Hostile order: a re-ask's answer arriving after sign-out, or after another account signed
/// in, changes nothing: no state, no yes, nothing recorded or asked for it. Red if the late
/// yes was taken for the session in hand.
#[test]
fn a_reask_answered_after_sign_out_or_for_another_account_changes_nothing() {
    // After sign-out.
    let mut rig = offered(0);
    let first = check(&rig.after(0, wanted()));
    rig.after(200, answered(first, recap_notice(0, 1)));
    let went = rig.after(RECAP_WANTED_MS - 200, Happened::Wake);
    let reask = check(&went);
    rig.after(500, Happened::Pressed(Press::SignOut));
    rig.client.take_recap_journal();
    let out = rig.after(500, answered(reask, notice_for(ev::recap::NOTICE_VERSION, account(), 1)));
    assert!(rig.client.recap_status().is_none());
    assert!(notice_asks(&out).is_empty() && rig.client.take_recap_journal().is_empty(), "nothing for it");

    // Another account signed in meanwhile: its row is its own.
    let mut rig = offered(0);
    let first = check(&rig.after(0, wanted()));
    rig.after(200, answered(first, recap_notice(0, 1)));
    let reask = check(&rig.after(RECAP_WANTED_MS - 200, Happened::Wake));
    let out = rig.after(500, Happened::Pressed(Press::SignOut));
    let mut pending: Vec<(u64, String)> = asks(&out).iter().map(|ask| (ask.id, ask.url.clone())).collect();
    let out = rig.after(500, Happened::Pressed(sign_in("nexus.example.org", "bo@example.org")));
    pending.extend(asks(&out).iter().map(|ask| (ask.id, ask.url.clone())));
    for _ in 0..40 {
        let Some(at) = pending.iter().position(|(id, url)| *id != reask
            && [proto::HELLO, account::SIGN_IN, ev::recap::NOTICE_PATH].iter().any(|path| url.ends_with(path)))
        else {
            let out = rig.after(1_000, Happened::Wake);
            if asks(&out).is_empty() { break }
            pending.extend(asks(&out).iter().map(|ask| (ask.id, ask.url.clone())));
            continue;
        };
        let (id, url) = pending.remove(at);
        let out = if url.ends_with(proto::HELLO) {
            rig.after(100, answered(id, recap_hello()))
        } else if url.ends_with(account::SIGN_IN) {
            rig.after(100, answered(id, signed_in_other()))
        } else {
            rig.after(100, answered(id, notice_for(0, other_account(), 1)))
        };
        pending.extend(asks(&out).iter().map(|ask| (ask.id, ask.url.clone())));
    }
    let before = rig.view();
    assert_eq!((before.account.account, before.row), (other_account(), Some(RecapRow::Offered)));
    rig.client.take_recap_journal();
    rig.after(500, answered(reask, notice_for(ev::recap::NOTICE_VERSION, account(), 1)));
    let after = rig.view();
    assert_eq!((after.account.account, after.row, after.confirmed), (other_account(), Some(RecapRow::Offered), false));
    assert!(rig.client.take_recap_journal().is_empty(), "nothing recorded for either account");
}

/// Hostile order: a re-ask out while Accept is pressed. The press wins: it waits for that read
/// and is then sent; no re-ask is due while it is held or out; and the older reading, even
/// arriving after the yes, never undoes it. Red if the re-ask's reading moved the row back to
/// offered, or a re-ask went beside the press.
#[test]
fn a_reask_out_while_accept_is_pressed_never_undoes_the_press() {
    // The read answered first: the press then goes, and its yes stands.
    let mut rig = offered(0);
    let first = check(&rig.after(0, wanted()));
    rig.after(200, answered(first, recap_notice(0, 1)));
    let reask = check(&rig.after(RECAP_WANTED_MS - 200, Happened::Wake));
    let out = rig.after(300, accept());
    assert_eq!(accepts(&out), 0, "one call to the notice at a time: the press waits for the read");
    assert!(rig.view().accepting && rig.client.recap_view_due().is_none(), "no re-ask due beside the press");
    let out = rig.after(300, answered(reask, recap_notice(0, 1)));
    let press = notice_asks(&out).into_iter().find(|(_, accept)| *accept).expect("the press, sent").0;
    assert!(rig.client.recap_view_due().is_none());
    rig.after(300, answered(press, recap_notice(ev::recap::NOTICE_VERSION, 1)));
    assert_eq!(row(&rig), RecapRow::Accepted);
    // The next re-ask, 15 s on: still accepted, read only.
    let went = wakes_for(&mut rig, RECAP_WANTED_MS + 1_000, &mut answer_status(ev::recap::NOTICE_VERSION));
    assert_eq!(notice_times(&went).len(), 1);
    assert_eq!(row(&rig), RecapRow::Accepted);

    // The read failed while the press waited on it (the press ends saying the server was not
    // reached, C53); pressed again, sent and granted; then the failed read's answer, the older
    // reading, comes after the yes.
    let mut rig = offered(0);
    let first = check(&rig.after(0, wanted()));
    rig.after(200, answered(first, recap_notice(0, 1)));
    let reask = check(&rig.after(RECAP_WANTED_MS - 200, Happened::Wake));
    let reask_at = rig.now;
    rig.after(300, accept());
    let out = rig.after(10_000, failed(reask));
    assert_eq!(accepts(&out), 0);
    let view = rig.view();
    assert!(view.unreachable && !view.accepting, "{view:?}");
    assert!(rig.client.recap_view_due().is_some_and(|due| due >= reask_at + RECAP_WANTED_MS), "paced from the last ask");
    let mut out = rig.after(1_000, accept());
    let mut press = None;
    for _ in 0..10 {
        if let Some((id, _)) = notice_asks(&out).into_iter().find(|(_, accept)| *accept) { press = Some(id); break }
        out = match asks(&out).iter().find(|ask| ask.url.ends_with(proto::HELLO)).map(|ask| ask.id) {
            Some(hello) => rig.after(200, answered(hello, recap_hello())),
            None => match notice_asks(&out).first() {
                Some((status, _)) => rig.after(200, answered(*status, recap_notice(0, 1))),
                None => {
                    let wake = rig.client.next_line_ms().filter(|wake| *wake > rig.now).expect("woken for the press");
                    rig.after(wake - rig.now, Happened::Wake)
                }
            },
        };
    }
    let press = press.expect("the press, sent once the server is checked");
    rig.after(300, answered(press, recap_notice(ev::recap::NOTICE_VERSION, 1)));
    assert_eq!(row(&rig), RecapRow::Accepted);
    rig.after(300, answered(reask, recap_notice(0, 1)));
    let view = rig.view();
    assert_eq!((view.row, view.confirmed), (Some(RecapRow::Accepted), true), "the older reading never undoes the press");
}

/// Hostile order: the server unreachable while the row stays in view. Asked no faster than
/// once per 15 s (the notice's state, or the server's own check when its yes went), the row
/// keeps what it knew, and no words come of a background reading. Red if a failed re-ask
/// was asked again sooner, or said "couldn't reach".
#[test]
fn the_server_unreachable_with_the_row_in_view_asks_no_faster_than_15_s_and_says_nothing() {
    for known in [0, ev::recap::NOTICE_VERSION] {
        let mut rig = offered(known);
        let first = check(&rig.after(0, wanted()));
        rig.after(200, answered(first, recap_notice(known, 1)));
        let before = rig.view();
        let went = wakes_for(&mut rig, 180_000, &mut |_| Some(failed(0)));
        let times: Vec<u64> = went.iter().map(|(at, _)| *at).collect();
        assert!(times.len() >= 6, "kept asking, known {known}: {went:?}");
        assert!(times.windows(2).all(|pair| pair[1] - pair[0] >= RECAP_WANTED_MS), "no faster than 15 s, known {known}: {went:?}");
        assert!(times.windows(2).all(|pair| pair[1] - pair[0] <= RECAP_WANTED_MS + 1_000), "and no slower, known {known}: {went:?}");
        let view = rig.view();
        assert_eq!((view.row, view.confirmed, view.notice), (before.row, before.confirmed, before.notice), "known {known}");
        assert!(view.words.is_none() && !view.unreachable && !view.accepting, "no words for a background reading, known {known}: {view:?}");
        // The server back: the row reads it within one more ask.
        let went = wakes_for(&mut rig, RECAP_WANTED_MS + 2_000, &mut answer_status(ev::recap::NOTICE_VERSION));
        assert!(!notice_times(&went).is_empty(), "known {known}: {went:?}");
        assert_eq!(row(&rig), RecapRow::Accepted, "known {known}");
    }
}

/// X18 fault 5: accepted on another device while the row stays in view here: it says
/// accepted within 15 s, with nothing pressed and the row never leaving the screen.
#[test]
fn accepted_on_another_device_shows_within_15_s_while_the_row_stays_in_view() {
    let mut rig = offered(0);
    let first = check(&rig.after(0, wanted()));
    rig.after(200, answered(first, recap_notice(0, 1)));
    rig.now += 3_000;
    let accepted_elsewhere = rig.now;
    let went = wakes_for(&mut rig, RECAP_WANTED_MS, &mut answer_status(ev::recap::NOTICE_VERSION));
    assert_eq!(notice_times(&went).len(), 1, "{went:?}");
    assert!(notice_times(&went)[0] <= accepted_elsewhere + RECAP_WANTED_MS);
    let view = rig.view();
    assert_eq!((view.row.unwrap(), view.row.unwrap().words()), (RecapRow::Accepted, words::RECAP_ROW_ACCEPTED));
}
