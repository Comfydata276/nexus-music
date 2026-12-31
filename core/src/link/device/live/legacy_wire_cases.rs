//! Compare peer frames from C48 with frames captured by running the same scenarios
//! on 5680c59. See legacy_wire_fixture.md for provenance and regeneration.
use super::*;
use crate::nexus::line::ClientFrame;

const CAPTURE: bool = false;
const BASELINE: &str = include_str!("legacy_wire_5680c59.tsv");

fn address(node: &Node) -> LivePeer {
    LivePeer { line: LINE, place: node.own.place, device: node.me() }
}

fn configure(subject: &mut Node, steer_volume: bool, upgraded: bool) {
    if steer_volume {
        subject.device.enable_volume_steps();
    }
    // BEGIN C48 ADAPTER
    if upgraded {
        subject.device.enable_applied_song();
        subject.device.enable_applied_sound();
        subject.device.enable_applied_list();
        subject.device.enable_applied_mute();
        subject.player.applied_source = Some(SourceList::Downloads);
    }
    // END C48 ADAPTER
}

fn add_source(command: Command) -> Command {
    // BEGIN C48 ADAPTER
    let mut command = command;
    if let Command::Adopt(adopt) | Command::PlayThis(adopt) = &mut command {
        adopt.list = Some(SourceList::Downloads);
    }
    // END C48 ADAPTER
    command
}

fn compare_or_capture(capture: &[(String, String)]) {
    if CAPTURE {
        for (case, frame) in capture {
            println!("WIRE\t{case}\t{frame}");
        }
        return;
    }
    let expected: Vec<_> = BASELINE.lines().map(|entry| entry.split_once('\t').unwrap()).collect();
    assert_eq!(capture.len(), expected.len(), "number of fixture rows");
    for ((case, bytes), (expected_case, expected_bytes)) in capture.iter().zip(expected) {
        assert_eq!(case, expected_case);
        // One-host mode has since gained two numbers: a state's clock and a press's time.
        // Nothing else of these frames may differ, and a steering frame not at all.
        if case.starts_with("one-host/") {
            assert_eq!(&without(&without(bytes, "clock"), "until"), expected_bytes, "{case}");
        } else {
            assert_eq!(bytes, expected_bytes, "{case}");
        }
    }
}

/// The frame's text without the number `member`, wherever an object says it.
fn without(frame: &str, member: &str) -> String {
    let key = format!("\"{member}\":");
    let mut left = frame.to_owned();
    while let Some(at) = left.find(&key) {
        let digits = left[at + key.len()..].bytes().take_while(u8::is_ascii_digit).count();
        assert!(digits > 0, "{member} is a number: {frame}");
        let end = at + key.len() + digits;
        if left[end..].starts_with(',') {
            left.replace_range(at..=end, "");
        } else {
            left.replace_range(at.saturating_sub(1)..end, "");
        }
    }
    left
}

// BEGIN C48 ADAPTER
/// The two numbers one-host mode has gained are really there, and only where they belong.
#[test]
fn one_host_frames_say_the_clock_and_a_press_s_time() {
    let (mut reader, mut target) = fresh_pair(Mode::OneHost, false, false, false);
    let mut capture = Vec::new();
    exchange_look(&mut capture, "look", &mut reader, &mut target, Want::Full, 10, NOW, false);
    let ask = LiveAsk::Do { command: Command::Next, against: target.against() };
    let (_, staged) = reader.turn(NOW + 10, |device, turn|
        device.stage(address(&target), ask, nonce(31), Purpose::Command("Remote".into()), turn).unwrap());
    keep(&mut capture, "press", staged.as_ref().unwrap());
    let said: Vec<_> = capture.iter().map(|(case, frame)| (case.as_str(),
        frame.contains(&format!("\"clock\":{NOW}")), frame.contains(&format!("\"until\":{}", NOW + 10 + WAIT_MS)))).collect();
    assert_eq!(said, [("look/ask", false, false), ("look/answer", true, false), ("press", false, true)]);
}
// END C48 ADAPTER

fn keep(capture: &mut Vec<(String, String)>, case: &str, effect: &LiveEffect) -> ToPeer {
    let LiveEffect::Send { peer, .. } = effect else { panic!("{case}: {effect:?}") };
    capture.push((case.into(), serde_json::to_string(&ClientFrame::Peer(peer.clone())).unwrap()));
    peer.clone()
}

fn repeat_ask(receiver: &mut Node, from: &line::Place, ask: ToPeer, now: u64) -> Vec<LiveEffect> {
    receiver.receive_at(from, LiveEffect::Send { line: LINE, peer: ask, until_ms: None }, now)
}

fn exchange_look(
    capture: &mut Vec<(String, String)>, case: &str, reader: &mut Node, target: &mut Node,
    want: Want, request_nonce: u8, now: u64, initial: bool,
) {
    let ask = reader.turn(now, |device, turn| device.ask(address(target), LiveAsk::Look(want), nonce(request_nonce), turn)).unwrap();
    if !initial {
        keep(capture, &format!("{case}/ask"), &ask);
    }
    let reply = take_send(&mut target.receive_at(&reader.own, ask, now));
    keep(capture, &format!("{case}/answer"), &reply);
    reader.receive_at(&target.own, reply, now);
}

fn fresh_pair(mode: Mode, swapped: bool, legacy_volume: bool, upgraded_reader: bool) -> (Node, Node) {
    let (reader_place, target_place) = if swapped { (phone(), pc()) } else { (pc(), phone()) };
    let mut reader = Node::new(&reader_place, vec![target_place.clone()], mode);
    let mut target = Node::new(&target_place, vec![reader_place], mode);
    configure(&mut reader, legacy_volume, upgraded_reader);
    configure(&mut target, legacy_volume, !upgraded_reader);
    if matches!(mode, Mode::OneHost) {
        let act = target.host_here();
        reader.word(Some((target.me(), act)), 0);
    } else {
        assert!(reader.turn(NOW, |device, turn| device.steer(address(&target), turn)));
    }
    (reader, target)
}

fn take_queue(
    capture: &mut Vec<(String, String)>, case: &str, reader: &mut Node, target: &mut Node,
) {
    target.player.sound();
    let ask = take_send(&mut reader.turn(NOW + 10, |device, turn| device.play_here(nonce(20), turn)));
    let original = keep(capture, &format!("{case}/handed/ask"), &ask);
    let reply = take_send(&mut target.receive_at(&reader.own, ask, NOW + 11));
    keep(capture, &format!("{case}/handed/answer"), &reply);
    let duplicate = take_send(&mut repeat_ask(target, &reader.own, original, NOW + 12));
    keep(capture, &format!("{case}/handed/cached"), &duplicate);
    let loads = reader.receive_at(&target.own, reply, NOW + 13);
    let id = loads.iter().find_map(|effect| match effect {
        LiveEffect::LoadPull { id, .. } => Some(*id),
        _ => None,
    }).unwrap_or_else(|| panic!("{case}: handed queue is loadable: {loads:?}"));
    let effects = reader.turn(NOW + 14, |device, turn| device.finish_pull(id, &LibraryHere, turn));
    assert!(sends(&effects).is_empty());
}

fn commands(mode: Mode, legacy_volume: bool) -> Vec<(&'static str, Command)> {
    let adopt = Adopt::fitted(&["hill".into(), "bay".into()], 0, 1, 12.0, "Evening").unwrap().0;
    let mut cases = vec![
        ("play", Command::Play), ("pause", Command::Pause), ("next", Command::Next),
        ("previous", Command::Previous), ("seek", Command::Seek { to: 42.0 }),
        ("volume", Command::Volume { to: 0.5 }), ("volume_already_so", Command::Volume { to: 0.75 }),
        ("jump", Command::Jump { at: 0, id: "bay".into() }),
        ("move", Command::Move { from: 0, to: 1, queued: false, id: "bay".into() }),
        ("remove", Command::Remove { at: 0, id: "bay".into() }), ("clear", Command::Clear { queued: false }),
        ("shuffle", Command::Shuffle { on: true }), ("repeat", Command::Repeat { mode: 1 }),
        ("add", Command::Add { ids: vec!["hill".into()], next: false }),
        ("adopt", Command::Adopt(adopt.clone())), ("moved", Command::Moved),
        ("already_so", if matches!(mode, Mode::OneHost) { Command::Play } else { Command::Pause }),
        ("cannot", Command::Pause), ("changed", Command::Next), ("lookup_busy", Command::Next),
    ];
    if matches!(mode, Mode::OneHost) {
        cases.extend([
            ("play_this", Command::PlayThis(adopt.clone())),
            ("adopt_paused", Command::AdoptPaused(adopt)),
            ("start", Command::Start), ("empty_start", Command::Start),
            ("not_host", Command::Next),
        ]);
    } else if legacy_volume {
        cases.push(("volume_step", Command::VolumeStep { count: -1 }));
    }
    cases
}

fn exchange_command(
    capture: &mut Vec<(String, String)>, case: &str, label: &str, command: Command,
    mut reader: Node, mut target: Node, mode: Mode,
) {
    let one_host = matches!(mode, Mode::OneHost);
    let name = format!("{case}/{label}");
    exchange_look(capture, &format!("{name}/prime"), &mut reader, &mut target, Want::Full, 30, NOW, true);
    if one_host {
        match label {
            "adopt" | "adopt_paused" => target.word(Some((reader.me(), Act::new(42).unwrap())), 0),
            "start" | "empty_start" => target.word(None, 0),
            "not_host" => target.word(Some((reader.me(), Act::new(42).unwrap())), 0),
            _ => {}
        }
        target.player.empty = label == "empty_start";
    }
    if label == "play" {
        target.player.facts.playing = false;
        target.player.facts.sounding_queue = None;
    } else if matches!(label, "cannot" | "moved") {
        target.player.sound();
        target.player.refuse_stop = label == "cannot";
    }
    let mut against = target.against();
    if label == "changed" {
        against.queue_number += 1;
    }
    let purpose = match &command {
        Command::Add { .. } => Purpose::Add { name: "Remote".into(), requested: 1, sent: 1 },
        _ => Purpose::Command("Remote".into()),
    };
    let ask = LiveAsk::Do { command: add_source(command), against };
    let (_, staged) = reader.turn(NOW + 10, |device, turn| device.stage(address(&target), ask, nonce(31), purpose, turn).unwrap());
    let repeat = keep(capture, &format!("{name}/ask"), staged.as_ref().unwrap());
    let mut effects = target.receive_at(&reader.own, staged.unwrap(), NOW + 11);
    if let Some(id) = effects.iter().find_map(|effect| match effect {
        LiveEffect::Work { id, .. } => Some(*id),
        _ => None,
    }) {
        effects = target.turn(NOW + 12, |device, turn| if label == "lookup_busy" {
            device.lookup_busy(id, turn)
        } else {
            device.finish(id, &LibraryHere, &[], turn)
        });
        if !one_host && label == "adopt" {
            assert!(sends(&effects).is_empty());
            target.player.sound();
            effects = target.turn(NOW + 13, |device, turn| device.poll(Some(nonce(32)), turn));
        }
        if !one_host && label == "moved" {
            let mark = effects.into_iter().find_map(|effect| match effect {
                LiveEffect::WriteMark(mark) => Some(mark),
                _ => None,
            }).unwrap();
            let marked = target.turn(NOW + 13, |device, turn| device.mark_finished(mark, MarkResult::Written, turn));
            let key = marked.into_iter().find_map(|effect| match effect {
                LiveEffect::PauseMarked(key) => Some(key),
                _ => None,
            }).unwrap();
            effects = target.turn(NOW + 14, |device, turn| device.pause_marked(key, turn));
        }
    }
    let reply = take_send(&mut effects);
    assert!(sends(&effects).is_empty(), "{case}/{label}");
    let packet = keep(capture, &format!("{name}/answer"), &reply);
    let (answer, state) = LiveAnswer::read_with_state(&packet.payload).expect(&name);
    if case.starts_with("steer-mask17/") && matches!(label, "volume" | "volume_already_so" | "volume_step") {
        let expected = if label == "volume_already_so" { LiveAnswer::AlreadySo } else { LiveAnswer::Changed };
        assert_eq!(answer, expected, "{name}");
        assert!(matches!(state.and_then(|state| state.applied),
            Some(AppliedState::Volume { volume, .. }) if volume == target.player.volume), "{name}");
    }
    reader.receive_at(&target.own, reply, NOW + 14);
    let cached = take_send(&mut repeat_ask(&mut target, &reader.own, repeat, NOW + 15));
    keep(capture, &format!("{name}/cached"), &cached);
}

#[test]
fn c48_compares_every_legacy_peer_frame_with_5680c59() {
    let mut capture = Vec::new();
    for (mode, mode_name, volume) in [(Mode::OneHost, "one-host", false), (Mode::Steer, "steer", false), (Mode::Steer, "steer-mask17", true)] {
        for (swapped, upgraded_reader, role) in [(false, true, "controller"), (true, false, "target")] {
            let case = format!("{mode_name}/{role}");
            let (mut reader, mut target) = fresh_pair(mode, swapped, volume, upgraded_reader);
            exchange_look(&mut capture, &format!("{case}/first-full"), &mut reader, &mut target, Want::Full, 10, NOW, true);
            for (want, label, n, at) in [(Want::Brief, "brief", 11, NOW + 1), (Want::Full, "later-full", 12, NOW + 2)] {
                exchange_look(&mut capture, &format!("{case}/{label}"), &mut reader, &mut target, want, n, at, false);
            }
            target.player.facts.playing = false;
            target.player.facts.sounding_queue = None;
            for (want, label) in [(Want::Brief, "silent-notice"), (Want::Full, "silent-full-notice")] {
                let notice = target.turn(NOW + 4, |device, turn| device.publish(address(&reader), nonce(14), want, turn)).unwrap();
                keep(&mut capture, &format!("{case}/{label}"), &notice);
            }
            // BEGIN C48 ADAPTER
            assert!(target.turn(NOW + 5, |device, turn| device.publish_sound(|| Some(nonce(15)), &[], turn)).is_empty());
            // END C48 ADAPTER
            take_queue(&mut capture, &case, &mut reader, &mut target);
            for (name, command) in commands(mode, volume) {
                let (reader, target) = fresh_pair(mode, swapped, volume, upgraded_reader);
                exchange_command(&mut capture, &case, name, command, reader, target, mode);
            }
        }
    }
    // A wire word can be emitted by several paths, including a bare refusal after a bad
    // ask. Pin every answer discriminant, including the less usual refusal reasons.
    let target = LivePeer { line: LINE, place: phone().place, device: phone().device };
    let id = AskId { peer: target, nonce: nonce(44), number: RequestId::new(44).unwrap() };
    for reply in [
        LiveAnswer::Changed, LiveAnswer::Done, LiveAnswer::AlreadySo, LiveAnswer::Added(1),
        LiveAnswer::Refused(Why::Changed), LiveAnswer::Refused(Why::Busy), LiveAnswer::Refused(Why::Late),
        LiveAnswer::Refused(Why::Invalid), LiveAnswer::Refused(Why::Cannot), LiveAnswer::Refused(Why::Nothing),
        LiveAnswer::Refused(Why::NotHost), LiveAnswer::Refused(Why::Empty),
    ] {
        keep(&mut capture, &format!("answer-word/{reply:?}"), &answer_to(id, reply.payload().unwrap()));
    }
    compare_or_capture(&capture);
}

/// PLAY-ANY-START: every command of a device from before it is read as it was, and written the
/// same again: none of them says that any song of its list will do.
#[test]
fn without_any_start_every_command_is_as_it_was() {
    let mut starts = 0;
    for (case, frame) in BASELINE.lines().map(|entry| entry.split_once('\t').unwrap()).filter(|(case, _)| case.ends_with("/ask")) {
        let frame: serde_json::Value = serde_json::from_str(frame).unwrap();
        let said = &frame["peer"]["payload"];
        if said["t"] != "do" {
            continue;
        }
        let (ask, speaks) = LiveAsk::read(&line::Payload::read(said.to_string().as_bytes()).unwrap()).unwrap_or_else(|| panic!("{case}: {said}"));
        if let LiveAsk::Do { command: Command::PlayThis(adopt) | Command::Adopt(adopt) | Command::AdoptPaused(adopt), .. } = &ask {
            assert!(!adopt.any_start, "{case}");
            starts += 1;
        }
        let again = ask.payload_for_peer(speaks, 0, true).unwrap();
        assert_eq!(String::from_utf8_lossy(again.bytes()), said.to_string(), "{case}");
    }
    assert_eq!(starts, 10, "the lists among them");
}
