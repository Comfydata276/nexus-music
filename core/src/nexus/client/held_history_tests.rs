//! H1: the question about a held history: asked once and only when one is held, of a server
//! that offers it, by an app that can put it; what waits goes up once it is answered, whichever
//! answer, in order; and an answer whose result was lost is looked up, never guessed.

use super::*;
use crate::nexus::events::held::{self, Answer, History, Now, Request};

const HAS: [&str; 4] = [proto::HAS_ACCOUNTS, ev::recap::CAPABILITY, ev::recap::NOTICE_CAPABILITY, held::CAPABILITY];
const WORDS: &str = "made up words";

fn now_is(history: History) -> (u16, Vec<u8>) {
    done(Now { history }, receipt(4))
}

/// The calls about a held history in `out`: (id, the answer carried).
fn calls(out: &[Do]) -> Vec<(u64, Option<Answer>)> {
    asks(out).into_iter().filter(|ask| ask.url.ends_with(held::PATH)).map(|ask| {
        let request: Request = account::read(ask.body.as_ref().unwrap().expose().as_bytes()).unwrap();
        (ask.id, request.answer)
    }).collect()
}

/// The one look in `out`, with no answer in it.
fn look(out: &[Do]) -> u64 {
    match calls(out).as_slice() {
        [(id, None)] => *id,
        found => panic!("one look and no answer: {found:?}"),
    }
}

fn answer(out: &[Do]) -> (u64, Answer) {
    let mut found = calls(out);
    assert_eq!(found.len(), 1, "one answer");
    let (id, answer) = found.remove(0);
    (id, answer.expect("an answer"))
}

fn held_input(input: HeldInput) -> Happened {
    Happened::Held(input)
}

fn delete_again() -> Happened {
    held_input(HeldInput::DeleteAgain { password: Typed::new(WORDS) })
}

/// Signed in to a server that offers the question, the recap accepted if `recap`; the look
/// made for this session not answered. The rig's clock is the line's from here.
fn looked(has: &[&str], recap: bool) -> (Rig, Vec<Do>) {
    let mut rig = Rig::new(DeviceKind::Pc);
    rig.client.advance_line_clock(rig.now);
    let start = rig.start(Kept { saved: Some(saved(4)), device_secret: Some(our_key()), ..Kept::default() });
    rig.happen(held_input(HeldInput::Enable));
    if recap { rig.happen(Happened::Recap(RecapInput::Enable)); }
    let out = rig.reply(ask_to(&start, proto::HELLO).id, hello_from(backend(), has));
    if recap { rig.reply(ask_to(&out, ev::recap::NOTICE_PATH).id, recap_notice(4, 1)); }
    if let Some(devices) = asks(&out).iter().find(|ask| ask.url.ends_with(account::LIST_DEVICES)).map(|ask| ask.id) {
        rig.reply(devices, devices_body(4, vec![this_device()]));
    }
    rig.now = rig.now.max(rig.client.line_clock());
    rig.confirm = false;
    (rig, out)
}

fn after(rig: &mut Rig, ms: u64, event: Happened) -> Vec<Do> {
    rig.now += ms;
    rig.happen_lined(event)
}

fn answered(ask: u64, (status, body): (u16, Vec<u8>)) -> Happened {
    Happened::Answered { ask, status, body: AnswerBody::new(body) }
}

fn held_rig(recap: bool) -> Rig {
    let (mut rig, out) = looked(&HAS, recap);
    rig.reply(look(&out), now_is(History::Held));
    rig
}

fn status(rig: &Rig) -> HeldStatus {
    rig.client.held_status().expect("held")
}

#[test]
fn it_is_asked_about_once_and_only_when_held() {
    let (mut rig, out) = looked(&HAS, false);
    assert_eq!(rig.client.held_status(), None, "nothing is said before the server has");
    rig.reply(look(&out), now_is(History::Open));
    assert_eq!(rig.client.held_status(), None);
    // It can only be held by a put-back, which ends the session: not looked at again.
    for event in [Happened::Wake, Happened::TransportChanged, Happened::Tick] {
        let out = after(&mut rig, 20 * 60_000, event);
        assert!(calls(&out).is_empty());
        for hello in asks(&out).iter().filter(|ask| ask.url.ends_with(proto::HELLO)).map(|ask| ask.id).collect::<Vec<_>>() {
            let out = after(&mut rig, 100, answered(hello, hello_from(backend(), &HAS)));
            assert!(calls(&out).is_empty());
        }
    }

    let rig = held_rig(false);
    let shown = status(&rig);
    assert_eq!((shown.account, shown.ask, shown.working, shown.words), (ours(), true, false, None));
}

/// The server before this, and the app that cannot put the question (every one before this):
/// no new call, whatever happens.
#[test]
fn a_server_without_it_or_an_app_without_it_makes_no_new_call() {
    let (mut rig, out) = looked(&HAS[..3], true);
    assert!(calls(&out).is_empty());
    let mut out = after(&mut rig, 60_000, Happened::Wake);
    out.extend(after(&mut rig, 60_000, held_input(HeldInput::Keep)));
    out.extend(after(&mut rig, 60_000, Happened::EventsWaiting { account: ours(), life: 1, pending: 2, from_sequence: 1 }));
    assert!(calls(&out).is_empty());
    assert!(read_asked(&out).is_some(), "what was played is sent as ever");
    assert_eq!(rig.client.held_status(), None);

    let mut rig = Rig::new(DeviceKind::Pc);
    let start = rig.start(Kept { saved: Some(saved(4)), device_secret: Some(our_key()), ..Kept::default() });
    let out = rig.reply(ask_to(&start, proto::HELLO).id, hello_from(backend(), &HAS));
    assert!(calls(&out).is_empty(), "not enabled, not asked");
}

#[test]
fn later_puts_it_off_until_the_next_start_or_until_it_is_opened() {
    let mut rig = held_rig(false);
    let out = after(&mut rig, 1_000, held_input(HeldInput::Later));
    assert!(calls(&out).is_empty(), "nothing is said to the server");
    assert!(!status(&rig).ask);
    after(&mut rig, 60 * 60_000, Happened::Wake);
    assert!(!status(&rig).ask, "not again while the app runs");
    after(&mut rig, 1_000, held_input(HeldInput::Open));
    assert!(status(&rig).ask);
    // The next start looks again, and asks.
    assert!(status(&held_rig(false)).ask);
}

/// Whether the recap notice is to be read is known first: the app shows that one, then this.
#[test]
fn it_waits_until_it_is_known_whether_the_recap_notice_comes_first() {
    let mut rig = Rig::new(DeviceKind::Pc);
    let start = rig.start(Kept { saved: Some(saved(4)), device_secret: Some(our_key()), ..Kept::default() });
    rig.happen(Happened::Recap(RecapInput::Enable));
    rig.happen(held_input(HeldInput::Enable));
    let out = rig.reply(ask_to(&start, proto::HELLO).id, hello_from(backend(), &HAS));
    let recap = ask_to(&out, ev::recap::NOTICE_PATH).id;
    rig.reply(look(&out), now_is(History::Held));
    assert_eq!(rig.client.recap_status().unwrap().row(), Some(RecapRow::Checking));
    assert!(!status(&rig).ask);
    rig.reply(recap, recap_notice(0, 1));
    assert_eq!(rig.client.recap_status().unwrap().row(), Some(RecapRow::Offered));
    assert!(status(&rig).ask);
}

/// What is played while it is held is neither read nor sent; it goes up, once and in order,
/// at either answer: the older journal first, then the recap's.
#[test]
fn plays_wait_and_go_up_once_in_order_after_either_answer() {
    for (press, word) in [(held_input(HeldInput::Keep), words::HELD_KEPT), (delete_again(), words::HELD_DELETED)] {
        let mut rig = held_rig(true);
        rig.client.take_recap_journal();
        let out = rig.waiting(1, 2, 1);
        assert!(read_asked(&out).is_none());
        rig.happen(recap_waiting());
        for _ in 0..3 {
            let out = after(&mut rig, 60_000, Happened::Wake);
            assert!(read_asked(&out).is_none() && rig.client.take_recap_journal().is_empty());
            for (look, _) in calls(&out) { after(&mut rig, 10, answered(look, now_is(History::Held))); }
        }

        let delete = matches!(press, Happened::Held(HeldInput::DeleteAgain { .. }));
        let out = after(&mut rig, 1_000, press);
        let (ask, said) = answer(&out);
        match said {
            Answer::Keep {} => assert!(!delete),
            Answer::DeleteAgain { password, .. } => assert!(delete && password == Password::presented(WORDS).unwrap()),
        }
        assert!(status(&rig).working);
        assert!(calls(&after(&mut rig, 100, held_input(HeldInput::Keep))).is_empty(), "one answer at a time");

        let out = after(&mut rig, 1_000, answered(ask, now_is(History::Open)));
        assert_eq!(rig.client.held_status(), None);
        assert_eq!(rig.client.take_held_said(), Some(word));
        assert_eq!(rig.client.take_held_said(), None, "said once");
        let (read, from, life) = read_asked(&out).expect("what waits goes up now");
        assert_eq!((from, life), (1, 1));
        assert!(rig.client.take_recap_journal().is_empty(), "the older journal first");
        let out = rig.events_read(read, 1, vec![placed(1), placed(2)]);
        let sent = ask_to(&out, ev::SEND_PATH);
        assert_eq!(body_of(sent)["events"].as_array().unwrap().len(), 2);
        let out = rig.reply(sent.id, batch_done(&[(1, ev::Outcome::Taken), (2, ev::Outcome::Taken)], 1));
        let (read, from, _) = read_asked(&out).unwrap();
        assert_eq!(from, 3, "from after what it sent");
        rig.events_read(read, 1, vec![]);
        send_recap_row(&mut rig);
    }
}

/// A batch sent before the server's word came is refused and held back; the answer lets it go.
#[test]
fn a_batch_refused_before_the_word_came_goes_up_after_the_answer() {
    let (mut rig, out) = looked(&HAS, true);
    let found = look(&out);
    let out = rig.waiting(1, 1, 1);
    let (read, ..) = read_asked(&out).unwrap();
    let out = rig.events_read(read, 1, vec![placed(1)]);
    rig.reply(ask_to(&out, ev::SEND_PATH).id, refused(Refusal::NotAllowed(NotAllowed::Denied)));
    rig.reply(found, now_is(History::Held));
    let out = after(&mut rig, 1_000, held_input(HeldInput::Keep));
    let out = after(&mut rig, 1_000, answered(answer(&out).0, now_is(History::Open)));
    assert!(read_asked(&out).is_some());
}

#[test]
fn an_answer_the_server_refuses_says_why_and_can_be_given_again() {
    let mut rig = held_rig(false);
    let out = after(&mut rig, 1_000, held_input(HeldInput::DeleteAgain { password: Typed::new("") }));
    assert!(calls(&out).is_empty());
    assert_eq!(status(&rig).words.as_deref(), Some(words::HELD_NO_PASSWORD));
    for (why, shown) in [
        (Refusal::NotAllowed(NotAllowed::WrongLogin), words::HELD_WRONG_PASSWORD.to_owned()),
        (Refusal::TooManyTries(account::Wait::new(9).unwrap()), words::too_many_tries(9)),
    ] {
        let out = after(&mut rig, 1_000, delete_again());
        let out = after(&mut rig, 1_000, answered(answer(&out).0, refused(why)));
        assert!(calls(&out).is_empty());
        let view = status(&rig);
        assert!(view.ask && !view.working);
        assert_eq!(view.words, Some(shown));
    }
    // "Later" closes it and takes its words with it.
    after(&mut rig, 1_000, held_input(HeldInput::Later));
    assert_eq!(status(&rig).words, None);
}

/// Opened by the person, the server is looked at again: an answer pressed before that look is
/// back waits for it, and goes then, with the password typed once.
#[test]
fn an_answer_pressed_while_the_server_is_asked_goes_after_that_look() {
    for (press, word) in [(held_input(HeldInput::Keep), words::HELD_KEPT), (delete_again(), words::HELD_DELETED)] {
        let mut rig = held_rig(false);
        let found = look(&after(&mut rig, 60_000, held_input(HeldInput::Open)));
        let delete = matches!(press, Happened::Held(HeldInput::DeleteAgain { .. }));
        assert!(calls(&after(&mut rig, 100, press)).is_empty(), "one call at a time");
        let view = status(&rig);
        assert!(view.ask && view.working);
        assert_eq!(view.words, None);
        assert!(calls(&after(&mut rig, 100, held_input(HeldInput::Keep))).is_empty(), "and one answer");
        let out = after(&mut rig, 100, answered(found, now_is(History::Held)));
        let (ask, said) = answer(&out);
        match said {
            Answer::Keep {} => assert!(!delete),
            Answer::DeleteAgain { password, .. } => assert!(delete && password == Password::presented(WORDS).unwrap()),
        }
        assert!(status(&rig).working);
        // Nothing else of it is out beside the answer, whatever asks for a look; and the look
        // before it, answered once more, is nobody's.
        assert!(calls(&after(&mut rig, 60, held_input(HeldInput::Open))).is_empty());
        after(&mut rig, 100, answered(ask, now_is(History::Open)));
        assert_eq!(rig.client.take_held_said(), Some(word));
        after(&mut rig, 100, answered(found, now_is(History::Held)));
        assert_eq!(rig.client.held_status(), None);
    }
}

/// The look an answer waits for may say it is answered already, or not come back at all.
#[test]
fn an_answer_that_waits_ends_with_what_its_look_finds() {
    let mut rig = held_rig(false);
    let found = look(&after(&mut rig, 60_000, held_input(HeldInput::Open)));
    after(&mut rig, 100, delete_again());
    let out = after(&mut rig, 100, answered(found, now_is(History::Open)));
    assert!(calls(&out).is_empty(), "answered on another device: not answered over");
    assert_eq!((rig.client.held_status(), rig.client.take_held_said()), (None, Some(words::HELD_SETTLED)));

    let mut rig = held_rig(false);
    let found = look(&after(&mut rig, 60_000, held_input(HeldInput::Open)));
    after(&mut rig, 100, delete_again());
    let mut out = after(&mut rig, 100, answered(found, refused(Refusal::Busy { retry_after_seconds: None })));
    assert!(matches!(answer(&out).1, Answer::DeleteAgain { .. }), "the look failed, the answer goes");

    let mut rig = held_rig(false);
    let found = look(&after(&mut rig, 60_000, held_input(HeldInput::Open)));
    assert!(rig.client.grant_ask(found, rig.now));
    after(&mut rig, 100, delete_again());
    out = after(&mut rig, 15_000, Happened::Failed { ask: found, failure: Failure { how: How::Timeout, inside: None, permission: None } });
    if calls(&out).is_empty() && status(&rig).working { out = hello_in(&mut rig, out); }
    assert!(matches!(answer(&out).1, Answer::DeleteAgain { .. }), "the network was away a moment: not typed again");
    assert!(status(&rig).working);

    // Offline switched on takes it back: nothing goes when it is off again.
    let mut rig = held_rig(false);
    after(&mut rig, 60_000, held_input(HeldInput::Open));
    after(&mut rig, 100, delete_again());
    after(&mut rig, 100, Happened::Offline(true));
    assert!(!status(&rig).working);
    let out = after(&mut rig, 1_000, Happened::Offline(false));
    let out = hello_in(&mut rig, out);
    look(&out);
}

/// "Later", or Escape, while an answer is on its way: the question stays, to say how it ended.
/// And what was said of one answer goes when the person turns to another.
#[test]
fn an_answer_on_its_way_is_not_put_off_and_its_words_go_when_the_person_turns() {
    let mut rig = held_rig(false);
    let (ask, _) = answer(&after(&mut rig, 1_000, delete_again()));
    for input in [HeldInput::Later, HeldInput::Turned] {
        after(&mut rig, 100, held_input(input));
        assert!(status(&rig).ask && status(&rig).working);
    }
    after(&mut rig, 1_000, answered(ask, refused(Refusal::NotAllowed(NotAllowed::WrongLogin))));
    assert_eq!(status(&rig).words.as_deref(), Some(words::HELD_WRONG_PASSWORD));
    assert!(calls(&after(&mut rig, 100, held_input(HeldInput::Turned))).is_empty());
    let view = status(&rig);
    assert!(view.ask && !view.working);
    assert_eq!(view.words, None);
}

/// The answer went and nothing came back. Core stays working and asks the server what the history
/// is now under one limit: Open settles with `HELD_SETTLED` and sends waiting plays; trusted Held
/// looks up to the limit end with `HELD_STILL_HELD` ("That didn't go through. Try again."), never
/// `HELD_UNREACHED`.
#[test]
fn an_answer_whose_result_was_lost_is_looked_up() {
    for press in [held_input(HeldInput::Keep), delete_again()] {
        let mut rig = held_rig(false);
        rig.waiting(1, 1, 1);
        let out = after(&mut rig, 1_000, press);
        let ask = answer(&out).0;
        assert!(rig.client.grant_ask(ask, rig.now));
        let out = after(&mut rig, 30_000, Happened::Failed { ask, failure: Failure { how: How::Timeout, inside: None, permission: None } });
        let view = status(&rig);
        assert!(view.ask && view.working, "stays working while reconciling");
        assert_eq!(view.words, None, "never claims couldn't reach on a written timeout");
        let out = hello_next(&mut rig, out);
        let out = after(&mut rig, 100, answered(look(&out), now_is(History::Open)));
        assert_eq!(rig.client.held_status(), None);
        assert_eq!(rig.client.take_held_said(), Some(words::HELD_SETTLED));
        assert!(read_asked(&out).is_some());
    }

    for press in [held_input(HeldInput::Keep), delete_again()] {
        let mut rig = held_rig(false);
        rig.waiting(1, 1, 1);
        let out = after(&mut rig, 1_000, press);
        let ask = answer(&out).0;
        assert!(rig.client.grant_ask(ask, rig.now));
        let out = after(&mut rig, 30_000, Happened::Failed { ask, failure: Failure { how: How::Timeout, inside: None, permission: None } });
        assert!(read_asked(&out).is_none(), "waiting plays stay held during timeout");
        let started = rig.client.line_clock();
        let mut out = hello_next(&mut rig, out);
        assert!(read_asked(&out).is_none());
        let mut looks = 0;
        loop {
            let view = status(&rig);
            if !view.working {
                assert!(view.ask);
                assert_eq!(view.words.as_deref(), Some(words::HELD_STILL_HELD));
                assert!(read_asked(&out).is_none(), "nothing is released when still held");
                break;
            }
            if let Some(found) = calls(&out).into_iter().find(|(_, answer)| answer.is_none()).map(|(id, _)| id) {
                let asked = asks(&out).into_iter().find(|ask| ask.id == found).unwrap();
                assert!(asked.within_ms <= RECONCILE_MS, "look wait stays inside the one limit");
                looks += 1;
                out = after(&mut rig, 100, answered(found, now_is(History::Held)));
                assert!(read_asked(&out).is_none(), "still held: waiting plays stay held");
                continue;
            }
            out = wake_next(&mut rig);
            assert!(read_asked(&out).is_none());
            assert!(rig.client.line_clock() <= started + RECONCILE_MS + 1_000);
        }
        assert!(looks >= 2, "looked more than once before concluding still held: {looks}");
        assert_eq!(rig.client.take_held_said(), None);
    }
}

/// Timeout, cut transport, cut body and proxy 502 on both a written Keep and a written DeleteAgain:
/// core reconciles, settles Open even if it lands between looks, and stops with `HELD_STILL_HELD`
/// at the one limit when trusted looks keep saying Held (allowing a fresh retry).
#[test]
fn a_written_answer_whose_reply_is_lost_reconciles_to_open_or_still_held() {
    #[derive(Clone, Copy, Debug)]
    enum Lost { Timeout, Cut, CutBody, Proxy502 }

    let lose = |rig: &mut Rig, ask: u64, lost: Lost| -> Vec<Do> {
        match lost {
            Lost::Timeout => after(rig, 15_000, Happened::Failed { ask, failure: Failure { how: How::Timeout, inside: None, permission: None } }),
            Lost::Cut => after(rig, 2_000, Happened::Failed { ask, failure: Failure { how: How::Cut, inside: None, permission: None } }),
            Lost::CutBody => after(rig, 2_000, answered(ask, (200, br#"{"done":{"result":{"hist"#.to_vec()))),
            Lost::Proxy502 => after(rig, 2_000, answered(ask, (502, b"<html>502 Bad Gateway</html>".to_vec()))),
        }
    };

    for lost in [Lost::Timeout, Lost::Cut, Lost::CutBody, Lost::Proxy502] {
        for delete in [false, true] {
            let press = || if delete { delete_again() } else { held_input(HeldInput::Keep) };

            // Case 1: first look says Held (server still finishing), second look says Open.
            let mut rig = held_rig(false);
            rig.waiting(1, 1, 1);
            let out = after(&mut rig, 1_000, press());
            let ask = answer(&out).0;
            assert!(rig.client.grant_ask(ask, rig.now));
            let out = lose(&mut rig, ask, lost);
            let view = status(&rig);
            assert!(view.ask && view.working && view.words.is_none(), "{lost:?} delete={delete}");
            let out = hello_next(&mut rig, out);
            let first = look(&out);
            let out = after(&mut rig, 100, answered(first, now_is(History::Held)));
            assert!(status(&rig).working, "{lost:?} delete={delete}: one Held look does not give up early");
            assert!(calls(&out).is_empty(), "waits the gap before the next look");
            let out = wake_next(&mut rig);
            let second = look(&out);
            let out = after(&mut rig, 100, answered(second, now_is(History::Open)));
            assert_eq!(rig.client.held_status(), None, "{lost:?} delete={delete}");
            assert_eq!(rig.client.take_held_said(), Some(words::HELD_SETTLED), "{lost:?} delete={delete}");
            assert!(read_asked(&out).is_some(), "{lost:?} delete={delete}: waiting plays go");

            // Case 2: trusted looks keep saying Held up to the limit -> HELD_STILL_HELD, then retry works.
            let mut rig = held_rig(false);
            let out = after(&mut rig, 1_000, press());
            let ask = answer(&out).0;
            assert!(rig.client.grant_ask(ask, rig.now));
            let out = lose(&mut rig, ask, lost);
            let started = rig.client.line_clock();
            let mut out = hello_next(&mut rig, out);
            while status(&rig).working {
                if let Some(found) = calls(&out).into_iter().find(|(_, answer)| answer.is_none()).map(|(id, _)| id) {
                    out = after(&mut rig, 100, answered(found, now_is(History::Held)));
                } else {
                    out = wake_next(&mut rig);
                }
                assert!(rig.client.line_clock() <= started + RECONCILE_MS + 1_000);
            }
            let view = status(&rig);
            assert!(view.ask && !view.working, "{lost:?} delete={delete}");
            assert_eq!(view.words.as_deref(), Some(words::HELD_STILL_HELD), "{lost:?} delete={delete}");
            let retry = after(&mut rig, 100, press());
            let (retry_ask, _) = answer(&retry);
            after(&mut rig, 100, answered(retry_ask, now_is(History::Open)));
            assert_eq!(rig.client.held_status(), None, "{lost:?} delete={delete}: retry succeeds");
        }
    }
}

/// Written answer with no trusted look within the limit (server unreachable, or Offline toggled):
/// stops working with `HELD_UNCONFIRMED`, never `HELD_UNREACHED`; when the server is reached again
/// core looks automatically and settles (`HELD_SETTLED` if Open, `HELD_STILL_HELD` if still Held).
#[test]
fn a_written_answer_with_no_trusted_look_ends_unconfirmed_and_settles_on_reconnect() {
    for (delete, reconnect_state) in [(false, History::Open), (true, History::Open), (false, History::Held)] {
        let mut rig = held_rig(false);
        rig.waiting(1, 1, 1);
        let out = after(&mut rig, 1_000, if delete { delete_again() } else { held_input(HeldInput::Keep) });
        let ask = answer(&out).0;
        assert!(rig.client.grant_ask(ask, rig.now));
        let mut out = after(&mut rig, 15_000, Happened::Failed { ask, failure: Failure { how: How::Timeout, inside: None, permission: None } });
        let started = rig.client.line_clock();
        while status(&rig).working {
            if let Some(check) = asks(&out).iter().find(|ask| ask.url.ends_with(proto::HELLO)).map(|ask| ask.id) {
                out = after(&mut rig, 100, Happened::Failed { ask: check, failure: Failure { how: How::Connect, inside: None, permission: None } });
            } else {
                out = wake_next(&mut rig);
            }
            assert!(rig.client.line_clock() <= started + RECONCILE_MS + HELLO_WITHIN_MS);
        }
        let view = status(&rig);
        assert!(view.ask && !view.working);
        assert_eq!(view.words.as_deref(), Some(words::HELD_UNCONFIRMED));
        assert_eq!(rig.client.take_held_said(), None);

        // Server reachable again: a fresh hello triggers an automatic look that settles it.
        let out = after(&mut rig, 5_000, Happened::TransportChanged);
        let out = hello_next(&mut rig, out);
        let out = after(&mut rig, 100, answered(look(&out), now_is(reconnect_state)));
        if reconnect_state == History::Open {
            assert_eq!(rig.client.held_status(), None);
            assert_eq!(rig.client.take_held_said(), Some(words::HELD_SETTLED));
            assert!(read_asked(&out).is_some());
        } else {
            let view = status(&rig);
            assert!(view.ask && !view.working);
            assert_eq!(view.words.as_deref(), Some(words::HELD_STILL_HELD));
        }
    }

    // Offline switched on during reconciliation ends unconfirmed at once and settles when back online.
    let mut rig = held_rig(false);
    let out = after(&mut rig, 1_000, held_input(HeldInput::Keep));
    let ask = answer(&out).0;
    assert!(rig.client.grant_ask(ask, rig.now));
    after(&mut rig, 15_000, Happened::Failed { ask, failure: Failure { how: How::Timeout, inside: None, permission: None } });
    assert!(status(&rig).working);
    let out = after(&mut rig, 100, Happened::Offline(true));
    assert!(calls(&out).is_empty());
    let view = status(&rig);
    assert!(!view.ask && !view.working);
    assert_eq!(view.words.as_deref(), Some(words::HELD_UNCONFIRMED));
    let out = after(&mut rig, 2_000, Happened::Offline(false));
    let out = hello_next(&mut rig, out);
    after(&mut rig, 100, answered(look(&out), now_is(History::Open)));
    assert_eq!(rig.client.held_status(), None);
    assert_eq!(rig.client.take_held_said(), Some(words::HELD_SETTLED));
}

/// Never-written control: failing before `grant_ask` (or a failed hello while held) says
/// `HELD_UNREACHED` immediately with no reconciliation.
#[test]
fn an_answer_never_written_says_not_reached_without_reconciling() {
    for press in [held_input(HeldInput::Keep), delete_again()] {
        let mut rig = held_rig(false);
        let out = after(&mut rig, 1_000, press);
        let ask = answer(&out).0;
        let out = after(&mut rig, 500, Happened::Failed { ask, failure: Failure { how: How::Connect, inside: None, permission: None } });
        let view = status(&rig);
        assert!(view.ask && !view.working);
        assert_eq!(view.words.as_deref(), Some(words::HELD_UNREACHED));
        assert!(calls(&out).is_empty(), "never written: no reconciliation look");
    }

    // Held behind a hello that fails: never written -> HELD_UNREACHED.
    let mut rig = held_rig(false);
    let out = after(&mut rig, 1_000, Happened::TransportChanged);
    let check = asks(&out).iter().find(|ask| ask.url.ends_with(proto::HELLO)).unwrap().id;
    let out = after(&mut rig, 100, held_input(HeldInput::Keep));
    assert!(calls(&out).is_empty() && status(&rig).working);
    let out = after(&mut rig, 500, Happened::Failed { ask: check, failure: Failure { how: How::Connect, inside: None, permission: None } });
    let view = status(&rig);
    assert!(view.ask && !view.working);
    assert_eq!(view.words.as_deref(), Some(words::HELD_UNREACHED));
    assert!(calls(&out).is_empty());
}

/// No second answer is ever sent while the first is unsettled (in flight, parked late, or
/// reconciling — before hello, during a look, or between looks).
#[test]
fn no_second_answer_is_sent_while_the_first_is_unsettled() {
    let mut rig = held_rig(false);
    let out = after(&mut rig, 1_000, held_input(HeldInput::Keep));
    let ask = answer(&out).0;
    assert!(rig.client.grant_ask(ask, rig.now));

    let press_all = |rig: &mut Rig, stage: &str| {
        for input in [held_input(HeldInput::Keep), delete_again(), held_input(HeldInput::Later), held_input(HeldInput::Turned)] {
            let out = after(rig, 50, input);
            assert!(calls(&out).is_empty(), "{stage}: no second answer or look while unsettled");
            let view = status(rig);
            assert!(view.ask && view.working, "{stage}: stays up and working");
            assert_eq!(rig.client.orphan_deed(), None, "{stage}: no orphan deed");
        }
    };

    // 1. In flight.
    press_all(&mut rig, "in flight");

    // 2. Reconciling while waiting for hello.
    let out = after(&mut rig, 15_000, Happened::Failed { ask, failure: Failure { how: How::Timeout, inside: None, permission: None } });
    press_all(&mut rig, "reconciling before hello");

    // 3. Reconciling while look is in flight.
    let out = hello_next(&mut rig, out);
    let first = look(&out);
    press_all(&mut rig, "reconciling look in flight");

    // 4. Reconciling during the gap after a first Held look.
    let out = after(&mut rig, 100, answered(first, now_is(History::Held)));
    assert!(calls(&out).is_empty());
    press_all(&mut rig, "reconciling gap after Held");

    // 5. Settles cleanly on next look.
    let out = wake_next(&mut rig);
    let second = look(&out);
    after(&mut rig, 100, answered(second, now_is(History::Open)));
    assert_eq!(rig.client.held_status(), None);
    assert_eq!(rig.client.take_held_said(), Some(words::HELD_SETTLED));
}

/// A written answer whose reply arrives after an epoch move with no stamp is parked, never
/// dropped: once hello names our server it is taken (with Kept / Deleted / WrongLogin), and if
/// hello does not confirm it, core reconciles instead of claiming couldn't reach.
#[test]
fn a_late_answer_is_parked_and_taken_when_confirmed_or_reconciled_when_not() {
    for (press, word) in [(held_input(HeldInput::Keep), words::HELD_KEPT), (delete_again(), words::HELD_DELETED)] {
        let mut rig = held_rig(false);
        rig.waiting(1, 1, 1);
        let out = after(&mut rig, 1_000, press);
        let ask = answer(&out).0;
        assert!(rig.client.grant_ask(ask, rig.now));
        let out = after(&mut rig, 500, Happened::TransportChanged);
        let check = asks(&out).iter().find(|ask| ask.url.ends_with(proto::HELLO)).unwrap().id;
        // Late unstamped 200 OK: parked, not dropped and not obeyed before hello confirms.
        let out = after(&mut rig, 200, answered(ask, now_is(History::Open)));
        let view = status(&rig);
        assert!(view.ask && view.working && view.words.is_none(), "parked: still working");
        assert_eq!(rig.client.take_held_said(), None);
        assert!(calls(&after(&mut rig, 50, held_input(HeldInput::Keep))).is_empty(), "parked: no second answer");
        assert!(calls(&out).is_empty());
        // Hello confirms our backend -> parked answer is delivered and closes the question.
        let out = after(&mut rig, 100, answered(check, hello_from(backend(), &HAS)));
        assert_eq!(rig.client.held_status(), None);
        assert_eq!(rig.client.take_held_said(), Some(word));
        assert!(read_asked(&out).is_some());
    }

    // Late unstamped WrongLogin: parked, then shown once hello confirms.
    let mut rig = held_rig(false);
    let out = after(&mut rig, 1_000, delete_again());
    let ask = answer(&out).0;
    assert!(rig.client.grant_ask(ask, rig.now));
    let out = after(&mut rig, 500, Happened::TransportChanged);
    let check = asks(&out).iter().find(|ask| ask.url.ends_with(proto::HELLO)).unwrap().id;
    after(&mut rig, 200, answered(ask, refused(Refusal::NotAllowed(NotAllowed::WrongLogin))));
    assert!(status(&rig).working && status(&rig).words.is_none());
    after(&mut rig, 100, answered(check, hello_from(backend(), &HAS)));
    let view = status(&rig);
    assert!(view.ask && !view.working);
    assert_eq!(view.words.as_deref(), Some(words::HELD_WRONG_PASSWORD));

    // Late unstamped answer whose hello fails: not dropped, enters reconciliation and settles.
    let mut rig = held_rig(false);
    let out = after(&mut rig, 1_000, held_input(HeldInput::Keep));
    let ask = answer(&out).0;
    assert!(rig.client.grant_ask(ask, rig.now));
    let out = after(&mut rig, 500, Happened::TransportChanged);
    let check = asks(&out).iter().find(|ask| ask.url.ends_with(proto::HELLO)).unwrap().id;
    after(&mut rig, 200, answered(ask, now_is(History::Open)));
    let out = after(&mut rig, 200, Happened::Failed { ask: check, failure: Failure { how: How::Connect, inside: None, permission: None } });
    let view = status(&rig);
    assert!(view.ask && view.working && view.words.is_none(), "unconfirmed park transitions to reconciliation");
    let out = hello_next(&mut rig, out);
    after(&mut rig, 100, answered(look(&out), now_is(History::Open)));
    assert_eq!(rig.client.held_status(), None);
    assert_eq!(rig.client.take_held_said(), Some(words::HELD_SETTLED));

    // Late unstamped 502: goes straight into reconciliation under ONE budget (never parked for an
    // extra wait and never settled twice).
    let mut rig = held_rig(false);
    let out = after(&mut rig, 1_000, held_input(HeldInput::Keep));
    let ask = answer(&out).0;
    assert!(rig.client.grant_ask(ask, rig.now));
    let out = after(&mut rig, 500, Happened::TransportChanged);
    let check = asks(&out).iter().find(|ask| ask.url.ends_with(proto::HELLO)).unwrap().id;
    let out = after(&mut rig, 200, answered(ask, (502, b"<html>502 Bad Gateway</html>".to_vec())));
    assert!(status(&rig).working && status(&rig).words.is_none());
    let _ = after(&mut rig, 100, answered(check, hello_from(backend(), &HAS)));
    let out = hello_next(&mut rig, out);
    assert!(status(&rig).working && status(&rig).words.is_none(), "reconciling directly");
    let found = look(&out);
    after(&mut rig, 100, answered(found, now_is(History::Open)));
    assert_eq!(rig.client.held_status(), None);
    assert_eq!(rig.client.take_held_said(), Some(words::HELD_SETTLED));
    assert_eq!(rig.client.take_held_said(), None, "settled once");
}

/// Must 1: after an unconfirmed result, a retry pressed while hello is still in flight waits as
/// working until a trusted look goes first and confirms `History::Held`. If that look finds `Open`,
/// no second answer is ever sent and the person sees `HELD_SETTLED` directly.
#[test]
fn retry_after_unconfirmed_waits_for_trusted_look_before_sending() {
    let unconfirmed_rig = |delete: bool| -> Rig {
        let mut rig = held_rig(false);
        rig.waiting(1, 1, 1);
        let out = after(&mut rig, 1_000, if delete { delete_again() } else { held_input(HeldInput::Keep) });
        let ask = answer(&out).0;
        assert!(rig.client.grant_ask(ask, rig.now));
        let mut out = after(&mut rig, 15_000, Happened::Failed { ask, failure: Failure { how: How::Timeout, inside: None, permission: None } });
        while status(&rig).working {
            if let Some(check) = asks(&out).iter().find(|ask| ask.url.ends_with(proto::HELLO)).map(|ask| ask.id) {
                out = after(&mut rig, 100, Happened::Failed { ask: check, failure: Failure { how: How::Connect, inside: None, permission: None } });
            } else {
                out = wake_next(&mut rig);
            }
        }
        assert_eq!(status(&rig).words.as_deref(), Some(words::HELD_UNCONFIRMED));
        rig
    };

    for (delete, word) in [(false, words::HELD_KEPT), (true, words::HELD_DELETED)] {
        let press = || if delete { delete_again() } else { held_input(HeldInput::Keep) };

        // Branch A: server already carried out the first choice; retry pressed while hello is out.
        let mut rig = unconfirmed_rig(delete);
        let out = after(&mut rig, 2_000, Happened::TransportChanged);
        let check = asks(&out).iter().find(|ask| ask.url.ends_with(proto::HELLO)).unwrap().id;
        let out = after(&mut rig, 100, press());
        assert!(calls(&out).is_empty() && status(&rig).working && status(&rig).words.is_none());
        let out = after(&mut rig, 100, answered(check, hello_from(backend(), &HAS)));
        // Only the look goes out — NEVER the retry answer before the look confirms Held.
        let found = look(&out);
        assert!(status(&rig).working);
        let out = after(&mut rig, 100, answered(found, now_is(History::Open)));
        assert_eq!(rig.client.held_status(), None);
        assert_eq!(rig.client.take_held_said(), Some(words::HELD_SETTLED));
        assert!(read_asked(&out).is_some(), "waiting plays released on Open");

        // Branch B: server still holds history; trusted Held look then sends the queued retry.
        let mut rig = unconfirmed_rig(delete);
        let out = after(&mut rig, 2_000, Happened::TransportChanged);
        let check = asks(&out).iter().find(|ask| ask.url.ends_with(proto::HELLO)).unwrap().id;
        after(&mut rig, 100, press());
        let out = after(&mut rig, 100, answered(check, hello_from(backend(), &HAS)));
        let found = look(&out);
        let out = after(&mut rig, 100, answered(found, now_is(History::Held)));
        let (retry_ask, sent) = answer(&out);
        match sent {
            Answer::Keep {} => assert!(!delete),
            Answer::DeleteAgain { .. } => assert!(delete),
        }
        assert!(status(&rig).working);
        let out = after(&mut rig, 100, answered(retry_ask, now_is(History::Open)));
        assert_eq!(rig.client.held_status(), None);
        assert_eq!(rig.client.take_held_said(), Some(word));
        assert!(read_asked(&out).is_some());

        // Branch C: look fails up to the bound -> ends HELD_UNCONFIRMED, retry never sent.
        let mut rig = unconfirmed_rig(delete);
        let out = after(&mut rig, 2_000, Happened::TransportChanged);
        let check = asks(&out).iter().find(|ask| ask.url.ends_with(proto::HELLO)).unwrap().id;
        after(&mut rig, 100, press());
        let started = rig.client.line_clock();
        let mut out = after(&mut rig, 100, answered(check, hello_from(backend(), &HAS)));
        while status(&rig).working {
            assert!(calls(&out).iter().all(|(_, answer)| answer.is_none()), "retry never sent without trusted Held");
            if let Some(found) = calls(&out).into_iter().find(|(_, answer)| answer.is_none()).map(|(id, _)| id) {
                out = after(&mut rig, 100, answered(found, (502, b"<html>502</html>".to_vec())));
            } else if let Some(h) = asks(&out).iter().find(|ask| ask.url.ends_with(proto::HELLO)).map(|ask| ask.id) {
                out = after(&mut rig, 100, answered(h, hello_from(backend(), &HAS)));
            } else {
                out = wake_next(&mut rig);
            }
            assert!(rig.client.line_clock() <= started + RECONCILE_MS + 1_000);
        }
        assert_eq!(status(&rig).words.as_deref(), Some(words::HELD_UNCONFIRMED));
    }
}

/// Must 2: "That didn't go through. Try again." may only be said when the LAST look was a fresh
/// trusted Held and nothing after it failed or went silent. An early Held followed by a failed
/// look, a silent look, or a sleep past the deadline ends `HELD_UNCONFIRMED`.
#[test]
fn stale_or_broken_held_evidence_ends_unconfirmed_not_still_held() {
    // Case A: first look returns trusted Held, second look fails (502) and later hellos fail.
    let mut rig = held_rig(false);
    let out = after(&mut rig, 1_000, held_input(HeldInput::Keep));
    let ask = answer(&out).0;
    assert!(rig.client.grant_ask(ask, rig.now));
    let out = after(&mut rig, 15_000, Happened::Failed { ask, failure: Failure { how: How::Timeout, inside: None, permission: None } });
    let started = rig.client.line_clock();
    let out = hello_next(&mut rig, out);
    let first = look(&out);
    let out = after(&mut rig, 100, answered(first, now_is(History::Held)));
    assert!(calls(&out).is_empty() && status(&rig).working);
    let out = wake_next(&mut rig);
    let second = look(&out);
    let mut out = after(&mut rig, 100, answered(second, (502, b"<html>502</html>".to_vec())));
    while status(&rig).working {
        if let Some(check) = asks(&out).iter().find(|ask| ask.url.ends_with(proto::HELLO)).map(|ask| ask.id) {
            out = after(&mut rig, 100, Happened::Failed { ask: check, failure: Failure { how: How::Connect, inside: None, permission: None } });
        } else {
            out = wake_next(&mut rig);
        }
        assert!(rig.client.line_clock() <= started + RECONCILE_MS + HELLO_WITHIN_MS);
    }
    assert_eq!(status(&rig).words.as_deref(), Some(words::HELD_UNCONFIRMED));

    // Case B: first look returns trusted Held, second look is silently never answered.
    let mut rig = held_rig(false);
    let out = after(&mut rig, 1_000, held_input(HeldInput::Keep));
    let ask = answer(&out).0;
    assert!(rig.client.grant_ask(ask, rig.now));
    let out = after(&mut rig, 15_000, Happened::Failed { ask, failure: Failure { how: How::Timeout, inside: None, permission: None } });
    let started = rig.client.line_clock();
    let out = hello_next(&mut rig, out);
    let first = look(&out);
    after(&mut rig, 100, answered(first, now_is(History::Held)));
    let out = wake_next(&mut rig);
    let _silent_second = look(&out);
    while status(&rig).working {
        wake_next(&mut rig);
        assert!(rig.client.line_clock() <= started + RECONCILE_MS + 1_000);
    }
    assert_eq!(status(&rig).words.as_deref(), Some(words::HELD_UNCONFIRMED));

    // Case C: first look returns trusted Held early, then the device sleeps past the deadline.
    let mut rig = held_rig(false);
    let out = after(&mut rig, 1_000, held_input(HeldInput::Keep));
    let ask = answer(&out).0;
    assert!(rig.client.grant_ask(ask, rig.now));
    let out = after(&mut rig, 15_000, Happened::Failed { ask, failure: Failure { how: How::Timeout, inside: None, permission: None } });
    let out = hello_next(&mut rig, out);
    let first = look(&out);
    after(&mut rig, 100, answered(first, now_is(History::Held)));
    // Jump clock past deadline without running the looks due at +2 s, +4 s, +6 s, +8 s.
    after(&mut rig, RECONCILE_MS + 5_000, Happened::Wake);
    let view = status(&rig);
    assert!(view.ask && !view.working);
    assert_eq!(view.words.as_deref(), Some(words::HELD_UNCONFIRMED));
}

/// Must 3: an unstamped late 502 (and a parked unstamped reply that later falls back to
/// reconciliation) share ONE `RECONCILE_MS` budget so buttons are never locked twice.
#[test]
fn late_unstamped_502_and_parked_reply_share_one_reconcile_budget() {
    // Case A: late unstamped 502 after TransportChanged, with hello silent / timing out.
    let mut rig = held_rig(false);
    let out = after(&mut rig, 1_000, held_input(HeldInput::Keep));
    let ask = answer(&out).0;
    assert!(rig.client.grant_ask(ask, rig.now));
    after(&mut rig, 500, Happened::TransportChanged);
    after(&mut rig, 200, answered(ask, (502, b"<html>502 Bad Gateway</html>".to_vec())));
    let lost_at = rig.client.line_clock();
    assert!(status(&rig).working);
    while status(&rig).working {
        wake_next(&mut rig);
        assert!(rig.client.line_clock() <= lost_at + RECONCILE_MS, "one 10 s budget, never 18-20 s");
    }
    assert_eq!(rig.client.line_clock(), lost_at + RECONCILE_MS);
    assert_eq!(status(&rig).words.as_deref(), Some(words::HELD_UNCONFIRMED));

    // Case B: late unstamped 200 parked, hello fails at +4 s, then looks fail -> total <= 10 s.
    let mut rig = held_rig(false);
    let out = after(&mut rig, 1_000, held_input(HeldInput::Keep));
    let ask = answer(&out).0;
    assert!(rig.client.grant_ask(ask, rig.now));
    let out = after(&mut rig, 500, Happened::TransportChanged);
    let check = asks(&out).iter().find(|ask| ask.url.ends_with(proto::HELLO)).unwrap().id;
    after(&mut rig, 200, answered(ask, now_is(History::Open)));
    let parked_at = rig.client.line_clock();
    let mut out = after(&mut rig, 4_000, Happened::Failed { ask: check, failure: Failure { how: How::Connect, inside: None, permission: None } });
    assert!(status(&rig).working);
    while status(&rig).working {
        if let Some(h) = asks(&out).iter().find(|ask| ask.url.ends_with(proto::HELLO)).map(|ask| ask.id) {
            out = after(&mut rig, 100, Happened::Failed { ask: h, failure: Failure { how: How::Connect, inside: None, permission: None } });
        } else {
            out = wake_next(&mut rig);
        }
        assert!(rig.client.line_clock() <= parked_at + RECONCILE_MS, "parked + reconcile share one budget");
    }
    assert_eq!(status(&rig).words.as_deref(), Some(words::HELD_UNCONFIRMED));

    // Case C: late unstamped 200 parked, hello silent -> stops at parked_at + RECONCILE_MS (10 s).
    let mut rig = held_rig(false);
    let out = after(&mut rig, 1_000, held_input(HeldInput::Keep));
    let ask = answer(&out).0;
    assert!(rig.client.grant_ask(ask, rig.now));
    after(&mut rig, 500, Happened::TransportChanged);
    after(&mut rig, 200, answered(ask, now_is(History::Open)));
    let parked_at = rig.client.line_clock();
    while status(&rig).working {
        wake_next(&mut rig);
        assert!(rig.client.line_clock() <= parked_at + RECONCILE_MS, "parked check capped to reconcile budget");
    }
    assert_eq!(rig.client.line_clock(), parked_at + RECONCILE_MS);
    assert_eq!(status(&rig).words.as_deref(), Some(words::HELD_UNCONFIRMED));
}

/// Additional review edge cases: old reply after retry, old reply after account switch, directly
/// stamped late replies, and life or restore changes during reconciliation.
#[test]
fn old_replies_directly_stamped_late_and_restore_or_life_change_during_reconciliation() {
    // 1. Old reply arriving after a retry is ignored; the retry's own reply closes the question.
    let mut rig = held_rig(false);
    let out = after(&mut rig, 1_000, held_input(HeldInput::Keep));
    let first_ask = answer(&out).0;
    assert!(rig.client.grant_ask(first_ask, rig.now));
    let out = after(&mut rig, 15_000, Happened::Failed { ask: first_ask, failure: Failure { how: How::Timeout, inside: None, permission: None } });
    let mut out = hello_next(&mut rig, out);
    while status(&rig).working {
        if let Some(found) = calls(&out).into_iter().find(|(_, answer)| answer.is_none()).map(|(id, _)| id) {
            out = after(&mut rig, 100, answered(found, now_is(History::Held)));
        } else {
            out = wake_next(&mut rig);
        }
    }
    assert_eq!(status(&rig).words.as_deref(), Some(words::HELD_STILL_HELD));
    let out = after(&mut rig, 100, delete_again());
    let retry_ask = answer(&out).0;
    assert!(status(&rig).working);
    // Stale reply for first_ask (both 200 Open and WrongLogin) has no effect.
    after(&mut rig, 100, answered(first_ask, now_is(History::Open)));
    assert!(status(&rig).working && status(&rig).words.is_none());
    assert_eq!(rig.client.take_held_said(), None);
    after(&mut rig, 100, answered(retry_ask, now_is(History::Open)));
    assert_eq!(rig.client.held_status(), None);
    assert_eq!(rig.client.take_held_said(), Some(words::HELD_DELETED));

    // 2. Old reply arriving after an account switch is ignored.
    let mut rig = held_rig(false);
    let out = after(&mut rig, 1_000, held_input(HeldInput::Keep));
    let acct1_ask = answer(&out).0;
    assert!(rig.client.grant_ask(acct1_ask, rig.now));
    after(&mut rig, 100, Happened::Pressed(Press::SignOut));
    assert_eq!(rig.client.held_status(), None);
    // Sign in as another account whose history is also held.
    let mut other = saved(4);
    other.account = AccountId::new(ACCOUNT + 1).unwrap();
    rig.client.stop();
    let out = rig.start(Kept { saved: Some(other), device_secret: Some(our_key()), ..Kept::default() });
    rig.happen(held_input(HeldInput::Enable));
    let out = hello_next(&mut rig, out);
    let look2 = look(&out);
    let acct2_held = done(Now { history: History::Held }, receipt_full(backend(), AccountId::new(ACCOUNT + 1).unwrap(), 1, 1, 4));
    after(&mut rig, 100, answered(look2, acct2_held));
    assert!(status(&rig).ask && !status(&rig).working);
    // Stale reply for account 1's ask arrives: completely ignored.
    after(&mut rig, 100, answered(acct1_ask, now_is(History::Open)));
    assert!(status(&rig).ask && !status(&rig).working);
    assert_eq!(rig.client.take_held_said(), None);

    // 3. Directly stamped late reply (matching X-Nexus-Backend after epoch move): taken at once
    // without parking or waiting for hello.
    for (press, word) in [(held_input(HeldInput::Keep), words::HELD_KEPT), (delete_again(), words::HELD_DELETED)] {
        let mut rig = held_rig(false);
        rig.waiting(1, 1, 1);
        let out = after(&mut rig, 1_000, press);
        let ask = answer(&out).0;
        assert!(rig.client.grant_ask(ask, rig.now));
        after(&mut rig, 500, Happened::TransportChanged);
        let (code, body) = now_is(History::Open);
        let out = after(&mut rig, 100, Happened::Answered { ask, status: code, body: AnswerBody::new(body).with_backend(Some(backend())) });
        assert_eq!(rig.client.held_status(), None);
        assert_eq!(rig.client.take_held_said(), Some(word));
        assert!(read_asked(&out).is_some());
    }
    // Directly stamped late Open on a reconciliation look after epoch move -> HELD_SETTLED.
    let mut rig = held_rig(false);
    rig.waiting(1, 1, 1);
    let out = after(&mut rig, 1_000, held_input(HeldInput::Keep));
    let ask = answer(&out).0;
    assert!(rig.client.grant_ask(ask, rig.now));
    let out = after(&mut rig, 15_000, Happened::Failed { ask, failure: Failure { how: How::Timeout, inside: None, permission: None } });
    let out = hello_next(&mut rig, out);
    let found = look(&out);
    assert!(rig.client.grant_ask(found, rig.now));
    after(&mut rig, 500, Happened::TransportChanged);
    let (code, body) = now_is(History::Open);
    let out = after(&mut rig, 100, Happened::Answered { ask: found, status: code, body: AnswerBody::new(body).with_backend(Some(backend())) });
    assert_eq!(rig.client.held_status(), None);
    assert_eq!(rig.client.take_held_said(), Some(words::HELD_SETTLED));
    assert!(read_asked(&out).is_some());

    // 4. Life change during reconciliation closes the question cleanly and moves journal life.
    let mut rig = held_rig(false);
    let out = after(&mut rig, 1_000, held_input(HeldInput::Keep));
    let ask = answer(&out).0;
    assert!(rig.client.grant_ask(ask, rig.now));
    let out = after(&mut rig, 15_000, Happened::Failed { ask, failure: Failure { how: How::Timeout, inside: None, permission: None } });
    let out = hello_next(&mut rig, out);
    let found = look(&out);
    let out = after(&mut rig, 100, answered(found, done(Now { history: History::Open }, receipt_full(backend(), account(), 1, 2, 4))));
    assert!(journal(&out).iter().any(|thing| matches!(thing, JournalDo::LifeMoved { life: 2, .. })));
    assert_eq!(rig.client.held_status(), None);
    assert_eq!(rig.client.orphan_deed(), None);

    // 5. Restore change (put-back) during reconciliation: unstamped waits for hello confirmation,
    // then ends session (`StartAgain`) and clears held state and reconciliation cleanly.
    let mut rig = held_rig(false);
    let out = after(&mut rig, 1_000, held_input(HeldInput::Keep));
    let ask = answer(&out).0;
    assert!(rig.client.grant_ask(ask, rig.now));
    let out = after(&mut rig, 15_000, Happened::Failed { ask, failure: Failure { how: How::Timeout, inside: None, permission: None } });
    let out = hello_next(&mut rig, out);
    let found = look(&out);
    let out = after(&mut rig, 100, answered(found, done(Now { history: History::Held }, receipt_full(backend(), account(), 2, 1, 4))));
    let out = hello_next(&mut rig, out);
    assert_eq!(rig.client.held_status(), None);
    assert_eq!(rig.client.orphan_deed(), None);
    assert!(out.iter().any(|thing| matches!(thing, Do::Show(shown) if shown.sign_in.state == SignInState::StartAgain)));
}

/// Hostile-reader bounds:
/// 1. An unanswered reconciliation look (transport silent, line never down) still stops working at
///    the one limit (`RECONCILE_MS`) with `HELD_UNCONFIRMED`.
/// 2. A stranger's reply or another account's reply (even carrying our backend's header stamp) is
///    never trusted as `Open` or `Held`.
#[test]
fn unanswered_look_ends_at_limit_and_foreign_or_other_account_replies_are_never_trusted() {
    // 1a. Reconciliation look goes out and is NEVER answered and NEVER fails; line stays up.
    let mut rig = held_rig(false);
    let out = after(&mut rig, 1_000, held_input(HeldInput::Keep));
    let ask = answer(&out).0;
    assert!(rig.client.grant_ask(ask, rig.now));
    let out = after(&mut rig, 15_000, Happened::Failed { ask, failure: Failure { how: How::Timeout, inside: None, permission: None } });
    let started = rig.client.line_clock();
    let out = hello_next(&mut rig, out);
    let _silent_look = look(&out);
    assert!(status(&rig).working);
    while status(&rig).working {
        wake_next(&mut rig);
        assert!(rig.client.line_clock() <= started + RECONCILE_MS + 1_000, "bounded even when look is silent");
    }
    let view = status(&rig);
    assert!(view.ask && !view.working);
    assert_eq!(view.words.as_deref(), Some(words::HELD_UNCONFIRMED));
    assert_eq!(rig.client.orphan_deed(), None);

    // 1b. Reconciliation hello itself is NEVER answered and NEVER fails; working still stops at limit.
    let mut rig = held_rig(false);
    let out = after(&mut rig, 1_000, held_input(HeldInput::Keep));
    let ask = answer(&out).0;
    assert!(rig.client.grant_ask(ask, rig.now));
    let out = after(&mut rig, 15_000, Happened::Failed { ask, failure: Failure { how: How::Timeout, inside: None, permission: None } });
    let started = rig.client.line_clock();
    assert!(asks(&out).iter().any(|ask| ask.url.ends_with(proto::HELLO)));
    while status(&rig).working {
        wake_next(&mut rig);
        assert!(rig.client.line_clock() <= started + RECONCILE_MS + 1_000, "bounded even when hello is silent");
    }
    assert_eq!(status(&rig).words.as_deref(), Some(words::HELD_UNCONFIRMED));

    // 2a. Stranger's header stamp on a reconciliation look is rejected, never trusted as Open.
    let mut rig = held_rig(false);
    let out = after(&mut rig, 1_000, held_input(HeldInput::Keep));
    let ask = answer(&out).0;
    assert!(rig.client.grant_ask(ask, rig.now));
    let out = after(&mut rig, 15_000, Happened::Failed { ask, failure: Failure { how: How::Timeout, inside: None, permission: None } });
    let out = hello_next(&mut rig, out);
    let found = look(&out);
    let (code, body) = done(Now { history: History::Open }, receipt_full(stranger(), account(), 1, 1, 4));
    after(&mut rig, 100, Happened::Answered { ask: found, status: code, body: AnswerBody::new(body).with_backend(Some(stranger())) });
    let view = status(&rig);
    assert!(view.ask && !view.working, "stranger ends reconciliation as unconfirmed");
    assert_eq!(view.words.as_deref(), Some(words::HELD_UNCONFIRMED));
    assert_eq!(rig.client.take_held_said(), None);

    // 2b. Another account's receipt (even with our backend's stamp) on a reconciliation look is never trusted.
    let mut rig = held_rig(false);
    let out = after(&mut rig, 1_000, held_input(HeldInput::Keep));
    let ask = answer(&out).0;
    assert!(rig.client.grant_ask(ask, rig.now));
    let out = after(&mut rig, 15_000, Happened::Failed { ask, failure: Failure { how: How::Timeout, inside: None, permission: None } });
    let started = rig.client.line_clock();
    let mut out = hello_next(&mut rig, out);
    while status(&rig).working {
        if let Some(found) = calls(&out).into_iter().find(|(_, answer)| answer.is_none()).map(|(id, _)| id) {
            let (code, body) = done(Now { history: History::Open }, receipt_full(backend(), AccountId::new(ACCOUNT + 1).unwrap(), 1, 1, 4));
            out = after(&mut rig, 100, Happened::Answered { ask: found, status: code, body: AnswerBody::new(body).with_backend(Some(backend())) });
        } else {
            out = wake_next(&mut rig);
        }
        assert!(rig.client.line_clock() <= started + RECONCILE_MS + 1_000);
    }
    let view = status(&rig);
    assert!(view.ask && !view.working, "other account's Open never closes this account's question");
    assert_eq!(view.words.as_deref(), Some(words::HELD_UNCONFIRMED));
    assert_eq!(rig.client.take_held_said(), None);
}

/// Steps the line clock to the next scheduled wake and delivers `Happened::Wake`.
fn wake_next(rig: &mut Rig) -> Vec<Do> {
    let at = rig.client.next_line_ms().expect("a wake is set");
    assert!(at > rig.client.line_clock(), "the wake is ahead");
    rig.now = at;
    rig.happen_lined(Happened::Wake)
}

/// Answers the hello owed, advancing only to scheduled wakes so bounded reconciliation limits hold.
fn hello_next(rig: &mut Rig, mut out: Vec<Do>) -> Vec<Do> {
    for _ in 0..8 {
        if let Some(ask) = asks(&out).iter().find(|ask| ask.url.ends_with(proto::HELLO)).map(|ask| ask.id) {
            return after(rig, 100, answered(ask, hello_from(backend(), &HAS)));
        }
        out = wake_next(rig);
    }
    panic!("no hello");
}

/// Answers the hello owed, whenever it comes due, as our server.
fn hello_in(rig: &mut Rig, mut out: Vec<Do>) -> Vec<Do> {
    for _ in 0..5 {
        if let Some(ask) = asks(&out).iter().find(|ask| ask.url.ends_with(proto::HELLO)).map(|ask| ask.id) {
            return after(rig, 100, answered(ask, hello_from(backend(), &HAS)));
        }
        out = after(rig, 15_000, Happened::Wake);
    }
    panic!("no hello");
}

/// Answered on another device: this one looks again when more plays wait, at its pace, and
/// its own go up.
#[test]
fn an_answer_given_elsewhere_is_heard_of() {
    let mut rig = held_rig(false);
    assert!(calls(&after(&mut rig, 60_000, Happened::Wake)).is_empty(), "no reason to look");
    let out = rig.waiting(1, 1, 1);
    let ask = look(&out);
    assert!(calls(&rig.waiting(1, 2, 1)).is_empty(), "one at a time");
    after(&mut rig, 10, answered(ask, now_is(History::Held)));
    assert!(calls(&after(&mut rig, 1_000, Happened::Wake)).is_empty(), "not within the pace");
    assert!(rig.client.next_line_ms().is_some_and(|wake| wake <= rig.now + HELD_LOOK_MS), "woken for it");
    let out = after(&mut rig, HELD_LOOK_MS, Happened::Wake);
    let out = after(&mut rig, 10, answered(look(&out), now_is(History::Open)));
    assert!(read_asked(&out).is_some());
    assert_eq!(rig.client.take_held_said(), Some(words::HELD_SETTLED), "the question was on screen");
}

/// Deleted by an older app on another device: the life moves on, and what the history is under
/// the new one is looked at; the plays of the one before are removed by the journal, as ever.
#[test]
fn a_life_moved_elsewhere_ends_the_question() {
    let mut rig = held_rig(false);
    after(&mut rig, 60_000, Happened::Wake);
    let out = rig.waiting(1, 1, 1);
    let out = after(&mut rig, 10, answered(look(&out), done(Now { history: History::Open }, receipt_full(backend(), account(), 1, 2, 4))));
    assert!(journal(&out).iter().any(|thing| matches!(thing, JournalDo::LifeMoved { life: 2, .. })));
    assert_eq!(rig.client.held_status(), None);
}

#[test]
fn offline_takes_the_question_down_and_back() {
    let mut rig = held_rig(false);
    after(&mut rig, 1_000, Happened::Offline(true));
    assert!(!status(&rig).ask);
    assert!(calls(&after(&mut rig, 1_000, held_input(HeldInput::Keep))).is_empty());
    let out = after(&mut rig, 1_000, Happened::Offline(false));
    assert!(status(&rig).ask);
    let out = hello_in(&mut rig, out);
    look(&out);
}

/// The phone's way in: the same inputs and the same status, and nothing at all of it in what
/// an app that does not enable it is given.
#[test]
fn the_json_bridge_carries_it() {
    let mut client = Client::default();
    let call = |client: &mut Client, event: &str| -> serde_json::Value {
        let given = format!(r#"{{"happened":{{"event":{event},"given":{{"now_ms":1800000000000}}}}}}"#);
        serde_json::from_slice(&client.call_json(given.as_bytes())).unwrap()
    };
    for event in [r#"{"held_enable":{}}"#, r#"{"held_keep":{}}"#, r#"{"held_later":{}}"#, r#"{"held_open":{}}"#, r#"{"held_turned":{}}"#, r#"{"held_delete_again":{"password":"p"}}"#] {
        let out = call(&mut client, event);
        assert!(out.get("error").is_none(), "{event}: {out}");
        assert!(out.get("held_status").is_none() && out.get("held_said").is_none());
    }
    let status = HeldStatus { account: ours(), ask: true, working: false, words: None };
    let status = serde_json::to_value(status).unwrap();
    assert_eq!((&status["ask"], &status["working"], &status["words"]), (&true.into(), &false.into(), &serde_json::Value::Null));
}

/// The play upload is refused before the first held look returns. Both were written.
fn upload_answers_first(reply: (u16, Vec<u8>)) -> (Rig, u64, Vec<Do>) {
    let (mut rig, out) = looked(&HAS, false);
    let first = look(&out);
    let send = rig.send(vec![placed(1)]);
    assert!(rig.client.grant_ask(first, rig.now));
    assert!(rig.client.grant_ask(send, rig.now));
    let out = after(&mut rig, 50, answered(send, reply));
    (rig, first, out)
}

#[test]
fn a_send_503_gives_the_fresh_held_look_a_turn_before_retrying() {
    for reply in [(503, vec![]), refused(Refusal::NotDealtWith)] {
        let (mut rig, first, mut out) = upload_answers_first(reply);
        assert!(!rig.client.active_confirmed());
        out.extend(after(&mut rig, 150, answered(first, now_is(History::Held))));
        assert!(rig.client.held_status().is_none(), "the unstamped late look is still stale");
        let out = hello_next(&mut rig, out);
        let fresh = look(&out);
        assert!(read_asked(&out).is_none(), "a faster failing send would invalidate this look too");
        assert!(rig.client.grant_ask(fresh, rig.now));
        assert!(read_asked(&rig.waiting(1, 2, 1)).is_none(), "more plays cannot jump the look");
        let out = after(&mut rig, 200, answered(fresh, now_is(History::Held)));
        assert!(status(&rig).ask);
        assert!(read_asked(&out).is_none());
    }
}

#[test]
fn open_after_a_send_503_releases_the_same_waiting_play() {
    let (mut rig, first, mut out) = upload_answers_first((503, vec![]));
    out.extend(after(&mut rig, 150, answered(first, now_is(History::Open))));
    let out = hello_next(&mut rig, out);
    let fresh = look(&out);
    assert!(rig.client.grant_ask(fresh, rig.now));
    let out = after(&mut rig, 200, answered(fresh, now_is(History::Open)));
    let (read, from, life) = read_asked(&out).expect("open must release waiting plays");
    assert_eq!((from, life), (1, 1));
    let out = rig.events_read(read, life, vec![placed(1)]);
    let send = ask_to(&out, ev::SEND_PATH).id;
    assert!(rig.client.grant_ask(send, rig.now));
    let out = after(&mut rig, 50, answered(send, batch_done(&[(1, ev::Outcome::Taken)], 1)));
    assert!(matches!(journal(&out)[0], JournalDo::Taken { ids, .. } if ids == &vec![event_id(1)]));
}

#[test]
fn a_failed_priority_look_does_not_hold_plays_forever() {
    let (mut rig, first, mut out) = upload_answers_first((503, vec![]));
    out.extend(after(&mut rig, 150, answered(first, now_is(History::Held))));
    let out = hello_next(&mut rig, out);
    let fresh = look(&out);
    assert!(rig.client.grant_ask(fresh, rig.now));
    let out = after(&mut rig, 200, answered(fresh, (502, vec![])));
    let (read, _, life) = read_asked(&out).expect("only one look gets priority per failed send");
    let mut pending = rig.events_read(read, life, vec![placed(1)]);
    pending.extend(out);
    assert!(!asks(&pending).iter().any(|a| a.url.ends_with(ev::SEND_PATH)), "the origin needs a check");
    let out = hello_next(&mut rig, pending);
    assert!(rig.client.grant_ask(ask_to(&out, ev::SEND_PATH).id, rig.now));
}

#[test]
fn an_upload_slot_refusal_keeps_the_original_held_look_current() {
    let busy = refused(Refusal::Busy { retry_after_seconds: None });
    assert_eq!(busy.0, 429);
    let (mut rig, first, out) = upload_answers_first(busy);
    assert!(rig.client.active_confirmed());
    assert!(asks(&out).is_empty());
    let out = after(&mut rig, 150, answered(first, now_is(History::Held)));
    assert!(status(&rig).ask);
    assert!(asks(&out).is_empty() && read_asked(&out).is_none());
}

#[test]
fn a_matching_backend_header_still_proves_the_held_look_after_a_send_503() {
    let (mut rig, first, _) = upload_answers_first((503, vec![]));
    let (status_code, body) = now_is(History::Held);
    let out = after(&mut rig, 150, Happened::Answered {
        ask: first, status: status_code, body: AnswerBody::new(body).with_backend(Some(backend())),
    });
    assert!(status(&rig).ask);
    assert!(read_asked(&out).is_none());
}

#[test]
fn a_send_503_still_yields_when_hello_beats_the_old_look() {
    let (mut rig, first, _) = upload_answers_first((503, vec![]));
    let out = after(&mut rig, HELLO_FLOOR_MS, Happened::Look { origin: NEXUS.into() });
    let out = hello_next(&mut rig, out);
    assert!(read_asked(&out).is_none() && calls(&out).is_empty());
    let out = after(&mut rig, 50, answered(first, now_is(History::Open)));
    assert!(read_asked(&out).is_none());
    let fresh = look(&out);
    assert!(rig.client.grant_ask(fresh, rig.now));
    after(&mut rig, 100, answered(fresh, now_is(History::Held)));
    assert!(status(&rig).ask);
}

fn confirm_before_sleep(rig: &mut Rig) {
    let out = after(rig, HELLO_FLOOR_MS, Happened::Look { origin: NEXUS.into() });
    let out = hello_next(rig, out);
    assert!(rig.client.active_confirmed());
    assert!(read_asked(&out).is_none() && calls(&out).is_empty());
}

fn replacement_after_503(rig: &mut Rig, first: u64, mut out: Vec<Do>) -> u64 {
    out.extend(after(rig, 150, answered(first, now_is(History::Open))));
    let out = hello_next(rig, out);
    assert!(read_asked(&out).is_none());
    let fresh = look(&out);
    assert!(rig.client.grant_ask(fresh, rig.now));
    fresh
}

fn send_waiting_play(rig: &mut Rig, out: &[Do]) {
    let (read, from, life) = read_asked(out).expect("the interrupted play must go up");
    assert_eq!((from, life), (1, 1));
    let out = rig.events_read(read, life, vec![placed(1)]);
    let send = ask_to(&out, ev::SEND_PATH).id;
    assert!(rig.client.grant_ask(send, rig.now));
    let out = after(rig, 50, answered(send, batch_done(&[(1, ev::Outcome::Taken)], 1)));
    assert!(matches!(journal(&out)[0], JournalDo::Taken { ids, .. } if ids == &vec![event_id(1)]));
}

#[test]
fn sleep_after_send_503_while_the_first_look_is_out_does_not_block_later_plays() {
    let (mut rig, _, _) = upload_answers_first((503, vec![]));
    confirm_before_sleep(&mut rig);
    let mut out = after(&mut rig, 60 * 60_000, Happened::Wake);
    out.extend(rig.waiting(1, 2, 1));
    assert!(rig.client.check_scheduled(NEXUS));
    assert!(read_asked(&out).is_none());
    let out = hello_next(&mut rig, out);
    assert!(read_asked(&out).is_none(), "the replacement still gets its turn");
    let fresh = look(&out);
    assert!(rig.client.grant_ask(fresh, rig.now));
    let out = after(&mut rig, 100, answered(fresh, now_is(History::Open)));
    send_waiting_play(&mut rig, &out);
}

#[test]
fn sleep_after_send_503_while_the_replacement_is_out_needs_no_new_play() {
    for hello_first in [false, true] {
        let (mut rig, first, out) = upload_answers_first((503, vec![]));
        if hello_first {
            confirm_before_sleep(&mut rig);
            let out = after(&mut rig, 50, answered(first, now_is(History::Open)));
            assert!(rig.client.grant_ask(look(&out), rig.now));
        } else {
            replacement_after_503(&mut rig, first, out);
        }
        let out = after(&mut rig, 60 * 60_000, Happened::Wake);
        assert!(rig.client.check_scheduled(NEXUS));
        let out = hello_next(&mut rig, out);
        send_waiting_play(&mut rig, &out);
    }
}

#[test]
fn after_send_503_a_timed_out_replacement_yields_to_plays() {
    let (mut rig, first, out) = upload_answers_first((503, vec![]));
    let fresh = replacement_after_503(&mut rig, first, out);
    let out = after(&mut rig, 100, Happened::Failed {
        ask: fresh, failure: Failure { how: How::Timeout, inside: None, permission: None },
    });
    assert!(!rig.client.active_confirmed());
    let out = hello_next(&mut rig, out);
    send_waiting_play(&mut rig, &out);
}

#[test]
fn after_send_503_a_server_that_no_longer_offers_the_question_gets_the_play() {
    let (mut rig, _, _) = upload_answers_first((503, vec![]));
    let out = after(&mut rig, HELLO_FLOOR_MS, Happened::Look { origin: NEXUS.into() });
    let verify = ask_to(&out, proto::HELLO).id;
    let out = after(&mut rig, 100, answered(verify, hello_from(backend(), &HAS[..3])));
    assert!(calls(&out).is_empty());
    assert!(rig.client.interrupted_look().is_none());
    send_waiting_play(&mut rig, &out);
}

#[test]
fn after_send_503_an_interrupted_look_cannot_hold_the_new_lifes_plays() {
    let (mut rig, _, _) = upload_answers_first((503, vec![]));
    confirm_before_sleep(&mut rig);
    assert!(rig.client.look_before_upload());
    let devices = only_ask(&rig.press(Press::OpenDevices)).id;
    rig.reply(devices, life_stamped_devices(2));
    assert!(!rig.client.look_before_upload());
    let (read, from, life) = read_asked(&rig.waiting(2, 1, 5)).expect("the new life's events go");
    assert_eq!((from, life), (5, 2));
    let out = rig.events_read(read, life, vec![placed(5)]);
    assert!(rig.client.grant_ask(ask_to(&out, ev::SEND_PATH).id, rig.now));
}

#[test]
fn after_send_503_every_yield_has_a_wake_or_a_bounded_flight() {
    fn check(rig: &Rig) {
        let client = &rig.client;
        if !client.look_before_upload() { return; }
        let wake = client.next_line_ms().expect("yielded the upload without a wake");
        let bounded = client.live.as_ref().unwrap().flight.iter().any(|f| {
            matches!(f.what, Purpose::HeldHistory { said: None, .. })
                && f.until.is_some_and(|deadline| deadline >= wake && deadline > client.line_clock())
        });
        assert!(bounded || client.check_scheduled(NEXUS)
            || client.held_look_due().is_some_and(|due| wake <= due),
            "an unrelated wake cannot release the upload");
    }

    // Interrupt the first or replacement request, then leave the transport silent.
    // Follow up to eight of the client's own wakes. A silent server can require
    // further checks, but the original flight must expire even without replies.
    for replacement in [false, true] {
        for event in [Happened::Tick, Happened::TransportChanged, Happened::Network { up: false },
            Happened::Offline(true), Happened::Look { origin: NEXUS.into() },
            Happened::EventsWaiting { account: ours(), life: 1, pending: 2, from_sequence: 1 }]
        {
            let (mut rig, first, out) = upload_answers_first((503, vec![]));
            check(&rig);
            let outstanding = if replacement {
                replacement_after_503(&mut rig, first, out)
            } else {
                confirm_before_sleep(&mut rig);
                first
            };
            assert!(rig.client.look_before_upload());
            check(&rig);
            after(&mut rig, HELLO_FLOOR_MS, event);
            check(&rig);
            for _ in 0..8 {
                if !rig.client.look_before_upload() { break; }
                wake_next(&mut rig);
                check(&rig);
            }
            assert!(!rig.client.live.as_ref().unwrap().flight.iter().any(|f| f.id == outstanding));
        }
    }
}

#[test]
fn pin_stale_unwritten_upload_after_unrelated_error() {
    let (mut rig, out) = looked(&HAS, false);
    let first = look(&out);
    assert!(rig.client.grant_ask(first, rig.now));
    let devices = ask_to(&rig.press(Press::OpenDevices), account::LIST_DEVICES).id;
    assert!(rig.client.grant_ask(devices, rig.now));
    let send = rig.send(vec![placed(1)]);
    assert!(rig.client.waits_for(send));
    let mut out = after(&mut rig, 50, answered(devices, (502, vec![])));
    assert!(!rig.client.grant_ask(send, rig.now));
    out.extend(after(&mut rig, 20, Happened::AskCancelled { ask: send }));
    out.extend(after(&mut rig, 20, answered(first, now_is(History::Open))));
    // Settling the late look can already start a local read. Deliver it just as
    // the phone does. The write must still wait for the new confirmation.
    if let Some((read, from, life)) = read_asked(&out) {
        assert_eq!((from, life), (1, 1));
        out.extend(rig.events_read(read, life, vec![placed(1)]));
    }
    assert!(!rig.client.active_confirmed());
    assert_eq!(asks_to(&out, ev::SEND_PATH), 0);
    assert!(journal(&out).iter().all(|j| matches!(j, JournalDo::ReadEvents { .. })));
    let mut progress = hello_next(&mut rig, out);
    let fresh = look(&progress);
    assert!(rig.client.grant_ask(fresh, rig.now));
    progress.extend(after(&mut rig, 50, answered(fresh, now_is(History::Open))));
    assert!(rig.client.active_confirmed());
    for pending in 2..=101 { progress.extend(rig.waiting(1, pending, 1)); }
    assert!(read_asked(&progress).is_some() || asks_to(&progress, ev::SEND_PATH) > 0,
        "confirmed and open, but no read or send even after 100 more journal summaries");
    assert_eq!(asks_to(&progress, ev::SEND_PATH), 1);
    let retry = ask_to(&progress, ev::SEND_PATH);
    assert_ne!(retry.id, send);
    assert!(rig.client.grant_ask(retry.id, rig.now));
}

/// A proxy error on another request moves the epoch between connecting and writing.
/// Return the old upload and the good hello's effects, with that upload still outstanding.
fn stale_upload(written: bool) -> (Rig, u64, Vec<Do>) {
    let (mut rig, out) = looked(&HAS, false);
    let first = look(&out);
    assert!(rig.client.grant_ask(first, rig.now));
    let devices = ask_to(&rig.press(Press::OpenDevices), account::LIST_DEVICES).id;
    assert!(rig.client.grant_ask(devices, rig.now));
    let send = rig.send(vec![placed(1)]);
    if written { assert!(rig.client.grant_ask(send, rig.now)); }
    let mut out = after(&mut rig, 50, answered(devices, (502, vec![])));
    if !written { assert!(!rig.client.grant_ask(send, rig.now)); }
    out.extend(after(&mut rig, 20, answered(first, now_is(History::Open))));
    let out = hello_next(&mut rig, out);
    assert!(rig.client.active_confirmed());
    assert!(rig.client.live.as_ref().unwrap().flight.iter().any(|f| f.id == send && f.granted == written));
    assert!(journal(&out).is_empty());
    (rig, send, out)
}

fn fresh_history(rig: &mut Rig, out: &[Do], history: History) -> Vec<Do> {
    let fresh = look(out);
    assert!(rig.client.grant_ask(fresh, rig.now));
    after(rig, 20, answered(fresh, now_is(history)))
}

#[test]
fn stale_upload_cancelled_after_hello_resumes_without_a_new_play() {
    let (mut rig, send, out) = stale_upload(false);
    assert!(journal(&fresh_history(&mut rig, &out, History::Open)).is_empty());
    let out = after(&mut rig, 20, Happened::AskCancelled { ask: send });
    assert_eq!(journal(&out).len(), 1, "only re-read, never acknowledge");
    send_waiting_play(&mut rig, &out);
}

#[test]
fn stale_upload_with_a_lost_written_reply_retries_the_same_id_until_taken() {
    let (mut rig, send, out) = stale_upload(true);
    assert!(journal(&fresh_history(&mut rig, &out, History::Open)).is_empty());
    let out = after(&mut rig, 20, Happened::Failed {
        ask: send, failure: Failure { how: How::Timeout, inside: None, permission: None },
    });
    assert_eq!(journal(&out).len(), 1);
    let (read, from, life) = read_asked(&out).unwrap();
    assert_eq!((from, life), (1, 1));
    let out = rig.events_read(read, life, vec![placed(1)]);
    let retry = ask_to(&out, ev::SEND_PATH);
    assert_ne!(send, retry.id);
    assert!(retry.body.as_ref().unwrap().expose().contains(&event_id(1).to_hex()));
    assert!(rig.client.grant_ask(retry.id, rig.now));
    let taken = || batch_done(&[(1, ev::Outcome::Taken)], 1);
    assert!(journal(&after(&mut rig, 10, answered(send, taken()))).is_empty());
    let out = after(&mut rig, 10, answered(retry.id, taken()));
    assert!(matches!(journal(&out)[0], JournalDo::Taken { ids, .. } if ids == &vec![event_id(1)]));
}

#[test]
fn stale_upload_denied_after_life_change_cannot_retire_the_new_batch() {
    let (mut rig, out) = looked(&HAS, false);
    fresh_history(&mut rig, &out, History::Open);
    let old = rig.send(vec![placed(1)]);
    let devices = only_ask(&rig.press(Press::OpenDevices)).id;
    rig.reply(devices, life_stamped_devices(2));
    let (read, _, _) = read_asked(&rig.waiting(2, 1, 5)).unwrap();
    let out = rig.events_read(read, 2, vec![placed(5)]);
    let new = ask_to(&out, ev::SEND_PATH).id;
    assert!(!rig.client.grant_ask(old, rig.now));
    assert!(journal(&rig.happen(Happened::AskCancelled { ask: old })).is_empty());
    assert!(rig.client.grant_ask(new, rig.now));
    assert!(journal(&rig.waiting(2, 2, 5)).is_empty());
    let out = rig.reply(new, batch_done(&[(5, ev::Outcome::Taken)], 2));
    assert!(matches!(journal(&out)[0], JournalDo::Taken { ids, .. } if ids == &vec![event_id(5)]));
}

#[test]
fn stale_upload_retired_while_held_waits_for_the_answer() {
    let (mut rig, send, out) = stale_upload(false);
    assert!(journal(&fresh_history(&mut rig, &out, History::Held)).is_empty());
    assert!(status(&rig).ask);
    let out = after(&mut rig, 20, Happened::AskCancelled { ask: send });
    assert!(journal(&out).is_empty() && asks_to(&out, ev::SEND_PATH) == 0);
    assert!(journal(&rig.waiting(1, 2, 1)).is_empty());
    let keep = answer(&rig.happen(held_input(HeldInput::Keep))).0;
    assert!(rig.client.grant_ask(keep, rig.now));
    let out = after(&mut rig, 20, answered(keep, now_is(History::Open)));
    send_waiting_play(&mut rig, &out);
}

#[test]
fn stale_upload_of_recap_rows_rechecks_after_sleep_and_reads_again() {
    for sleep in [false, true] {
        let (mut rig, out) = looked(&HAS, true);
        fresh_history(&mut rig, &out, History::Open);
        rig.waiting(1, 0, 1);
        rig.happen(recap_waiting());
        let send = send_recap_row(&mut rig);
        let mut out = Vec::new();
        if sleep {
            rig.now += 60 * 60_000;
        } else {
            let devices = only_ask(&rig.press(Press::OpenDevices)).id;
            out = after(&mut rig, 20, answered(devices, (502, vec![])));
        }
        assert!(!rig.client.grant_ask(send, rig.now));
        out.extend(rig.happen_lined(Happened::AskCancelled { ask: send }));
        assert!(rig.client.take_recap_journal().is_empty());
        assert!(rig.client.check_scheduled(NEXUS), "the waiting rows owe a server check");
        let out = hello_next(&mut rig, out);
        let notice = ask_to(&out, ev::recap::NOTICE_PATH).id;
        rig.reply(notice, recap_notice(4, 1));
        let retry = send_recap_row(&mut rig);
        assert_ne!(send, retry);
        assert!(rig.client.grant_ask(retry, rig.now));
    }
}

#[test]
fn stale_upload_retry_read_cannot_overtake_a_newly_held_history() {
    let (mut rig, send, out) = stale_upload(false);
    let retry = after(&mut rig, 10, Happened::AskCancelled { ask: send });
    let (read, _, life) = read_asked(&retry).unwrap();
    fresh_history(&mut rig, &out, History::Held);
    let out = rig.events_read(read, life, vec![placed(1)]);
    assert!(journal(&out).is_empty() && asks_to(&out, ev::SEND_PATH) == 0);
    let keep = answer(&rig.happen(held_input(HeldInput::Keep))).0;
    assert!(rig.client.grant_ask(keep, rig.now));
    let out = after(&mut rig, 20, answered(keep, now_is(History::Open)));
    send_waiting_play(&mut rig, &out);
}

#[test]
fn stale_upload_round_is_always_backed_by_a_read_or_bounded_flight() {
    fn check(rig: &Rig) {
        let client = &rig.client;
        let live = client.live.as_ref().unwrap();
        let (cursor, read) = live.sending.round_state();
        if cursor.is_none() {
            assert!(read.is_none());
            return;
        }
        let sends: Vec<_> = live.flight.iter().filter(|f| matches!(f.what, Purpose::Events { .. })).collect();
        assert_eq!(sends.len() + usize::from(read.is_some()), 1, "orphan or overlapping round");
        if let Some(f) = sends.first() {
            if f.held.is_some() {
                assert!(client.check_scheduled(&f.origin));
            } else {
                let deadline = f.until.unwrap();
                assert!(deadline > client.line_clock() && client.next_line_ms().is_some_and(|wake| wake <= deadline));
            }
        }
    }

    // A local read can finish before the check. Until hello a held batch
    // has no transport deadline of its own. The check must bound the wait.
    let (mut rig, out) = looked(&HAS, false);
    fresh_history(&mut rig, &out, History::Open);
    let devices = only_ask(&rig.press(Press::OpenDevices)).id;
    let mut out = after(&mut rig, 20, answered(devices, (502, vec![])));
    let (read, _, life) = read_asked(&rig.waiting(1, 1, 1)).unwrap();
    check(&rig);
    out.extend(rig.events_read(read, life, vec![placed(1)]));
    assert_eq!(asks_to(&out, ev::SEND_PATH), 0);
    assert!(rig.client.live.as_ref().unwrap().flight.iter()
        .any(|f| matches!(f.what, Purpose::Events { .. }) && f.held.is_some()));
    check(&rig);
    let out = hello_next(&mut rig, out);
    assert_eq!(asks_to(&out, ev::SEND_PATH), 1);
    check(&rig);

    for written in [false, true] {
        for event in [Happened::Tick, Happened::Offline(true), Happened::Network { up: false },
            Happened::TransportChanged, Happened::Pressed(Press::SignOut), Happened::Wake]
        {
            let (mut rig, out) = looked(&HAS, false);
            fresh_history(&mut rig, &out, History::Open);
            let devices = only_ask(&rig.press(Press::OpenDevices)).id;
            let (read, _, life) = read_asked(&rig.waiting(1, 1, 1)).unwrap();
            check(&rig);
            let out = rig.events_read(read, life, vec![placed(1)]);
            let send = ask_to(&out, ev::SEND_PATH).id;
            if written { assert!(rig.client.grant_ask(send, rig.now)); }
            check(&rig);
            after(&mut rig, 20, answered(devices, (502, vec![])));
            check(&rig);
            after(&mut rig, 20, event);
            check(&rig);
            // Lose even the cancellation. Deliver only the line's scheduled wakes.
            for _ in 0..8 {
                if !rig.client.live.as_ref().unwrap().flight.iter().any(|f| f.id == send) { break; }
                wake_next(&mut rig);
                check(&rig);
            }
            assert!(!rig.client.live.as_ref().unwrap().flight.iter().any(|f| f.id == send));
        }
    }
}

#[path = "busy_beyond_503_tests.rs"]
mod busy_beyond_503;
