//! C53: Accept on the recap notice after a cut call. A cut call clears the server's
//! confirmation and leaves its backend seen; the press must still end in something the person
//! sees, ask the server at once, and switch nothing without the server's yes, for that account,
//! that sign-in, that life and the notice status that was on screen, once.

use super::*;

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

/// The notice offered (the account's status 0), then a call cut: the server's confirmation is
/// gone and its backend is still the one seen. From here the rig answers nothing by itself.
fn cut() -> Rig {
    let mut rig = Rig::new(DeviceKind::Pc);
    // The line's clock and the rig's together from the start, as the apps drive core.
    rig.client.advance_line_clock(rig.now);
    let start = rig.start(Kept { saved: Some(saved(4)), device_secret: Some(our_key()), ..Kept::default() });
    rig.happen(Happened::Recap(RecapInput::Enable));
    let out = rig.reply(ask_to(&start, proto::HELLO).id, recap_hello());
    let notice = ask_to(&out, ev::recap::NOTICE_PATH).id;
    if let Some(devices) = asks(&out).iter().find(|ask| ask.url.ends_with(account::LIST_DEVICES)).map(|ask| ask.id) {
        rig.reply(devices, devices_body(4, vec![this_device()]));
    }
    rig.reply(notice, recap_notice(0, 1));
    assert!(rig.client.live.as_ref().unwrap().flight.is_empty(), "nothing left out");
    // Past C32's 15 s since the start's own check.
    rig.now = rig.now.max(rig.client.line_clock()) + 20_000;
    assert!(rig.view().notice.is_some());
    rig.confirm = false;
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

/// Rule 3: Offline drops a held Accept, and while Offline a press asks nothing and says the
/// server can't be reached.
#[test]
fn offline_drops_a_held_accept_and_a_press_while_offline_asks_nothing() {
    let mut rig = cut();
    let out = rig.after(1_000, accept());
    ask_to(&out, proto::HELLO);
    rig.after(1_000, Happened::Offline(true));
    assert!(!rig.view().accepting);
    let out = rig.after(1_000, accept());
    assert!(asks(&out).is_empty());
    let view = rig.view();
    assert!(view.unreachable && !view.accepting && !view.confirmed);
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
