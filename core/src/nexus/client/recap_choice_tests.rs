//! A2: yearly recap recording on by default. Core reads the account's state with the choice
//! call, decides from the server's last answer alone what is recorded and shown, and sends the
//! person's presses; a server without the choice capability is sent exactly what it was before.

use super::*;
use ev::recap::{OffMarker, OnDisk, RecapState, RecordingForm, Recording, Switch, SwitchedOff};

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

/// As the apps drive core: on the line's clock, `ms` after the last.
fn later(rig: &mut Rig, ms: u64, event: Happened) -> Vec<Do> {
    rig.now = rig.now.max(rig.client.line_clock()) + ms;
    rig.happen_lined(event)
}

fn press(press: RecapPress) -> Happened {
    Happened::Recap(RecapInput::Choose(press))
}

/// Whether core's status says the recap form (what the Windows app records by in this run,
/// beside the journal's own files).
fn recorded(rig: &Rig) -> bool {
    rig.client.recap_status().expect("recap recording enabled").confirmed
}

impl Rig {
    fn choice(&self) -> RecapChoiceView {
        self.client.recap_choice().expect("a server that takes choices")
    }

    fn recap_effects(&mut self) -> Vec<RecapJournalDo> {
        self.client.take_recap_journal()
    }

    /// The journal effects about rows (reads and outcomes): the switch's left out.
    fn row_effects(&mut self) -> Vec<RecapJournalDo> {
        let mut effects = self.recap_effects();
        effects.retain(|effect| !matches!(effect, RecapJournalDo::SwitchOn { .. } | RecapJournalDo::SwitchOff { .. }));
        effects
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
    assert_eq!((view.recording, recorded(&rig), view.switch_on, view.comparisons, view.notice_wanted),
        (None, false, None, None, false));
    assert_eq!(view.unknown_line, Some(words::RECAP_STATE_CHECKING), "beside a switch, not a notice's words");
    assert!(!rig.client.recap_status().unwrap().confirmed);
    rig.reply(read, state_in(Recording::On, false, 1));
    let view = rig.choice();
    assert_eq!((view.recording, recorded(&rig), view.switch_on, view.comparisons, view.notice_wanted, view.unknown_line),
        (Some(Recording::On), true, Some(true), Some(false), false, None));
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
    assert_eq!((view.recording, view.switch_on, recorded(&rig)), (Some(Recording::Off), Some(false), false));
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
    assert_eq!(recorded(&rig), false);
    assert_eq!(rig.client.december_recording(), ev::december::RecordingState::Unknown);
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
    assert_eq!((view.recording, view.switch_on, recorded(&rig), view.notice_wanted), (None, None, false, false));
    assert_eq!(view.unknown_line, Some(words::RECAP_ROW_UNREACHED));

    let mut rig = answered(Recording::On);
    let (off, _) = sent(&rig.happen(press(RecapPress::SwitchOff)));
    rig.fail(off, How::Connect);
    let view = rig.choice();
    assert_eq!((view.switch_on, recorded(&rig), view.working, view.line), (Some(true), true, false, Some(words::RECAP_NOT_SAVED)));
}

// ---------------------------------------------------------------------------------------
// 3. What is recorded
// ---------------------------------------------------------------------------------------

/// What both apps' journals keep for one account across runs: the switch file, the off
/// marker and whether a recap file of the life is on disk, as core's journal effects and the
/// plays leave them (effects applied in order, as the apps apply them).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Disk(OnDisk);

impl Disk {
    /// This run's journal effects so far, applied; the switch's ones returned as (on, life).
    fn apply(&mut self, rig: &mut Rig) -> Vec<(bool, u64)> {
        let mut said = Vec::new();
        for effect in rig.recap_effects() {
            match effect {
                RecapJournalDo::SwitchOn { life, .. } => {
                    self.0.switch = Some(Switch { life });
                    self.0.off = OffMarker::Absent;
                    said.push((true, life));
                }
                RecapJournalDo::SwitchOff { life, .. } => {
                    self.0.off = OffMarker::Kept(SwitchedOff { life });
                    self.0.switch = None;
                    said.push((false, life));
                }
                _ => {}
            }
        }
        said
    }

    /// Whether a play of life 1 goes in the recap form now, as both journals decide it (with
    /// no status, as at a start with no connection, nothing is confirmed); a recap play leaves
    /// a recap file of the life on disk.
    fn play(&mut self, rig: &Rig) -> bool {
        let confirmed = rig.client.recap_status().is_some_and(|status| status.confirmed);
        let recap = match ev::recap::recap_form(1, self.0, confirmed) {
            RecordingForm::Legacy => false,
            RecordingForm::InstallSwitch(switch) => {
                self.0.switch = Some(switch);
                true
            }
            RecordingForm::Recap => true,
        };
        self.0.recap_file_of_life |= recap;
        recap
    }
}

/// Point 3 (round 2, must fix 1): the journal is told at the server's answer, not at the next
/// play: `accepted` and `on` switch it on, `off` and `not_told` switch it off, from a kept
/// switch (the last known state at this start); the recap form only on `accepted` or `on`.
#[test]
fn only_accepted_or_on_records_the_recap_form() {
    for (recording, on) in [
        (Recording::Accepted, true),
        (Recording::On, true),
        (Recording::Off, false),
        (Recording::NotTold, false),
    ] {
        let mut disk = Disk(OnDisk { switch: Some(Switch { life: 1 }), ..OnDisk::default() });
        let mut rig = answered(recording);
        assert_eq!(disk.apply(&mut rig), [(on, 1)], "told at the answer: {recording:?}");
        assert_eq!(rig.client.recap_status().unwrap().confirmed, on, "{recording:?}");
        assert_eq!(disk.play(&rig), on, "{recording:?}");
        assert_eq!(disk.0.switch.is_some(), on, "{recording:?}: the kept switch");
        let read = read_of(&later(&mut rig, 20_000, Happened::Recap(RecapInput::Wanted)));
        rig.reply(read, state(recording));
        assert!(disk.apply(&mut rig).is_empty(), "{recording:?}: the same answer again tells it nothing new");
    }
    let form = ev::recap::recap_form;
    let (kept, off) = (Some(Switch { life: 1 }), OffMarker::Kept(SwitchedOff { life: 1 }));
    let disk = |switch, off, recap_file_of_life| OnDisk { switch, off, recap_file_of_life };
    assert_eq!(form(1, disk(kept, OffMarker::Absent, false), false), RecordingForm::Recap, "the last known state at a start: on");
    assert_eq!(form(1, disk(None, OffMarker::Absent, true), false), RecordingForm::Recap, "a recap file of the life is a switch, as before A2");
    assert_eq!(form(1, disk(None, OffMarker::Absent, false), false), RecordingForm::Legacy, "unknown records nothing in the recap form");
    assert_eq!(form(1, disk(None, off, false), false), RecordingForm::Legacy, "the last known state at a start: off");
    assert_eq!(form(1, disk(kept, off, true), true), RecordingForm::Legacy,
        "the marker wins over a switch left by a crash, a recap file of the life, and a stale yes");
    assert_eq!(form(1, disk(None, off, false), true), RecordingForm::Legacy, "only SwitchOn lifts the marker");
    assert_eq!(form(1, disk(kept, OffMarker::Unreadable, true), true), RecordingForm::Legacy, "a marker that cannot be read counts as off");
    assert_eq!(form(2, disk(None, off, true), true), RecordingForm::Recap, "another life's marker is not this one's");
    assert_eq!(form(2, disk(None, off, false), true), RecordingForm::InstallSwitch(Switch { life: 2 }));
}

/// Must fix 1: off answered, no play after it, a new run with no connection, a play: the old
/// form, as the journal keeps it on disk.
#[test]
fn off_answered_then_a_new_run_with_no_connection_records_the_old_form() {
    let mut disk = Disk::default();
    let mut rig = answered(Recording::Accepted);
    disk.apply(&mut rig);
    assert!(disk.play(&rig), "accepted: the recap form");
    let read = read_of(&later(&mut rig, 20_000, Happened::Recap(RecapInput::Wanted)));
    rig.reply(read, state(Recording::Off));
    assert_eq!(disk.apply(&mut rig), [(false, 1)], "switched off at the answer, with no play after it");
    drop(rig);
    // The next run: the same sign-in, and no connection all through it.
    let mut next = Rig::new(DeviceKind::Pc);
    next.start(Kept { saved: Some(saved(4)), device_secret: Some(our_key()), ..Kept::default() });
    next.happen(Happened::Recap(RecapInput::Enable));
    next.happen(Happened::Network { up: false });
    later(&mut next, 60_000, Happened::Recap(RecapInput::Wanted));
    assert!(disk.apply(&mut next).is_empty(), "nothing told without an answer");
    assert!(!disk.play(&next), "the old form");
    assert_eq!((disk.0.switch, disk.0.off), (None, OffMarker::Kept(SwitchedOff { life: 1 })));
    assert!(disk.0.recap_file_of_life, "the recap file of the life is still on disk, and does not count");
}

/// Must fix 1: a Switch off going to the server switches the journal off as it goes (a crash
/// while its answer is on the way leaves the old form); the server's answer then keeps it so
/// or switches it back on. Switching on waits for the answer.
#[test]
fn a_switch_off_press_switches_the_journal_off_as_it_goes() {
    for answer in [Recording::Off, Recording::On] {
        let mut disk = Disk::default();
        let mut rig = answered(Recording::On);
        disk.apply(&mut rig);
        let (off, _) = sent(&rig.happen(press(RecapPress::SwitchOff)));
        assert_eq!(disk.apply(&mut rig), [(false, 1)], "as the press goes, before its answer");
        assert!(!disk.play(&rig));
        rig.reply(off, state(answer));
        let on = answer == Recording::On;
        assert_eq!(disk.apply(&mut rig), if on { vec![(true, 1)] } else { vec![] }, "{answer:?}");
        assert_eq!(disk.play(&rig), on, "{answer:?}");
    }
    let mut disk = Disk::default();
    let mut rig = answered(Recording::Off);
    disk.apply(&mut rig);
    let (on, _) = sent(&rig.happen(press(RecapPress::SwitchOn)));
    assert!(disk.apply(&mut rig).is_empty(), "switching on waits for the answer");
    assert!(!disk.play(&rig));
    rig.reply(on, state(Recording::On));
    assert_eq!(disk.apply(&mut rig), [(true, 1)]);
    assert!(disk.play(&rig));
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
    assert_eq!((recorded(&rig), view.switch_on), (false, Some(false)), "the press is not the answer");
    assert!(!rig.client.recap_status().unwrap().confirmed);
    let out = rig.fail(on, How::Timeout);
    let view = rig.choice();
    assert_eq!((view.working, recorded(&rig), view.switch_on, view.line), (true, false, Some(false), None),
        "it may have been done: read again, saying nothing yet");
    assert!(!rig.client.recap_status().unwrap().confirmed);
    let read = read_after_check(&mut rig, out);
    rig.reply(read, state(Recording::Off));
    let view = rig.choice();
    assert_eq!((view.working, recorded(&rig), view.switch_on, view.line), (false, false, Some(false), Some(words::RECAP_NOT_SAVED)));
    assert!(!rig.client.recap_status().unwrap().confirmed);
}

/// Should-know 2: a press whose answer was lost (cut, timed out) may have been done. The view
/// stays working ("Saving…") with the switch where the server last said, a read is asked at
/// once, and the person then sees only what the server says: the switch moved and no line if
/// it was done, the switch where it was and "That couldn't be saved…" if not. If that read
/// fails too, the state is not known (the not-known line), never "nothing has changed".
#[test]
fn a_press_whose_answer_was_lost_says_only_what_the_server_says() {
    for (answer, line) in [(Recording::Off, None), (Recording::On, Some(words::RECAP_NOT_SAVED))] {
        let mut rig = answered(Recording::On);
        let (off, _) = sent(&rig.happen(press(RecapPress::SwitchOff)));
        let out = rig.fail(off, How::Cut);
        let view = rig.choice();
        assert_eq!((view.working, view.switch_on, view.line), (true, Some(true), None), "{answer:?}");
        let read = read_after_check(&mut rig, out);
        rig.reply(read, state(answer));
        let view = rig.choice();
        assert_eq!((view.working, view.switch_on, view.line), (false, Some(answer == Recording::On), line), "{answer:?}");
    }
    // R-A2W must fix 2: an account that pressed Accept before, switched off and on again, the
    // On's answer lost: the read says `accepted` (the server keeps the acceptance), which is
    // the On done: on, no line, the recap form.
    let mut rig = answered(Recording::Off);
    let (on, _) = sent(&rig.happen(press(RecapPress::SwitchOn)));
    let out = rig.fail(on, How::Cut);
    let read = read_after_check(&mut rig, out);
    rig.reply(read, state(Recording::Accepted));
    let view = rig.choice();
    assert_eq!((view.working, view.switch_on, view.line, recorded(&rig)), (false, Some(true), None, true), "accepted is the On done");
    let mut rig = answered(Recording::On);
    let (off, _) = sent(&rig.happen(press(RecapPress::SwitchOff)));
    let out = rig.fail(off, How::Cut);
    let check = asks(&out).iter().find(|ask| ask.url.ends_with(proto::HELLO)).map(|ask| ask.id).expect("the server checked again");
    rig.fail(check, How::Connect);
    let view = rig.choice();
    assert_eq!((view.working, view.recording, view.switch_on, view.line), (false, None, None, None));
    assert!(view.unknown_line.is_some());
}

/// Should-know 2: the not-saved line goes the moment a read shows the server's state.
#[test]
fn the_not_saved_line_goes_when_a_read_answers() {
    let mut rig = answered(Recording::On);
    rig.happen(Happened::Network { up: false });
    rig.happen(press(RecapPress::SwitchOff));
    assert_eq!(rig.choice().line, Some(words::RECAP_NOT_SAVED));
    let out = rig.happen(Happened::Network { up: true });
    let read = read_after_check(&mut rig, out);
    rig.reply(read, state(Recording::On));
    assert_eq!((rig.choice().line, rig.choice().switch_on), (None, Some(true)));
}

/// The server checked again (after a cut call, or coming back), its hello and the device list
/// answered as at a start, until the state's read is asked: that read.
fn read_after_check(rig: &mut Rig, mut out: Vec<Do>) -> u64 {
    for _ in 0..6 {
        if let Some((read, _)) = choices(&out).into_iter().find(|(_, choice)| choice.is_none()) {
            return read;
        }
        let found = asks(&out);
        out = if let Some(hello) = found.iter().find(|ask| ask.url.ends_with(proto::HELLO)) {
            rig.reply(hello.id, choice_hello())
        } else if let Some(devices) = found.iter().find(|ask| ask.url.ends_with(account::LIST_DEVICES)) {
            rig.reply(devices.id, devices_body(4, vec![this_device()]))
        } else {
            later(rig, 20_000, Happened::Recap(RecapInput::Wanted))
        };
    }
    panic!("no read of the state after coming back: {:?}", rig.log);
}

/// Should-know 7: with Offline on, a press is not sent and says Offline mode is on.
#[test]
fn with_offline_on_a_press_says_offline_mode_is_on() {
    let mut rig = answered(Recording::On);
    later(&mut rig, 1_000, Happened::Offline(true));
    let out = rig.happen(press(RecapPress::SwitchOff));
    assert!(choices(&out).is_empty());
    assert_eq!(rig.choice().line, Some(words::RECAP_STATE_OFFLINE));
}

/// Should-know 3: the old Settings row is not given at a server that takes choices, so no
/// screen can draw it (it would say the server could not be reached); the view is drawn.
#[test]
fn the_old_row_is_not_given_at_a_server_that_takes_choices() {
    let (rig, _) = choosing();
    let status = rig.client.recap_status().unwrap();
    assert_eq!((status.row(), status.row_words), (None, ""));
    let json = serde_json::to_value(&status).unwrap();
    assert!(json.get("row").is_none() && json.get("row_words").is_none(), "{json}");
    for recording in [Recording::Accepted, Recording::On, Recording::Off, Recording::NotTold] {
        assert_eq!(answered(recording).client.recap_status().unwrap().row(), None, "{recording:?}");
    }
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
    assert_eq!(rig.client.december_recording(), ev::december::RecordingState::NotAccepted);
    let view = rig.choice();
    assert!(view.notice_wanted && !view.working);
    assert_eq!((view.switch_on, view.comparisons), (Some(false), None), "nothing is recorded in the recap form yet");
    let out = rig.happen(press(RecapPress::Ok));
    let (ok, choice) = sent(&out);
    assert_eq!(choice, "shown");
    assert!(rig.choice().notice_wanted && rig.choice().working, "on screen, saving, until the answer");
    assert_eq!(rig.client.december_recording(), ev::december::RecordingState::NotAccepted);
    let out = rig.happen(press(RecapPress::Ok));
    assert!(choices(&out).is_empty(), "one press at a time");
    rig.reply(ok, state(Recording::On));
    let view = rig.choice();
    assert_eq!((view.notice_wanted, view.working, recorded(&rig), view.line), (false, false, true, None));
    assert_eq!(rig.client.december_recording(), ev::december::RecordingState::On);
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
    assert_eq!((view.notice_wanted, recorded(&rig), view.switch_on), (false, false, Some(false)));
}

/// Point 4: closing it settles nothing: nothing is sent, it is not wanted again in this run,
/// and the next run (a new start, the same account) wants it again.
#[test]
fn closing_the_notice_settles_nothing_and_it_is_wanted_next_run() {
    let mut rig = answered(Recording::NotTold);
    let out = rig.happen(press(RecapPress::Closed));
    assert!(asks(&out).is_empty());
    let view = rig.choice();
    assert_eq!((view.notice_wanted, view.recording, recorded(&rig)), (false, Some(Recording::NotTold), false));
    let next_run = answered(Recording::NotTold);
    assert!(next_run.choice().notice_wanted);
}

/// Point 4: a failed call changes nothing: still wanted, still the old form, with the line;
/// so a run ended now wants it again at the next.
#[test]
fn a_failed_ok_changes_nothing_and_says_so() {
    let mut rig = answered(Recording::NotTold);
    let (ok, _) = sent(&rig.happen(press(RecapPress::Ok)));
    let out = rig.reply(ok, refused(Refusal::NotAllowed(NotAllowed::Denied)));
    let view = rig.choice();
    assert_eq!((view.notice_wanted, view.working, view.line), (true, true, None), "read before saying anything");
    let read = read_after_check(&mut rig, out);
    rig.reply(read, state(Recording::NotTold));
    let view = rig.choice();
    assert_eq!((view.notice_wanted, view.working, view.recording, recorded(&rig), view.line),
        (true, false, Some(Recording::NotTold), false, Some(words::RECAP_NOT_SAVED)));
}

/// Should-know 6: the notice closed while OK is saving stays put off for this run, also when
/// OK was not saved (its line then goes under the switch).
#[test]
fn closing_the_notice_while_ok_is_saving_puts_it_off_for_this_run() {
    let mut rig = answered(Recording::NotTold);
    let (ok, _) = sent(&rig.happen(press(RecapPress::Ok)));
    rig.happen(press(RecapPress::Closed));
    let out = rig.fail(ok, How::Cut);
    assert!(!rig.choice().notice_wanted, "closed while saving: put off");
    let read = read_after_check(&mut rig, out);
    rig.reply(read, state(Recording::NotTold));
    let view = rig.choice();
    assert_eq!((view.notice_wanted, view.line), (false, Some(words::RECAP_NOT_SAVED)));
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

/// Point 5: in every state, incl. `accepted`; the view shows the answer, and a press that
/// never reached the server puts the switch back as the server last said, with the line.
#[test]
fn the_switch_sends_off_and_on_and_shows_only_the_answer() {
    let mut rig = answered(Recording::Accepted);
    assert_eq!(rig.choice().switch_on, Some(true));
    assert_eq!(rig.client.december_recording(), ev::december::RecordingState::On);
    let (off, choice) = sent(&rig.happen(press(RecapPress::SwitchOff)));
    assert_eq!(choice, "off");
    assert_eq!(rig.choice().switch_on, Some(true), "not the press");
    assert_eq!(rig.client.december_recording(), ev::december::RecordingState::SwitchingOff);
    rig.reply(off, state(Recording::Off));
    assert_eq!((rig.choice().switch_on, recorded(&rig)), (Some(false), false));
    assert_eq!(rig.client.december_recording(), ev::december::RecordingState::Off);
    let out = rig.happen(press(RecapPress::SwitchOff));
    assert!(choices(&out).is_empty(), "already off");

    let (on, choice) = sent(&rig.happen(press(RecapPress::SwitchOn)));
    assert_eq!(choice, "on");
    assert_eq!(rig.client.december_recording(), ev::december::RecordingState::Off);
    rig.fail(on, How::Connect);
    let view = rig.choice();
    assert_eq!((view.switch_on, view.line, view.working), (Some(false), Some(words::RECAP_NOT_SAVED), false), "put back, with the line");
    assert_eq!(rig.client.december_recording(), ev::december::RecordingState::Off);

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
    assert_eq!(rig.client.december_recording(), ev::december::RecordingState::Off);
    rig.reply(on, state(Recording::On));
    assert_eq!((rig.choice().switch_on, recorded(&rig)), (Some(true), true));
    assert_eq!(rig.client.december_recording(), ev::december::RecordingState::On);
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
    assert_eq!((rig.choice().switch_on, recorded(&rig)), (Some(false), false), "the older read is not taken");
    let again = read_of(&out);
    rig.happen_lined(answered_with(again, state(Recording::Off)));
    assert_eq!(rig.choice().switch_on, Some(false));
}

/// R-A2W must fix 1: a read asked before a Switch off (About's, or one after an upload) that
/// saw on and is answered while the off is out never switches the journal back on; the off's
/// answer then lost and the state not read again: the journal stays off, and a new run with no
/// connection records the old form. Asserted on what the journal keeps on disk.
#[test]
fn a_read_that_saw_on_never_undoes_a_switch_off_that_is_out() {
    let mut disk = Disk::default();
    let mut rig = answered(Recording::On);
    disk.apply(&mut rig);
    assert!(disk.play(&rig), "on: the recap form");
    let read = read_of(&later(&mut rig, 20_000, Happened::Recap(RecapInput::Wanted)));
    let (off, _) = sent(&rig.happen_lined(press(RecapPress::SwitchOff)));
    assert_eq!(disk.apply(&mut rig), [(false, 1)], "off as the press goes");
    rig.happen_lined(answered_with(read, state(Recording::On)));
    assert!(disk.apply(&mut rig).is_empty(), "the read from before the press switches nothing");
    assert!(!disk.play(&rig), "the old form while the off is out");
    // The server takes the off; its answer and the connection are lost.
    let out = rig.fail(off, How::Cut);
    let check = asks(&out).iter().find(|ask| ask.url.ends_with(proto::HELLO)).map(|ask| ask.id).expect("the server checked again");
    rig.fail(check, How::Connect);
    assert_eq!(rig.choice().switch_on, None, "not known");
    assert!(disk.apply(&mut rig).iter().all(|(on, _)| !on), "nothing switches it on");
    assert!(!disk.play(&rig), "not known after an off: the old form");
    drop(rig);
    let mut next = Rig::new(DeviceKind::Pc);
    next.start(Kept { saved: Some(saved(4)), device_secret: Some(our_key()), ..Kept::default() });
    next.happen(Happened::Recap(RecapInput::Enable));
    next.happen(Happened::Network { up: false });
    later(&mut next, 60_000, Happened::Recap(RecapInput::Wanted));
    assert!(disk.apply(&mut next).is_empty());
    assert!(!disk.play(&next), "a new run with no connection: the old form");
    assert_eq!((disk.0.switch, disk.0.off), (None, OffMarker::Kept(SwitchedOff { life: 1 })));
}

/// The R-A2W round-2 rig: answered `On`, a read asked (About), then `press` while it is out,
/// the read answered with `answer` while the press is out; the journal's switches applied.
fn read_answered_while_a_press_is_out(press_of: RecapPress, answer: (u16, Vec<u8>)) -> (Rig, Disk, u64) {
    let mut disk = Disk::default();
    let mut rig = answered(Recording::On);
    disk.apply(&mut rig);
    let read = read_of(&later(&mut rig, 20_000, Happened::Recap(RecapInput::Wanted)));
    let (pressed, _) = sent(&rig.happen_lined(press(press_of)));
    rig.happen_lined(answered_with(read, answer));
    (rig, disk, pressed)
}

/// The R-A2W round-2 must fix: the person switched off on another device; here a read of
/// About saw that Off while this device's own press was out, and the press never left (no
/// connection): the Off is the newest thing the server said and is what shows and records,
/// also after a new run with no connection. Never the older On.
#[test]
fn an_off_read_while_a_press_is_out_holds_when_the_press_never_leaves() {
    for press_of in [RecapPress::SwitchOff, RecapPress::LeaveComparisons] {
        let (mut rig, mut disk, pressed) = read_answered_while_a_press_is_out(press_of, state(Recording::Off));
        disk.apply(&mut rig);
        rig.fail(pressed, How::Connect);
        assert!(disk.apply(&mut rig).iter().all(|(on, _)| !on), "{press_of:?}: nothing switches it on");
        let view = rig.choice();
        assert_eq!((view.switch_on, view.working, view.line), (Some(false), false, Some(words::RECAP_NOT_SAVED)), "{press_of:?}");
        assert!(!disk.play(&rig), "{press_of:?}: the old form");
        drop(rig);
        let mut next = Rig::new(DeviceKind::Pc);
        next.start(Kept { saved: Some(saved(4)), device_secret: Some(our_key()), ..Kept::default() });
        next.happen(Happened::Recap(RecapInput::Enable));
        next.happen(Happened::Network { up: false });
        later(&mut next, 60_000, Happened::Recap(RecapInput::Wanted));
        disk.apply(&mut next);
        assert!(!disk.play(&next), "{press_of:?}: a new run with no connection: the old form");
    }
}

/// The reverse, as before: a read that saw On while a Switch off was out, the press never
/// left: On again (the server's newest answer), the journal on.
#[test]
fn an_on_read_while_a_switch_off_is_out_is_on_again_when_it_never_leaves() {
    let (mut rig, mut disk, pressed) = read_answered_while_a_press_is_out(RecapPress::SwitchOff, state(Recording::On));
    assert_eq!(disk.apply(&mut rig), [(false, 1)], "off as the press went; the read not taken over it");
    rig.fail(pressed, How::Connect);
    assert_eq!(disk.apply(&mut rig), [(true, 1)]);
    assert_eq!(rig.choice().switch_on, Some(true));
    assert!(disk.play(&rig));
}

/// Two reads around two presses: a kept answer never outlives a press that was answered (a
/// newer write), and the next press that never leaves falls back to that write's answer.
#[test]
fn a_kept_answer_never_outlives_an_answered_press() {
    let (mut rig, mut disk, off) = read_answered_while_a_press_is_out(RecapPress::SwitchOff, state(Recording::On));
    let out = rig.happen_lined(answered_with(off, state(Recording::Off)));
    assert_eq!(rig.choice().switch_on, Some(false), "the press's answer");
    // The read asked again after the one not taken: it says Off too.
    let read = if choices(&out).is_empty() { read_of(&later(&mut rig, 20_000, Happened::Recap(RecapInput::Wanted))) } else { read_of(&out) };
    rig.happen_lined(answered_with(read, state(Recording::Off)));
    let (on, _) = sent(&rig.happen_lined(press(RecapPress::SwitchOn)));
    disk.apply(&mut rig);
    rig.fail(on, How::Connect);
    assert_eq!(rig.choice().switch_on, Some(false), "the answered Off, not the On kept before it");
    assert!(disk.apply(&mut rig).iter().all(|(on, _)| !on));
    assert!(!disk.play(&rig));
}

/// A read asked before a press and answered after the press was answered is never kept: the
/// next press that never leaves falls back to the press's answer.
#[test]
fn a_read_answered_after_its_press_was_answered_is_never_kept() {
    let mut rig = answered(Recording::On);
    let read = read_of(&later(&mut rig, 20_000, Happened::Recap(RecapInput::Wanted)));
    let (off, _) = sent(&rig.happen_lined(press(RecapPress::SwitchOff)));
    rig.happen_lined(answered_with(off, state(Recording::Off)));
    rig.happen_lined(answered_with(read, state(Recording::On)));
    let (on, _) = sent(&rig.happen_lined(press(RecapPress::SwitchOn)));
    rig.fail(on, How::Connect);
    assert_eq!(rig.choice().switch_on, Some(false), "the answered Off, not the older read's On");
}

/// A press whose answer was lost ends what was kept before it (it may have been done): its
/// confirming read decides, and a later press that never leaves falls back to that read.
#[test]
fn a_press_whose_answer_was_lost_ends_what_was_kept() {
    let (mut rig, _, off) = read_answered_while_a_press_is_out(RecapPress::SwitchOff, state(Recording::On));
    let out = rig.fail(off, How::Cut);
    let read = read_after_check(&mut rig, out);
    rig.reply(read, state(Recording::Off));
    assert_eq!(rig.choice().switch_on, Some(false), "it was done");
    let (on, _) = sent(&rig.happen(press(RecapPress::SwitchOn)));
    rig.fail(on, How::Connect);
    assert_eq!(rig.choice().switch_on, Some(false), "the confirming read, not the On kept before the lost press");
}

/// The lead's read of e81e4309: a slow read asked before an answered Switch off and answered
/// while a second press is out is older than that answered write: it is never kept, and the
/// second press that never leaves falls back to the answered Off.
#[test]
fn a_read_older_than_an_answered_press_is_not_kept_for_the_next() {
    // (The comparisons switch is not given while off, so the second press here is Switch on.)
    for second in [RecapPress::SwitchOn] {
        let mut disk = Disk::default();
        let mut rig = answered(Recording::On);
        disk.apply(&mut rig);
        let read = read_of(&later(&mut rig, 20_000, Happened::Recap(RecapInput::Wanted)));
        let (off, _) = sent(&rig.happen_lined(press(RecapPress::SwitchOff)));
        rig.happen_lined(answered_with(off, state_in(Recording::Off, true, 1)));
        assert_eq!(rig.choice().comparisons, None, "no comparisons switch while off");
        let (pressed, _) = sent(&rig.happen_lined(press(second)));
        rig.happen_lined(answered_with(read, state(Recording::On)));
        disk.apply(&mut rig);
        rig.fail(pressed, How::Connect);
        assert!(disk.apply(&mut rig).iter().all(|(on, _)| !on), "{second:?}: nothing switches it on");
        assert_eq!(rig.choice().switch_on, Some(false), "{second:?}: the answered Off");
        assert!(!disk.play(&rig), "{second:?}: the old form");
        drop(rig);
        let mut next = Rig::new(DeviceKind::Pc);
        next.start(Kept { saved: Some(saved(4)), device_secret: Some(our_key()), ..Kept::default() });
        next.happen(Happened::Recap(RecapInput::Enable));
        next.happen(Happened::Network { up: false });
        later(&mut next, 60_000, Happened::Recap(RecapInput::Wanted));
        disk.apply(&mut next);
        assert!(!disk.play(&next), "{second:?}: a new run with no connection: the old form");
    }
}

/// Point 5: switching on from `not_told` is a real press and settles the notice.
#[test]
fn switching_on_from_not_told_settles_the_notice() {
    let mut rig = answered(Recording::NotTold);
    let (on, choice) = sent(&rig.happen(press(RecapPress::SwitchOn)));
    assert_eq!(choice, "on");
    rig.reply(on, state(Recording::On));
    let view = rig.choice();
    assert_eq!((view.notice_wanted, view.switch_on, recorded(&rig)), (false, Some(true), true));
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
        "search" => format!(r#"{{"id":"{id}","at_ms":{},"sequence":{n},"event":{{"kind":"search","words":"w","found":1,"where":"library"}}}}"#, START_MS + n),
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
    let effects = rig.row_effects();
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
    let rows = vec![row(1, "search"), row(2, "action"), row(3, "search"), row(4, "action"), row(5, "search")];
    let ask = upload(&mut rig, rows, 1);
    rig.reply(ask, upload_answer(&[(1, ev::Outcome::Taken), (2, ev::Outcome::Taken), (3, ev::Outcome::Taken),
        (4, ev::Outcome::Refused), (5, ev::Outcome::Taken)]));
    let effects = rig.row_effects();
    let taken: Vec<_> = effects.iter().filter_map(|effect| match effect { RecapJournalDo::Taken { ids, .. } => Some(ids.clone()), _ => None }).collect();
    let refused: Vec<_> = effects.iter().filter_map(|effect| match effect { RecapJournalDo::Refused { ids, .. } => Some(ids.clone()), _ => None }).collect();
    assert_eq!(taken, vec![vec![event_id(1), event_id(2), event_id(3), event_id(5)]]);
    assert_eq!(refused, vec![vec![event_id(4)]], "refused rows are settled, never held");
    // The journal has settled them all: the next read finds nothing, and nothing more is
    // read or sent, however long it waits.
    rig.happen(Happened::Wake);
    for effect in rig.row_effects() {
        let RecapJournalDo::Read { read, .. } = effect else { panic!("only a read: {effect:?}") };
        let out = rig.happen(Happened::Recap(RecapInput::Read { read, account: ours(), life: 1, rows: vec![] }));
        assert_eq!(asks_to(&out, ev::recap::PATH), 0);
    }
    for _ in 0..4 {
        rig.now += 60_000;
        let out = rig.happen_lined(Happened::Wake);
        assert_eq!(asks_to(&out, ev::recap::PATH), 0);
        assert!(rig.row_effects().is_empty(), "no loop");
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
        assert!(rig.row_effects().is_empty(), "{first:?}: nothing read while the state is not known");
        rig.reply(read, state(first));
        if let Some((press_it, answer)) = then {
            rig.happen(Happened::Wake);
            assert!(rig.row_effects().is_empty(), "{first:?}: held until OK or Switch off is answered");
            let (pressed, _) = sent(&rig.happen(press(press_it)));
            rig.reply(pressed, state(answer));
        }
        rig.happen(Happened::Wake);
        let effects = rig.row_effects();
        let [RecapJournalDo::Read { read, .. }] = effects.as_slice() else { panic!("{first:?} {then:?}: the held rows are read: {effects:?}") };
        let out = rig.happen(Happened::Recap(RecapInput::Read { read: *read, account: ours(), life: 1, rows: vec![row(1, "search"), row(2, "action")] }));
        let upload = ask_to(&out, ev::recap::PATH).id;
        let second = if matches!(first, Recording::Off) || matches!(then, Some((_, Recording::Off))) { ev::Outcome::Refused } else { ev::Outcome::Taken };
        rig.reply(upload, upload_answer(&[(1, ev::Outcome::Taken), (2, second)]));
        let settled: Vec<EventId> = rig.row_effects().into_iter().flat_map(|effect| match effect {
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
    assert!(rig.row_effects().is_empty(), "held while not told");
    let (ok, _) = sent(&rig.happen(press(RecapPress::Ok)));
    rig.reply(ok, state(Recording::On));
    rig.happen(Happened::Wake);
    let effects = rig.row_effects();
    assert!(matches!(effects.as_slice(), [RecapJournalDo::Read { .. }]), "the rows go after OK: {effects:?}");
}

/// Point 7 and 8: a held `NoticeNeeded` (another device's state behind this one's) is the
/// server's answer: the old form at once, and the state is read again.
#[test]
fn notice_needed_on_an_upload_is_not_told_and_the_state_is_read_again() {
    let mut rig = answered(Recording::On);
    let ask = upload(&mut rig, vec![row(1, "search")], 1);
    let out = rig.reply(ask, done(ev::recap::ResultOfUpload::NoticeNeeded { version: 4 }, receipt(4)));
    let view = rig.choice();
    assert_eq!((recorded(&rig), view.recording), (false, Some(Recording::NotTold)));
    let effects = rig.recap_effects();
    assert!(effects.iter().any(|effect| matches!(effect, RecapJournalDo::SwitchOff { life: 1, .. })), "the journal switched off at once: {effects:?}");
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
    let ask = upload(&mut rig, vec![row(1, "search"), row(2, "action")], 1);
    let out = rig.reply(ask, upload_answer(&[(1, ev::Outcome::Taken), (2, ev::Outcome::Refused)]));
    let read = match choices(&out).as_slice() {
        [(id, None)] => *id,
        _ => read_of(&rig.happen(Happened::Wake)),
    };
    rig.reply(read, state(Recording::Off));
    assert_eq!((recorded(&rig), rig.choice().switch_on), (false, Some(false)));
}

/// The lead's 21:45 (R-A2C round 2, should-know 1): a Switch off that never left the device
/// (no connection could be opened) puts the journal back to the server's last answer at once,
/// and the state is read again: the next play is in the recap form, not the old one for hours.
#[test]
fn a_switch_off_that_never_left_puts_the_journal_back_and_reads_again() {
    let mut disk = Disk::default();
    let mut rig = answered(Recording::On);
    disk.apply(&mut rig);
    assert!(disk.play(&rig));
    let (off, _) = sent(&rig.happen(press(RecapPress::SwitchOff)));
    assert_eq!(disk.apply(&mut rig), [(false, 1)], "off as the press goes");
    let out = rig.fail(off, How::Connect);
    assert_eq!(rig.choice().line, Some(words::RECAP_NOT_SAVED));
    assert_eq!(disk.apply(&mut rig), [(true, 1)], "the journal on again at once, as the server last said");
    assert!(disk.play(&rig), "the next play is in the recap form");
    assert!(choices(&out).is_empty(), "nothing more sent with no connection");
    // The connection back (the server checked again): the state is read, with nothing in view.
    let out = rig.happen(Happened::TransportChanged);
    let read = read_by_itself(&mut rig, out).expect("the state read again, with nothing else asking");
    rig.reply(read, state(Recording::On));
    assert_eq!((rig.choice().switch_on, recorded(&rig)), (Some(true), true));
    assert!(disk.apply(&mut rig).is_empty(), "told once");
}

/// The state's read core asks by itself (nothing in view): the server's check answered as at a
/// start if it is asked, the app's minute tick and wakes passing, for up to five minutes.
fn read_by_itself(rig: &mut Rig, mut out: Vec<Do>) -> Option<u64> {
    for _ in 0..10 {
        if let Some((read, _)) = choices(&out).into_iter().find(|(_, choice)| choice.is_none()) {
            return Some(read);
        }
        let found = asks(&out);
        out = if let Some(hello) = found.iter().find(|ask| ask.url.ends_with(proto::HELLO)) {
            rig.reply(hello.id, choice_hello())
        } else if let Some(devices) = found.iter().find(|ask| ask.url.ends_with(account::LIST_DEVICES)) {
            rig.reply(devices.id, devices_body(4, vec![this_device()]))
        } else {
            let mut out = later(rig, 30_000, Happened::Wake);
            out.extend(later(rig, 30_000, Happened::Tick));
            out
        };
    }
    None
}

/// A legacy batch of this device's own plays, sent and answered Taken; the round's next read
/// of the play log finds nothing more.
fn legacy_upload(rig: &mut Rig, n: u64) -> Vec<Do> {
    let batch = rig.send(vec![placed(n)]);
    let mut out = rig.reply(batch, batch_done(&[(n, ev::Outcome::Taken)], 1));
    if let Some((read, _, life)) = read_asked(&out) {
        out.extend(rig.events_read(read, life, Vec::new()));
    }
    out
}

/// The read of the state an upload's answer asks for, now or at the next step.
fn read_after_upload(rig: &mut Rig, out: &[Do]) -> Option<u64> {
    match choices(out).as_slice() {
        [(id, None)] => Some(*id),
        [] => {
            let found = choices(&later(rig, 100, Happened::Wake));
            match found.as_slice() { [(id, None)] => Some(*id), [] => None, other => panic!("{other:?}") }
        }
        other => panic!("{other:?}"),
    }
}

/// The lead's 21:45 (R-A2C round 2, should-know 2): a device behind another device's Switch
/// on (or off) learns it within one upload batch, not at its next start: each batch the server
/// answers reads the state again, at most once a minute and never within 15 s of the last ask,
/// and only at a server that takes choices.
#[test]
fn a_device_behind_another_devices_switch_learns_it_within_one_upload() {
    // Switched on elsewhere: this device records the old form, and its old-form batch reads.
    let mut rig = answered(Recording::Off);
    later(&mut rig, 60_000, Happened::Wake);
    let out = legacy_upload(&mut rig, 1);
    let read = read_after_upload(&mut rig, &out).expect("the state read after the batch");
    rig.reply(read, state(Recording::On));
    assert!(recorded(&rig), "on, as the other device switched it");
    // Within the minute, another batch reads nothing.
    later(&mut rig, 20_000, Happened::Wake);
    let out = legacy_upload(&mut rig, 2);
    assert_eq!(read_after_upload(&mut rig, &out), None, "at most one such read a minute");
    // Switched off elsewhere: its recap batch, a minute on, reads.
    later(&mut rig, 60_000, Happened::Wake);
    let ask = upload(&mut rig, vec![row(1, "search")], 1);
    let out = rig.reply(ask, upload_answer(&[(1, ev::Outcome::Taken)]));
    let read = read_after_upload(&mut rig, &out).expect("the state read after the recap batch");
    rig.reply(read, state(Recording::Off));
    assert!(!recorded(&rig), "off, as the other device switched it");

    // Within 15 s of a read asked for Settings, nothing more.
    let mut rig = answered(Recording::On);
    later(&mut rig, 60_000, Happened::Wake);
    let out = later(&mut rig, 0, Happened::Recap(RecapInput::Wanted));
    rig.reply(read_of(&out), state(Recording::On));
    rig.happen(Happened::Recap(RecapInput::Unwanted));
    later(&mut rig, 5_000, Happened::Wake);
    let out = legacy_upload(&mut rig, 3);
    assert_eq!(read_after_upload(&mut rig, &out), None, "none within 15 s of the last read");
}

/// Should-know 2, at a server without choices: an upload reads nothing new.
#[test]
fn an_upload_at_a_server_without_choices_reads_nothing_new() {
    let mut rig = Rig::new(DeviceKind::Pc);
    rig.client.advance_line_clock(rig.now);
    let start = rig.start(Kept { saved: Some(saved(4)), device_secret: Some(our_key()), ..Kept::default() });
    rig.happen(Happened::Recap(RecapInput::Enable));
    let out = rig.reply(ask_to(&start, proto::HELLO).id, recap_hello());
    if let Some(devices) = asks(&out).iter().find(|ask| ask.url.ends_with(account::LIST_DEVICES)).map(|ask| ask.id) {
        rig.reply(devices, devices_body(4, vec![this_device()]));
    }
    rig.reply(ask_to(&out, ev::recap::NOTICE_PATH).id, recap_notice(4, 1));
    rig.confirm = false;
    later(&mut rig, 120_000, Happened::Wake);
    let out = legacy_upload(&mut rig, 1);
    let more = later(&mut rig, 100, Happened::Wake);
    assert_eq!(asks_to(&out, ev::recap::NOTICE_PATH) + asks_to(&more, ev::recap::NOTICE_PATH), 0, "no read of the notice");
    assert!(choices(&out).is_empty() && choices(&more).is_empty());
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
    assert_eq!(recorded(&rig), false);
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
    assert!(view.get("form").is_none(), "the journal is told by effects, not by a form to decide");
    assert_eq!(view["words"]["title"], words::RECAP_ONCE_TITLE);
    let effects = serde_json::to_value([RecapJournalDo::SwitchOn { account: ours(), life: 1 }, RecapJournalDo::SwitchOff { account: ours(), life: 1 }]).unwrap();
    assert_eq!((effects[0]["switch_on"]["life"].as_u64(), effects[1]["switch_off"]["life"].as_u64()), (Some(1), Some(1)), "{effects}");
    assert_eq!(effects[1]["switch_off"]["account"], serde_json::to_value(ours()).unwrap());
}

// ---------------------------------------------------------------------------------------
// 10. December recording-state accessor (S7e)
// ---------------------------------------------------------------------------------------

#[test]
fn december_recording_stays_switching_off_through_a_lost_write() {
    use ev::december::RecordingState;

    // In-flight SwitchOff, then lost write (confirming), then confirmed Off.
    let mut rig = answered(Recording::On);
    assert_eq!(rig.client.december_recording(), RecordingState::On);
    let (off, _) = sent(&rig.happen(press(RecapPress::SwitchOff)));
    assert!(recorded(&rig), "recap_status.confirmed stays true while SwitchOff is in flight");
    assert_eq!(rig.client.december_recording(), RecordingState::SwitchingOff);
    let out = rig.fail(off, How::Cut);
    assert!(recorded(&rig), "recap_status.confirmed stays true while SwitchOff is confirming");
    assert_eq!(rig.client.december_recording(), RecordingState::SwitchingOff);
    let read = read_after_check(&mut rig, out);
    rig.reply(read, state(Recording::Off));
    assert_eq!(rig.client.december_recording(), RecordingState::Off);

    // Lost SwitchOff whose confirming read shows On settles back to On.
    let mut rig = answered(Recording::On);
    let (off, _) = sent(&rig.happen(press(RecapPress::SwitchOff)));
    let out = rig.fail(off, How::Cut);
    assert_eq!(rig.client.december_recording(), RecordingState::SwitchingOff);
    let read = read_after_check(&mut rig, out);
    rig.reply(read, state(Recording::On));
    assert_eq!(rig.client.december_recording(), RecordingState::On);

    // Lost SwitchOff whose confirming check fails becomes Unknown.
    let mut rig = answered(Recording::On);
    let (off, _) = sent(&rig.happen(press(RecapPress::SwitchOff)));
    let out = rig.fail(off, How::Cut);
    let check = asks(&out)
        .iter()
        .find(|ask| ask.url.ends_with(proto::HELLO))
        .map(|ask| ask.id)
        .expect("server recheck");
    rig.fail(check, How::Connect);
    assert_eq!(rig.client.december_recording(), RecordingState::Unknown);
}

#[test]
fn december_recording_ignores_comparison_only_press() {
    use ev::december::RecordingState;

    let mut rig = answered(Recording::On);
    assert_eq!(rig.client.december_recording(), RecordingState::On);

    let (leave, _) = sent(&rig.happen(press(RecapPress::LeaveComparisons)));
    assert_eq!(rig.client.december_recording(), RecordingState::On);
    let out = rig.fail(leave, How::Cut);
    assert_eq!(rig.client.december_recording(), RecordingState::On);
    let read = read_after_check(&mut rig, out);
    rig.reply(read, state_in(Recording::On, false, 1));
    assert_eq!(rig.client.december_recording(), RecordingState::On);

    let (rejoin, _) = sent(&rig.happen(press(RecapPress::RejoinComparisons)));
    assert_eq!(rig.client.december_recording(), RecordingState::On);
    rig.reply(rejoin, state_in(Recording::On, true, 1));
    assert_eq!(rig.client.december_recording(), RecordingState::On);
}

#[test]
fn december_recording_is_unknown_before_confirmation() {
    use ev::december::RecordingState;

    let rig = Rig::new(DeviceKind::Pc);
    assert_eq!(rig.client.december_recording(), RecordingState::Unknown);

    let (mut rig, read) = choosing();
    assert_eq!(rig.client.december_recording(), RecordingState::Unknown);
    rig.fail(read, How::Connect);
    assert_eq!(rig.client.december_recording(), RecordingState::Unknown);

    let rig = answered(Recording::NotTold);
    assert_eq!(rig.client.december_recording(), RecordingState::NotAccepted);
    let rig = answered(Recording::Accepted);
    assert_eq!(rig.client.december_recording(), RecordingState::On);
}

#[test]
fn december_recording_tracks_pre_a2_notice_acceptance() {
    use ev::december::RecordingState;

    // Pre-A2 server with recap notice capability but no recap_choice_1.
    let mut rig = Rig::new(DeviceKind::Pc);
    let start = rig.start(Kept {
        saved: Some(saved(4)),
        device_secret: Some(our_key()),
        ..Kept::default()
    });
    rig.happen(Happened::Recap(RecapInput::Enable));
    let out = rig.reply(ask_to(&start, proto::HELLO).id, recap_hello());
    assert_eq!(rig.client.december_recording(), RecordingState::Unknown);

    rig.reply(ask_to(&out, ev::recap::NOTICE_PATH).id, recap_notice(0, 1));
    assert_eq!(rig.client.december_recording(), RecordingState::NotAccepted);

    rig.happen(Happened::Recap(RecapInput::Wanted));
    let accepted = rig.happen(Happened::Recap(RecapInput::Accept));
    rig.reply(ask_to(&accepted, ev::recap::NOTICE_PATH).id, recap_notice(4, 1));
    assert_eq!(rig.client.december_recording(), RecordingState::On);

    // Server without recap capabilities at all never counts as accepted.
    let mut old = Rig::new(DeviceKind::Pc);
    let start = old.start(Kept {
        saved: Some(saved(4)),
        device_secret: Some(our_key()),
        ..Kept::default()
    });
    old.happen(Happened::Recap(RecapInput::Enable));
    old.reply(ask_to(&start, proto::HELLO).id, hello_from(backend(), &[proto::HAS_ACCOUNTS]));
    assert_eq!(old.client.december_recording(), RecordingState::Unknown);
}

#[test]
fn december_recording_stays_switching_off_if_choices_disappear_after_cut_write() {
    use chrono::DateTime;
    use ev::december::{
        self, EntryDecision, EntrySession, HistoryState, Policy, RecordingState,
    };

    let open_at = DateTime::parse_from_rfc3339("2027-01-05T09:00:00+10:00").unwrap();
    let allow_off = Policy { offered: true, show_when_recording_off: true, ..Policy::default() };
    let notice_only_hello = || {
        hello_from(
            backend(),
            &[
                proto::HAS_ACCOUNTS,
                ev::recap::CAPABILITY,
                ev::recap::NOTICE_CAPABILITY,
                ev::lookback::CAPABILITY,
            ],
        )
    };

    // Accepted caches notice version 4; SwitchOff reply is lost (How::Cut), and the recheck
    // returns notice + lookback without recap_choice_1.
    let mut rig = answered(Recording::Accepted);
    assert_eq!(rig.client.december_recording(), RecordingState::On);
    let (off, _) = sent(&rig.happen(press(RecapPress::SwitchOff)));
    assert_eq!(rig.client.december_recording(), RecordingState::SwitchingOff);
    let out = rig.fail(off, How::Cut);
    let hello = ask_to(&out, proto::HELLO).id;
    let out = rig.reply(hello, notice_only_hello());

    // Before the notice reply: must stay SwitchingOff (never On from cached version 4) and
    // keep the December entry hidden even when show_when_recording_off is enabled.
    assert_eq!(rig.client.december_recording(), RecordingState::SwitchingOff);
    assert_eq!(
        december::entry(
            &open_at,
            EntrySession::eligible(),
            HistoryState::Open,
            rig.client.december_recording(),
            allow_off,
        ),
        EntryDecision::Hidden { next_boundary_ms: None }
    );

    // The legacy notice reply does not consume confirming; stays SwitchingOff and hidden.
    let notice = ask_to(&out, ev::recap::NOTICE_PATH).id;
    rig.reply(notice, recap_notice(4, 1));
    assert_eq!(rig.client.december_recording(), RecordingState::SwitchingOff);
    assert_eq!(
        december::entry(
            &open_at,
            EntrySession::eligible(),
            HistoryState::Open,
            rig.client.december_recording(),
            allow_off,
        ),
        EntryDecision::Hidden { next_boundary_ms: None }
    );

    // When choices return on a subsequent check, the confirming choice read settles Off.
    let out = later(&mut rig, HELLO_FLOOR_MS, Happened::TransportChanged);
    let hello = ask_to(&out, proto::HELLO).id;
    let out = later(&mut rig, 100, answered_with(hello, choice_hello()));
    let read = read_of(&out);
    later(&mut rig, 100, answered_with(read, state(Recording::Off)));
    assert_eq!(rig.client.december_recording(), RecordingState::Off);

    // Sibling recovery: when choices return and the server still says Accepted, resolves to On.
    let mut rig = answered(Recording::Accepted);
    let (off, _) = sent(&rig.happen(press(RecapPress::SwitchOff)));
    let out = rig.fail(off, How::Cut);
    let out = rig.reply(ask_to(&out, proto::HELLO).id, notice_only_hello());
    rig.reply(ask_to(&out, ev::recap::NOTICE_PATH).id, recap_notice(4, 1));
    assert_eq!(rig.client.december_recording(), RecordingState::SwitchingOff);
    let out = later(&mut rig, HELLO_FLOOR_MS, Happened::TransportChanged);
    let out = later(&mut rig, 100, answered_with(ask_to(&out, proto::HELLO).id, choice_hello()));
    later(&mut rig, 100, answered_with(read_of(&out), state(Recording::Accepted)));
    assert_eq!(rig.client.december_recording(), RecordingState::On);
}

#[test]
fn december_recording_resets_to_unknown_on_account_change_from_accepted() {
    use ev::december::RecordingState;

    let mut rig = answered(Recording::Accepted);
    assert_eq!(rig.client.december_recording(), RecordingState::On);

    // Follow a_held_accept_never_reaches_another_account (recap_accept_tests.rs:300-325):
    // answer the Verify HELLO and SIGN_OUT triggered by SignOut so the origin is ready for
    // the second account's sign-in HELLO.
    let out = later(&mut rig, HELLO_FLOOR_MS, Happened::Pressed(Press::SignOut));
    assert_eq!(rig.client.december_recording(), RecordingState::Unknown);
    if let Some(hello) = asks(&out).iter().find(|ask| ask.url.ends_with(proto::HELLO)).map(|ask| ask.id) {
        let out = later(&mut rig, 100, answered_with(hello, choice_hello()));
        if let Some(tell) = asks(&out).iter().find(|ask| ask.url.ends_with(account::SIGN_OUT)).map(|ask| ask.id) {
            later(&mut rig, 100, answered_with(tell, done(SignedOut {}, receipt(1))));
        }
    }

    let other = AccountId::new(ACCOUNT + 1).unwrap();
    let out = later(
        &mut rig,
        HELLO_FLOOR_MS,
        Happened::Pressed(sign_in("nexus.example.org", "bo@example.org")),
    );
    let hello = ask_to(&out, proto::HELLO).id;
    let out = later(&mut rig, 100, answered_with(hello, choice_hello()));
    let ask = ask_to(&out, account::SIGN_IN).id;
    let out = later(
        &mut rig,
        100,
        answered_with(
            ask,
            done(
                SignedIn {
                    session: Session::from_bytes([0x6f; 32]),
                    session_id: SessionId::new(SESSION_ID + 1).unwrap(),
                    sign_out: SignOutNote {
                        session: SessionId::new(SESSION_ID + 1).unwrap(),
                        secret: SignOutSecret::from_bytes([0x51; 32]),
                    },
                    person: Person {
                        id: other,
                        revision: 1,
                        email: Email::new("bo@example.org").unwrap(),
                        name: Name::new("Bo").unwrap(),
                        admin: false,
                    },
                    device: DeviceId::new(3).unwrap(),
                    restore: 1,
                    music: MusicLoginResult::Login(login(4)),
                    notice: Notice::recording_at(3),
                },
                receipt_full(backend(), other, 1, 1, 4),
            ),
        ),
    );
    // Before the second account's choice read answers: must be Unknown, never the old On.
    assert_eq!(rig.client.december_recording(), RecordingState::Unknown);
    let read = read_of(&out);
    later(
        &mut rig,
        100,
        answered_with(
            read,
            done(
                RecapState {
                    version: 0,
                    account_full: false,
                    recording: Recording::NotTold,
                    in_comparisons: true,
                },
                receipt_full(backend(), other, 1, 1, 4),
            ),
        ),
    );
    assert_eq!(rig.client.december_recording(), RecordingState::NotAccepted);
}

#[test]
fn december_recording_keeps_on_when_ordinary_refresh_fails_unlike_first_read() {
    use ev::december::RecordingState;

    // Failed first read stays Unknown.
    let (mut first, read) = choosing();
    first.fail(read, How::Connect);
    assert_eq!(first.client.december_recording(), RecordingState::Unknown);

    // Failed ordinary refresh after confirmed On keeps On.
    let mut rig = answered(Recording::On);
    assert_eq!(rig.client.december_recording(), RecordingState::On);
    let out = later(&mut rig, 20_000, Happened::Recap(RecapInput::Wanted));
    let refresh = read_of(&out);
    rig.fail(refresh, How::Connect);
    assert_eq!(rig.client.december_recording(), RecordingState::On);
}

/// The words name the button as both apps have it.
#[test]
fn the_notice_and_the_switch_name_the_button_that_deletes_a_history() {
    let button = ev::stats::DELETE_HISTORY.trim_end_matches('…');
    for text in [words::RECAP_ONCE_BODY, words::RECAP_RECORDING_LINE] {
        assert!(text.ends_with(&format!("until you use {button} in Settings.")), "{text}");
    }
}
