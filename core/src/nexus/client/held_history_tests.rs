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
    assert_eq!(rig.client.recap_status().unwrap().row(), RecapRow::Checking);
    assert!(!status(&rig).ask);
    rig.reply(recap, recap_notice(0, 1));
    assert_eq!(rig.client.recap_status().unwrap().row(), RecapRow::Offered);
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

/// The answer went and nothing came back. Whether it was taken is the server's to say.
#[test]
fn an_answer_whose_result_was_lost_is_looked_up() {
    for (found, said) in [(History::Open, Some(words::HELD_SETTLED)), (History::Held, None)] {
        let mut rig = held_rig(false);
        rig.waiting(1, 1, 1);
        let out = after(&mut rig, 1_000, delete_again());
        let ask = answer(&out).0;
        assert!(rig.client.grant_ask(ask, rig.now));
        let out = after(&mut rig, 30_000, Happened::Failed { ask, failure: Failure { how: How::Timeout, inside: None, permission: None } });
        let view = status(&rig);
        assert!(view.ask && !view.working);
        assert_eq!(view.words.as_deref(), Some(words::HELD_UNREACHED));
        let out = hello_in(&mut rig, out);
        let out = after(&mut rig, 100, answered(look(&out), now_is(found)));
        assert_eq!(rig.client.held_status().is_some(), found == History::Held);
        assert_eq!(rig.client.take_held_said(), said);
        assert_eq!(read_asked(&out).is_some(), found == History::Open);
    }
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
