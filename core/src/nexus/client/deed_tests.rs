//! C61: a deed that changes the account for good, out when another call's answer cannot be
//! read (a 404 page, a proxy's 502 page, a body cut short), and a deed whose own answer cannot
//! be read. A deed asked with the right password ends done and said done, or not done and said
//! so; never "done" on a guess and never an error for one that was done. All names, addresses
//! and passwords are made up.

use super::*;
use super::super::confirmation::REHOLD_MAX;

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
            assert_eq!(app_result(&out, 1), Some(AppResult::Unsure), "{named:?}: written, and not confirmed");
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
// R5: the delete's own answer cannot be read after it was written
// ---------------------------------------------------------------------------------------------

/// A delete written, whose own answer is a proxy page (case 0), cut (1) or a cut body (2):
/// "unsure", with nothing taken on a guess.
fn unsure_delete(rig: &mut Rig, case: usize) -> (AppScope, events::HistoryDeletion) {
    let (scope, deletion) = deletion(rig);
    let out = feature_post(rig, 1, scope, account::DELETE_LISTENING_DATA, &delete_body(&deletion));
    let delete = only_ask(&out).id;
    assert!(write(rig, delete));
    let out = match case {
        0 => rig.reply(delete, (502, b"<html>Bad Gateway</html>".to_vec())),
        1 => rig.fail(delete, How::Cut),
        _ => rig.reply(delete, (200, br#"{"done":{"result":{},"rec"#.to_vec())),
    };
    assert_eq!(app_result(&out, 1), Some(AppResult::Unsure), "case {case}: written, and not known");
    assert_eq!(saved_life(rig), 1, "case {case}: nothing taken on a guess");
    (scope, deletion)
}

/// The app's read of the stats after an unsure delete (request `request`), answered by the
/// server at `life`: what core makes of it, read number `read`.
fn read_after(rig: &mut Rig, deletion: &events::HistoryDeletion, scope: AppScope, request: u64, read: u32, life: u64)
    -> Result<events::Settled, events::HistoryDeleteError> {
    let out = feature_post(rig, request, scope, events::STATS_PATH, &stats_body(scope));
    let stats = ask_to(&out, events::STATS_PATH).id;
    assert!(write(rig, stats));
    let answer = done(page(), at_life(life));
    let out = stamped(rig, stats, answer.clone());
    assert_eq!(app_result(&out, request), Some(AppResult::Checked));
    deletion.settle(read, answer.0, &answer.1)
}

/// Red before C61: a proxy page or a cut body for the delete itself was "invalid" or "not
/// reached", which the apps said as "couldn't reach" or "couldn't complete": a guess. Now it is
/// "unsure", the app reads the stats again (held for the check), and the life tells: moved,
/// Done; not moved, read again within core's bound before anything is said.
#[test]
fn a_delete_whose_own_answer_cannot_be_read_is_settled_by_the_life() {
    for case in 0..3 {
        let mut rig = running(1);
        let (scope, deletion) = unsure_delete(&mut rig, case);
        assert_eq!(read_after(&mut rig, &deletion, scope, 2, 1, 2), Ok(events::Settled::Deleted(2)), "case {case}");
        assert_eq!(rig.client.app_session().unwrap().scope.life, 2, "case {case}: and the life is in place");

        let mut rig = running(1);
        let (scope, deletion) = unsure_delete(&mut rig, case);
        assert_eq!(read_after(&mut rig, &deletion, scope, 2, 1, 1),
            Ok(events::Settled::ReadAgain { after_ms: events::SETTLE_GAP_MS }), "case {case}: one read is not a fact");
        assert_eq!(rig.client.app_session().unwrap().scope.life, 1);
    }
}

/// The lead's case: the proxy gave up on the delete while the backend was still doing it. The
/// first read still shows the old life; the delete lands before the second: Done.
#[test]
fn a_delete_that_lands_between_the_first_and_second_read_is_done() {
    for case in 0..3 {
        let mut rig = running(1);
        let (scope, deletion) = unsure_delete(&mut rig, case);
        let first = read_after(&mut rig, &deletion, scope, 2, 1, 1);
        let Ok(events::Settled::ReadAgain { after_ms }) = first else { panic!("case {case}: {first:?}") };
        assert!(after_ms > 0 && after_ms <= 5_000, "case {case}: a moment, not a wait: {after_ms}");
        rig.now += after_ms;
        assert_eq!(read_after(&mut rig, &deletion, scope, 3, 2, 2), Ok(events::Settled::Deleted(2)), "case {case}");
        assert_eq!(rig.client.app_session().unwrap().scope.life, 2, "case {case}");
    }
}

/// The read that never shows it: after core's bound of reads, all at the old life, the app is
/// told "nothing deleted yet" (what was seen, and what to do), never "nothing was deleted";
/// and the whole bound is a few seconds.
#[test]
fn a_delete_the_reads_never_show_ends_in_what_was_seen() {
    let mut rig = running(1);
    let (scope, deletion) = unsure_delete(&mut rig, 0);
    let mut waited = 0;
    for read in 1..events::SETTLE_READS {
        let settled = read_after(&mut rig, &deletion, scope, 1 + read as u64, read, 1);
        let Ok(events::Settled::ReadAgain { after_ms }) = settled else { panic!("read {read}: {settled:?}") };
        waited += after_ms;
        rig.now += after_ms;
    }
    let last = events::SETTLE_READS;
    assert_eq!(read_after(&mut rig, &deletion, scope, 1 + last as u64, last, 1), Ok(events::Settled::NotYet));
    assert!((2..=4).contains(&last) && waited <= 10_000, "a couple of reads, a few seconds: {last} reads, {waited} ms");
    assert_eq!(saved_life(&rig), 1);
    assert!(events::stats::NOT_DELETED_YET.contains("nothing deleted yet"));
    assert!(!events::stats::NOT_DELETED_YET.contains("Nothing was deleted"));
}

/// R5 with the server out of reach: the stats asked after an unsure delete are not reached, and
/// nothing is settled (the app says it could not be confirmed, never done or not done).
#[test]
fn an_unsure_delete_with_the_server_out_of_reach_settles_nothing() {
    let mut rig = running(1);
    let (scope, deletion) = deletion(&rig);
    let out = feature_post(&mut rig, 1, scope, account::DELETE_LISTENING_DATA, &delete_body(&deletion));
    let delete = only_ask(&out).id;
    assert!(write(&mut rig, delete));
    let out = rig.fail(delete, How::Timeout);
    assert_eq!(app_result(&out, 1), Some(AppResult::Unsure));
    rig.confirm = false;
    let out = feature_post(&mut rig, 2, scope, events::STATS_PATH, &stats_body(scope));
    let out = rig.pace(out);
    let check = ask_to(&out, proto::HELLO).id;
    let out = rig.fail(check, How::Connect);
    assert_eq!(app_result(&out, 2), Some(AppResult::Unreachable));
    assert_eq!(deletion.settle(1, 502, b"<html>Bad Gateway</html>"), Err(events::HistoryDeleteError::Invalid));
    assert_eq!(saved_life(&rig), 1);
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

    // Another account named in the receipt.
    let mut rig = running(1);
    let delete = written(&mut rig);
    let out = stamped(&mut rig, delete, done(SignedOut {}, receipt_full(backend(), AccountId::new(999).unwrap(), 1, 2, 1)));
    assert_eq!(app_result(&out, 1), Some(AppResult::Stopped));
    assert_eq!(saved_life(&rig), 1);

    // An older restore number: not this backend's present.
    let mut rig = running(1);
    let delete = written(&mut rig);
    let out = stamped(&mut rig, delete, done(SignedOut {}, receipt_full(backend(), account(), 0, 2, 1)));
    assert_eq!(app_result(&out, 1), Some(AppResult::Stopped));
    assert_eq!(saved_life(&rig), 1);

    // A newer restore number: the data was put back; the session goes, the life does not move.
    let mut rig = running(1);
    let delete = written(&mut rig);
    let out = stamped(&mut rig, delete, done(SignedOut {}, receipt_full(backend(), account(), 2, 2, 1)));
    assert_eq!(app_result(&out, 1), Some(AppResult::Stopped));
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
    assert_eq!(app_result(&out, 1), Some(AppResult::Unsure));
    assert_eq!(serde_json::to_value(AppResult::Unsure).unwrap(), "unsure");
    assert_eq!(ask(&mut rig.client), serde_json::json!({"waiting": false, "written": false}));
}
