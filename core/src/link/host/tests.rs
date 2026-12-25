//! The device's side of one-host mode (design D2, 4.4 to 4.9 and 4.12), and section 6's
//! list for C22, against the pure rule.

use super::*;

#[test]
fn c6_counts_only_rival_retirements_and_resets_on_coverage_or_a_new_activation() {
    let act = Act::new(1).unwrap();
    let next = Act::new(2).unwrap();
    let mut run = RivalRetirements::default();
    run.activation(Some(act));
    run.word(true, false);
    run.retire(true);
    assert_eq!(run.give_way(act), None);

    // No word on this line. An offline interval leaves the first retirement intact.
    run.retire(true);
    run.word(true, false);
    assert_eq!(run.give_way(act), None, "the first reopened judging line keeps its window");
    run.retire(true);
    assert_eq!(run.give_way(act), None, "an offline device never gives way");
    run.word(false, false);
    assert_eq!(run.give_way(act), None, "Nobody or this device cannot stop via C6");
    run.word(true, false);
    assert_eq!(run.give_way(act), Some(0));

    let mut retry = run;
    retry.activation(Some(next));
    assert_eq!(retry.give_way(act), None);
    retry.word(true, false);
    assert_eq!(retry.give_way(next), None);

    run.word(true, true);
    assert_eq!(run.give_way(act), None, "coverage takes effect at receipt");
    run.retire(true);
    run.word(true, false);
    run.retire(true);
    run.word(true, false);
    assert_eq!(run.give_way(act), None, "a covered line cannot count at retirement");
}

fn dev(n: u64) -> DeviceId {
    DeviceId::new(n).unwrap()
}

fn act(n: u64) -> Act {
    Act::new(n).unwrap()
}

fn line(n: u64) -> LineId {
    LineId { account_generation: 1, line_generation: n }
}

const ME: u64 = 1;
const PC: u64 = 2;
const TABLET: u64 = 3;

fn word(n: u64, host: Option<(u64, u64)>, seen: u64) -> Word {
    Word { n, device: host.map(|(d, _)| dev(d)), act: host.map(|(_, a)| act(a)), away: false, car: false, seen }
}

thread_local! {
    /// The line client's claim record, standing in for `Client::line_latest_claim`: (line,
    /// activation, number of the latest report that claimed it). Each test has its thread.
    static CLAIMS: std::cell::RefCell<Vec<(LineId, Act, u64)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The line records a written report that claims `a` under `seq`.
fn record(on: LineId, a: Act, seq: u64) {
    CLAIMS.with(|claims| {
        let mut claims = claims.borrow_mut();
        claims.retain(|(l, known, _)| !(*l == on && *known == a));
        claims.push((on, a, seq));
    });
}

fn latest(on: LineId, a: Act, _: ClaimHold) -> Option<u64> {
    CLAIMS.with(|claims| claims.borrow().iter().find(|(l, known, _)| *l == on && *known == a).map(|(_, _, seq)| *seq))
}

/// The line hands up a word.
fn hear(rule: &mut Rule, on: LineId, word: Word, now: u64) {
    rule.heard(Heard::Word { line: on, word }, now);
}

/// A device with line 1 open and the server's first word (nobody the host) on it.
fn judged() -> Rule {
    let mut rule = Rule::new(dev(ME));
    rule.heard(Heard::Ready(line(1)), 0);
    hear(&mut rule, line(1), word(1, None, 0), 0);
    rule
}

/// Takes the owed state, as the line would, writes it on line 1 under `seq`, and records a
/// claim there.
fn send(rule: &mut Rule, seq: u64, now: u64) -> Option<State> {
    let state = rule.report(now)?;
    if let Some(a) = state.act.filter(|_| state.claims()) {
        record(line(1), a, seq);
    }
    Some(state)
}

/// A device that started activation `a` here and whose sound was reported as `seq`.
fn sounding_here(a: u64, seq: u64) -> Rule {
    let mut rule = judged();
    send(&mut rule, seq - 1, 0);
    rule.activate(act(a), 100, false, false);
    rule.sounding(true);
    let state = send(&mut rule, seq, 200).expect("a sounding report");
    assert!(state.sounding && state.act == Some(act(a)));
    rule
}

#[test]
fn the_modes_say_how_they_speak() {
    assert_eq!(Mode::default(), Mode::Steer);
    assert_eq!(Mode::Steer.speaks(), 2);
    assert_eq!(Mode::OneHost.speaks(), 3);
}

/// a7.
#[test]
fn a_device_stops_on_the_first_word_that_has_seen_its_claim() {
    let mut rule = sounding_here(11, 4);
    hear(&mut rule, line(1), word(2, Some((PC, 77)), 3), 300);
    assert_eq!(rule.due(&latest), None, "the word has not seen the claim");
    assert_eq!(rule.turn(&latest), None);
    hear(&mut rule, line(1), word(3, Some((PC, 77)), 4), 400);
    assert_eq!(rule.due(&latest), Some(Stop { act: act(11), holding: false, lost: false }));
    // Only on the player's turn.
    assert_eq!(rule.act(), Some(act(11)));
    assert_eq!(rule.turn(&latest), Some(Stop { act: act(11), holding: false, lost: false }));
    assert_eq!(rule.act(), None);
    assert!(rule.retired(act(11)), "the writer is fenced for it");
    // It says it has nothing now.
    let state = rule.report(500).expect("a report after the stop");
    assert_eq!((state.act, state.sounding), (None, false));
}

/// a8.
#[test]
fn a_stop_never_touches_a_newer_local_activation() {
    let mut rule = sounding_here(11, 8);
    rule.activate(act(21), 600, false, false);
    rule.sounding(true);
    send(&mut rule, 10, 700);
    hear(&mut rule, line(1), word(4, Some((PC, 77)), 9), 800);
    assert_eq!(rule.due(&latest), None);
    assert_eq!(rule.turn(&latest), None);
    assert_eq!(rule.act(), Some(act(21)));
    assert!(!rule.retired(act(21)) && !rule.retired(act(11)), "the first was ended here, not by the word");
    // Not yet claimed on the line either: nothing is stopped before it sounds.
    rule.activate(act(31), 900, false, false);
    hear(&mut rule, line(1), word(5, Some((PC, 77)), 12), 900);
    assert_eq!(rule.due(&latest), None);
}

/// The lead's ruling 1: the latest claim, not the first. The car report of the same
/// activation, already written, puts a stop off until its own answer.
#[test]
fn the_latest_claim_decides_not_the_first() {
    let mut rule = sounding_here(11, 2);
    rule.car(true, 300);
    let state = send(&mut rule, 3, 300).unwrap();
    assert!(state.car && state.sounding);
    // The answer to report 2: told to stop. Report 3 is already on its way.
    hear(&mut rule, line(1), word(2, Some((PC, 77)), 2), 310);
    assert_eq!(rule.due(&latest), None);
    // Its answer: the phone is the host (line 6).
    hear(&mut rule, line(1), word(3, Some((ME, 11)), 3), 320);
    assert_eq!(rule.due(&latest), None);
    assert_eq!(rule.authority(), Authority::Host { device: dev(ME), act: act(11), away: false, car: false });
}

/// A paused take reports holding, and a holding activation can be stopped: it drops the hold.
#[test]
fn a_hold_is_a_claim_and_a_stop_drops_it() {
    let mut rule = judged();
    send(&mut rule, 1, 0);
    rule.activate(act(5), 1_000, true, true);
    let state = send(&mut rule, 2, 1_100).expect("a hold is reported at once");
    assert!(state.holding && !state.sounding && state.deliberate);
    assert_eq!(state.frame(2, 1_100).age_ms, Some(100), "the age from the press, at the write");
    hear(&mut rule, line(1), word(2, Some((PC, 77)), 2), 1_200);
    assert_eq!(rule.turn(&latest), Some(Stop { act: act(5), holding: true, lost: true }));
}

/// Section 6: a word for a line that is no longer current.
#[test]
fn a_word_for_a_line_no_longer_current_changes_nothing() {
    let mut rule = sounding_here(11, 2);
    rule.heard(Heard::Ready(line(2)), 400);
    // The old line's word, arriving late, would have stopped it.
    hear(&mut rule, line(1), word(9, Some((PC, 77)), 2), 410);
    assert_eq!(rule.authority(), Authority::Unknown);
    assert_eq!(rule.due(&latest), None);
    // Nor does the old line's claim record count on the new one.
    record(line(1), act(11), 3);
    hear(&mut rule, line(2), word(10, Some((PC, 77)), 0), 430);
    assert_eq!(rule.due(&latest), None, "no claim on this line yet");
    // An older line never replaces a newer one.
    rule.heard(Heard::Ready(line(1)), 440);
    assert_eq!(rule.authority(), Authority::Host { device: dev(PC), act: act(77), away: false, car: false });
    // A word that is not newer than the newest is not taken.
    hear(&mut rule, line(2), word(10, None, 0), 450);
    assert!(matches!(rule.authority(), Authority::Host { .. }));
}

/// 4.12's `no_report_before_the_first_word` is the line client's (C21). The link hands its
/// state over every time it changes, whatever the line's judging, so that the line's first
/// report after a word (late or not) is the current state (the lead's ruling of 21:30).
#[test]
fn the_state_is_handed_over_whatever_the_line_judges() {
    let mut rule = Rule::new(dev(ME));
    rule.activate(act(5), 0, false, false);
    assert_eq!(rule.report(5), None, "a press that has not sounded is not a change to report");
    rule.sounding(true);
    assert!(rule.report(10).is_some_and(|state| state.sounding), "no line yet: handed over");
    rule.heard(Heard::Ready(line(1)), 20);
    assert_eq!(rule.judging(), Judging::Waiting);
    rule.paused();
    assert!(rule.report(30).is_some_and(|state| !state.sounding), "no word yet: handed over");
    assert!(rule.leaving().leaving);
    hear(&mut rule, line(1), word(1, None, 0), 40);
    assert_eq!(rule.report(50), None, "the line sends its first report itself, from the state it holds");
}

/// The lead's ruling of 21:30: a late first word turns judging on for that socket, after the
/// five seconds; judging never turns off on the same socket.
#[test]
fn a_late_first_word_turns_judging_on() {
    let mut rule = Rule::new(dev(ME));
    rule.heard(Heard::Ready(line(1)), 0);
    rule.heard(Heard::NotJudging(line(1)), 5_000);
    assert_eq!(rule.judging(), Judging::No);
    hear(&mut rule, line(1), word(1, Some((PC, 6)), 0), 30_000);
    assert_eq!(rule.judging(), Judging::Yes);
    assert_eq!(rule.shown(), Shown::There { device: dev(PC), car: false });
    rule.heard(Heard::NotJudging(line(1)), 31_000);
    assert_eq!(rule.judging(), Judging::Yes, "not back to unsupported on the same socket");
    rule.heard(Heard::Ready(line(2)), 40_000);
    rule.heard(Heard::NotJudging(line(2)), 45_000);
    assert_eq!(rule.judging(), Judging::No, "a new socket checks afresh");
}

/// A server that does not judge: a single device, nothing reported, nothing obeyed.
#[test]
fn a_line_with_no_first_word_is_a_single_device() {
    let mut rule = Rule::new(dev(ME));
    rule.heard(Heard::Ready(line(1)), 0);
    rule.heard(Heard::NotJudging(line(1)), 5_000);
    rule.activate(act(5), 5_000, false, false);
    rule.sounding(true);
    assert_eq!(rule.judging(), Judging::No);
    assert!(rule.report(5_100).is_some(), "handed to the line, which holds it");
    assert_eq!(rule.shown(), Shown::Nobody);
    assert_eq!(rule.route(Pressed::Transport), Route::Here);
    assert_eq!(rule.admits(Asked::Other), Err(NotHost));
    assert_eq!(rule.admits(Asked::Start), Err(NotHost));
    // A word after the verdict on the same socket is still taken (the server did judge).
    rule.heard(Heard::NotJudging(line(2)), 5_200);
    assert_eq!(rule.judging(), Judging::No);
}

/// 4.12: the fence. Admission and the final apply ask the same question of the newest word;
/// what changes between them is the word (the apply is tested in `device`).
#[test]
fn a_command_is_carried_out_only_by_the_host_checked_at_admission_and_at_apply() {
    let mut rule = judged();
    hear(&mut rule, line(1), word(2, Some((ME, 5)), 0), 0);
    assert_eq!(rule.admits(Asked::Other), Ok(()));
    hear(&mut rule, line(1), word(3, Some((PC, 6)), 0), 0);
    assert_eq!(rule.admits(Asked::Other), Err(NotHost), "the word changed before the apply");
    hear(&mut rule, line(1), word(4, None, 0), 0);
    assert_eq!(rule.admits(Asked::Other), Err(NotHost));
    // No word at all: nothing is carried out.
    assert_eq!(Rule::new(dev(ME)).admits(Asked::Other), Err(NotHost));
}

#[test]
fn start_only_when_the_word_says_nobody() {
    let mut rule = judged();
    assert_eq!(rule.admits(Asked::Start), Ok(()));
    hear(&mut rule, line(1), word(2, Some((PC, 6)), 0), 0);
    assert_eq!(rule.admits(Asked::Start), Err(NotHost));
    hear(&mut rule, line(1), word(3, Some((ME, 6)), 0), 0);
    assert_eq!(rule.admits(Asked::Start), Err(NotHost), "only with nobody the host, even when it is this device");
}

#[test]
fn adopt_only_from_the_host() {
    let mut rule = judged();
    assert_eq!(rule.admits(Asked::Adopt { from: dev(PC) }), Err(NotHost), "nobody is the host");
    hear(&mut rule, line(1), word(2, Some((PC, 6)), 0), 0);
    assert_eq!(rule.admits(Asked::Adopt { from: dev(PC) }), Ok(()));
    assert_eq!(rule.admits(Asked::Adopt { from: dev(TABLET) }), Err(NotHost));
    // Away, the host is still the host named.
    hear(&mut rule, line(1), Word { away: true, ..word(3, Some((PC, 6)), 0) }, 0);
    assert_eq!(rule.admits(Asked::Adopt { from: dev(PC) }), Ok(()));
    // This device the host: an adopt from a device that has lost the seat is refused.
    hear(&mut rule, line(1), word(4, Some((ME, 6)), 0), 0);
    assert_eq!(rule.admits(Asked::Adopt { from: dev(PC) }), Err(NotHost));
    assert_eq!(rule.admits(Asked::Other), Ok(()));
}

/// Section 6: `play_this` delivered to a device that has stopped being host.
#[test]
fn play_this_delivered_to_a_device_that_has_stopped_being_host_is_refused() {
    let mut rule = sounding_here(11, 2);
    hear(&mut rule, line(1), word(2, Some((ME, 11)), 2), 300);
    assert_eq!(rule.admits(Asked::Other), Ok(()), "admitted while it was the host");
    hear(&mut rule, line(1), word(3, Some((PC, 77)), 2), 400);
    assert_eq!(rule.admits(Asked::Other), Err(NotHost), "refused at the apply");
}

#[test]
fn a_refused_play_gets_the_offer() {
    let mut rule = judged();
    hear(&mut rule, line(1), word(2, Some((PC, 6)), 0), 0);
    assert_eq!(rule.resolve(dev(PC), Reply::Refused, true), Some(Notice { trouble: Trouble::CouldNot, host: dev(PC), offer: true }));
    assert_eq!(rule.resolve(dev(PC), Reply::Refused, false), None, "a Pause refused: the view puts itself right");
    assert_eq!(rule.resolve(dev(PC), Reply::Done, true), None);
    assert_eq!(rule.resolve(dev(PC), Reply::NoAnswer, true).map(|n| n.trouble), Some(Trouble::NotAnswering));
    assert_eq!(rule.before_start(dev(PC), false, false), Some(Notice { trouble: Trouble::CannotStart, host: dev(PC), offer: true }));
    assert_eq!(rule.before_start(dev(PC), false, true), None, "a sounding host has nothing to start");
    assert_eq!(rule.before_start(dev(PC), true, false), None);
    // While the host holds the car's lease, no offer.
    hear(&mut rule, line(1), Word { car: true, ..word(3, Some((PC, 6)), 0) }, 0);
    assert_eq!(rule.resolve(dev(PC), Reply::NoAnswer, true), Some(Notice { trouble: Trouble::NotAnswering, host: dev(PC), offer: false }));
}

#[test]
fn a_press_not_delivered_gets_the_offer() {
    let mut rule = judged();
    hear(&mut rule, line(1), word(2, Some((PC, 6)), 0), 0);
    for starts in [true, false] {
        assert_eq!(rule.resolve(dev(PC), Reply::NotDelivered, starts), Some(Notice { trouble: Trouble::DidNotGet, host: dev(PC), offer: true }));
    }
    // It stays for that press whatever the screen shows now.
    hear(&mut rule, line(1), word(3, None, 0), 0);
    assert_eq!(rule.resolve(dev(PC), Reply::NotDelivered, true).map(|n| (n.host, n.offer)), Some((dev(PC), true)));
}

/// Nothing starts by itself: no word, verdict or answer makes an activation; only an act
/// here does (the offer taken is a deliberate start the app makes).
#[test]
fn nothing_starts_by_itself() {
    let mut rule = judged();
    for heard in [
        Heard::Word { line: line(1), word: word(2, Some((ME, 6)), 0) },
        Heard::Word { line: line(1), word: word(3, None, 0) },
        Heard::Closed(line(1)),
        Heard::Ready(line(2)),
        Heard::NotJudging(line(2)),
    ] {
        rule.heard(heard, 0);
        assert_eq!(rule.act(), None);
    }
    let _ = rule.resolve(dev(PC), Reply::NoAnswer, true);
    rule.tick(60_000);
    assert_eq!(rule.act(), None);
    assert_eq!(rule.state().act, None);
}

/// 4.12 and 4.9: in the car, shown is nobody; authority is the word, and a stop still stops.
#[test]
fn in_the_car_shown_is_nobody_and_authority_is_the_word() {
    let mut rule = sounding_here(11, 2);
    hear(&mut rule, line(1), word(2, Some((PC, 77)), 1), 300);
    // (C26: sounding its own start, not stopped, it shows itself.)
    assert_eq!(rule.shown(), Shown::Here);
    assert_eq!(rule.route(Pressed::Transport), Route::Here);
    rule.car(true, 400);
    assert_eq!(rule.shown(), Shown::Nobody);
    assert_eq!(rule.route(Pressed::Transport), Route::Here);
    assert_eq!(rule.route(Pressed::Song), Route::Here);
    assert_eq!(rule.authority(), Authority::Host { device: dev(PC), act: act(77), away: false, car: false });
    assert_eq!(rule.admits(Asked::Other), Err(NotHost));
    // Its claim seen, the word not naming it: it stops, in the car too. (C31: the car's report,
    // owed, is a claim too; it is written, and the word has seen it.)
    send(&mut rule, 3, 450);
    hear(&mut rule, line(1), word(3, Some((PC, 77)), 3), 500);
    assert!(rule.turn(&latest).is_some());
    // As the host in the car, it obeys commands as the host.
    hear(&mut rule, line(1), word(4, Some((ME, 12)), 3), 600);
    assert_eq!(rule.admits(Asked::Other), Ok(()));
    assert_eq!(rule.shown(), Shown::Nobody);
}

/// 4.9: reports say "in the car"; every five seconds while sounding there; the release
/// after five seconds of staying disconnected; a flap is one change.
#[test]
fn the_car_reports_renews_and_releases() {
    let mut rule = sounding_here(11, 2);
    rule.car(true, 1_000);
    let state = send(&mut rule, 3, 1_000).unwrap();
    assert!(state.car);
    assert_eq!(rule.next_deadline(), Some(6_000));
    rule.tick(5_999);
    assert!(!rule.owed());
    rule.tick(6_000);
    assert!(send(&mut rule, 4, 6_000).unwrap().car, "the renewal");
    // A flap: off and on inside five seconds changes nothing that is reported.
    rule.car(false, 7_000);
    rule.car(true, 8_000);
    rule.tick(12_500);
    assert!(rule.in_car());
    send(&mut rule, 5, 12_500);
    // Off, and staying off.
    rule.car(false, 13_000);
    assert!(rule.in_car(), "not before five seconds");
    rule.tick(17_999);
    assert!(rule.in_car());
    rule.tick(18_000);
    assert!(!rule.in_car());
    let state = send(&mut rule, 6, 18_000).unwrap();
    assert!(!state.car && state.sounding, "still sounding: it stays the host, without a lease");
    // Not sounding in the car: no renewals.
    rule.car(true, 20_000);
    rule.paused();
    send(&mut rule, 7, 20_000);
    rule.tick(30_000);
    assert!(!rule.owed());
}

/// 4.1: a stream that recovers by itself keeps its activation; the stall and the recovery
/// are reported, and a later claim moves the stop's mark forward.
#[test]
fn a_stall_and_recovery_keep_the_activation() {
    let mut rule = sounding_here(11, 2);
    rule.sounding(false);
    let stalled = send(&mut rule, 3, 300).unwrap();
    assert!(!stalled.sounding && !stalled.holding && stalled.act == Some(act(11)), "a stall is sounding false, holding false");
    rule.sounding(true);
    send(&mut rule, 4, 400);
    assert_eq!(rule.act(), Some(act(11)));
    hear(&mut rule, line(1), word(2, Some((PC, 77)), 3), 500);
    assert_eq!(rule.due(&latest), None, "the recovery's report is the latest claim");
}

/// Shown, and where presses go, with the host away and with this device's own line down.
#[test]
fn a_held_view_disables_the_transport_and_a_tapped_song_starts_here() {
    let mut rule = judged();
    hear(&mut rule, line(1), Word { away: true, ..word(2, Some((PC, 6)), 0) }, 0);
    assert_eq!(rule.shown(), Shown::Held { device: dev(PC) });
    assert_eq!(rule.route(Pressed::Transport), Route::Disabled);
    assert_eq!(rule.route(Pressed::Song), Route::Here);
    // Back: shown there.
    hear(&mut rule, line(1), word(3, Some((PC, 6)), 0), 0);
    assert_eq!(rule.route(Pressed::Song), Route::Host(dev(PC)));
    // This device's own line drops: held for ten seconds, then nobody.
    rule.heard(Heard::Closed(line(1)), 1_000);
    assert_eq!(rule.shown(), Shown::Held { device: dev(PC) });
    rule.heard(Heard::Ready(line(2)), 1_500);
    assert_eq!(rule.shown(), Shown::Held { device: dev(PC) }, "no word yet on the new line");
    assert_eq!(rule.next_deadline(), Some(11_000));
    rule.tick(11_000);
    assert_eq!(rule.shown(), Shown::Nobody);
    // A word on the new line decides at once.
    let mut rule = judged();
    hear(&mut rule, line(1), word(2, Some((PC, 6)), 0), 0);
    rule.heard(Heard::Closed(line(1)), 0);
    rule.heard(Heard::Ready(line(2)), 0);
    hear(&mut rule, line(2), word(3, None, 0), 0);
    assert_eq!(rule.shown(), Shown::Nobody);
    // A line that closes while this device or nobody was the host holds nothing.
    let mut rule = judged();
    rule.heard(Heard::Closed(line(1)), 0);
    assert_eq!(rule.shown(), Shown::Nobody);
}

/// Section 6: a take begun while following. The take is an ordinary start here, marked
/// deliberate, its age from the press; shown is this device from the start (C26: section 6
/// said the old host until the word names this device); the old host is not stopped by
/// anything this device sends.
#[test]
fn a_take_begun_while_following() {
    let mut rule = judged();
    send(&mut rule, 1, 0);
    hear(&mut rule, line(1), word(2, Some((PC, 6)), 1), 0);
    assert_eq!(rule.may_take_from(), Some(dev(PC)));
    assert!(!rule.may_give() && !rule.may_pick());
    // Pressed at 1,000; the queue loaded and the player started at 1,800.
    rule.activate(act(9), 1_000, true, false);
    assert_eq!(rule.report(1_800), None, "nothing until it sounds");
    assert_eq!(rule.shown(), Shown::Here);
    assert_eq!(rule.may_take_from(), Some(dev(PC)), "the authority is still the word");
    rule.sounding(true);
    let state = send(&mut rule, 2, 2_000).unwrap();
    assert!(state.deliberate && state.sounding);
    assert_eq!(state.frame(2, 2_000).age_ms, Some(1_000), "counted from the press");
    // An answer that has not seen the claim does nothing.
    hear(&mut rule, line(1), word(3, Some((PC, 6)), 1), 2_050);
    assert_eq!(rule.due(&latest), None);
    hear(&mut rule, line(1), word(4, Some((ME, 9)), 2), 2_100);
    assert_eq!(rule.shown(), Shown::Here);
    assert!(rule.may_give() && rule.may_pick());
    assert_eq!(rule.due(&latest), None);
}

/// Section 6: a take that loses (a stale take) is told to stop like any start.
#[test]
fn a_stale_take_is_stopped_like_any_start() {
    let mut rule = judged();
    send(&mut rule, 1, 0);
    rule.activate(act(9), 1_000, true, false);
    rule.sounding(true);
    send(&mut rule, 2, 5_000);
    hear(&mut rule, line(1), word(3, Some((TABLET, 4)), 2), 5_100);
    assert_eq!(rule.turn(&latest), Some(Stop { act: act(9), holding: false, lost: true }));
}

/// Section 6: a give whose taker's word arrives before its answer. The giver stops by the
/// stopping rule on the word, before `done`; the late `done` (and a `moved`, twice, or from
/// a device that is not the taker) stops nothing, least of all a newer activation.
#[test]
fn a_give_whose_takers_word_arrives_before_its_answer() {
    let mut rule = sounding_here(11, 2);
    hear(&mut rule, line(1), word(2, Some((ME, 11)), 2), 300);
    assert!(rule.may_give());
    // `adopt` sent to the PC. The PC carries it out and sounds; the judge's word arrives here.
    hear(&mut rule, line(1), word(3, Some((PC, 40)), 2), 900);
    assert_eq!(rule.turn(&latest), Some(Stop { act: act(11), holding: false, lost: false }));
    // A press here meanwhile makes a newer activation.
    rule.activate(act(12), 1_000, false, false);
    rule.sounding(true);
    send(&mut rule, 3, 1_100);
    // `done` arrives, then `moved` twice, then a `moved` from the tablet: none is a word,
    // and none is a stop. Only the judge's words change anything here.
    let before = rule.clone();
    for _late in 0..4 {
        assert_eq!(rule.turn(&latest), None);
    }
    assert_eq!(rule, before);
    assert_eq!(rule.act(), Some(act(12)));
}

/// A paused give: the taker holds; a paused old host has nothing to stop, the same word
/// ends its hosting, and its hold-less activation is retired so it cannot save.
#[test]
fn a_paused_give_ends_the_old_hosting_by_the_word() {
    let mut rule = sounding_here(11, 2);
    rule.paused();
    send(&mut rule, 3, 300);
    hear(&mut rule, line(1), word(2, Some((ME, 11)), 3), 310);
    assert_eq!(rule.due(&latest), None);
    hear(&mut rule, line(1), word(3, Some((PC, 40)), 3), 900);
    // The latest claim was report 2 (sounding); report 3 was quiet.
    assert_eq!(rule.turn(&latest), Some(Stop { act: act(11), holding: false, lost: false }));
    assert!(rule.retired(act(11)));
}

/// What the line is handed, through the small trait C22 builds against until C21 lands.
#[test]
fn the_owed_report_goes_to_the_line() {
    struct Out(Vec<State>);
    impl HostLine for Out {
        fn report(&mut self, state: State) {
            self.0.push(state);
        }
    }
    let mut out = Out(Vec::new());
    let mut rule = judged();
    rule.report_to(&mut out, 0);
    assert!(out.0.is_empty(), "nothing has changed");
    rule.activate(act(3), 10, false, false);
    rule.report_to(&mut out, 20);
    assert!(out.0.is_empty(), "a buffering press is not reported");
    rule.sounding(true);
    rule.report_to(&mut out, 30);
    rule.report_to(&mut out, 30);
    assert_eq!(out.0.len(), 1, "once for each change");
    assert_eq!(out.0.last().map(|s| (s.act, s.sounding)), Some((Some(act(3)), true)));
    let leaving = rule.leaving();
    assert!(leaving.leaving && leaving.sounding);
}

/// The fence's memory is bounded, and remembers the newest.
#[test]
fn the_writer_fence_is_bounded() {
    let mut rule = judged();
    let mut seq = 1;
    for a in 1..=40 {
        rule.activate(act(a), 0, false, false);
        rule.sounding(true);
        send(&mut rule, seq, 0);
        hear(&mut rule, line(1), word(seq + 1, Some((PC, 99)), seq), 0);
        assert!(rule.turn(&latest).is_some());
        seq += 2;
    }
    assert!(rule.retired(act(40)) && rule.retired(act(25)));
    assert!(!rule.retired(act(1)));
}

/// The model's M1 and M2: a new press replacing an activation the line was last handed is
/// handed over at once, so the server never names an activation this device no longer holds.
#[test]
fn a_new_press_is_handed_over_when_the_last_state_named_an_activation() {
    let mut rule = sounding_here(11, 2);
    rule.activate(act(12), 300, false, false);
    let state = rule.report(300).expect("M1: the old sound has stopped");
    assert_eq!((state.act, state.sounding, state.holding), (Some(act(12)), false, false));
    rule.paused();
    assert_eq!(rule.report(310), None, "nothing more: it never sounded");
    // M2: quiet before the press.
    let mut rule = sounding_here(11, 2);
    rule.paused();
    send(&mut rule, 3, 300);
    rule.activate(act(12), 400, false, false);
    assert!(rule.report(400).is_some_and(|state| state.act == Some(act(12)) && !state.sounding));
    // With nothing handed before, a press is not handed over until it sounds.
    let mut rule = judged();
    rule.activate(act(12), 400, false, false);
    assert_eq!(rule.report(400), None);
}

/// C26 (W24): a device sounding (or holding, or with a start under way) an activation of its
/// own, not handed a stop, shows itself: not a held host, not a remembered one; its presses
/// are local. When the word names another device and stops this one, it follows.
#[test]
fn a_device_sounding_its_own_start_shows_itself() {
    let latest_on = |on: LineId| move |l: LineId, a: Act, hold| (l == on).then(|| latest(l, a, hold)).flatten();
    // The host away: a song tapped here starts here, and this device is shown at once.
    let mut rule = judged();
    hear(&mut rule, line(1), Word { away: true, ..word(2, Some((PC, 6)), 0) }, 0);
    assert_eq!(rule.shown(), Shown::Held { device: dev(PC) });
    rule.activate(act(9), 100, true, false);
    assert_eq!(rule.shown(), Shown::Here, "under way");
    assert_eq!(rule.route(Pressed::Transport), Route::Here);
    rule.sounding(true);
    assert_eq!(rule.shown(), Shown::Here, "sounding");
    send(&mut rule, 5, 200);
    // The PC is back, but the word has not seen this claim: still here.
    hear(&mut rule, line(1), word(3, Some((PC, 6)), 4), 300);
    assert_eq!(rule.due(&latest_on(line(1))), None);
    assert_eq!(rule.shown(), Shown::Here);
    // The judge names the PC having seen the claim: stopped, and it follows.
    hear(&mut rule, line(1), word(4, Some((PC, 6)), 5), 400);
    let stop = rule.due(&latest_on(line(1))).expect("stopped");
    rule.hand_stop(stop);
    assert_eq!(rule.shown(), Shown::There { device: dev(PC), car: false }, "follows once the stop is handed");
    rule.stop_finished(act(9));
    assert_eq!(rule.shown(), Shown::There { device: dev(PC), car: false });

    // Paused here: not sounding, holding or under way; the view follows the word.
    let mut rule = judged();
    hear(&mut rule, line(1), Word { away: true, ..word(2, Some((PC, 6)), 0) }, 0);
    rule.activate(act(9), 100, true, false);
    rule.sounding(true);
    rule.paused();
    assert_eq!(rule.shown(), Shown::Held { device: dev(PC) });
    // A held (paused) take is shown here.
    rule.activate(act(10), 200, true, true);
    assert_eq!(rule.shown(), Shown::Here, "holding");

    // Its own line down while following: the remembered host is not shown, and a start on the
    // new line before its first word (or with a first word that has not seen the claim) stays.
    let mut rule = judged();
    hear(&mut rule, line(1), word(2, Some((PC, 6)), 0), 0);
    rule.heard(Heard::Closed(line(1)), 1_000);
    assert_eq!(rule.shown(), Shown::Held { device: dev(PC) });
    rule.activate(act(9), 1_200, true, false);
    assert_eq!(rule.shown(), Shown::Here, "line down");
    rule.heard(Heard::Ready(line(2)), 1_500);
    assert_eq!(rule.shown(), Shown::Here, "before the first word on the new line");
    hear(&mut rule, line(2), word(1, Some((PC, 6)), 0), 1_600);
    assert_eq!(rule.due(&latest_on(line(2))), None, "not claimed there yet");
    assert_eq!(rule.shown(), Shown::Here);

    // Nobody the host, and a server that cannot judge: its own player, as before.
    let mut rule = judged();
    rule.activate(act(9), 100, true, false);
    assert_eq!(rule.shown(), Shown::Nobody, "nobody the host");
    let mut rule = Rule::new(dev(ME));
    rule.heard(Heard::Ready(line(1)), 0);
    rule.heard(Heard::NotJudging(line(1)), 5_000);
    rule.activate(act(9), 5_100, true, false);
    assert_eq!(rule.shown(), Shown::Nobody, "the server cannot judge");

    // The car: nobody, as before.
    let mut rule = judged();
    hear(&mut rule, line(1), Word { away: true, ..word(2, Some((PC, 6)), 0) }, 0);
    rule.car(true, 0);
    rule.activate(act(9), 100, true, false);
    rule.sounding(true);
    assert_eq!(rule.shown(), Shown::Nobody, "in the car");
}

#[test]
fn a_recovery_owed_in_the_rule_waits_under_nobody_but_yields_to_a_rival() {
    let mut rule = judged();
    rule.activate(act(7), 100, false, false);
    rule.sounding(true);
    rule.report(100).unwrap();
    record(line(1), act(7), 2);
    hear(&mut rule, line(1), word(2, Some((ME, 7)), 2), 101);

    rule.sounding(false);
    rule.report(200).unwrap();
    hear(&mut rule, line(1), word(3, None, 3), 201);
    rule.sounding(true);
    rule.tick(3_000);
    assert_eq!(rule.due(&latest), None);

    hear(&mut rule, line(1), word(4, Some((PC, 8)), 3), 3_000);
    assert_eq!(rule.due(&latest).map(|stop| stop.act), Some(act(7)));
}

#[test]
fn a_reconnect_keeps_the_player_and_a_discard_does_not_retire_its_replacement() {
    let mut rule = judged();
    rule.activate(act(5), 1, false, false);
    rule.sounding(true);
    rule.heard(Heard::Closed(line(1)), 2);
    rule.heard(Heard::Ready(line(2)), 3);
    assert_eq!(rule.act(), Some(act(5)), "a transport failure keeps the queue's start");
    assert!(rule.state().sounding);

    assert_eq!(rule.leave().act, Some(act(5)));
    rule.ended();
    rule.activate(act(6), 4, false, false);
    let next = LineId { account_generation: 2, line_generation: 1 };
    rule.heard(Heard::Ready(next), 5);
    assert_eq!(rule.act(), Some(act(6)), "the new queue's activation belongs to it");
}

#[test]
fn abandoned_leave_keeps_the_sounding_start_on_the_same_account() {
    let mut rule = judged();
    rule.activate(act(5), 1, false, false);
    rule.sounding(true);
    assert_eq!(rule.leave().act, Some(act(5)));
    rule.heard(Heard::Closed(line(1)), 2);
    rule.heard(Heard::Ready(line(2)), 3);
    assert_eq!(rule.act(), Some(act(5)));
    assert!(rule.state().sounding);
}

/// C56: a deliberate start pressed here that a word named the host had the music; stopped
/// later by a start elsewhere it did not lose, so nothing is to be said of it.
#[test]
fn a_take_named_the_host_has_not_lost_when_it_is_stopped_later() {
    let mut rule = judged();
    send(&mut rule, 1, 0);
    rule.activate(act(9), 1_000, true, false);
    rule.sounding(true);
    send(&mut rule, 2, 1_100);
    hear(&mut rule, line(1), word(3, Some((ME, 9)), 2), 1_200);
    assert_eq!(rule.shown(), Shown::Here);
    hear(&mut rule, line(1), word(4, Some((TABLET, 4)), 2), 60_000);
    assert_eq!(rule.turn(&latest), Some(Stop { act: act(9), holding: false, lost: false }));
}

/// C56: a word naming this device under an older activation does not count for a new one.
#[test]
fn a_word_for_an_older_start_does_not_name_the_new_one() {
    let mut rule = judged();
    send(&mut rule, 1, 0);
    rule.activate(act(8), 1_000, false, false);
    rule.sounding(true);
    send(&mut rule, 2, 1_100);
    hear(&mut rule, line(1), word(3, Some((ME, 8)), 2), 1_200);
    rule.activate(act(9), 2_000, true, false);
    rule.sounding(true);
    send(&mut rule, 3, 2_100);
    hear(&mut rule, line(1), word(4, Some((TABLET, 4)), 3), 2_200);
    assert_eq!(rule.turn(&latest), Some(Stop { act: act(9), holding: false, lost: true }));
}

/// C56: a deliberate start carried out here for another device (its `adopt`) that loses was
/// nobody's press here: not lost, as far as this device's words go.
#[test]
fn a_carried_start_that_loses_was_not_lost_here() {
    let mut rule = judged();
    send(&mut rule, 1, 0);
    rule.activate_carried(act(9), 1_000, true, false);
    rule.sounding(true);
    let state = send(&mut rule, 2, 1_100).expect("reported");
    assert!(state.deliberate, "the judge still hears it as deliberate");
    hear(&mut rule, line(1), word(3, Some((TABLET, 4)), 2), 1_200);
    assert_eq!(rule.turn(&latest), Some(Stop { act: act(9), holding: false, lost: false }));
}

/// L28: a start carried out for another device gives way to a newer word only, and only on the
/// line it was carried out on.
#[test]
fn a_carried_start_gives_way_to_a_newer_word_on_its_own_line() {
    let mut rule = judged();
    hear(&mut rule, line(1), word(2, Some((ME, 8)), 0), 0);
    rule.activate_carried(act(9), 1_000, false, false);
    rule.gives_way();
    assert_eq!(rule.turn(&latest), None);
    let mut other = rule.clone();
    hear(&mut rule, line(1), word(3, Some((TABLET, 4)), 0), 1_100);
    assert_eq!(rule.turn(&latest), Some(Stop { act: act(9), holding: false, lost: false }));
    other.heard(Heard::Ready(line(2)), 1_050);
    hear(&mut other, line(2), word(3, Some((TABLET, 4)), 0), 1_100);
    assert_eq!(other.turn(&latest), None, "on another line it argues its case");
}

/// C62, x18's record (A3-c4-nohold): word n 86 names the phone, n 88 names this PC under its
/// take (190 ms), n 90 names the phone again. The take had the music for 190 ms only: lost,
/// and said.
#[test]
fn c62_the_race_as_recorded_is_a_race_lost() {
    let mut rule = judged();
    send(&mut rule, 1, 0);
    rule.activate(act(9), 994, true, false);
    rule.sounding(true);
    send(&mut rule, 2, 994);
    hear(&mut rule, line(1), word(86, Some((TABLET, 4)), 1), 991);
    hear(&mut rule, line(1), word(88, Some((ME, 9)), 2), 994);
    assert_eq!(rule.shown(), Shown::Here);
    hear(&mut rule, line(1), word(90, Some((TABLET, 5)), 2), 1_185);
    assert_eq!(rule.turn(&latest), Some(Stop { act: act(9), holding: false, lost: true }));
}

/// C62: named twice, briefly each time (100 ms, then 1.9 s), neither standing 2 s: lost. Named
/// 1.5 s, then 0.6 s: neither stood (each naming counts on its own), lost.
#[test]
fn c62_namings_count_one_at_a_time() {
    for spans in [[100u64, 1_900], [1_500, 600]] {
        let mut rule = judged();
        send(&mut rule, 1, 0);
        rule.activate(act(9), 1_000, true, false);
        rule.sounding(true);
        send(&mut rule, 2, 1_000);
        let mut at = 1_000;
        let mut n = 3;
        for span in spans {
            hear(&mut rule, line(1), word(n, Some((ME, 9)), 2), at);
            at += span;
            hear(&mut rule, line(1), word(n + 1, None, 1), at);
            n += 2;
        }
        hear(&mut rule, line(1), word(n, Some((TABLET, 5)), 2), at + 10);
        assert_eq!(rule.turn(&latest), Some(Stop { act: act(9), holding: false, lost: true }), "{spans:?}");
    }
}

/// C62: this device's own give marks the activation; its stop is silent whatever the timing.
#[test]
fn c62_a_stop_after_this_devices_own_give_is_not_lost() {
    let mut rule = judged();
    send(&mut rule, 1, 0);
    rule.activate(act(9), 1_000, true, false);
    rule.sounding(true);
    send(&mut rule, 2, 1_000);
    hear(&mut rule, line(1), word(3, Some((ME, 9)), 2), 1_100);
    rule.gave();
    hear(&mut rule, line(1), word(4, Some((TABLET, 5)), 2), 1_300);
    assert_eq!(rule.turn(&latest), Some(Stop { act: act(9), holding: false, lost: false }));
}

/// C62: a naming repeated by later words (the server's next word still names this PC) counts
/// from its first word: named at 1.0 s and again at 2.5 s, then the phone at 3.1 s, it stood
/// 2.1 s and had the music.
#[test]
fn c62_a_naming_repeated_counts_from_its_first_word() {
    let mut rule = judged();
    send(&mut rule, 1, 0);
    rule.activate(act(9), 1_000, true, false);
    rule.sounding(true);
    send(&mut rule, 2, 1_000);
    hear(&mut rule, line(1), word(3, Some((ME, 9)), 2), 1_000);
    hear(&mut rule, line(1), word(4, Some((ME, 9)), 2), 2_500);
    hear(&mut rule, line(1), word(5, Some((TABLET, 5)), 2), 3_100);
    assert_eq!(rule.turn(&latest), Some(Stop { act: act(9), holding: false, lost: false }));
}

/// PH1: whose music was left when the server names nobody. A table: the words heard (and
/// what this device did), then the device `left_by` names. The device the newest naming word
/// named is remembered while later words name nobody; this device, a device in the car, a
/// device starting its own music and a rule made after a restart remember nobody.
#[test]
fn ph1_left_by_names_the_host_the_words_left() {
    #[derive(Clone, Copy, Debug)]
    enum Step {
        /// The server's next word on line 1: its host (device, activation) or nobody.
        Word(Option<(u64, u64)>),
        /// Line 1 closes; line 2 opens with the given first word.
        NewLine(Option<(u64, u64)>),
        /// Line 1 closes and no new line has spoken yet.
        Closed,
        /// The car connects.
        Car,
        /// A start pressed here (sounding).
        StartHere,
        /// The line says this is another device now (a new sign-in).
        Renamed,
        /// The app closes its line on purpose (sign-out, quit), then a line of the same
        /// account opens and names nobody.
        Leave,
        /// A new sign-in of the same device and account: the next line is of a new account
        /// generation.
        SignedInAgain,
        /// A line of the same account on which the server does not judge (linking off), then
        /// a judging line again.
        NotJudged,
        /// The app hands over linking switched off at the server.
        SwitchedOff,
    }
    use Step::*;
    let table: &[(&str, &[Step], Option<u64>)] = &[
        ("nobody from the start", &[], None),
        ("the PC is the host", &[Word(Some((PC, 5)))], None),
        ("the PC was the host, then nobody", &[Word(Some((PC, 5))), Word(None)], Some(PC)),
        ("nobody repeated keeps it", &[Word(Some((PC, 5))), Word(None), Word(None)], Some(PC)),
        ("the newest naming word wins", &[Word(Some((PC, 5))), Word(Some((TABLET, 6))), Word(None)], Some(TABLET)),
        ("this device was the host", &[Word(Some((PC, 5))), Word(Some((ME, 7))), Word(None)], None),
        ("named again: no offer while it is", &[Word(Some((PC, 5))), Word(None), Word(Some((TABLET, 6)))], None),
        ("own line down: not judged yet", &[Word(Some((PC, 5))), Word(None), Closed], None),
        ("kept across a new line", &[Word(Some((PC, 5))), Word(None), NewLine(None)], Some(PC)),
        ("kept when the line drops while the PC hosts", &[Word(Some((PC, 5))), NewLine(None)], Some(PC)),
        ("in the car", &[Word(Some((PC, 5))), Word(None), Car], None),
        ("starting its own music", &[Word(Some((PC, 5))), Word(None), StartHere], None),
        ("a new sign-in forgets", &[Word(Some((PC, 5))), Word(None), Renamed], None),
        ("a sign-out (leaving) forgets", &[Word(Some((PC, 5))), Word(None), Leave], None),
        ("a sign-in again forgets", &[Word(Some((PC, 5))), Word(None), SignedInAgain], None),
        ("linking off at the server forgets", &[Word(Some((PC, 5))), Word(None), NotJudged], None),
        ("linking switched off forgets", &[Word(Some((PC, 5))), Word(None), SwitchedOff], None),
    ];
    for (name, steps, expected) in table {
        let mut rule = judged();
        let mut n = 1;
        let mut on = line(1);
        let mut now = 1_000;
        for step in *steps {
            n += 1;
            now += 1_000;
            match *step {
                Word(host) => hear(&mut rule, on, word(n, host, 0), now),
                NewLine(host) => {
                    rule.heard(Heard::Closed(on), now);
                    on = line(on.line_generation + 1);
                    rule.heard(Heard::Ready(on), now);
                    hear(&mut rule, on, word(1, host, 0), now);
                }
                Closed => rule.heard(Heard::Closed(on), now),
                Car => rule.car(true, now),
                StartHere => {
                    rule.activate(act(9), now, true, false);
                    rule.sounding(true);
                }
                Renamed => {
                    rule.named(dev(7));
                    on = line(on.line_generation + 1);
                    rule.heard(Heard::Ready(on), now);
                    hear(&mut rule, on, word(1, None, 0), now);
                }
                Leave => {
                    rule.leave();
                    rule.heard(Heard::Closed(on), now);
                    on = line(on.line_generation + 1);
                    rule.heard(Heard::Ready(on), now);
                    hear(&mut rule, on, word(1, None, 0), now);
                }
                SignedInAgain => {
                    rule.heard(Heard::Closed(on), now);
                    on = LineId { account_generation: on.account_generation + 1, line_generation: on.line_generation + 1 };
                    rule.heard(Heard::Ready(on), now);
                    hear(&mut rule, on, word(1, None, 0), now);
                }
                NotJudged => {
                    rule.heard(Heard::Closed(on), now);
                    on = line(on.line_generation + 1);
                    rule.heard(Heard::Ready(on), now);
                    rule.heard(Heard::NotJudging(on), now);
                    on = line(on.line_generation + 1);
                    rule.heard(Heard::Ready(on), now);
                    hear(&mut rule, on, word(1, None, 0), now);
                }
                SwitchedOff => rule.forget_left(),
            }
        }
        assert_eq!(rule.left_by(), expected.map(dev), "{name}");
    }
}

/// PH1: a device started again (a new rule) has heard no naming word, so it offers nobody's
/// music, whatever the line says now; the other device, which heard the words, does.
#[test]
fn ph1_a_restarted_device_remembers_nobody() {
    let mut phone = judged();
    hear(&mut phone, line(1), word(2, Some((PC, 5)), 0), 1_000);
    hear(&mut phone, line(1), word(3, None, 0), 2_000);
    let restarted = judged();
    assert_eq!(phone.left_by(), Some(dev(PC)));
    assert_eq!(restarted.left_by(), None);
    // Left music changes nothing else: nobody is the host, a press here plays here.
    assert_eq!(phone.authority(), Authority::Nobody);
    assert_eq!(phone.shown(), Shown::Nobody);
    assert_eq!(phone.may_take_from(), None);
    assert!(phone.may_pick());
    assert_eq!(phone.route(Pressed::Transport), Route::Here);
}
