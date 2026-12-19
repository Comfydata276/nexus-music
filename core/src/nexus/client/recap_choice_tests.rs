//! A2: yearly recap recording on by default. Core reads the account's state with the choice
//! call, decides from the server's last answer alone what is recorded and shown, and sends the
//! person's presses; a server without the choice capability is sent exactly what it was before.

use super::*;
use ev::recap::{RecapForm, RecapState, Recording};

fn choice_hello() -> (u16, Vec<u8>) {
    hello_from(backend(), &[proto::HAS_ACCOUNTS, ev::recap::CAPABILITY, ev::recap::NOTICE_CAPABILITY, ev::recap::CHOICE_CAPABILITY])
}

fn state_in(recording: Recording, in_comparisons: bool, life: u64) -> (u16, Vec<u8>) {
    let version = if recording == Recording::Accepted { ev::recap::NOTICE_VERSION } else { 0 };
    done(RecapState { version, account_full: false, recording, in_comparisons }, receipt_full(backend(), account(), 1, life, 4))
}

fn state(recording: Recording) -> (u16, Vec<u8>) {
    state_in(recording, true, 1)
}

/// The choice calls in `out`: (id, what was chosen; `None` for a read).
fn choices(out: &[Do]) -> Vec<(u64, Option<String>)> {
    asks(out).into_iter().filter(|ask| ask.url.ends_with(ev::recap::CHOICE_PATH))
        .map(|ask| (ask.id, body_of(ask)["choice"].as_str().map(str::to_owned))).collect()
}

/// The one read of the state in `out`.
fn read_of(out: &[Do]) -> u64 {
    let found = choices(out);
    assert!(matches!(found.as_slice(), [(_, None)]), "one read of the state: {found:?}");
    found[0].0
}

/// The one press sent in `out`, and what it chose.
fn sent(out: &[Do]) -> (u64, String) {
    let found = choices(out);
    let [(id, Some(choice))] = found.as_slice() else { panic!("one press sent: {found:?}") };
    (*id, choice.clone())
}

fn press(press: RecapPress) -> Happened {
    Happened::Recap(RecapInput::Choose(press))
}

impl Rig {
    fn choice(&self) -> RecapChoiceView {
        self.client.recap_choice().expect("a server that takes choices")
    }

    fn recap_effects(&mut self) -> Vec<RecapJournalDo> {
        self.client.take_recap_journal()
    }
}

/// Started with a session at a server that takes choices; the state's read asked and not yet
/// answered. The rig answers nothing by itself from here.
fn choosing() -> (Rig, u64) {
    let mut rig = Rig::new(DeviceKind::Pc);
    rig.client.advance_line_clock(rig.now);
    let start = rig.start(Kept { saved: Some(saved(4)), device_secret: Some(our_key()), ..Kept::default() });
    rig.happen(Happened::Recap(RecapInput::Enable));
    let out = rig.reply(ask_to(&start, proto::HELLO).id, choice_hello());
    if let Some(devices) = asks(&out).iter().find(|ask| ask.url.ends_with(account::LIST_DEVICES)).map(|ask| ask.id) {
        rig.reply(devices, devices_body(4, vec![this_device()]));
    }
    assert_eq!(asks_to(&out, ev::recap::NOTICE_PATH), 0, "the old notice is not read at a server that takes choices");
    let read = read_of(&out);
    rig.confirm = false;
    (rig, read)
}

/// `choosing`, its read answered with `recording`.
fn answered(recording: Recording) -> Rig {
    let (mut rig, read) = choosing();
    rig.reply(read, state(recording));
    assert!(rig.client.live.as_ref().unwrap().flight.is_empty(), "nothing left out");
    rig.now = rig.now.max(rig.client.line_clock()) + 20_000;
    rig
}

// ---------------------------------------------------------------------------------------
// 1. A server without the choice capability: exactly as before
// ---------------------------------------------------------------------------------------

/// Point 1: against a server without `recap_choice_1`, no press, read or view sends anything
/// new: every call made is one made before A2, and no choice call is ever made.
#[test]
fn a_server_without_choices_is_sent_nothing_new() {
    let choice_calls = |rig: &Rig| rig.log.iter().filter(|line| line.contains(ev::recap::CHOICE_PATH)).count();
    let mut rig = Rig::new(DeviceKind::Pc);
    let start = rig.start(Kept { saved: Some(saved(4)), device_secret: Some(our_key()), ..Kept::default() });
    rig.happen(Happened::Recap(RecapInput::Enable));
    let out = rig.reply(ask_to(&start, proto::HELLO).id, recap_hello());
    assert_eq!(choice_calls(&rig), 0, "the state of an old server is read the old way");
    rig.reply(ask_to(&out, ev::recap::NOTICE_PATH).id, recap_notice(0, 1));
    assert!(rig.client.recap_choice().is_none(), "no view: the apps show what they showed before");
    for each in [RecapPress::Ok, RecapPress::SwitchOff, RecapPress::SwitchOn, RecapPress::LeaveComparisons,
        RecapPress::RejoinComparisons, RecapPress::Closed]
    {
        let out = rig.happen(press(each));
        assert!(asks(&out).is_empty(), "{each:?} sends nothing to an old server");
    }
    let refresh = rig.happen(Happened::Recap(RecapInput::Refresh));
    rig.reply(ask_to(&refresh, ev::recap::NOTICE_PATH).id, recap_notice(0, 1));
    rig.happen(Happened::Recap(RecapInput::Wanted));
    let accepted = rig.happen(Happened::Recap(RecapInput::Accept));
    rig.reply(ask_to(&accepted, ev::recap::NOTICE_PATH).id, recap_notice(4, 1));
    assert!(rig.client.recap_status().unwrap().confirmed, "Accept as before");
    assert_eq!(choice_calls(&rig), 0, "no choice call to an old server");
    let old_paths = [proto::HELLO, account::LIST_DEVICES, ev::recap::NOTICE_PATH];
    for line in &rig.log {
        if let Ok(serde_json::Value::Object(thing)) = serde_json::from_str::<serde_json::Value>(line)
            && let Some(url) = thing.get("ask").and_then(|ask| ask["url"].as_str())
        {
            assert!(old_paths.iter().any(|path| url.ends_with(path)), "only calls made before A2: {url}");
        }
    }
}

// ---------------------------------------------------------------------------------------
// 2. Reading the state
// ---------------------------------------------------------------------------------------

/// Point 2: at a start with a session, the state is read with `choice: null` and nothing else
/// is chosen; until it answers nothing is known and nothing is recorded in the recap form
/// beyond the kept switch (the last known state); the answer is what the view shows.
#[test]
fn the_state_is_read_at_a_start_and_shown_as_the_server_answered() {
    let (mut rig, read) = choosing();
    let view = rig.choice();
    assert_eq!((view.recording, view.form, view.switch_on, view.comparisons, view.notice_wanted),
        (None, RecapForm::AsKept, None, None, false));
    assert_eq!(view.unknown_line, Some(words::RECAP_STATE_CHECKING), "beside a switch, not a notice's words");
    assert!(!rig.client.recap_status().unwrap().confirmed);
    rig.reply(read, state_in(Recording::On, false, 1));
    let view = rig.choice();
    assert_eq!((view.recording, view.form, view.switch_on, view.comparisons, view.notice_wanted, view.unknown_line),
        (Some(Recording::On), RecapForm::Recap, Some(true), Some(false), false, None));
    assert_eq!(view.words, RecapWords::WORDS);
    assert!(rig.client.recap_status().unwrap().confirmed, "on is recorded in the recap form");
    assert_eq!(rig.client.recap_status().unwrap().notice, None, "never the old Accept notice");
}

/// Point 2: after a sign-in the state is read; and while Settings, About is in view it is read
/// again, no more than once in 15 s, never with a press.
#[test]
fn the_state_is_read_after_a_sign_in_and_again_while_settings_shows_it() {
    let mut rig = Rig::new(DeviceKind::Pc);
    rig.start(Kept::default());
    rig.happen(Happened::Recap(RecapInput::Enable));
    let hello = ask_to(&rig.sign_in_press(), proto::HELLO).id;
    let out = rig.reply(hello, choice_hello());
    let ask = ask_to(&out, account::SIGN_IN).id;
    let out = rig.reply(ask, done(SignedIn {
        session: Session::from_bytes(SESSION), session_id: SessionId::new(SESSION_ID).unwrap(), sign_out: revoke(),
        person: person(), device: DeviceId::new(3).unwrap(), restore: 1,
        music: MusicLoginResult::Login(login(4)), notice: Notice::recording_at(3),
    }, receipt(4)));
    assert_eq!(asks_to(&out, ev::recap::NOTICE_PATH), 0);
    let read = read_of(&out);
    rig.reply(read, state(Recording::Accepted));
    assert_eq!(rig.choice().recording, Some(Recording::Accepted));

    rig.confirm = false;
    rig.now = rig.client.line_clock() + 20_000;
    let out = rig.happen_lined(Happened::Recap(RecapInput::Wanted));
    let read = read_of(&out);
    rig.now += 100;
    rig.happen_lined(answered_with(read, state(Recording::Off)));
    let view = rig.choice();
    assert_eq!((view.recording, view.switch_on, view.form), (Some(Recording::Off), Some(false), RecapForm::Old));
    rig.now += 1_000;
    let out = rig.happen_lined(Happened::Recap(RecapInput::Wanted));
    assert!(choices(&out).is_empty(), "not again within 15 s");
}

fn answered_with(ask: u64, (status, body): (u16, Vec<u8>)) -> Happened {
    Happened::Answered { ask, status, body: AnswerBody::new(body) }
}

/// Point 2: the state is the account's and the life's: another account's answer is not
/// taken, and an account change reads the state again before anything is known.
#[test]
fn an_answer_for_another_life_is_not_taken() {
    let (mut rig, read) = choosing();
    rig.reply(read, state_in(Recording::On, true, 2));
    assert_eq!(rig.choice().recording, None, "another life's state is not this one's");
    assert_eq!(rig.choice().form, RecapForm::AsKept);
}

/// The lead's note of 19 Dec: a call the device refuses before any byte leaves (an app's own
/// list of allowed paths) comes to core as a failure. A read refused so is "not known", never "a
/// server without choices" (that is a view of `None`) and never a state; a press refused so is
/// the plain line with the switch where the server last said.
#[test]
fn a_call_refused_on_the_device_is_a_failure_not_an_old_server() {
    let (mut rig, read) = choosing();
    rig.fail(read, How::Connect);
    let view = rig.client.recap_choice().expect("still a server that takes choices");
    assert_eq!((view.recording, view.switch_on, view.form, view.notice_wanted), (None, None, RecapForm::AsKept, false));
    assert_eq!(view.unknown_line, Some(words::RECAP_ROW_UNREACHED));

    let mut rig = answered(Recording::On);
    let (off, _) = sent(&rig.happen(press(RecapPress::SwitchOff)));
    rig.fail(off, How::Connect);
    let view = rig.choice();
    assert_eq!((view.switch_on, view.form, view.working, view.line), (Some(true), RecapForm::Recap, false, Some(words::RECAP_NOT_SAVED)));
}

// ---------------------------------------------------------------------------------------
// 3. What is recorded
// ---------------------------------------------------------------------------------------

/// Point 3: the recap form only on the server's `accepted` or `on`; `off` and `not_told` are
/// the old form, with the kept switch of this life removed.
#[test]
fn only_accepted_or_on_records_the_recap_form() {
    for (recording, form, confirmed) in [
        (Recording::Accepted, RecapForm::Recap, true),
        (Recording::On, RecapForm::Recap, true),
        (Recording::Off, RecapForm::Old, false),
        (Recording::NotTold, RecapForm::Old, false),
    ] {
        let rig = answered(recording);
        assert_eq!(rig.choice().form, form, "{recording:?}");
        assert_eq!(rig.client.recap_status().unwrap().confirmed, confirmed, "{recording:?}");
    }
    let kept = Some(ev::recap::Switch { life: 1 });
    let now = |kept, confirmed, state| ev::recap::recording_form_now(1, kept, confirmed, state);
    assert_eq!(now(kept, false, RecapForm::Old), ev::recap::FormNow { form: ev::recap::RecordingForm::Legacy, remove_switch: true });
    assert_eq!(now(None, true, RecapForm::Old), ev::recap::FormNow { form: ev::recap::RecordingForm::Legacy, remove_switch: false });
    assert_eq!(now(Some(ev::recap::Switch { life: 0 }), false, RecapForm::Old).remove_switch, false, "another life's switch is not this one's");
    assert_eq!(now(None, false, RecapForm::Recap).form, ev::recap::RecordingForm::InstallSwitch(ev::recap::Switch { life: 1 }));
    assert_eq!(now(kept, false, RecapForm::AsKept).form, ev::recap::RecordingForm::Recap, "the last known state at a start");
    assert_eq!(now(None, false, RecapForm::AsKept).form, ev::recap::RecordingForm::Legacy, "unknown records nothing in the recap form");
}

/// Point 3: a press whose answer has not come back, or never comes, starts nothing.
#[test]
fn a_press_not_answered_never_starts_the_recap_form() {
    let mut rig = answered(Recording::Off);
    let out = rig.happen(press(RecapPress::SwitchOn));
    let (on, choice) = sent(&out);
    assert_eq!(choice, "on");
    let view = rig.choice();
    assert!(view.working);
    assert_eq!((view.form, view.switch_on), (RecapForm::Old, Some(false)), "the press is not the answer");
    assert!(!rig.client.recap_status().unwrap().confirmed);
    rig.fail(on, How::Timeout);
    let view = rig.choice();
    assert_eq!((view.working, view.form, view.switch_on, view.line), (false, RecapForm::Old, Some(false), Some(words::RECAP_NOT_SAVED)));
    assert!(!rig.client.recap_status().unwrap().confirmed);
}

// ---------------------------------------------------------------------------------------
// 4. The one-time notice
// ---------------------------------------------------------------------------------------

/// Point 4: wanted for `not_told` only; OK sends `shown`, and the server's `on` ends it and
/// starts the recap form.
#[test]
fn ok_on_the_notice_sends_shown_and_the_answer_settles_it() {
    for recording in [Recording::Accepted, Recording::On, Recording::Off] {
        assert!(!answered(recording).choice().notice_wanted, "{recording:?}");
    }
    let mut rig = answered(Recording::NotTold);
    let view = rig.choice();
    assert!(view.notice_wanted && !view.working);
    assert_eq!((view.switch_on, view.comparisons), (Some(false), None), "nothing is recorded in the recap form yet");
    let out = rig.happen(press(RecapPress::Ok));
    let (ok, choice) = sent(&out);
    assert_eq!(choice, "shown");
    assert!(rig.choice().notice_wanted && rig.choice().working, "on screen, saving, until the answer");
    let out = rig.happen(press(RecapPress::Ok));
    assert!(choices(&out).is_empty(), "one press at a time");
    rig.reply(ok, state(Recording::On));
    let view = rig.choice();
    assert_eq!((view.notice_wanted, view.working, view.form, view.line), (false, false, RecapForm::Recap, None));
}

/// The lead's ruling on the words (19 Dec): while the notice is wanted nothing is recorded in the
/// recap form, so it must not say recording is on; it says it starts at OK.
#[test]
fn the_notice_says_recording_starts_when_ok_is_pressed() {
    let body = answered(Recording::NotTold).choice().words.body;
    assert!(!body.contains("This is switched on for your account."), "not true until OK");
    assert!(body.contains("so it can make you a yearly recap. It starts when you press OK. Press Switch off to leave it off. Later, recaps"), "{body}");
}

/// Point 4: Switch off on the notice sends `off`, and the answer settles it with the old form.
#[test]
fn switch_off_on_the_notice_sends_off() {
    let mut rig = answered(Recording::NotTold);
    let (off, choice) = sent(&rig.happen(press(RecapPress::SwitchOff)));
    assert_eq!(choice, "off");
    rig.reply(off, state(Recording::Off));
    let view = rig.choice();
    assert_eq!((view.notice_wanted, view.form, view.switch_on), (false, RecapForm::Old, Some(false)));
}

/// Point 4: closing it settles nothing: nothing is sent, it is not wanted again in this run,
/// and the next run (a new start, the same account) wants it again.
#[test]
fn closing_the_notice_settles_nothing_and_it_is_wanted_next_run() {
    let mut rig = answered(Recording::NotTold);
    let out = rig.happen(press(RecapPress::Closed));
    assert!(asks(&out).is_empty());
    let view = rig.choice();
    assert_eq!((view.notice_wanted, view.recording, view.form), (false, Some(Recording::NotTold), RecapForm::Old));
    let next_run = answered(Recording::NotTold);
    assert!(next_run.choice().notice_wanted);
}

/// Point 4: a failed call changes nothing: still wanted, still the old form, with the line;
/// so a run ended now wants it again at the next.
#[test]
fn a_failed_ok_changes_nothing_and_says_so() {
    let mut rig = answered(Recording::NotTold);
    let (ok, _) = sent(&rig.happen(press(RecapPress::Ok)));
    rig.reply(ok, refused(Refusal::NotAllowed(NotAllowed::Denied)));
    let view = rig.choice();
    assert_eq!((view.notice_wanted, view.working, view.recording, view.form, view.line),
        (true, false, Some(Recording::NotTold), RecapForm::Old, Some(words::RECAP_NOT_SAVED)));
}

/// Point 4: never `shown` for an `accepted` account (nor for `on` or `off`): OK sends nothing.
#[test]
fn ok_is_never_sent_for_an_accepted_account() {
    for recording in [Recording::Accepted, Recording::On, Recording::Off] {
        let mut rig = answered(recording);
        let out = rig.happen(press(RecapPress::Ok));
        assert!(choices(&out).is_empty(), "no shown for {recording:?}");
    }
}

/// Point 4: with no connection the press fails at once with the line; nothing is held.
#[test]
fn a_press_with_no_connection_fails_at_once() {
    let mut rig = answered(Recording::NotTold);
    rig.happen(Happened::Network { up: false });
    let out = rig.happen(press(RecapPress::Ok));
    assert!(choices(&out).is_empty());
    let view = rig.choice();
    assert_eq!((view.working, view.line, view.notice_wanted), (false, Some(words::RECAP_NOT_SAVED), true));
    rig.happen(Happened::Network { up: true });
    assert_eq!(rig.choice().line, Some(words::RECAP_NOT_SAVED), "nothing sent later by itself");
    assert!(!rig.client.live.as_ref().unwrap().flight.iter().any(|flight| matches!(flight.what, Purpose::RecapChoice { choice: Some(_), .. })));
}

// ---------------------------------------------------------------------------------------
// 5. The switch
// ---------------------------------------------------------------------------------------

/// Point 5: in every state, incl. `accepted`; the view shows the answer, and a failure puts
/// the switch back as the server last said, with the line.
#[test]
fn the_switch_sends_off_and_on_and_shows_only_the_answer() {
    let mut rig = answered(Recording::Accepted);
    assert_eq!(rig.choice().switch_on, Some(true));
    let (off, choice) = sent(&rig.happen(press(RecapPress::SwitchOff)));
    assert_eq!(choice, "off");
    assert_eq!(rig.choice().switch_on, Some(true), "not the press");
    rig.reply(off, state(Recording::Off));
    assert_eq!((rig.choice().switch_on, rig.choice().form), (Some(false), RecapForm::Old));
    let out = rig.happen(press(RecapPress::SwitchOff));
    assert!(choices(&out).is_empty(), "already off");

    let (on, choice) = sent(&rig.happen(press(RecapPress::SwitchOn)));
    assert_eq!(choice, "on");
    rig.fail(on, How::Timeout);
    let view = rig.choice();
    assert_eq!((view.switch_on, view.line), (Some(false), Some(words::RECAP_NOT_SAVED)), "put back, with the line");

    // The next press clears the line; its answer is what shows.
    rig.confirm = false;
    let out = rig.happen(Happened::TransportChanged);
    if let Some(hello) = asks(&out).iter().find(|ask| ask.url.ends_with(proto::HELLO)).map(|ask| ask.id) {
        let out = rig.reply(hello, choice_hello());
        if let Some(read) = choices(&out).first().map(|(id, _)| *id) {
            rig.reply(read, state(Recording::Off));
        }
    }
    let (on, _) = sent(&rig.happen(press(RecapPress::SwitchOn)));
    assert_eq!(rig.choice().line, None);
    rig.reply(on, state(Recording::On));
    assert_eq!((rig.choice().switch_on, rig.choice().form), (Some(true), RecapForm::Recap));
}

/// Point 5: a read asked before a press is answered after it is not taken (it would show the
/// state from before the press): the press's answer stays, and the state is read again.
#[test]
fn a_read_answered_after_a_press_does_not_undo_it() {
    let mut rig = answered(Recording::On);
    let out = rig.happen_lined(Happened::Recap(RecapInput::Wanted));
    let read = read_of(&out);
    let (off, _) = sent(&rig.happen_lined(press(RecapPress::SwitchOff)));
    rig.happen_lined(answered_with(off, state(Recording::Off)));
    let out = rig.happen_lined(answered_with(read, state(Recording::On)));
    assert_eq!((rig.choice().switch_on, rig.choice().form), (Some(false), RecapForm::Old), "the older read is not taken");
    let again = read_of(&out);
    rig.happen_lined(answered_with(again, state(Recording::Off)));
    assert_eq!(rig.choice().switch_on, Some(false));
}

/// Point 5: switching on from `not_told` is a real press and settles the notice.
#[test]
fn switching_on_from_not_told_settles_the_notice() {
    let mut rig = answered(Recording::NotTold);
    let (on, choice) = sent(&rig.happen(press(RecapPress::SwitchOn)));
    assert_eq!(choice, "on");
    rig.reply(on, state(Recording::On));
    let view = rig.choice();
    assert_eq!((view.notice_wanted, view.switch_on, view.form), (false, Some(true), RecapForm::Recap));
}

// ---------------------------------------------------------------------------------------
// 6. Comparisons
// ---------------------------------------------------------------------------------------

/// Point 6: shown only while `accepted` or `on`; the press sends its choice and the answer is
/// what shows; while off the switch is not shown and the server keeps its value.
#[test]
fn comparisons_follow_the_answer_and_show_only_while_recording() {
    for recording in [Recording::Off, Recording::NotTold] {
        let mut rig = answered(recording);
        assert_eq!(rig.choice().comparisons, None, "{recording:?}");
        assert!(choices(&rig.happen(press(RecapPress::LeaveComparisons))).is_empty(), "{recording:?}");
    }
    let mut rig = answered(Recording::On);
    assert_eq!(rig.choice().comparisons, Some(true));
    assert!(choices(&rig.happen(press(RecapPress::RejoinComparisons))).is_empty(), "already in");
    let (leave, choice) = sent(&rig.happen(press(RecapPress::LeaveComparisons)));
    assert_eq!(choice, "leave_comparisons");
    assert_eq!(rig.choice().comparisons, Some(true), "not the press");
    rig.reply(leave, state_in(Recording::On, false, 1));
    assert_eq!(rig.choice().comparisons, Some(false));
    let (off, _) = sent(&rig.happen(press(RecapPress::SwitchOff)));
    rig.reply(off, state_in(Recording::Off, false, 1));
    assert_eq!(rig.choice().comparisons, None);
    let (on, _) = sent(&rig.happen(press(RecapPress::SwitchOn)));
    rig.reply(on, state_in(Recording::On, false, 1));
    assert_eq!(rig.choice().comparisons, Some(false), "kept while off");
    let (rejoin, choice) = sent(&rig.happen(press(RecapPress::RejoinComparisons)));
    assert_eq!(choice, "rejoin_comparisons");
    rig.reply(rejoin, state_in(Recording::On, true, 1));
    assert_eq!(rig.choice().comparisons, Some(true));
}

// ---------------------------------------------------------------------------------------
// 7. Uploads
// ---------------------------------------------------------------------------------------

fn row(n: u64, kind: &str) -> ev::recap::Row {
    let id = event_id(n).to_hex();
    let line = match kind {
        "play" => format!(r#"{{"id":"{id}","at_ms":{},"sequence":{n},"event":{{"kind":"search","words":"w","found":1,"where":"library"}}}}"#, START_MS + n),
        _ => format!(r#"{{"id":"{id}","at_ms":{},"sequence":{n},"event":{{"kind":"future","fact":"x"}}}}"#, START_MS + n),
    };
    ev::recap::Row::read(line.as_bytes()).unwrap()
}

fn upload_answer(answers: &[(u64, ev::Outcome)]) -> (u16, Vec<u8>) {
    let answers = answers.iter().map(|(n, outcome)| ev::Answered { id: event_id(*n), outcome: *outcome }).collect();
    done(ev::recap::ResultOfUpload::Events { result: ev::BatchAnswer::new(answers).unwrap() }, receipt_full(backend(), account(), 1, 1, 4))
}

/// Rows waiting in the recap journal; the read core asks for, answered with `rows`: the upload.
fn upload(rig: &mut Rig, rows: Vec<ev::recap::Row>, from_sequence: u64) -> u64 {
    rig.waiting(1, 0, 1);
    rig.happen(Happened::Recap(RecapInput::Waiting { account: ours(), life: 1, pending: rows.len() as u64, from_sequence }));
    let effects = rig.recap_effects();
    let [RecapJournalDo::Read { read, .. }] = effects.as_slice() else { panic!("one read of the recap journal: {effects:?}") };
    let out = rig.happen(Happened::Recap(RecapInput::Read { read: *read, account: ours(), life: 1, rows }));
    ask_to(&out, ev::recap::PATH).id
}

/// Point 7: switched off, the rows already in the recap journal still go (the server takes
/// those before the off window, takes plays inside it stripped and refuses the rest); every
/// answer settles its row, `Refused` drops it, and nothing is left to send or read again.
#[test]
fn an_off_account_uploads_what_is_waiting_and_ends_with_nothing_left() {
    let mut rig = answered(Recording::Off);
    let rows = vec![row(1, "play"), row(2, "action"), row(3, "play"), row(4, "action"), row(5, "play")];
    let ask = upload(&mut rig, rows, 1);
    rig.reply(ask, upload_answer(&[(1, ev::Outcome::Taken), (2, ev::Outcome::Taken), (3, ev::Outcome::Taken),
        (4, ev::Outcome::Refused), (5, ev::Outcome::Taken)]));
    let effects = rig.recap_effects();
    let taken: Vec<_> = effects.iter().filter_map(|effect| match effect { RecapJournalDo::Taken { ids, .. } => Some(ids.clone()), _ => None }).collect();
    let refused: Vec<_> = effects.iter().filter_map(|effect| match effect { RecapJournalDo::Refused { ids, .. } => Some(ids.clone()), _ => None }).collect();
    assert_eq!(taken, vec![vec![event_id(1), event_id(2), event_id(3), event_id(5)]]);
    assert_eq!(refused, vec![vec![event_id(4)]], "refused rows are settled, never held");
    // The journal has settled them all: the next read finds nothing, and nothing more is
    // read or sent, however long it waits.
    rig.happen(Happened::Wake);
    for effect in rig.recap_effects() {
        let RecapJournalDo::Read { read, .. } = effect else { panic!("only a read: {effect:?}") };
        let out = rig.happen(Happened::Recap(RecapInput::Read { read, account: ours(), life: 1, rows: vec![] }));
        assert_eq!(asks_to(&out, ev::recap::PATH), 0);
    }
    for _ in 0..4 {
        rig.now += 60_000;
        let out = rig.happen_lined(Happened::Wake);
        assert_eq!(asks_to(&out, ev::recap::PATH), 0);
        assert!(rig.recap_effects().is_empty(), "no loop");
    }
}

/// The lead's ruling of 19 Dec (O3's walk of the released phones): rows a device made and held
/// under the old rules (its old version read "not accepted" for an account switched off
/// elsewhere, or on by default and never accepted) are in its recap journal when it updates.
/// Core sends them once it knows the state, whatever it is: taken in `accepted` and `on`,
/// stripped or refused in `off`, and settled; in `not_told` held until OK or Switch off is
/// answered. Nothing stays held for ever, and nothing is dropped unsent.
#[test]
fn rows_held_by_an_older_version_go_once_the_state_is_known() {
    let cases = [
        (Recording::Off, None), (Recording::On, None), (Recording::Accepted, None),
        (Recording::NotTold, Some((RecapPress::Ok, Recording::On))),
        (Recording::NotTold, Some((RecapPress::SwitchOff, Recording::Off))),
    ];
    for (first, then) in cases {
        let (mut rig, read) = choosing();
        // Held from before the update: waiting in the recap journal at the start.
        rig.waiting(1, 0, 1);
        rig.happen(Happened::Recap(RecapInput::Waiting { account: ours(), life: 1, pending: 2, from_sequence: 1 }));
        assert!(rig.recap_effects().is_empty(), "{first:?}: nothing read while the state is not known");
        rig.reply(read, state(first));
        if let Some((press_it, answer)) = then {
            rig.happen(Happened::Wake);
            assert!(rig.recap_effects().is_empty(), "{first:?}: held until OK or Switch off is answered");
            let (pressed, _) = sent(&rig.happen(press(press_it)));
            rig.reply(pressed, state(answer));
        }
        rig.happen(Happened::Wake);
        let effects = rig.recap_effects();
        let [RecapJournalDo::Read { read, .. }] = effects.as_slice() else { panic!("{first:?} {then:?}: the held rows are read: {effects:?}") };
        let out = rig.happen(Happened::Recap(RecapInput::Read { read: *read, account: ours(), life: 1, rows: vec![row(1, "play"), row(2, "action")] }));
        let upload = ask_to(&out, ev::recap::PATH).id;
        let second = if matches!(first, Recording::Off) || matches!(then, Some((_, Recording::Off))) { ev::Outcome::Refused } else { ev::Outcome::Taken };
        rig.reply(upload, upload_answer(&[(1, ev::Outcome::Taken), (2, second)]));
        let settled: Vec<EventId> = rig.recap_effects().into_iter().flat_map(|effect| match effect {
            RecapJournalDo::Taken { ids, .. } | RecapJournalDo::Refused { ids, .. } => ids,
            _ => Vec::new(),
        }).collect();
        assert_eq!(settled, vec![event_id(1), event_id(2)], "{first:?} {then:?}: both settled, none dropped unsent");
    }
}

/// Point 7: `not_told` holds uploads (the server says the notice is needed, as before), and
/// it is the notice that ends the hold: after OK the rows go.
#[test]
fn not_told_holds_uploads_until_the_notice_is_answered() {
    let mut rig = answered(Recording::NotTold);
    rig.waiting(1, 0, 1);
    rig.happen(Happened::Recap(RecapInput::Waiting { account: ours(), life: 1, pending: 1, from_sequence: 1 }));
    assert!(rig.recap_effects().is_empty(), "held while not told");
    let (ok, _) = sent(&rig.happen(press(RecapPress::Ok)));
    rig.reply(ok, state(Recording::On));
    rig.happen(Happened::Wake);
    let effects = rig.recap_effects();
    assert!(matches!(effects.as_slice(), [RecapJournalDo::Read { .. }]), "the rows go after OK: {effects:?}");
}

/// Point 7 and 8: a held `NoticeNeeded` (another device's state behind this one's) is the
/// server's answer: the old form at once, and the state is read again.
#[test]
fn notice_needed_on_an_upload_is_not_told_and_the_state_is_read_again() {
    let mut rig = answered(Recording::On);
    let ask = upload(&mut rig, vec![row(1, "play")], 1);
    let out = rig.reply(ask, done(ev::recap::ResultOfUpload::NoticeNeeded { version: 4 }, receipt(4)));
    let view = rig.choice();
    assert_eq!((view.form, view.recording), (RecapForm::Old, Some(Recording::NotTold)));
    let read = match choices(&out).as_slice() {
        [(id, None)] => *id,
        _ => read_of(&rig.happen(Happened::Wake)),
    };
    rig.reply(read, state(Recording::NotTold));
    assert!(rig.choice().notice_wanted);
}

// ---------------------------------------------------------------------------------------
// 8. A second device
// ---------------------------------------------------------------------------------------

/// Point 8: a device that still thinks `on` after another switched off: its refused rows are
/// dropped, and a refusal makes it read the state again, so it learns at once.
#[test]
fn a_refused_row_reads_the_state_again() {
    let mut rig = answered(Recording::On);
    let ask = upload(&mut rig, vec![row(1, "play"), row(2, "action")], 1);
    let out = rig.reply(ask, upload_answer(&[(1, ev::Outcome::Taken), (2, ev::Outcome::Refused)]));
    let read = match choices(&out).as_slice() {
        [(id, None)] => *id,
        _ => read_of(&rig.happen(Happened::Wake)),
    };
    rig.reply(read, state(Recording::Off));
    assert_eq!((rig.choice().form, rig.choice().switch_on), (RecapForm::Old, Some(false)));
}

/// Point 8: a new epoch (the connection changed, the server checked again) reads the state.
#[test]
fn a_new_check_of_the_server_reads_the_state_again() {
    let mut rig = answered(Recording::On);
    let out = rig.happen(Happened::TransportChanged);
    let hello = ask_to(&out, proto::HELLO).id;
    let out = rig.reply(hello, choice_hello());
    let read = read_of(&out);
    rig.reply(read, state(Recording::Off));
    assert_eq!(rig.choice().form, RecapForm::Old);
}

// ---------------------------------------------------------------------------------------
// 9. The phone's bridge
// ---------------------------------------------------------------------------------------

/// Point 9: the phone reads the same view through the JSON bridge (its presses: json.rs).
#[test]
fn the_phone_reads_the_same_view() {
    let rig = answered(Recording::NotTold);
    let view = serde_json::to_value(rig.choice()).unwrap();
    assert_eq!(view["recording"], "not_told");
    assert_eq!(view["notice_wanted"], true);
    assert_eq!(view["form"], "old");
    assert_eq!(view["words"]["title"], words::RECAP_ONCE_TITLE);
}
