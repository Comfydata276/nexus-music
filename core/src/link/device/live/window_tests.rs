//! C58 closing round: the window's bound and its clock, with the summary's view as core's own
//! `view()` gives it (stale, playing false) and the place drawn not the Full's stored place.
use super::*;

/// The PC steering the phone, which plays "hill" at 30 s (the Full's stored place).
fn steered(sound: bool) -> (Node, Node) {
    let (mut pc, mut phone) = pair();
    if sound {
        for node in [&mut pc, &mut phone] {
            node.device.enable_applied_song();
            node.device.enable_applied_sound();
        }
    }
    phone.player.sound();
    phone.player.position = 30.0;
    let target = peer(pc.line, &phone.own);
    assert!(pc.turn(NOW, |device, turn| device.steer(target, turn)));
    pc.hear(&mut phone, Want::Full);
    (pc, phone)
}

/// `press` carried out by the phone, its answer heard at `at + 3` with the Full owed.
fn carried(pc: &mut Node, phone: &mut Node, press: Press, at: u64) -> (RemoteView, SteeringSummary, RemotePlayerFacts) {
    let before = pc.view(at).unwrap();
    let ask = take_send(&mut pc.turn(at, |device, turn| device.press_on_player(Some(&before), press, nonce(40), turn)));
    let jobs = phone.receive(&pc.own, ask, at + 1);
    let answer = take_send(&mut phone.finish(work(&jobs), at + 2));
    pc.receive(&phone.own, answer, at + 3);
    let view = pc.view(at + 3).unwrap();
    let summary = pc.device.steering_presentation(Some(&view), at + 3, &|_, _| true).0
        .expect("a summary ahead of the Full");
    let facts = pc.device.remote_player_facts(summary.peer, summary.against, at + 3, &|_, _| true);
    (view, summary, facts)
}

const AT: u64 = NOW + 10;
const DRAWN: f64 = 42.0;

fn clock_drawn() -> WindowClock {
    let mut clock = WindowClock::default();
    clock.drew(DRAWN, AT + 3);
    clock
}

#[test]
fn core_marks_the_kept_full_stale_and_not_playing_in_the_window() {
    let (mut pc, mut phone) = steered(false);
    let (view, summary, _) = carried(&mut pc, &mut phone, Press::Play(false), AT);
    assert!(view.stale && !view.player.playing && !view.can_set_volume);
    assert!(!summary.playing);
    assert_eq!(summary.over_full(&view), SummaryOverFull::SameEntry);
    // The Full's stored place is not where the bar was drawn.
    assert_eq!(view.player.full.position, 30.0);
}

#[test]
fn a_pause_stops_where_it_was_drawn_never_at_the_fulls_stored_place() {
    let (mut pc, mut phone) = steered(false);
    let (view, summary, facts) = carried(&mut pc, &mut phone, Press::Play(false), AT);
    assert!(facts.sound.is_none());
    let over = summary.over_full(&view);
    for later in [0, 1_000, 4_000] {
        let shown = clock_drawn().shown(over, &summary, facts.sound, facts.heard_ms, 230.0, AT + 3 + later);
        assert_eq!(shown, ClockShown { position: DRAWN, running: false }, "{later} ms on");
    }
}

#[test]
fn a_pause_with_the_players_place_stops_there() {
    let (mut pc, mut phone) = steered(true);
    phone.player.applied_status = Some(SoundStatus::Paused);
    phone.player.position = 43.5;
    let (view, summary, facts) = carried(&mut pc, &mut phone, Press::Play(false), AT);
    let sample = facts.sound.expect("a sample for the paused version");
    assert_eq!(sample.position_ms, Some(43_500));
    let shown = clock_drawn().shown(summary.over_full(&view), &summary, facts.sound, facts.heard_ms, 230.0, AT + 2_000);
    assert_eq!(shown, ClockShown { position: 43.5, running: false });
}

#[test]
fn a_play_stands_until_the_sound_starts_then_runs_on_from_where_it_was_drawn() {
    let (mut pc, mut phone) = steered(false);
    // Paused first, with its Full in, then Play.
    let (_, _, _) = carried(&mut pc, &mut phone, Press::Play(false), AT);
    pc.hear_at(&mut phone, Want::Full, AT + 4);
    let (view, summary, facts) = carried(&mut pc, &mut phone, Press::Play(true), AT + 10);
    // Core's summary says playing only once sound has started there.
    assert!(!summary.playing && !view.player.playing);
    let mut clock = WindowClock::default();
    clock.drew(DRAWN, AT + 13);
    let over = summary.over_full(&view);
    assert_eq!(clock.shown(over, &summary, facts.sound, facts.heard_ms, 230.0, AT + 13 + 2_000),
        ClockShown { position: DRAWN, running: false });
    // The summary saying playing (the sound started, its Full not in yet): on from where drawn.
    let sounding = SteeringSummary { playing: true, ..summary };
    assert_eq!(clock.shown(over, &sounding, facts.sound, facts.heard_ms, 230.0, AT + 13 + 2_000),
        ClockShown { position: DRAWN + 2.0, running: true });
}

/// A seek pressed on the PC (`nonce(key)`) and carried out by the phone, the clock told of it as
/// the app tells it: asked, then what came of it with the version painted at its answer.
fn seek_carried(pc: &mut Node, phone: &mut Node, clock: &mut WindowClock, to: f64, key: u8, at: u64) -> RemoteView {
    let before = pc.view(at).unwrap();
    let ask = take_send(&mut pc.turn(at, |device, turn| device.press_on_player(Some(&before), Press::Seek(to), nonce(key), turn)));
    clock.seek_asked(to, nonce(key), at);
    let jobs = phone.receive(&pc.own, ask, at + 1);
    let answer = take_send(&mut phone.finish(work(&jobs), at + 2));
    let effects = pc.receive(&phone.own, answer, at + 3);
    let results: Vec<_> = effects.iter().filter_map(PressResult::from_effect).collect();
    assert!(results.iter().any(|result| matches!(result, PressResult::CarriedOut { id, .. } if id.nonce == nonce(key))), "{effects:?}");
    for result in &results {
        clock.settled(result, Some(before.against));
    }
    pc.view(at + 3).unwrap()
}

#[test]
fn a_seek_in_steer_mode_opens_no_window_and_moves_the_version_by_one() {
    // The seek is carried out there and moves the player's version on by one, as every press
    // carried out does; its answer, exact for a seek, brings the Full to that version with the
    // seek's place in it. The bar is painted from it (no summary).
    let (mut pc, mut phone) = steered(false);
    let before = pc.view(AT).unwrap();
    let view = seek_carried(&mut pc, &mut phone, &mut WindowClock::default(), 100.0, 40, AT);
    assert!(pc.device.steering_presentation(Some(&view), AT + 3, &|_, _| true).0.is_none());
    assert_eq!(view.against.queue_number, before.against.queue_number);
    assert_eq!(view.against.at.generation, before.against.at.generation + 1);
    assert_eq!(view.player.position(AT + 3), 100.0);
}

#[test]
fn a_seek_pressed_here_stands_at_the_place_asked_until_the_player_says_where() {
    // A seek pressed here, its answer not yet in, and a window opened by a press carried out
    // there (core's own stale view).
    let (mut pc, mut phone) = steered(false);
    let mut clock = clock_drawn();
    clock.seek_asked(100.0, nonce(39), AT);
    let (view, summary, facts) = carried(&mut pc, &mut phone, Press::Play(false), AT);
    let over = summary.over_full(&view);
    assert_eq!(over, SummaryOverFull::SameEntry);
    clock.painted(summary.against, facts.sound, facts.heard_ms);
    for later in [0, 3_000] {
        assert_eq!(clock.shown(over, &summary, facts.sound, facts.heard_ms, 230.0, AT + 3 + later),
            ClockShown { position: 100.0, running: false });
    }
    // The player's own place comes: the clock follows it, and the seek no longer stands.
    let sample = SoundSample { status: SoundStatus::Playing, position_ms: Some(100_200) };
    clock.painted(summary.against, Some(sample), AT + 5);
    assert_eq!(clock.shown(over, &summary, Some(sample), AT + 5, 230.0, AT + 1_005),
        ClockShown { position: 101.2, running: true });
    assert_eq!(clock.shown(over, &summary, None, 0, 230.0, AT + 1_005).position, DRAWN);
    // A place heard before the press is not the player's answer to it.
    let mut early = clock_drawn();
    early.seek_asked(100.0, nonce(39), AT);
    early.painted(summary.against, Some(sample), AT - 1);
    assert_eq!(early.shown(over, &summary, None, 0, 230.0, AT + 1_005).position, 100.0);
    // A seek asked long ago is not waited on.
    let mut old = clock_drawn();
    old.seek_asked(100.0, nonce(39), AT);
    assert_eq!(old.shown(over, &summary, None, 0, 230.0, AT + 10_000).position, DRAWN);
}

#[test]
fn a_pause_after_a_seek_answered_stops_where_drawn_not_at_the_place_asked() {
    // The seek is carried out and its Full painted; the clock runs on from the place asked.
    // Then the phone pauses on its own, sending no place: the clock stops where it was drawn.
    let (mut pc, mut phone) = steered(false);
    let mut clock = WindowClock::default();
    let seeked = seek_carried(&mut pc, &mut phone, &mut clock, 100.0, 41, AT);
    clock.painted(seeked.against, None, 0);
    clock.drew(seeked.player.position(AT + 3), AT + 3);
    clock.drew(103.0, AT + 3_003);
    let (view, summary, facts) = carried(&mut pc, &mut phone, Press::Play(false), AT + 3_010);
    assert!(facts.sound.is_none());
    clock.painted(summary.against, facts.sound, facts.heard_ms);
    let over = summary.over_full(&view);
    assert_eq!(over, SummaryOverFull::SameEntry);
    assert_eq!(clock.shown(over, &summary, facts.sound, facts.heard_ms, 230.0, AT + 3_100),
        ClockShown { position: 103.0, running: false });
}

#[test]
fn a_seek_refused_stands_for_nothing() {
    let (mut pc, mut phone) = steered(false);
    let before = pc.view(AT).unwrap();
    let mut clock = clock_drawn();
    clock.seek_asked(100.0, nonce(42), AT);
    // Another press's outcome is not this seek's.
    clock.settled(&PressResult::Refused { peer: None, line: None, nonce: nonce(43), reason: PressFailure::Remote(Why::Late), announced: true }, Some(before.against));
    let (view, summary, facts) = carried(&mut pc, &mut phone, Press::Play(false), AT);
    let over = summary.over_full(&view);
    assert_eq!(clock.shown(over, &summary, facts.sound, facts.heard_ms, 230.0, AT + 100).position, 100.0);
    for refused in [
        PressResult::Refused { peer: None, line: None, nonce: nonce(42), reason: PressFailure::Remote(Why::Late), announced: true },
        PressResult::Refused { peer: None, line: None, nonce: nonce(42), reason: PressFailure::BeforeSend(PressRefusalReason::OlderView), announced: false },
        PressResult::Replaced { nonce: nonce(42) },
    ] {
        let mut clock = clock_drawn();
        clock.seek_asked(100.0, nonce(42), AT);
        clock.settled(&refused, Some(before.against));
        clock.painted(summary.against, facts.sound, facts.heard_ms);
        assert_eq!(clock.shown(over, &summary, facts.sound, facts.heard_ms, 230.0, AT + 100),
            ClockShown { position: DRAWN, running: false }, "{refused:?}");
    }
}

#[test]
fn a_song_restarted_after_a_seek_holds_where_drawn_not_at_the_place_asked() {
    // The same song started again with no place yet (repeat-one there, or Previous): a
    // version after the seek's answer, or a press here.
    let restarting = SoundSample { status: SoundStatus::Starting, position_ms: None };
    for pressed_here in [false, true] {
        let (mut pc, mut phone) = steered(false);
        let mut clock = WindowClock::default();
        let seeked = seek_carried(&mut pc, &mut phone, &mut clock, 100.0, 44, AT);
        clock.painted(seeked.against, None, 0);
        clock.drew(104.0, AT + 4_000);
        if pressed_here {
            clock.pressed();
        }
        let (view, summary, _) = carried(&mut pc, &mut phone, Press::Play(false), AT + 4_010);
        let again = SteeringSummary { playing: true, ..summary };
        if !pressed_here {
            clock.painted(again.against, Some(restarting), AT + 4_013);
        }
        let over = again.over_full(&view);
        assert_eq!(over, SummaryOverFull::SameEntry);
        assert_eq!(clock.shown(over, &again, Some(restarting), AT + 4_013, 230.0, AT + 4_100),
            ClockShown { position: 104.0, running: false }, "pressed here: {pressed_here}");
    }
}

#[test]
fn a_seek_carried_out_there_on_its_own_holds_where_it_was_drawn() {
    let (mut pc, mut phone) = steered(true);
    phone.player.applied_status = Some(SoundStatus::Playing);
    let (view, summary, facts) = carried(&mut pc, &mut phone, Press::Play(false), AT);
    // The player's sound for a seek's version: playing, its place not yet read (core's own
    // tracker clears it on a seek).
    let after_seek = SoundSample { status: SoundStatus::Starting, position_ms: None };
    let shown = clock_drawn().shown(summary.over_full(&view), &summary, Some(after_seek), facts.heard_ms, 230.0, AT + 2_000);
    assert_eq!(shown, ClockShown { position: DRAWN, running: false });
    assert_ne!(shown.position, view.player.full.position);
}

#[test]
fn next_onto_a_row_starts_it_from_the_players_place_or_from_its_start() {
    let (mut pc, mut phone) = steered(true);
    let before = pc.view(AT).unwrap();
    let ask = take_send(&mut pc.turn(AT, |device, turn| device.press_on_player(Some(&before), Press::Next, nonce(41), turn)));
    let jobs = phone.receive(&pc.own, ask, AT + 1);
    // The player moves on to "bay", the first row.
    phone.player.current = "bay";
    let answer = take_send(&mut phone.finish(work(&jobs), AT + 2));
    pc.receive(&phone.own, answer, AT + 3);
    let view = pc.view(AT + 3).unwrap();
    let summary = pc.device.steering_presentation(Some(&view), AT + 3, &|_, _| true).0.unwrap();
    assert_eq!(summary.entry.as_deref(), Some("bay"));
    let over = summary.over_full(&view);
    assert_eq!(over, SummaryOverFull::Moved { row: Some(0) });
    assert_eq!(clock_drawn().shown(over, &summary, None, 0, 230.0, AT + 2_000), ClockShown { position: 0.0, running: false });
    let sample = SoundSample { status: SoundStatus::Playing, position_ms: Some(1_500) };
    assert_eq!(clock_drawn().shown(over, &summary, Some(sample), AT + 3, 230.0, AT + 1_003), ClockShown { position: 2.5, running: true });
}

#[test]
fn the_clock_never_runs_past_the_songs_length_and_radio_has_no_end() {
    let (mut pc, mut phone) = steered(false);
    let (_, _, _) = carried(&mut pc, &mut phone, Press::Play(false), AT);
    pc.hear_at(&mut phone, Want::Full, AT + 4);
    let (view, summary, facts) = carried(&mut pc, &mut phone, Press::Play(true), AT + 10);
    let summary = SteeringSummary { playing: true, ..summary };
    let over = summary.over_full(&view);
    let mut clock = WindowClock::default();
    clock.drew(228.0, AT + 13);
    assert_eq!(clock.shown(over, &summary, facts.sound, facts.heard_ms, 230.0, AT + 13 + 4_000),
        ClockShown { position: 230.0, running: false });
    // No length: it runs on, and stands where drawn when paused.
    assert_eq!(clock.shown(over, &summary, facts.sound, facts.heard_ms, 0.0, AT + 13 + 4_000),
        ClockShown { position: 232.0, running: true });
    let paused = SteeringSummary { playing: false, ..summary };
    assert_eq!(clock.shown(over, &paused, None, 0, 0.0, AT + 13 + 4_000), ClockShown { position: 228.0, running: false });
}

#[test]
fn nothing_known_of_the_song_stands_at_its_start() {
    let summary_of = SteeringSummary {
        peer: LivePeer { line: LINE, place: PlaceId::from_bytes([2; 16]), device: DeviceId::new(2).unwrap() },
        against: Against { at: At { generation: 1, minute: 0 }, queue_number: 1 },
        title: "Elsewhere".into(), artist: "Wren".into(), playing: true, entry: None,
    };
    for over in [SummaryOverFull::Not, SummaryOverFull::Moved { row: None }] {
        assert_eq!(clock_drawn().shown(over, &summary_of, None, 0, 230.0, AT + 9_000), ClockShown { position: 0.0, running: false });
    }
}

#[test]
fn a_full_kept_under_a_summary_is_painted_for_five_seconds_at_most() {
    let (mut pc, mut phone) = steered(false);
    let (view, summary, _) = carried(&mut pc, &mut phone, Press::Play(false), AT);
    let start = AT + 3;
    let mut kept = KeptFull::default();
    assert_eq!(kept.judge(Some(&summary), Some(&view), start), SummaryOverFull::SameEntry);
    assert_eq!(kept.deadline_ms(start), Some(start + KEPT_FULL_MS));
    assert_eq!(kept.judge(Some(&summary), Some(&view), start + KEPT_FULL_MS - 1), SummaryOverFull::SameEntry);
    assert_eq!(kept.judge(Some(&summary), Some(&view), start + KEPT_FULL_MS), SummaryOverFull::Not);
    // A newer summary of the same player does not open the window again on the same Full.
    let newer = SteeringSummary { playing: true, ..summary.clone() };
    assert_eq!(kept.judge(Some(&newer), Some(&view), start + KEPT_FULL_MS + 10), SummaryOverFull::Not);
    assert_eq!(kept.deadline_ms(start + KEPT_FULL_MS + 10), None);
    // The Full comes: no window. A later press opens a new one on the new Full.
    assert_eq!(kept.judge(None, Some(&view), start + 6_000), SummaryOverFull::Not);
    pc.hear_at(&mut phone, Want::Full, AT + 7_000);
    let (view, summary, _) = carried(&mut pc, &mut phone, Press::Play(true), AT + 7_000);
    assert_eq!(kept.judge(Some(&summary), Some(&view), AT + 7_003), SummaryOverFull::SameEntry);
}


/// C58 V7 (the fault 57888fd had, found again through the Windows rig): a state the player
/// pushes after a press carried out there opens the window and lets core's heard state go;
/// its own word on the volume stands for it, so the volume control is not lost for the window.
#[test]
fn a_state_the_player_pushes_keeps_the_volume_word_in_the_window() {
    let (mut pc, mut phone) = steered(false);
    let auth = |_: LivePeer, _: u64| true;
    assert_eq!(pc.device.fresh_can_set_volume(AT, &auth), Some(true));
    let mut paused = phone.turn(AT, |device, turn| device.state(Want::Brief, turn));
    paused.against.at.generation += 1;
    paused.playing = false;
    let push = ToPeer { to: pc.own.place, nonce: nonce(41), kind: PeerKind::State, number: None, payload: paused.payload().unwrap() };
    pc.receive_marked(MarkedPeer::at_ingress(pc.line, push.forward(&phone.own)), AT + 1);
    let view = pc.view(AT + 1).unwrap();
    let summary = pc.device.steering_presentation(Some(&view), AT + 1, &auth).0.expect("a summary ahead of the Full");
    assert_eq!(summary.over_full(&view), SummaryOverFull::SameEntry);
    assert_eq!(pc.device.fresh_can_set_volume(AT + 1, &auth), Some(true), "the pushed state's word on the volume");
    paused.can_set_volume = false;
    paused.against.at.generation += 1;
    let push = ToPeer { to: pc.own.place, nonce: nonce(42), kind: PeerKind::State, number: None, payload: paused.payload().unwrap() };
    pc.receive_marked(MarkedPeer::at_ingress(pc.line, push.forward(&phone.own)), AT + 2);
    assert_eq!(pc.device.fresh_can_set_volume(AT + 2, &auth), Some(false), "the newest word counts");
    assert_eq!(pc.device.fresh_can_set_volume(AT + 2 + FRESH_MS, &auth), None, "and only while fresh");
}
