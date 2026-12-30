//! C61: a deed that changes the account for good, out when another call's answer cannot be
//! read (a 404 page, a proxy's 502 page, a body cut short), and a deed whose own answer cannot
//! be read. A deed asked with the right password ends done and said done, or not done and said
//! so; never "done" on a guess and never an error for one that was done. All names, addresses
//! and passwords are made up.

use super::*;
use super::super::confirmation::REHOLD_MAX;
use super::super::parked::LATE_WITHIN_MS;

/// Another call's answer that is not the backend's: a 404 page, a proxy's 502 page, a body cut
/// short.
fn unreadable() -> [(&'static str, (u16, Vec<u8>)); 3] {
    [
        ("a 404 page", (404, b"<html><body><h1>Not Found</h1></body></html>".to_vec())),
        ("a proxy's 502 page", (502, b"<html><head><title>502 Bad Gateway</title></head></html>".to_vec())),
        ("a body cut short", (200, br#"{"done":{"result":{"starts":0,"rec"#.to_vec())),
    ]
}

/// An answer stamped by our backend (`X-Nexus-Backend`), as the real server stamps every one.
fn stamped(rig: &mut Rig, ask: u64, (status, body): (u16, Vec<u8>)) -> Vec<Do> {
    rig.happen(Happened::Answered { ask, status, body: AnswerBody::new(body).with_backend(Some(backend())) })
}

/// The driver asks to write the ask, now.
fn write(rig: &mut Rig, ask: u64) -> bool {
    let now = rig.client.line_clock();
    rig.client.grant_ask(ask, now)
}

fn page() -> events::StatsPage {
    events::StatsPage { starts: 0, recent: Vec::new(), next: None, account_revision: Some(9) }
}

fn at_life(life: u64) -> Receipt {
    receipt_full(backend(), account(), 1, life, 1)
}

/// The delete as both apps make it, from the stats page and its stamp.
fn deletion(rig: &Rig) -> (AppScope, events::HistoryDeletion) {
    let scope = rig.client.app_session().unwrap().scope;
    let stamp = at_life(scope.life).stamp;
    let deletion = events::HistoryDeletion::new(scope.head(), &stamp, &page(), account::RequestId::new(72).unwrap()).unwrap();
    (scope, deletion)
}

fn grant_body(deletion: &events::HistoryDeletion) -> account::WireBody {
    deletion.grant(account::Password::presented(PASSWORD).unwrap()).unwrap()
}

fn delete_body(deletion: &events::HistoryDeletion) -> account::WireBody {
    let (status, body) = done(account::GrantIssued { grant: account::GrantSecret::from_bytes([4; 32]) }, at_life(1));
    deletion.spend(status, &body).unwrap()
}

fn stats_body(scope: AppScope) -> account::WireBody {
    account::encode(&events::StatsRequest::summary(scope.head())).unwrap()
}

fn saved_life(rig: &Rig) -> u64 {
    rig.client.live.as_ref().unwrap().saved.as_ref().unwrap().life
}

/// Another call out at the same time (the stats, as Your stats asks them), answered with
/// something that is not the backend's: the origin's epoch moves.
fn another_answer_unreadable(rig: &mut Rig, scope: AppScope, request: u64, other: (u16, Vec<u8>)) {
    let out = feature_post(rig, request, scope, events::STATS_PATH, &stats_body(scope));
    let ask = ask_to(&out, events::STATS_PATH).id;
    let epoch = rig.client.epoch(NEXUS);
    rig.reply(ask, other);
    assert!(rig.client.epoch(NEXUS) > epoch, "the unreadable answer moved the epoch");
    assert!(!rig.client.active_confirmed());
}

fn delete_asks(out: &[Do]) -> Vec<&Ask> {
    asks(out).into_iter().filter(|ask| ask.url.ends_with(account::DELETE_LISTENING_DATA)).collect()
}

// ---------------------------------------------------------------------------------------------
// R1, path A: the delete was written, then another answer could not be read
// ---------------------------------------------------------------------------------------------

/// Red before C61: the delete's answer came under the old epoch, `common` gave it back without
/// taking its receipt, the app was told "checked" with the session still on life 1, and the
/// phone said "Sign in again or turn off Offline mode to continue." (Windows closed the dialog
/// without a word and kept the history.)
#[test]
fn a_written_delete_is_done_and_its_new_life_taken_when_another_answer_cannot_be_read() {
    for (what, other) in unreadable() {
        let mut rig = running(1);
        let (scope, deletion) = deletion(&rig);
        let out = feature_post(&mut rig, 1, scope, account::DELETE_LISTENING_DATA, &delete_body(&deletion));
        let delete = only_ask(&out).id;
        assert!(write(&mut rig, delete), "{what}: the delete is written");
        another_answer_unreadable(&mut rig, scope, 2, other);

        let out = stamped(&mut rig, delete, done(SignedOut {}, at_life(2)));
        assert_eq!(app_result(&out, 1), Some(AppResult::Checked), "{what}");
        let kept = index_of(&out, |item| matches!(item, Do::Keep(Keep::Saved(saved)) if saved.life == 2));
        let journal = index_of(&out, |item| matches!(item, Do::Journal(JournalDo::LifeMoved { life: 2, .. })));
        let completion = index_of(&out, |item| matches!(item, Do::AppResult { request: 1, result: AppResult::Checked }));
        assert!(kept < journal && journal < completion, "{what}: kept, then the journal told, then the app");
        assert_eq!(rig.client.app_session().unwrap().scope.life, 2, "{what}: the session is on the new life");
        // What the app reads of it: done, at the life now in place (the phone's confirm step).
        let (status, body) = done(SignedOut {}, at_life(2));
        assert_eq!(deletion.confirmed_life(status, &body), Ok(2));
    }
}

/// The lead's question (closing round): on the old build a delete whose late answer was dropped
/// left core on the old life; a song started afterwards was journaled under it, and its rows
/// were thrown away (never sent, no loss counted) when a later answer carried the new life. By
/// design now: on every path that tells the app "deleted" (a late stamped answer, an unstamped
/// one taken after its check, core's own read), the new life is kept and the journal moved to it
/// BEFORE the app is told, so nothing recorded after the words can land under the old life.
#[test]
fn the_new_life_is_in_place_before_the_app_is_told_a_delete_was_done() {
    let fence = |out: &[Do], result: AppResult, how: &str, rig: &Rig| {
        let kept = index_of(out, |item| matches!(item, Do::Keep(Keep::Saved(saved)) if saved.life == 2));
        let journal = index_of(out, |item| matches!(item, Do::Journal(JournalDo::LifeMoved { life: 2, .. })));
        let told = index_of(out, |item| matches!(item, Do::AppResult { request: 1, result: given } if *given == result));
        assert!(kept < journal && journal < told, "{how}: kept, then the journal moved, then the app told: {out:?}");
        let journal = rig.client.live.as_ref().unwrap().journal().map(|(_, life)| life);
        assert_eq!(journal, Some(2), "{how}: what is recorded from now on is under the new life");
    };
    for how in ["late, stamped", "late, unstamped, taken after the check", "own answer unreadable, core's read"] {
        let mut rig = running(1);
        let (scope, deletion) = deletion(&rig);
        if how.starts_with("own") {
            let (_, read) = unsure_delete(&mut rig, 0);
            let out = answer_read(&mut rig, read, 2);
            fence(&out, AppResult::Done { life: 2 }, how, &rig);
            continue;
        }
        let out = feature_post(&mut rig, 1, scope, account::DELETE_LISTENING_DATA, &delete_body(&deletion));
        let delete = only_ask(&out).id;
        assert!(write(&mut rig, delete));
        another_answer_unreadable(&mut rig, scope, 2, (502, b"<html>Bad Gateway</html>".to_vec()));
        if how == "late, stamped" {
            let out = stamped(&mut rig, delete, done(SignedOut {}, at_life(2)));
            fence(&out, AppResult::Checked, how, &rig);
            continue;
        }
        rig.confirm = false;
        let out = rig.reply(delete, done(SignedOut {}, at_life(2)));
        let out = rig.pace(out);
        assert_eq!(rig.client.live.as_ref().unwrap().journal().map(|(_, life)| life), Some(1), "{how}: not yet");
        let check = ask_to(&out, proto::HELLO).id;
        let out = rig.reply(check, hello_from(backend(), &["accounts"]));
        fence(&out, AppResult::Checked, how, &rig);
    }
}

/// Found on the rig (closing round, D1 on 78dc8e3): the delete written, another call's answer a
/// 404 page, the check back, and then a third call's answer (the recap notice's status) carrying
/// the new life before the delete's own answer, the server having done it. The life move
/// retired the delete's flight as a call of the old life: the driver stopped reading its answer
/// and the window said nothing was deleted, of an account still signed in. A written delete is
/// not retired by the life it moved: its own answer ends it as done; lost, the reconciliation
/// finds the life moved and says done.
#[test]
fn a_written_delete_whose_new_life_comes_first_on_another_answer_is_still_done() {
    for lost in [false, true] {
        let mut rig = running(1);
        let (scope, deletion) = deletion(&rig);
        let out = feature_post(&mut rig, 1, scope, account::DELETE_LISTENING_DATA, &delete_body(&deletion));
        let delete = only_ask(&out).id;
        assert!(write(&mut rig, delete));
        another_answer_unreadable(&mut rig, scope, 2, (404, b"<html>Not Found</html>".to_vec()));
        // Another call (the rig answers its check: our server), answered at the new life.
        let out = feature_post(&mut rig, 3, scope, events::STATS_PATH, &stats_body(scope));
        assert!(rig.client.active_confirmed());
        let other = ask_to(&out, events::STATS_PATH).id;
        assert!(write(&mut rig, other));
        let out = stamped(&mut rig, other, done(page(), at_life(2)));
        assert_eq!(saved_life(&rig), 2, "lost {lost}: the new life is taken from the other answer");
        assert_eq!(app_result(&out, 1), None, "lost {lost}: nothing said of the delete yet");
        assert!(rig.client.knows_ask(delete), "lost {lost}: the delete's answer is still read");
        assert!(rig.client.app_call_written(1) && rig.client.app_call_waiting(1));

        // Lost: core already holds the moved life, so the reconciliation says done at once.
        let out = if lost {
            rig.fail(delete, How::Cut)
        } else {
            stamped(&mut rig, delete, done(SignedOut {}, at_life(2)))
        };
        let mut out = out;
        let result = loop {
            if let Some(result) = app_result(&out, 1) {
                break result;
            }
            out = wake(&mut rig);
        };
        let expected = if lost { AppResult::Done { life: 2 } } else { AppResult::Checked };
        assert_eq!(result, expected, "lost {lost}");
        assert!(!rig.client.app_call_waiting(1));
    }
}

/// C2: with no stamp, a late answer waits for a check of the address. Our server: taken, and the
/// app told; another server, or none: nothing taken, and the app told it is not known (it was
/// written).
#[test]
fn an_unstamped_late_answer_waits_for_the_check_and_is_taken_only_if_it_names_ours() {
    for (named, taken) in [(Some(backend()), true), (Some(stranger()), false), (None, false)] {
        let mut rig = running(1);
        let (scope, deletion) = deletion(&rig);
        let out = feature_post(&mut rig, 1, scope, account::DELETE_LISTENING_DATA, &delete_body(&deletion));
        let delete = only_ask(&out).id;
        assert!(write(&mut rig, delete));
        another_answer_unreadable(&mut rig, scope, 2, (404, b"<html>Not Found</html>".to_vec()));
        rig.confirm = false;

        let out = rig.reply(delete, done(SignedOut {}, at_life(2)));
        let out = rig.pace(out);
        assert_eq!(app_result(&out, 1), None, "{named:?}: given only after the check");
        assert!(rig.client.app_call_waiting(1));
        assert_eq!(saved_life(&rig), 1, "{named:?}: nothing taken yet");
        let check = ask_to(&out, proto::HELLO).id;
        let out = match named {
            Some(id) => rig.reply(check, hello_from(id, &["accounts"])),
            None => rig.fail(check, How::Connect),
        };
        if taken {
            assert_eq!(app_result(&out, 1), Some(AppResult::Checked));
            assert_eq!(saved_life(&rig), 2);
            assert_eq!(rig.client.app_session().unwrap().scope.life, 2);
        } else {
            // K6: written, and not confirmed: core reconciles it. Another server at the address
            // can be asked nothing (not known at once); with the check failed, core's reads
            // find no answer by the limit: not known.
            assert_eq!(saved_life(&rig), 1, "{named:?}: nothing of an unconfirmed answer is taken");
            let mut out = out;
            let result = loop {
                if let Some(result) = app_result(&out, 1) {
                    break result;
                }
                assert!(rig.client.app_call_written(1), "{named:?}: still written");
                out = match asks(&out).into_iter().find(|ask| ask.url.ends_with(proto::HELLO)).map(|ask| ask.id) {
                    Some(check) => rig.fail(check, How::Connect),
                    None => wake(&mut rig),
                };
            };
            assert_eq!(result, AppResult::Unsure, "{named:?}: written, and not confirmed");
            assert_eq!(saved_life(&rig), 1, "{named:?}: nothing of an unconfirmed answer is taken");
        }
        assert!(!rig.client.app_call_waiting(1));
    }
}

// ---------------------------------------------------------------------------------------------
// R2, path B: not yet written when the epoch moved
// ---------------------------------------------------------------------------------------------

/// Red before C61: the write was refused, and the call failed at once as not reached. Each step
/// of the delete (the stats, the grant with the password, the delete) waits for the check
/// instead, and goes once it names our server.
#[test]
fn a_delete_step_not_yet_written_waits_for_the_check_and_then_goes() {
    for (what, other) in unreadable() {
        for step in [events::STATS_PATH, account::GRANT, account::DELETE_LISTENING_DATA] {
            let mut rig = running(1);
            let (scope, deletion) = deletion(&rig);
            let body = match step {
                events::STATS_PATH => stats_body(scope),
                account::GRANT => grant_body(&deletion),
                _ => delete_body(&deletion),
            };
            let out = feature_post(&mut rig, 1, scope, step, &body);
            let first = ask_to(&out, step).id;
            another_answer_unreadable(&mut rig, scope, 2, other.clone());

            assert!(!write(&mut rig, first), "{what} {step}: refused at the write, the epoch moved");
            assert!(rig.client.app_call_waiting(1), "{what} {step}: held again, not failed");
            assert!(!rig.client.app_call_written(1));
            // A grant is not a step: the check is due a moment from now, so even a driver that
            // says nothing more wakes to ask it (the epoch search found this one).
            let origin = rig.client.active_origin().unwrap().to_owned();
            assert!(rig.client.check_scheduled(&origin), "{what} {step}: a check is due");
            let clock = rig.client.line_clock();
            assert!(rig.client.next_line_ms().is_some_and(|wake| wake > clock), "{what} {step}: at a future wake: {:?} at {clock}", rig.client.next_line_ms());
            // The driver says it dropped the ask: the check is asked, our server answers it, and
            // the same call goes again under a new number, with the same body.
            let out = rig.happen(Happened::AskCancelled { ask: first });
            assert_eq!(app_result(&out, 1), None, "{what} {step}");
            let again = ask_to(&out, step);
            assert_eq!(again.app_request, Some(1));
            assert_ne!(again.id, first);
            assert_eq!(again.body.as_ref().unwrap().expose(), std::str::from_utf8(body.bytes()).unwrap());
            let again = again.id;
            assert!(write(&mut rig, again), "{what} {step}");
            let answer = match step {
                events::STATS_PATH => done(page(), at_life(1)),
                account::GRANT => done(account::GrantIssued { grant: account::GrantSecret::from_bytes([4; 32]) }, at_life(1)),
                _ => done(SignedOut {}, at_life(2)),
            };
            let out = stamped(&mut rig, again, answer);
            assert_eq!(app_result(&out, 1), Some(AppResult::Checked), "{what} {step}");
            if step == account::DELETE_LISTENING_DATA {
                assert_eq!(rig.client.app_session().unwrap().scope.life, 2);
            }
        }
    }
}

/// The lead's ruling on C3: a call held again is never written once its caller has gone (the
/// person was already told it stopped). A delete never happens after the app said it did not.
#[test]
fn a_delete_held_again_is_never_written_once_its_caller_has_gone() {
    let mut rig = running(1);
    let (scope, deletion) = deletion(&rig);
    let out = feature_post(&mut rig, 1, scope, account::DELETE_LISTENING_DATA, &delete_body(&deletion));
    let delete = only_ask(&out).id;
    another_answer_unreadable(&mut rig, scope, 2, (502, b"<html>Bad Gateway</html>".to_vec()));
    rig.confirm = false;
    assert!(!write(&mut rig, delete));
    let out = rig.happen(Happened::AskCancelled { ask: delete });
    let out = rig.pace(out);
    let check = ask_to(&out, proto::HELLO).id;

    // The app gives up on it (its own limit, the dialog closed): told to core.
    rig.happen(Happened::AppCancelled { request: 1 });
    assert!(!rig.client.app_call_waiting(1));
    // Our server answers the check: nothing of the delete goes.
    let out = rig.reply(check, hello());
    assert!(rig.client.active_confirmed());
    assert!(delete_asks(&out).is_empty(), "{out:?}");
    assert_eq!(app_result(&out, 1), None);
    let out = rig.happen(Happened::TransportChanged);
    assert!(delete_asks(&out).is_empty());
    assert!(!rig.client.live.as_ref().unwrap().flight.iter().any(|flight| matches!(flight.what, Purpose::App { request: 1, .. })));
}

/// R2's bound: the server truly out of reach, the held delete ends in words, and nothing goes.
#[test]
fn a_delete_held_again_ends_as_not_reached_when_the_server_cannot_be_reached() {
    let mut rig = running(1);
    let (scope, deletion) = deletion(&rig);
    let out = feature_post(&mut rig, 1, scope, account::DELETE_LISTENING_DATA, &delete_body(&deletion));
    let delete = only_ask(&out).id;
    another_answer_unreadable(&mut rig, scope, 2, (404, b"Not Found".to_vec()));
    rig.confirm = false;
    assert!(!write(&mut rig, delete));
    let out = rig.happen(Happened::AskCancelled { ask: delete });
    let out = rig.pace(out);
    let check = ask_to(&out, proto::HELLO).id;
    let out = rig.fail(check, How::Connect);
    // Not written: "not reached", which the apps say as "nothing was deleted".
    assert_eq!(app_result(&out, 1), Some(AppResult::Unreachable));
    assert!(delete_asks(&out).is_empty());
    assert!(!rig.client.app_call_waiting(1));
    assert_eq!(saved_life(&rig), 1);
}

/// R2's bound: a server that keeps answering garbage cannot keep a call waiting: held again at
/// most `REHOLD_MAX` times, then not reached.
#[test]
fn a_call_is_held_again_at_most_twice() {
    let mut rig = running(1);
    let (scope, deletion) = deletion(&rig);
    let out = feature_post(&mut rig, 1, scope, account::DELETE_LISTENING_DATA, &delete_body(&deletion));
    let mut delete = only_ask(&out).id;
    for round in 0..u64::from(REHOLD_MAX) {
        another_answer_unreadable(&mut rig, scope, 10 + round, (404, b"Not Found".to_vec()));
        assert!(!write(&mut rig, delete));
        assert!(rig.client.app_call_waiting(1), "round {round}");
        let out = rig.happen(Happened::AskCancelled { ask: delete });
        delete = delete_asks(&out)[0].id;
    }
    another_answer_unreadable(&mut rig, scope, 20, (404, b"Not Found".to_vec()));
    assert!(!write(&mut rig, delete));
    let out = rig.happen(Happened::AskCancelled { ask: delete });
    assert_eq!(app_result(&out, 1), Some(AppResult::Unreachable));
    assert!(delete_asks(&out).is_empty());
}

/// A write refused for a reason other than the epoch stands: Offline on, nothing waits.
#[test]
fn a_write_refused_for_offline_is_not_held_again() {
    let mut rig = running(1);
    let (scope, deletion) = deletion(&rig);
    let out = feature_post(&mut rig, 1, scope, account::DELETE_LISTENING_DATA, &delete_body(&deletion));
    let delete = only_ask(&out).id;
    let out = rig.happen(Happened::Offline(true));
    assert_eq!(app_result(&out, 1), Some(AppResult::Stopped));
    assert!(!write(&mut rig, delete));
    assert!(!rig.client.app_call_waiting(1));
}

// ---------------------------------------------------------------------------------------------
// The wrong password
// ---------------------------------------------------------------------------------------------

/// The wrong password, even with the grant's answer late and unstamped after another answer
/// could not be read: refused in words, the delete never asked, nothing deleted.
#[test]
fn the_wrong_password_is_refused_in_words_and_nothing_is_deleted() {
    for late in [false, true] {
        let mut rig = running(1);
        let (scope, deletion) = deletion(&rig);
        let out = feature_post(&mut rig, 1, scope, account::GRANT, &grant_body(&deletion));
        let grant = only_ask(&out).id;
        assert!(write(&mut rig, grant));
        if late {
            another_answer_unreadable(&mut rig, scope, 2, (404, b"Not Found".to_vec()));
        }
        let wrong = reply(Reply::<account::GrantIssued>::Refused(Refusal::NotAllowed(account::NotAllowed::WrongLogin)));
        let out = rig.reply(grant, wrong.clone());
        assert_eq!(app_result(&out, 1), Some(AppResult::Checked), "late: {late}");
        assert_eq!(
            deletion.spend(wrong.0, &wrong.1).unwrap_err(),
            events::HistoryDeleteError::Refused(Refusal::NotAllowed(account::NotAllowed::WrongLogin)),
        );
        assert!(delete_asks(&out).is_empty());
        assert_eq!(saved_life(&rig), 1);
    }
}

// ---------------------------------------------------------------------------------------------
// R5, K6: the delete's own answer cannot be read after it was written: core reconciles it
// ---------------------------------------------------------------------------------------------

/// Core's own read of the stats for a reconciliation (it carries no app request).
fn reconcile_read(out: &[Do]) -> Option<u64> {
    asks(out).into_iter().find(|ask| ask.url.ends_with(events::STATS_PATH) && ask.app_request.is_none()).map(|ask| ask.id)
}

fn flight_until(rig: &Rig, ask: u64) -> u64 {
    rig.client.live.as_ref().unwrap().flight.iter().find(|flight| flight.id == ask).and_then(|flight| flight.until).unwrap()
}

/// A delete written, whose own answer is a proxy page (case 0), cut (1), a cut body (2), or the
/// server's "not dealt with", which it can say after saving the delete (3, K8): no verdict on a
/// guess; the call is still written (K2), and core reads the stats itself. Gives core's read.
fn unsure_delete(rig: &mut Rig, case: usize) -> (AppScope, u64) {
    let (scope, deletion) = deletion(rig);
    let out = feature_post(rig, 1, scope, account::DELETE_LISTENING_DATA, &delete_body(&deletion));
    let delete = only_ask(&out).id;
    assert!(write(rig, delete));
    let out = match case {
        0 => rig.reply(delete, (502, b"<html>Bad Gateway</html>".to_vec())),
        1 => rig.fail(delete, How::Cut),
        2 => rig.reply(delete, (200, br#"{"done":{"result":{},"rec"#.to_vec())),
        _ => rig.reply(delete, refused(Refusal::NotDealtWith)),
    };
    assert_eq!(app_result(&out, 1), None, "case {case}: nothing said on a guess");
    assert!(rig.client.app_call_written(1) && rig.client.app_call_waiting(1), "case {case}: still written, and waited on");
    assert_eq!(saved_life(rig), 1, "case {case}: nothing taken on a guess");
    let read = reconcile_read(&out).unwrap_or_else(|| panic!("case {case}: core reads the stats: {out:?}"));
    (scope, read)
}

/// Core's read, written and answered by the server at `life`.
fn answer_read(rig: &mut Rig, read: u64, life: u64) -> Vec<Do> {
    assert!(write(rig, read));
    stamped(rig, read, done(page(), at_life(life)))
}

/// The driver's next wake, and what it asks.
fn wake(rig: &mut Rig) -> Vec<Do> {
    let at = rig.client.next_line_ms().expect("a wake is set");
    assert!(at > rig.client.line_clock(), "P5: the wake is ahead");
    rig.client.advance_line_clock(at);
    rig.happen(Happened::Wake)
}

/// Red before C61: a proxy page, a cut answer, a cut body or "not dealt with" for the delete
/// itself was said as "couldn't reach" or "couldn't complete": a guess. Now core reads the
/// stats itself, and the life tells: moved, done, with the new life in place.
#[test]
fn a_delete_whose_own_answer_cannot_be_read_is_reconciled_by_core() {
    for case in 0..4 {
        let mut rig = running(1);
        let (_, read) = unsure_delete(&mut rig, case);
        let out = answer_read(&mut rig, read, 2);
        assert_eq!(app_result(&out, 1), Some(AppResult::Done { life: 2 }), "case {case}");
        assert_eq!(rig.client.app_session().unwrap().scope.life, 2, "case {case}: and the life is in place");
        // L2: given, and nothing more is done for it; written, and the result, kept until the app
        // says it has it.
        assert!(!rig.client.app_call_waiting(1), "case {case}: given");
        assert!(rig.client.app_call_written(1) && rig.client.app_call_result(1) == Some(AppResult::Done { life: 2 }), "case {case}: kept");
        rig.happen(Happened::AppTaken { request: 1 });
        assert!(!rig.client.app_call_written(1) && rig.client.app_call_result(1).is_none(), "case {case}: taken, and over");
    }
}

/// The lead's case: the proxy gave up on the delete while the backend was still doing it. The
/// first read still shows the old life (nothing is said); the delete lands before the second:
/// done.
#[test]
fn a_delete_that_lands_between_the_first_and_second_read_is_done() {
    for case in 0..4 {
        let mut rig = running(1);
        let (_, read) = unsure_delete(&mut rig, case);
        rig.confirm = false;
        let out = answer_read(&mut rig, read, 1);
        assert_eq!(app_result(&out, 1), None, "case {case}: one read is not a fact");
        assert!(reconcile_read(&out).is_none(), "case {case}: the next read waits its gap");
        let before = rig.client.line_clock();
        let out = wake(&mut rig);
        assert!(rig.client.line_clock() - before <= RECONCILE_GAP_MS, "case {case}: a moment, not a wait");
        let read = reconcile_read(&out).unwrap_or_else(|| panic!("case {case}: {out:?}"));
        let out = answer_read(&mut rig, read, 2);
        assert_eq!(app_result(&out, 1), Some(AppResult::Done { life: 2 }), "case {case}");
    }
}

/// K6: the reads that never show it end "nothing deleted yet" (what was seen), never "nothing
/// was deleted", at ONE limit from the first read: with each read answered at once, and with
/// each answered just inside its own wait (every wait cut to what is left of the limit).
#[test]
fn a_delete_the_reads_never_show_ends_in_what_was_seen_at_one_limit() {
    for just_inside in [false, true] {
        let mut rig = running(1);
        let (_, mut read) = unsure_delete(&mut rig, 1);
        rig.confirm = false;
        let first = rig.client.line_clock();
        let mut reads = 1;
        let result = loop {
            let until = flight_until(&rig, read);
            assert!(until <= first + RECONCILE_MS, "{just_inside}: read {reads}'s wait fits the one limit");
            if just_inside {
                rig.client.advance_line_clock(until - 1);
            }
            let out = answer_read(&mut rig, read, 1);
            if let Some(result) = app_result(&out, 1) {
                break result;
            }
            let out = wake(&mut rig);
            match (reconcile_read(&out), app_result(&out, 1)) {
                (Some(next), None) => {
                    read = next;
                    reads += 1;
                }
                (None, Some(result)) => break result,
                other => panic!("{just_inside}: {other:?}"),
            }
        };
        assert_eq!(result, AppResult::NotYet, "{just_inside}");
        assert!(rig.client.line_clock() <= first + RECONCILE_MS, "{just_inside}: ended at the limit");
        assert!(if just_inside { reads == 1 } else { (4..=6).contains(&reads) }, "{just_inside}: {reads} reads");
        assert_eq!(saved_life(&rig), 1);
    }
    assert!(events::stats::NOT_DELETED_YET.contains("nothing deleted yet"));
    assert!(!events::stats::NOT_DELETED_YET.contains("Nothing was deleted"));
}

/// K6: core holds the session's life as a number that only rises. Once another answer has shown
/// the new life, the delete is done; the reconciliation's own read, answered last with the old
/// body, takes nothing back and says nothing more.
#[test]
fn an_old_stats_body_read_last_never_takes_back_a_delete_core_has_seen() {
    let mut rig = running(1);
    let (scope, read) = unsure_delete(&mut rig, 1);
    assert!(write(&mut rig, read));
    let out = feature_post(&mut rig, 2, scope, events::STATS_PATH, &stats_body(scope));
    let page_read = asks(&out).into_iter().find(|ask| ask.app_request == Some(2)).unwrap().id;
    assert!(write(&mut rig, page_read));
    let out = stamped(&mut rig, page_read, done(page(), at_life(2)));
    assert_eq!(app_result(&out, 1), Some(AppResult::Done { life: 2 }));
    let out = stamped(&mut rig, read, done(page(), at_life(1)));
    assert_eq!(app_result(&out, 1), None, "said once");
    assert!(kept_saved(&out).iter().all(|saved| saved.life >= 2));
    assert_eq!(saved_life(&rig), 2);
}

/// K6 with the server out of reach: every check fails, no read is ever answered, and the
/// delete ends not known (never "nothing was deleted") at the one limit.
#[test]
fn an_unsure_delete_with_the_server_out_of_reach_ends_not_known_at_the_limit() {
    let mut rig = running(1);
    rig.confirm = false;
    let (scope, deletion) = deletion(&rig);
    let out = feature_post(&mut rig, 1, scope, account::DELETE_LISTENING_DATA, &delete_body(&deletion));
    let delete = only_ask(&out).id;
    assert!(write(&mut rig, delete));
    let first = rig.client.line_clock();
    let mut out = rig.fail(delete, How::Timeout);
    let result = loop {
        if let Some(result) = app_result(&out, 1) {
            break result;
        }
        assert!(rig.client.app_call_written(1), "written until its result is given (K2)");
        out = match asks(&out).into_iter().find(|ask| ask.url.ends_with(proto::HELLO)).map(|ask| ask.id) {
            Some(check) => rig.fail(check, How::Connect),
            None => wake(&mut rig),
        };
    };
    assert_eq!(result, AppResult::Unsure);
    assert!(rig.client.line_clock() <= first + RECONCILE_MS + HELLO_WITHIN_MS, "within the limit (a check out at its end)");
    assert_eq!(saved_life(&rig), 1);
}

/// K6, K7 in core: a reconciliation cut off (Offline switched on, the account signed out) ends
/// not known at once: nothing is sent, and nothing is said done or not done.
#[test]
fn a_reconciliation_cut_off_ends_not_known() {
    for cut in ["Offline", "sign-out"] {
        let mut rig = running(1);
        let (_, read) = unsure_delete(&mut rig, 0);
        let out = rig.happen(if cut == "Offline" { Happened::Offline(true) } else { Happened::Pressed(Press::SignOut) });
        assert_eq!(app_result(&out, 1), Some(AppResult::Unsure), "{cut:?}");
        assert!(!write(&mut rig, read), "{cut:?}: its read is not written");
        // L2: kept for the app (even signed out since) until it says it has the result.
        assert!(rig.client.app_call_written(1) && rig.client.app_call_result(1) == Some(AppResult::Unsure), "{cut:?}");
    }
}

/// Not written, no answer: not reached, as before (nothing was deleted).
#[test]
fn a_delete_that_failed_before_its_write_is_not_reached() {
    let mut rig = running(1);
    let (scope, deletion) = deletion(&rig);
    let out = feature_post(&mut rig, 1, scope, account::DELETE_LISTENING_DATA, &delete_body(&deletion));
    let delete = only_ask(&out).id;
    let out = rig.fail(delete, How::Connect);
    assert_eq!(app_result(&out, 1), Some(AppResult::Unreachable));
}

// ---------------------------------------------------------------------------------------------
// R4: the epoch's protections hold
// ---------------------------------------------------------------------------------------------

/// A late answer, stamped or not, never moves the life of another account, another server,
/// another restore, or a session signed out since.
#[test]
fn a_late_answer_never_moves_another_accounts_servers_or_restores_life() {
    let written = |rig: &mut Rig| {
        let (scope, deletion) = deletion(rig);
        let out = feature_post(rig, 1, scope, account::DELETE_LISTENING_DATA, &delete_body(&deletion));
        let delete = only_ask(&out).id;
        assert!(write(rig, delete));
        another_answer_unreadable(rig, scope, 2, (404, b"Not Found".to_vec()));
        delete
    };

    // Signed out since: the call ends with the session (written: unsure), and its answer is
    // not taken by anyone.
    let mut rig = running(1);
    let delete = written(&mut rig);
    let out = rig.press(Press::SignOut);
    assert_eq!(app_result(&out, 1), Some(AppResult::Unsure));
    let out = stamped(&mut rig, delete, done(SignedOut {}, at_life(2)));
    assert!(kept_saved(&out).is_empty());
    assert!(rig.client.app_session().is_none());

    // Another account named in the receipt. L3 (MUST 3): a written delete whose answer cannot
    // be taken for its scope is not known, never "not done": reconciled.
    let mut rig = running(1);
    let delete = written(&mut rig);
    let out = stamped(&mut rig, delete, done(SignedOut {}, receipt_full(backend(), AccountId::new(999).unwrap(), 1, 2, 1)));
    assert_eq!(app_result(&out, 1), None);
    assert!(reconcile_read(&out).is_some() && rig.client.app_call_waiting(1), "reconciled: {out:?}");
    assert_eq!(saved_life(&rig), 1);

    // An older restore number: not this backend's present.
    let mut rig = running(1);
    let delete = written(&mut rig);
    let out = stamped(&mut rig, delete, done(SignedOut {}, receipt_full(backend(), account(), 0, 2, 1)));
    assert_eq!(app_result(&out, 1), None);
    assert!(reconcile_read(&out).is_some() && rig.client.app_call_waiting(1), "reconciled: {out:?}");
    assert_eq!(saved_life(&rig), 1);

    // A newer restore number: the data was put back; the session goes, the life does not move.
    // Not known (the reconciliation is cut off with the session).
    let mut rig = running(1);
    let delete = written(&mut rig);
    let out = stamped(&mut rig, delete, done(SignedOut {}, receipt_full(backend(), account(), 2, 2, 1)));
    assert_eq!(app_result(&out, 1), Some(AppResult::Unsure));
    assert!(kept_saved(&out).iter().all(|saved| saved.life == 1));

    // Another server's stamp on the answer.
    let mut rig = running(1);
    let delete = written(&mut rig);
    let out = rig.happen(Happened::Answered {
        ask: delete, status: 200,
        body: AnswerBody::new(done(SignedOut {}, receipt_full(stranger(), account(), 1, 2, 1)).1).with_backend(Some(stranger())),
    });
    assert_eq!(app_result(&out, 1), Some(AppResult::Stopped));
    assert_eq!(saved_life(&rig), 1);

    // Our stamp on the wire, another server's in the receipt.
    let mut rig = running(1);
    let delete = written(&mut rig);
    let out = stamped(&mut rig, delete, done(SignedOut {}, receipt_full(stranger(), account(), 1, 2, 1)));
    assert_ne!(app_result(&out, 1), Some(AppResult::Checked));
    assert_eq!(saved_life(&rig), 1);
}

/// R4: a late answer from before a sign-out is never taken by the session signed in after it
/// (the call ended with the sign-out; its answer belongs to no one now).
#[test]
fn a_late_answer_from_before_a_sign_out_is_never_taken_by_the_next_sign_in() {
    let mut rig = running(1);
    let (scope, deletion) = deletion(&rig);
    let out = feature_post(&mut rig, 1, scope, account::DELETE_LISTENING_DATA, &delete_body(&deletion));
    let delete = only_ask(&out).id;
    assert!(write(&mut rig, delete));
    rig.press(Press::SignOut);
    let hello_ask = ask_to(&rig.sign_in_press(), proto::HELLO).id;
    let sign_in = ask_to(&rig.reply(hello_ask, hello()), account::SIGN_IN).id;
    rig.reply(sign_in, signed_in_body(1));
    let before = rig.client.app_session().unwrap().scope;
    let out = stamped(&mut rig, delete, done(SignedOut {}, at_life(5)));
    assert!(kept_saved(&out).is_empty(), "{out:?}");
    assert_eq!(rig.client.app_session().unwrap().scope, before);
}

// ---------------------------------------------------------------------------------------------
// R3: the other pressed deeds
// ---------------------------------------------------------------------------------------------

fn change_password() -> Press {
    Press::ChangePassword {
        current: Typed::new(PASSWORD),
        new: Typed::new("another long made-up password"),
        again: Typed::new("another long made-up password"),
    }
}

/// Changing the password, not yet written when another answer cannot be read: held for the
/// check, then sent, then "changed". Red before C61: "can't be reached" at once.
#[test]
fn a_password_change_not_yet_written_waits_for_the_check_and_then_goes() {
    let mut rig = running(1);
    let scope = rig.client.app_session().unwrap().scope;
    let out = rig.press(change_password());
    let change = ask_to(&out, account::CHANGE_PASSWORD).id;
    another_answer_unreadable(&mut rig, scope, 2, (404, b"Not Found".to_vec()));
    assert!(!write(&mut rig, change));
    let out = rig.happen(Happened::AskCancelled { ask: change });
    assert_eq!(rig.shown().password.state, PasswordState::Working, "still working, not failed");
    let again = ask_to(&out, account::CHANGE_PASSWORD).id;
    assert!(write(&mut rig, again));
    stamped(&mut rig, again, done(PasswordChanged {}, receipt(1)));
    assert_eq!(rig.shown().password.state, PasswordState::Changed);
}

/// Changing the password, written, its answer late: "changed" (as before C61).
#[test]
fn a_written_password_change_is_changed_when_another_answer_cannot_be_read() {
    let mut rig = running(1);
    let scope = rig.client.app_session().unwrap().scope;
    let change = ask_to(&rig.press(change_password()), account::CHANGE_PASSWORD).id;
    assert!(write(&mut rig, change));
    another_answer_unreadable(&mut rig, scope, 2, (404, b"Not Found".to_vec()));
    stamped(&mut rig, change, done(PasswordChanged {}, receipt(1)));
    assert_eq!(rig.shown().password.state, PasswordState::Changed);
}

/// R5 for the password: written, its own answer cannot be read: the words say it is not known.
/// Red before C61: "Your Nexus server can't be reached. Try again when it can.", a guess.
#[test]
fn a_written_password_change_whose_answer_cannot_be_read_says_it_is_not_known() {
    for case in 0..2 {
        let mut rig = running(1);
        let change = ask_to(&rig.press(change_password()), account::CHANGE_PASSWORD).id;
        assert!(write(&mut rig, change));
        match case {
            0 => rig.reply(change, (502, b"<html>Bad Gateway</html>".to_vec())),
            _ => rig.fail(change, How::Cut),
        };
        assert_eq!(rig.shown().password.state, PasswordState::CantReach);
        assert_eq!(rig.shown().password.words, words::PASSWORD_UNCONFIRMED, "case {case}");
    }
    // Not written: can't be reached, as before.
    let mut rig = running(1);
    let change = ask_to(&rig.press(change_password()), account::CHANGE_PASSWORD).id;
    rig.fail(change, How::Connect);
    assert_eq!(rig.shown().password.words, words::password(PasswordState::CantReach, 0, false));
}

/// Opens the devices list with another device signed in, and presses its Sign out.
fn force_out(rig: &mut Rig) -> u64 {
    let out = rig.press(Press::OpenDevices);
    let list = ask_to(&out, account::LIST_DEVICES).id;
    rig.reply(list, devices_body(1, vec![this_device(), device(4, Some(80), false)]));
    ask_to(&rig.press(Press::ForceOut { device: 4 }), account::FORCE_OUT).id
}

fn device_words(rig: &Rig) -> String {
    rig.client.live.as_ref().unwrap().devices.words.clone()
}

/// Signing another device out, not yet written when another answer cannot be read: held, then
/// sent, then done. Red before C61: "can't be reached" at once.
#[test]
fn a_force_out_not_yet_written_waits_for_the_check_and_then_goes() {
    let mut rig = running(1);
    let scope = rig.client.app_session().unwrap().scope;
    let first = force_out(&mut rig);
    another_answer_unreadable(&mut rig, scope, 2, (502, b"<html>Bad Gateway</html>".to_vec()));
    assert!(!write(&mut rig, first));
    let out = rig.happen(Happened::AskCancelled { ask: first });
    let again = ask_to(&out, account::FORCE_OUT).id;
    assert!(write(&mut rig, again));
    stamped(&mut rig, again, done(ForcedOut { music_cut_off: true }, receipt(1)));
    assert_eq!(device_words(&rig), words::devices(words::Devices::ForcedOut { music_cut_off: true }));
}

/// R5 for a force out: written, its answer cannot be read: the words say it is not known, and
/// the list is asked again (it shows whether that device is signed out).
#[test]
fn a_written_force_out_whose_answer_cannot_be_read_says_so_and_asks_the_list_again() {
    let mut rig = running(1);
    let first = force_out(&mut rig);
    assert!(write(&mut rig, first));
    let out = rig.reply(first, (502, b"<html>Bad Gateway</html>".to_vec()));
    assert_eq!(device_words(&rig), words::devices(words::Devices::Unconfirmed));
    assert_eq!(asks_to(&out, account::LIST_DEVICES), 1, "the list asked again: {out:?}");
}

/// The JSON bridge gives the phone the same answers.
#[test]
fn the_json_bridge_says_whether_a_call_is_still_held_and_written() {
    let mut rig = running(1);
    let (scope, deletion) = deletion(&rig);
    let out = feature_post(&mut rig, 1, scope, account::DELETE_LISTENING_DATA, &delete_body(&deletion));
    let delete = only_ask(&out).id;
    let ask = |client: &mut Client| -> serde_json::Value {
        serde_json::from_slice(&client.call_json(br#"{"app_call":{"request":1}}"#)).unwrap()
    };
    assert_eq!(ask(&mut rig.client), serde_json::json!({"waiting": true, "written": false}));
    assert!(write(&mut rig, delete));
    assert_eq!(ask(&mut rig.client), serde_json::json!({"waiting": true, "written": true}));
    let out = rig.fail(delete, How::Cut);
    // K2, K6: being reconciled, it is still waited on and written.
    assert_eq!(app_result(&out, 1), None);
    assert_eq!(ask(&mut rig.client), serde_json::json!({"waiting": true, "written": true}));
    let read = reconcile_read(&out).unwrap();
    let out = answer_read(&mut rig, read, 2);
    assert_eq!(app_result(&out, 1), Some(AppResult::Done { life: 2 }));
    assert_eq!(serde_json::to_value(AppResult::Unsure).unwrap(), "unsure");
    assert_eq!(serde_json::to_value(AppResult::NotYet).unwrap(), "not_yet");
    assert_eq!(serde_json::to_value(AppResult::Done { life: 2 }).unwrap(), serde_json::json!({"done": {"life": 2}}));
    // L2: written until the app says it has the result.
    assert_eq!(ask(&mut rig.client), serde_json::json!({"waiting": false, "written": true}));
    let now = rig.client.line_clock();
    let taken = serde_json::json!({"happened": {"event": {"app_taken": {"request": 1}}, "given": {"now_ms": now}}});
    let answer: serde_json::Value = serde_json::from_slice(&rig.client.call_json(taken.to_string().as_bytes())).unwrap();
    assert!(answer.get("error").is_none(), "{answer}");
    assert_eq!(ask(&mut rig.client), serde_json::json!({"waiting": false, "written": false}));
}

// ---------------------------------------------------------------------------------------------
// Closing round: K1 parked whole, K2 the parked lifecycle, K5 dropped held deeds, K8 "not dealt
// with", K10 one grant
// ---------------------------------------------------------------------------------------------

/// A deed written, then another answer that is not the backend's, then the deed's own answer
/// with no stamp. Gives what that answer brought; `rig.confirm` is off from here.
fn late_unstamped(rig: &mut Rig, ask: u64, answer: (u16, Vec<u8>)) -> Vec<Do> {
    let scope = rig.client.app_session().unwrap().scope;
    assert!(write(rig, ask));
    another_answer_unreadable(rig, scope, 90, (404, b"<html>Not Found</html>".to_vec()));
    rig.confirm = false;
    let out = rig.reply(ask, answer);
    rig.pace(out)
}

fn check_in(out: &[Do]) -> u64 {
    ask_to(out, proto::HELLO).id
}

/// K1: a password change's late answer with no stamp says nothing until the check: "working"
/// while parked; ours named, "changed"; another server or none, not known (never "changed" and
/// never "can't reach" on a guess).
#[test]
fn a_late_unstamped_password_answer_says_nothing_until_the_check() {
    for named in [Some(backend()), Some(stranger()), None] {
        let mut rig = running(1);
        let change = ask_to(&rig.press(change_password()), account::CHANGE_PASSWORD).id;
        let out = late_unstamped(&mut rig, change, done(PasswordChanged {}, receipt(1)));
        assert_eq!(rig.shown().password.state, PasswordState::Working, "{named:?}: no verdict yet");
        let check = check_in(&out);
        match named {
            Some(id) => rig.reply(check, hello_from(id, &["accounts"])),
            None => rig.fail(check, How::Connect),
        };
        if named == Some(backend()) {
            assert_eq!(rig.shown().password.state, PasswordState::Changed);
        } else {
            assert_eq!(rig.shown().password.words, words::PASSWORD_UNCONFIRMED, "{named:?}");
        }
    }
}

/// K1: the same for signing another device out: the row stays "working" while parked.
#[test]
fn a_late_unstamped_force_out_answer_says_nothing_until_the_check() {
    for ours in [true, false] {
        let mut rig = running(1);
        let first = force_out(&mut rig);
        let out = late_unstamped(&mut rig, first, done(ForcedOut { music_cut_off: false }, receipt(1)));
        let row = |rig: &Rig| rig.shown().devices.rows.iter().find(|row| row.id == 4).cloned().unwrap();
        assert!(row(&rig).working, "{ours}: no verdict yet");
        let check = check_in(&out);
        if ours {
            rig.reply(check, hello());
            assert_eq!(device_words(&rig), words::devices(words::Devices::ForcedOut { music_cut_off: false }));
        } else {
            rig.fail(check, How::Connect);
            assert_eq!(device_words(&rig), words::devices(words::Devices::Unconfirmed));
            assert!(!row(&rig).working);
        }
    }
}

/// SHOULD 2: two answers parked at one address are each settled on their own merits: one that
/// cannot be taken (another account's) never stops the other's verdict.
#[test]
fn parked_answers_are_each_settled_on_their_own_merits() {
    let mut rig = running(1);
    let (scope, deletion) = deletion(&rig);
    let change = ask_to(&rig.press(change_password()), account::CHANGE_PASSWORD).id;
    assert!(write(&mut rig, change));
    let out = feature_post(&mut rig, 1, scope, account::DELETE_LISTENING_DATA, &delete_body(&deletion));
    let delete = only_ask(&out).id;
    let out = late_unstamped(&mut rig, delete, done(SignedOut {}, receipt_full(backend(), AccountId::new(999).unwrap(), 1, 2, 1)));
    let check = check_in(&out);
    rig.reply(change, done(PasswordChanged {}, receipt(1)));
    let out = rig.reply(check, hello());
    assert_eq!(rig.shown().password.state, PasswordState::Changed, "the password's own verdict");
    // L3: another account's answer is not this one's: the delete is not known, and reconciled.
    assert_eq!(app_result(&out, 1), None, "another account's answer is not this one's");
    assert!(reconcile_read(&out).is_some() && rig.client.app_call_waiting(1), "reconciled: {out:?}");
    assert_eq!(saved_life(&rig), 1);
}

/// K2: a parked answer is never stranded. With its check never answered, the driver is woken
/// for it, and it is settled (not known, then reconciled, for a delete) within its own limit
/// and the reconciliation's; written all the while, never "not reached".
#[test]
fn a_parked_answer_with_no_answer_to_its_check_is_settled_by_its_limit() {
    let mut rig = running(1);
    let (_, deletion) = deletion(&rig);
    let scope = rig.client.app_session().unwrap().scope;
    let out = feature_post(&mut rig, 1, scope, account::DELETE_LISTENING_DATA, &delete_body(&deletion));
    let delete = only_ask(&out).id;
    let parked_at = rig.client.line_clock();
    let mut out = late_unstamped(&mut rig, delete, done(SignedOut {}, at_life(2)));
    assert!(!rig.client.live.as_ref().unwrap().late.is_empty());
    let result = loop {
        if let Some(result) = app_result(&out, 1) {
            break result;
        }
        assert!(rig.client.app_call_written(1));
        let parked = !rig.client.live.as_ref().unwrap().late.is_empty();
        assert!(!parked || rig.client.line_clock() < parked_at + LATE_WITHIN_MS + HELLO_FLOOR_MS * 4, "settled by its limit");
        out = wake(&mut rig);
    };
    assert_eq!(result, AppResult::Unsure, "the check never came: not known");
    assert_eq!(saved_life(&rig), 1);
}

/// K2: no network or Offline: no check is coming, and a parked password answer says at once that
/// it could not be confirmed.
#[test]
fn a_parked_answer_is_settled_when_no_check_can_come() {
    for cut in ["network", "Offline"] {
        let mut rig = running(1);
        let change = ask_to(&rig.press(change_password()), account::CHANGE_PASSWORD).id;
        late_unstamped(&mut rig, change, done(PasswordChanged {}, receipt(1)));
        rig.happen(if cut == "network" { Happened::Network { up: false } } else { Happened::Offline(true) });
        assert_ne!(rig.shown().password.state, PasswordState::Working, "{cut}");
        assert_eq!(rig.shown().password.words, words::PASSWORD_UNCONFIRMED, "{cut}");
        assert!(rig.client.live.as_ref().unwrap().late.is_empty(), "{cut}");
    }
}

/// K2: the app gave up on a parked delete: its receipt is still taken when the check names ours
/// (and gives no result to a caller that is gone).
#[test]
fn a_parked_answer_whose_caller_gave_up_still_has_its_receipt_taken() {
    let mut rig = running(1);
    let (scope, deletion) = deletion(&rig);
    let out = feature_post(&mut rig, 1, scope, account::DELETE_LISTENING_DATA, &delete_body(&deletion));
    let delete = only_ask(&out).id;
    let out = late_unstamped(&mut rig, delete, done(SignedOut {}, at_life(2)));
    let check = check_in(&out);
    // L2: the caller giving up settles the call at once (written: not known), for it to read.
    let out = rig.happen(Happened::AppCancelled { request: 1 });
    assert_eq!(app_result(&out, 1), Some(AppResult::Unsure));
    assert!(!rig.client.app_call_waiting(1) && rig.client.app_call_result(1) == Some(AppResult::Unsure));
    let out = rig.reply(check, hello());
    assert_eq!(app_result(&out, 1), None);
    assert_eq!(saved_life(&rig), 2, "the life it carried is taken");
}

/// K5: every way a held deed is dropped settles it on screen. Held (not written) when the
/// network goes, or when the check names another server: the password sheet and the device row
/// leave "working".
#[test]
fn a_held_deed_dropped_is_never_left_working() {
    for how in ["network", "another server"] {
        let mut rig = running(1);
        let scope = rig.client.app_session().unwrap().scope;
        let first = force_out(&mut rig);
        assert!(write(&mut rig, first));
        rig.reply(first, done(ForcedOut { music_cut_off: false }, receipt(1)));
        let out = rig.press(Press::OpenDevices);
        let list = ask_to(&out, account::LIST_DEVICES).id;
        rig.reply(list, devices_body(1, vec![this_device(), device(5, Some(81), false)]));
        another_answer_unreadable(&mut rig, scope, 2, (404, b"Not Found".to_vec()));
        rig.confirm = false;
        let out = rig.press(change_password());
        assert_eq!(asks_to(&out, account::CHANGE_PASSWORD), 0, "{how}: held for the check");
        let out = rig.press(Press::ForceOut { device: 5 });
        assert_eq!(asks_to(&out, account::FORCE_OUT), 0, "{how}: held for the check");
        assert_eq!(rig.shown().password.state, PasswordState::Working);
        let check = rig.client.live.as_ref().unwrap().flight.iter().find(|flight| matches!(flight.what, Purpose::Verify { .. })).map(|flight| flight.id);
        match how {
            "network" => { rig.happen(Happened::Network { up: false }); }
            _ => { rig.reply(check.unwrap(), hello_from(stranger(), &["accounts"])); }
        }
        assert_ne!(rig.shown().password.state, PasswordState::Working, "{how}: the sheet");
        assert!(rig.shown().devices.rows.iter().all(|row| !row.working), "{how}: the row");
        assert!(rig.client.live.as_ref().unwrap().flight.iter().all(|flight| flight.held.is_none()), "{how}: nothing held");
    }
}

/// K8: for a deed written, "not dealt with" (which the server can say after saving it) is not a
/// refusal: not known. A definite refusal (the wrong password, busy, too many tries) stays one.
#[test]
fn not_dealt_with_after_a_write_is_not_known_and_a_definite_refusal_stays_definite() {
    let mut rig = running(1);
    let change = ask_to(&rig.press(change_password()), account::CHANGE_PASSWORD).id;
    assert!(write(&mut rig, change));
    rig.reply(change, refused(Refusal::NotDealtWith));
    assert_eq!(rig.shown().password.words, words::PASSWORD_UNCONFIRMED);

    let mut rig = running(1);
    let change = ask_to(&rig.press(change_password()), account::CHANGE_PASSWORD).id;
    assert!(write(&mut rig, change));
    rig.reply(change, refused(Refusal::NotAllowed(account::NotAllowed::WrongLogin)));
    assert_eq!(rig.shown().password.state, PasswordState::WrongCurrent);

    let mut rig = running(1);
    let first = force_out(&mut rig);
    assert!(write(&mut rig, first));
    rig.reply(first, refused(Refusal::NotDealtWith));
    assert_eq!(device_words(&rig), words::devices(words::Devices::Unconfirmed));

    for definite in [Refusal::Busy { retry_after_seconds: None }, Refusal::NotAllowed(account::NotAllowed::Denied), Refusal::TooManyTries(Wait::new(3).unwrap())] {
        let mut rig = running(1);
        let (scope, deletion) = deletion(&rig);
        let out = feature_post(&mut rig, 1, scope, account::DELETE_LISTENING_DATA, &delete_body(&deletion));
        let delete = only_ask(&out).id;
        assert!(write(&mut rig, delete));
        let what = format!("{definite:?}");
        let out = rig.reply(delete, refused(definite));
        assert_eq!(app_result(&out, 1), Some(AppResult::Checked), "{what}: the app reads the refusal");
    }
}

/// K10: a grant is a one-use permit: a second for the same ask is refused, and the ask is still
/// waited on once.
#[test]
fn a_second_grant_for_the_same_ask_is_refused() {
    let mut rig = running(1);
    let (scope, deletion) = deletion(&rig);
    let out = feature_post(&mut rig, 1, scope, account::DELETE_LISTENING_DATA, &delete_body(&deletion));
    let delete = only_ask(&out).id;
    assert!(write(&mut rig, delete));
    assert!(!write(&mut rig, delete), "a second write of the same deed");
    assert!(rig.client.knows_ask(delete));
    let out = stamped(&mut rig, delete, done(SignedOut {}, at_life(2)));
    assert_eq!(app_result(&out, 1), Some(AppResult::Checked));
}

// ---------------------------------------------------------------------------------------------
// Second closing round: L1 to L5 in core
// ---------------------------------------------------------------------------------------------

/// L1, L2: core is the only owner of a call's completion. Every call gets exactly one result,
/// kept with whether its deed was written until the app says it took it; the caller giving up
/// settles an unsettled call (written: not known; not written: not reached); a machine stopped
/// for good settles what is left (written: not known; else stopped), for the driver to hand on;
/// and a call some remover forgot is settled by the sweep, never left for a driver to end.
#[test]
fn every_call_gets_exactly_one_result_kept_until_the_app_takes_it() {
    // The caller gives up: not written, not reached.
    let mut rig = running(1);
    let scope = rig.client.app_session().unwrap().scope;
    feature_post(&mut rig, 1, scope, events::STATS_PATH, &stats_body(scope));
    let out = rig.happen(Happened::AppCancelled { request: 1 });
    assert_eq!(app_result(&out, 1), Some(AppResult::Unreachable));
    assert_eq!(rig.client.app_call_result(1), Some(AppResult::Unreachable), "kept for the caller to read");
    let out = rig.happen(Happened::AppCancelled { request: 1 });
    assert_eq!(app_result(&out, 1), None, "one result, once");
    rig.happen(Happened::AppTaken { request: 1 });
    assert_eq!(rig.client.app_call_result(1), None, "taken: forgotten");

    // A remover that took the flight and gave nothing: the sweep settles it in the next step.
    let mut rig = running(1);
    feature_post(&mut rig, 2, scope, events::STATS_PATH, &stats_body(scope));
    rig.client.live.as_mut().unwrap().flight.retain(|flight| !matches!(flight.what, Purpose::App { .. }));
    let out = rig.happen(Happened::Tick);
    assert_eq!(app_result(&out, 2), Some(AppResult::Unreachable));
    assert_eq!(rig.client.orphan_deed(), None);

    // Stopped for good: a delete written is not known; a read, stopped. Both handed on.
    let mut rig = running(1);
    let (scope, deletion) = deletion(&rig);
    let delete = only_ask(&feature_post(&mut rig, 3, scope, account::DELETE_LISTENING_DATA, &delete_body(&deletion))).id;
    assert!(write(&mut rig, delete));
    feature_post(&mut rig, 4, scope, events::STATS_PATH, &stats_body(scope));
    rig.client.stop();
    assert_eq!(rig.client.app_results(), vec![(3, AppResult::Unsure), (4, AppResult::Stopped)]);
    assert!(rig.client.app_call_written(3), "written, until taken");
}

/// The driver's time limit with a result core decided and the worker yet to hand it on (L2,
/// MUST 4): the result is there to read, and the deed is still known written; nothing makes it
/// "not reached". Red before: `results_given` cleared "written" at emission, and the caller's
/// limit said "nothing was deleted".
#[test]
fn a_result_decided_and_not_yet_handed_on_is_read_at_the_callers_limit() {
    let mut rig = running(1);
    let (scope, deletion) = deletion(&rig);
    let delete = only_ask(&feature_post(&mut rig, 1, scope, account::DELETE_LISTENING_DATA, &delete_body(&deletion))).id;
    assert!(write(&mut rig, delete));
    let out = stamped(&mut rig, delete, done(SignedOut {}, at_life(2)));
    assert_eq!(app_result(&out, 1), Some(AppResult::Checked));
    // The worker has not handed it on; the caller's limit comes.
    assert!(rig.client.app_call_written(1) && rig.client.app_call_result(1) == Some(AppResult::Checked));
    let out = rig.happen(Happened::AppCancelled { request: 1 });
    assert_eq!(app_result(&out, 1), None, "nothing new decided");
    assert_eq!(rig.client.app_call_result(1), Some(AppResult::Checked), "the caller reads what core decided");
    // Signed out of since: still that result, for that account.
    rig.press(Press::SignOut);
    assert_eq!(rig.client.app_call_result(1), Some(AppResult::Checked));
}

fn incompatible() -> (u16, Vec<u8>) {
    refused(Refusal::NotAllowed(account::NotAllowed::Incompatible { speaks: Speaks::new(7, 9).unwrap() }))
}

/// Held after an unreadable answer, then released by the matching check: a password change and
/// a force out, each sent again under a new number (not written yet). Returns their new asks.
fn released_deeds(rig: &mut Rig) -> (u64, u64) {
    let scope = rig.client.app_session().unwrap().scope;
    let out = rig.press(Press::OpenDevices);
    let list = ask_to(&out, account::LIST_DEVICES).id;
    rig.reply(list, devices_body(1, vec![this_device(), device(4, Some(80), false)]));
    another_answer_unreadable(rig, scope, 2, (404, b"Not Found".to_vec()));
    rig.confirm = false;
    let held = rig.press(change_password());
    assert_eq!(asks_to(&held, account::CHANGE_PASSWORD), 0);
    rig.press(Press::ForceOut { device: 4 });
    let check = rig.client.live.as_ref().unwrap().flight.iter().find(|flight| matches!(flight.what, Purpose::Verify { .. })).map(|flight| flight.id).unwrap();
    let out = rig.reply(check, hello());
    (ask_to(&out, account::CHANGE_PASSWORD).id, ask_to(&out, account::FORCE_OUT).id)
}

/// L3 (MUST 7): a deed shown as working always has work behind it. A password change and a force
/// out released from hold, and the compatibility fence (another call's current "too old")
/// retiring them before they are written: each says not done. Written first: not known. The
/// deed's own "too old": not done. Red before: both stayed "working" with nothing out.
#[test]
fn a_deed_whose_work_goes_at_the_compatibility_fence_is_settled_in_words() {
    for written in [false, true] {
        let mut rig = running(1);
        let scope = rig.client.app_session().unwrap().scope;
        let (change, force) = released_deeds(&mut rig);
        if written {
            assert!(write(&mut rig, change) && write(&mut rig, force));
        }
        let read = ask_to(&feature_post(&mut rig, 5, scope, events::STATS_PATH, &stats_body(scope)), events::STATS_PATH).id;
        rig.reply(read, incompatible());
        assert_eq!(rig.client.orphan_deed(), None, "{written}: nothing working with nothing behind it");
        let row = rig.shown().devices.rows.iter().find(|row| row.id == 4).cloned().unwrap();
        assert!(!row.working, "{written}");
        if written {
            assert_eq!(rig.shown().password.words, words::PASSWORD_UNCONFIRMED);
            assert_eq!(device_words(&rig), words::devices(words::Devices::Unconfirmed));
        } else {
            assert_eq!(rig.shown().password.state, PasswordState::NotChanged);
            assert_eq!(device_words(&rig), words::devices(words::Devices::NotSignedOut));
        }
    }
    // The deed's own "too old": a definite refusal.
    let mut rig = running(1);
    let (change, force) = released_deeds(&mut rig);
    assert!(write(&mut rig, change));
    rig.reply(change, incompatible());
    assert_eq!(rig.shown().password.state, PasswordState::NotChanged);
    let _ = force;
    assert_eq!(rig.client.orphan_deed(), None);
}

/// MUST 3: a written deed's late answer with no stamp that says "this session has ended" is
/// parked like any other: no verdict and no ending until the check. Ours named: not done, and
/// the ending obeyed. The check failing: not known (a delete reconciled), never "stopped".
/// Red before: the delete was ended "stopped" and the sheet "can't reach" at once.
#[test]
fn a_late_unstamped_ending_waits_for_the_check_like_any_late_answer() {
    for ours in [true, false] {
        let mut rig = running(1);
        let change = ask_to(&rig.press(change_password()), account::CHANGE_PASSWORD).id;
        let out = late_unstamped(&mut rig, change, refused(Refusal::NotSignedIn(account::NotSignedIn::SessionEnded)));
        assert_eq!(rig.shown().password.state, PasswordState::Working, "{ours}: no verdict yet");
        assert!(rig.client.app_session().is_some(), "{ours}: not signed out on an unstamped word");
        let check = check_in(&out);
        if ours {
            rig.reply(check, hello());
            assert!(rig.client.app_session().is_none(), "the ending, ours, obeyed");
        } else {
            rig.fail(check, How::Connect);
            assert_eq!(rig.shown().password.words, words::PASSWORD_UNCONFIRMED);
            assert!(rig.client.app_session().is_some());
        }
    }
    for ours in [true, false] {
        let mut rig = running(1);
        let (scope, deletion) = deletion(&rig);
        let delete = only_ask(&feature_post(&mut rig, 1, scope, account::DELETE_LISTENING_DATA, &delete_body(&deletion))).id;
        let out = late_unstamped(&mut rig, delete, refused(Refusal::NotSignedIn(account::NotSignedIn::SessionEnded)));
        assert_eq!(app_result(&out, 1), None, "{ours}: no verdict yet");
        let check = check_in(&out);
        if ours {
            let out = rig.reply(check, hello());
            assert_eq!(app_result(&out, 1), Some(AppResult::Stopped), "refused by ours: not done");
        } else {
            rig.fail(check, How::Connect);
            assert!(rig.client.app_call_result(1).is_none_or(|result| result == AppResult::Unsure), "not known");
            assert_ne!(rig.client.app_call_result(1), Some(AppResult::Stopped));
        }
    }
}

/// BA8: an ending that waited for the check, once obeyed, keeps the note before the forgetting.
#[test]
fn a_late_ending_obeyed_after_the_check_keeps_a_note_before_forgetting() {
    let mut rig = running(1);
    let change = ask_to(&rig.press(change_password()), account::CHANGE_PASSWORD).id;
    let out = late_unstamped(&mut rig, change, refused(Refusal::NotSignedIn(account::NotSignedIn::SessionEnded)));
    let out = rig.reply(check_in(&out), hello());
    let keep_at = out.iter().position(|thing| matches!(thing, Do::Keep(Keep::Note(_)))).expect("a note is kept");
    let forget_at = out.iter().position(|thing| matches!(thing, Do::Forget(Forget::Saved))).unwrap();
    assert!(keep_at < forget_at);
    assert_eq!(kept_note(&out).unwrap().made_ms, rig.given().now_ms);
}

/// MUST 3 (second half), L3: a parked password answer for an older restore, then a check naming
/// ours: the answer is not this restore's, and the change was written: not known. Red before:
/// "working" for good.
#[test]
fn a_parked_answer_for_another_restore_settles_its_deed_as_not_known() {
    let mut rig = running(1);
    let change = ask_to(&rig.press(change_password()), account::CHANGE_PASSWORD).id;
    let out = late_unstamped(&mut rig, change, done(PasswordChanged {}, receipt_full(backend(), account(), 0, 1, 1)));
    rig.reply(check_in(&out), hello());
    assert_ne!(rig.shown().password.state, PasswordState::Working);
    assert_eq!(rig.shown().password.words, words::PASSWORD_UNCONFIRMED);
    assert_eq!(rig.client.orphan_deed(), None);
}

/// L5 (SHOULD 2): a definite refusal by a server that answered is said as a refusal on the row
/// and the sheet, never as "can't be reached".
#[test]
fn a_definite_refusal_is_said_as_one_on_the_device_row_and_the_password_sheet() {
    let cases = [
        (Refusal::Busy { retry_after_seconds: Wait::new(4) }, words::devices(words::Devices::Busy { seconds: 4 })),
        (Refusal::NotAllowed(account::NotAllowed::AccountOff), words::devices(words::Devices::AccountOff)),
        (Refusal::NotAllowed(account::NotAllowed::Denied), words::devices(words::Devices::NotSignedOut)),
    ];
    for (refusal, said) in cases {
        let mut rig = running(1);
        let first = force_out(&mut rig);
        assert!(write(&mut rig, first));
        rig.reply(first, refused(refusal));
        assert_eq!(device_words(&rig), said);
        assert_ne!(device_words(&rig), words::devices(words::Devices::CantReach));
    }
    let mut rig = running(1);
    let change = ask_to(&rig.press(change_password()), account::CHANGE_PASSWORD).id;
    assert!(write(&mut rig, change));
    rig.reply(change, refused(Refusal::NotAllowed(account::NotAllowed::AccountOff)));
    assert_eq!(rig.shown().password.state, PasswordState::AccountOff);
    assert_eq!(rig.shown().password.words, words::password(PasswordState::AccountOff, 0, false));
}
