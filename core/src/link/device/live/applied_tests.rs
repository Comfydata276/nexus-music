use super::*;
use serde_json::{Value, json};

fn body(effect: &LiveEffect) -> Value {
    let LiveEffect::Send { peer, .. } = effect else { panic!("expected wire send") };
    serde_json::from_slice(peer.payload.bytes()).unwrap()
}

fn change_body(effect: LiveEffect, change: impl FnOnce(&mut Value)) -> LiveEffect {
    let mut value = body(&effect);
    change(&mut value);
    let LiveEffect::Send { line, mut peer } = effect else { unreachable!() };
    peer.payload = Payload::read(value.to_string().as_bytes()).unwrap();
    LiveEffect::Send { line, peer }
}

fn selected_pair() -> (Node, Node) {
    let (mut controller, mut target) = pair();
    controller.device.enable_applied_volume();
    target.device.enable_applied_volume();
    let selected = peer(controller.line, &target.own);
    controller.turn(NOW, |device, turn| assert!(device.steer(selected, turn)));
    (controller, target)
}

fn full(controller: &mut Node, target: &Node, at: u64, key: u8) -> LiveEffect {
    let selected = peer(controller.line, &target.own);
    controller.turn(at, |device, turn| device.ask(selected, LiveAsk::Look(Want::Full), nonce(key), turn)).unwrap()
}

fn confirmed_pair() -> (Node, Node) {
    let (mut controller, mut target) = selected_pair();
    let look = full(&mut controller, &target, NOW, 41);
    assert_eq!(body(&look)["applied_v1"], 1);
    let reply = take_send(&mut target.receive(&controller.own, look, NOW + 1));
    assert_eq!(body(&reply)["applied"]["mask"], 1);
    controller.receive(&target.own, reply, NOW + 2);
    (controller, target)
}

fn volume(controller: &Node, at: u64) -> f64 {
    controller.view(at).unwrap().player.full.volume
}

fn volume_answer(controller: &mut Node, target: &mut Node, to: f64, at: u64) -> LiveEffect {
    let press = take_send(&mut controller.turn(at, |device, turn| device.press(None, Press::Volume(to), nonce(43), turn)));
    let incoming = target.receive(&controller.own, press, at);
    let work = work(&incoming);
    take_send(&mut target.finish(work, at + 1))
}

#[test]
fn c44_one_probe_for_a_released_place_then_probe_its_replacement() {
    let (mut controller, mut target) = selected_pair();
    let look = full(&mut controller, &target, NOW, 41);
    assert_eq!(body(&look)["applied_v1"], 1);
    assert_eq!(body(&look).to_string().len(), 52);
    let reply = take_send(&mut target.receive(&controller.own, look, NOW + 1));
    let legacy = change_body(reply, |value| { value.as_object_mut().unwrap().remove("applied"); });
    controller.receive(&target.own, legacy, NOW + 2);
    let next = full(&mut controller, &target, NOW + LOOK_EVERY_MS, 42);
    assert_eq!(body(&next), json!({"speaks": 2, "t": "look", "want": "full"}));
    target.own.place = PlaceId::from_bytes([35; 16]);
    let roster = ready(&controller.own, vec![target.own.clone()]).places;
    controller.device.places(controller.line, roster, NOW + LOOK_EVERY_MS + 1);
    let selected = peer(controller.line, &target.own);
    controller.turn(NOW + LOOK_EVERY_MS + 2, |device, turn| assert!(device.steer(selected, turn)));
    let replacement = full(&mut controller, &target, NOW + LOOK_EVERY_MS + 3, 43);
    assert_eq!(body(&replacement)["applied_v1"], 1);
}

#[test]
fn c44_malformed_full_has_no_player_state() {
    let (mut controller, mut target) = selected_pair();
    let look = full(&mut controller, &target, NOW, 41);
    let reply = take_send(&mut target.receive(&controller.own, look, NOW + 1));
    let invalid = change_body(reply, |value| value["at"] = json!(false));
    controller.receive(&target.own, invalid, NOW + 2);
    assert!(controller.view(NOW + 2).is_none());
}

#[test]
fn c44_volume_uses_changed_and_already_so_readbacks_before_a_full() {
    for (requested, measured, word) in [(0.3, 0.25, "changed"), (0.74, 0.75, "already_so")] {
        let (mut controller, mut target) = confirmed_pair();
        target.player.quantize_volume = true;
        let answer = volume_answer(&mut controller, &mut target, requested, NOW + 10);
        assert_eq!(volume(&controller, NOW + 10), 0.75);
        assert_eq!(body(&answer)[word], true);
        assert_eq!(body(&answer)["state"]["applied"]["volume"], measured);
        let effects = controller.receive(&target.own, answer, NOW + 12);
        assert!(effects.iter().any(|effect| matches!(effect, LiveEffect::VolumeApplied { id, level }
            if id.nonce == nonce(43) && id.peer == peer(controller.line, &target.own) && *level == measured)));
        assert_eq!(volume(&controller, NOW + 12), target.player.volume);
    }
}

#[test]
fn c44_duplicate_and_wrong_request_or_nonce_can_never_move_the_slider() {
    let (mut controller, mut target) = confirmed_pair();
    let other = place(3, "Spare");
    let roster = ready(&controller.own, vec![target.own.clone(), other.clone()]).places;
    controller.device.places(controller.line, roster, NOW + 3);
    let receipt = volume_answer(&mut controller, &mut target, 0.3, NOW + 10);
    let (line, mut frame) = sent(receipt);
    assert_eq!(serde_json::from_slice::<Value>(frame.payload.bytes()).unwrap()["state"]["applied"]["volume"], 0.3);
    let original = frame.clone();
    frame.number = Some(request(original.number.unwrap().get() + 1));
    assert!(controller.receive(&target.own, LiveEffect::Send { line, peer: frame }, NOW + 12).is_empty());
    let mut frame = original.clone();
    frame.nonce = nonce(77);
    assert!(controller.receive(&target.own, LiveEffect::Send { line, peer: frame }, NOW + 13).is_empty());
    assert!(controller.receive(&other, LiveEffect::Send { line, peer: original.clone() }, NOW + 13).is_empty());
    assert_eq!(volume(&controller, NOW + 13), 0.75);
    controller.receive(&target.own, LiveEffect::Send { line, peer: original.clone() }, NOW + 14);
    assert_eq!(volume(&controller, NOW + 14), 0.3);
    let duplicate = change_body(LiveEffect::Send { line, peer: original }, |value| value["state"]["applied"]["volume"] = json!(0.1));
    assert!(controller.receive(&target.own, duplicate, NOW + 15).is_empty());
    assert_eq!(volume(&controller, NOW + 15), 0.3);
}

#[test]
fn c44_late_or_previous_line_receipt_cannot_move_the_slider() {
    for replace_line in [false, true] {
        let (mut controller, mut target) = confirmed_pair();
        let receipt = volume_answer(&mut controller, &mut target, 0.3, NOW + 10);
        assert_eq!(body(&receipt)["state"]["applied"]["volume"], 0.3);
        let (_, frame) = sent(receipt);
        let stale = MarkedPeer::at_ingress(controller.line, frame.forward(&target.own));
        let at = if replace_line {
            let at = NOW + 12;
            controller.line = NEW_LINE;
            controller.device.ready(NEW_LINE, ready(&controller.own, vec![target.own.clone()]), at);
            at
        } else {
            NOW + 10 + WAIT_MS
        };
        let effects = controller.receive_marked(stale, at);
        assert!(effects.iter().all(|effect| !matches!(effect, LiveEffect::Answered { .. })));
        assert!(controller.view(at).is_none_or(|view| view.player.full.volume == 0.75));
    }
}

#[test]
fn c44_newer_target_sample_wins_over_a_held_receipt() {
    let (mut controller, mut target) = confirmed_pair();
    let old = volume_answer(&mut controller, &mut target, 0.3, NOW + 10);
    assert_eq!(body(&old)["state"]["applied"]["volume"], 0.3);
    target.player.volume = 0.6;
    let look = full(&mut controller, &target, NOW + 12, 44);
    let newer = take_send(&mut target.receive(&controller.own, look, NOW + 13));
    controller.receive(&target.own, newer, NOW + 14);
    assert_eq!(volume(&controller, NOW + 14), 0.6);
    let effects = controller.receive(&target.own, old, NOW + 15);
    assert!(effects.iter().all(|effect| !matches!(effect, LiveEffect::VolumeApplied { .. })));
    assert_eq!(volume(&controller, NOW + 15), 0.6);
}

#[test]
fn c44_newer_volume_notice_wins_over_a_held_receipt_of_the_same_generation() {
    let (mut controller, mut target) = confirmed_pair();
    let old = volume_answer(&mut controller, &mut target, 0.3, NOW + 10);
    target.player.volume = 0.6;
    let receiver = peer(target.line, &controller.own);
    let newer = target.turn(NOW + 12, |device, turn| device.publish(receiver, nonce(49), Want::Brief, turn)).unwrap();
    assert_eq!(body(&old)["state"]["at"], body(&newer)["at"]);
    controller.receive(&target.own, newer, NOW + 13);
    assert_eq!(volume(&controller, NOW + 13), 0.6);
    let effects = controller.receive(&target.own, old, NOW + 14);
    assert!(effects.iter().all(|effect| !matches!(effect, LiveEffect::VolumeApplied { .. })));
    assert_eq!(volume(&controller, NOW + 14), 0.6);
}

#[test]
fn c44_refused_and_unknown_volume_keep_the_confirmed_level() {
    for refuse in [false, true] {
        let (mut controller, mut target) = confirmed_pair();
        let press = take_send(&mut controller.turn(NOW + 10, |device, turn| device.press(None, Press::Volume(0.3), nonce(43), turn)));
        assert_eq!(volume(&controller, NOW + 10), 0.75);
        let effects = if refuse {
            target.player.facts.can_set_volume = false;
            let refusal = take_send(&mut target.receive(&controller.own, press, NOW + 11));
            assert_eq!(body(&refusal), json!({"refused": "cannot"}));
            controller.receive(&target.own, refusal, NOW + 12)
        } else {
            controller.poll(NOW + 10 + WAIT_MS)
        };
        assert!(effects.iter().any(|effect| matches!(effect, LiveEffect::Answered { id, answer: Some(LiveAnswer::Refused(Why::Cannot)) }
            | LiveEffect::Unknown(id) if id.nonce == nonce(43))));
        assert!(effects.iter().all(|effect| !matches!(effect, LiveEffect::VolumeApplied { .. })));
        assert_eq!(volume(&controller, NOW + 10 + WAIT_MS), 0.75);
    }
}

#[test]
fn c44_r2_late_legacy_full_is_classification_even_after_slot_expires() {
    let (mut controller, mut target) = selected_pair();
    let look = full(&mut controller, &target, NOW, 41);
    let answer = take_send(&mut target.receive(&controller.own, look, NOW + 1));
    let legacy = change_body(answer, |value| { value.as_object_mut().unwrap().remove("applied"); });
    controller.poll(NOW + WAIT_MS);
    controller.receive(&target.own, legacy, NOW + WAIT_MS + 1);
    assert!(controller.view(NOW + WAIT_MS + 1).is_none());
    let subsequent = full(&mut controller, &target, NOW + WAIT_MS + 2, 42);
    assert_eq!(body(&subsequent), json!({"speaks": 2, "t": "look", "want": "full"}));
}

#[test]
fn c44_r2_confirmation_survives_a_discarded_full_slot() {
    let (mut controller, mut target) = selected_pair();
    let look = full(&mut controller, &target, NOW, 41);
    let answer = take_send(&mut target.receive(&controller.own, look, NOW + 1));
    let selected = peer(controller.line, &target.own);
    let (peer, outcomes) = controller.device.peer_with_outcomes(selected).unwrap();
    peer.discard_obsolete_look(outcomes);
    controller.receive(&target.own, answer, NOW + 2);
    assert!(controller.view(NOW + 2).is_none());
    let subsequent = full(&mut controller, &target, NOW + 3, 42);
    assert!(body(&subsequent).get("applied_v1").is_none());
    let reply = take_send(&mut target.receive(&controller.own, subsequent, NOW + 4));
    controller.receive(&target.own, reply, NOW + 5);
    let receipt = volume_answer(&mut controller, &mut target, 0.3, NOW + 11_000);
    assert_eq!(body(&receipt)["state"]["applied"]["volume"], 0.3);
    controller.receive(&target.own, receipt, NOW + 11_002);
    assert_eq!(volume(&controller, NOW + 11_002), 0.3);
}

#[test]
fn c44_r2_bad_extension_leaves_the_full_available_immediately() {
    for extension in [json!({"mask": 2, "sample": 1}), json!({"mask": 1, "sample": "wrong"})] {
        let (mut controller, mut target) = selected_pair();
        let look = full(&mut controller, &target, NOW, 41);
        let answer = take_send(&mut target.receive(&controller.own, look, NOW + 1));
        controller.receive(&target.own, change_body(answer, |value| value["applied"] = extension), NOW + 2);
        assert_eq!(volume(&controller, NOW + 2), 0.75);
        let subsequent = full(&mut controller, &target, NOW + 3, 42);
        assert!(body(&subsequent).get("applied_v1").is_none());
    }
}

#[test]
fn c44_r2_future_fields_and_unknown_bits_do_not_prevent_confirmation() {
    let (mut controller, mut target) = selected_pair();
    let look = full(&mut controller, &target, NOW, 41);
    let answer = take_send(&mut target.receive(&controller.own, look, NOW + 1));
    let future = change_body(answer, |value| {
        value["applied"]["mask"] = json!(9);
        value["applied"]["song"] = json!("amber-ladder");
    });
    controller.receive(&target.own, future, NOW + 2);
    assert_eq!(volume(&controller, NOW + 2), 0.75);
    let answer = volume_answer(&mut controller, &mut target, 0.3, NOW + 10);
    let effects = controller.receive(&target.own, answer, NOW + 12);
    assert!(effects.iter().any(|effect| matches!(effect, LiveEffect::VolumeApplied { level, .. } if *level == 0.3)));
}

#[test]
fn c44_r2_sampled_volume_receipt_wins_even_when_a_later_request_sampled_first() {
    let (mut controller, mut target) = confirmed_pair();
    target.player.quantize_volume = true;
    let press = take_send(&mut controller.turn(NOW + 10, |device, turn| device.press(None, Press::Volume(0.74), nonce(43), turn)));
    let incoming = target.receive(&controller.own, press, NOW + 10);
    let look = full(&mut controller, &target, NOW + 11, 44);
    let reading = take_send(&mut target.receive(&controller.own, look, NOW + 12));
    let answer = take_send(&mut target.finish(work(&incoming), NOW + 13));
    controller.receive(&target.own, reading, NOW + 14);
    let effects = controller.receive(&target.own, answer, NOW + 15);
    assert!(effects.iter().any(|effect| matches!(effect, LiveEffect::VolumeApplied { level, .. } if *level == 0.75)));
}

#[test]
fn c44_r2_relative_step_is_based_on_the_actual_level_at_dispatch() {
    let (mut controller, mut target) = confirmed_pair();
    target.player.quantize_volume = true;
    let first = take_send(&mut controller.turn(NOW + 10, |device, turn| device.step_volume(-1, 0.10, nonce(43), turn)));
    assert!(controller.turn(NOW + 11, |device, turn| device.step_volume(-1, 0.10, nonce(44), turn)).is_empty());
    let incoming = target.receive(&controller.own, first, NOW + 12);
    let answer = take_send(&mut target.finish(work(&incoming), NOW + 13));
    assert_eq!(body(&answer)["already_so"], true);
    let mut effects = controller.receive(&target.own, answer, NOW + 14);
    let next = take_send(&mut effects);
    assert_eq!(body(&next)["with"]["to"], 0.65);
}

#[test]
fn c44_r2_measured_level_remains_available_with_only_a_track_summary() {
    let (mut controller, mut target) = confirmed_pair();
    target.player.sound();
    target.device.rule.moved();
    let look = full(&mut controller, &target, NOW + 4, 50);
    let reply = take_send(&mut target.receive(&controller.own, look, NOW + 5));
    controller.receive(&target.own, reply, NOW + 6);
    let pause = take_send(&mut controller.turn(NOW + 8, |device, turn| device.press(None, Press::Play(false), nonce(51), turn)));
    assert!(controller.turn(NOW + 9, |device, turn| device.press(None, Press::Volume(0.30), nonce(52), turn)).is_empty());
    let incoming = target.receive(&controller.own, pause, NOW + 10);
    let paused = take_send(&mut target.finish(work(&incoming), NOW + 11));
    let staged = take_send(&mut controller.receive(&target.own, paused, NOW + 12));
    let incoming = target.receive(&controller.own, staged, NOW + 13);
    let answer = take_send(&mut target.finish(work(&incoming), NOW + 14));
    controller.receive(&target.own, answer, NOW + 15);
    let auth = |peer, at| controller.authority(peer, at);
    let view = controller.view(NOW + 15);
    assert!(controller.device.steering_presentation(view.as_ref(), NOW + 15, &auth).0.is_some());
    assert_eq!(controller.device.steering_volume(NOW + 15, &auth), Some((0.30, true)));
}

#[test]
fn c44_r2_refusal_drops_dependent_steps() {
    let (mut controller, mut target) = confirmed_pair();
    let first = take_send(&mut controller.turn(NOW + 10, |device, turn| device.step_volume(-1, 0.10, nonce(43), turn)));
    controller.turn(NOW + 11, |device, turn| device.step_volume(-1, 0.10, nonce(44), turn));
    target.player.facts.can_set_volume = false;
    let answer = take_send(&mut target.receive(&controller.own, first, NOW + 12));
    let effects = controller.receive(&target.own, answer, NOW + 13);
    assert!(effects.iter().any(|effect| matches!(effect, LiveEffect::Answered { answer: Some(LiveAnswer::Refused(Why::Cannot)), .. })));
    assert!(!effects.iter().any(|effect| matches!(effect, LiveEffect::Send { .. })));
    assert!(controller.device.take_press_outcomes().iter().any(|effect| matches!(effect,
        LiveEffect::PressRefused { nonce: id, reason: PressRefusalReason::EarlierRefused, .. } if *id == nonce(44))));
}

#[test]
fn c44_r2_legacy_fast_keys_build_on_the_successful_absolute_levels() {
    let (mut controller, mut target) = selected_pair();
    target.device.applied_serial = None;
    target.player.volume = 0.8;
    let look = full(&mut controller, &target, NOW, 41);
    let reply = take_send(&mut target.receive(&controller.own, look, NOW + 1));
    controller.receive(&target.own, reply, NOW + 2);
    let first = take_send(&mut controller.turn(NOW + 10, |device, turn| device.step_volume(-1, 1.0 / 15.0, nonce(43), turn)));
    for key in [44, 45] {
        assert!(controller.turn(NOW + 11, |device, turn| device.step_volume(-1, 1.0 / 15.0, nonce(key), turn)).is_empty());
    }
    let mut current = first;
    for (index, level) in [11.0 / 15.0, 10.0 / 15.0, 0.6].into_iter().enumerate() {
        assert!((body(&current)["with"]["to"].as_f64().unwrap() - level).abs() < 1e-9);
        let at = NOW + 12 + index as u64 * 3;
        let incoming = target.receive(&controller.own, current, at);
        let answer = take_send(&mut target.finish(work(&incoming), at + 1));
        let mut effects = controller.receive(&target.own, answer, at + 2);
        if index == 2 {
            break;
        }
        current = take_send(&mut effects);
    }
    assert!((target.player.volume - 0.6).abs() < 1e-9);
}

#[test]
fn c44_r2_target_slider_replaces_steps_behind_its_newer_sample() {
    let (mut controller, mut target) = confirmed_pair();
    let first = take_send(&mut controller.turn(NOW + 10, |device, turn| device.step_volume(-1, 0.10, nonce(43), turn)));
    controller.turn(NOW + 11, |device, turn| device.step_volume(-1, 0.10, nonce(44), turn));
    let incoming = target.receive(&controller.own, first, NOW + 12);
    let old_receipt = take_send(&mut target.finish(work(&incoming), NOW + 13));
    target.player.volume = 0.4;
    target.device.rule.moved();
    let recipient = peer(target.line, &controller.own);
    let notice = target.turn(NOW + 14, |device, turn| device.publish(recipient, nonce(53), Want::Brief, turn)).unwrap();
    controller.receive(&target.own, notice, NOW + 15);
    let effects = controller.receive(&target.own, old_receipt, NOW + 16);
    assert!(!effects.iter().any(|effect| matches!(effect, LiveEffect::Send { .. })));
    assert!(controller.device.take_press_outcomes().iter().any(|effect| matches!(effect,
        LiveEffect::PressRefused { nonce: id, reason: PressRefusalReason::Superseded, .. } if *id == nonce(44))));
    let look = full(&mut controller, &target, NOW + 17, 54);
    let reply = take_send(&mut target.receive(&controller.own, look, NOW + 18));
    controller.receive(&target.own, reply, NOW + 19);
    let fresh = take_send(&mut controller.turn(NOW + 20, |device, turn| device.step_volume(-1, 0.10, nonce(45), turn)));
    assert!((body(&fresh)["with"]["to"].as_f64().unwrap() - 0.3).abs() < 1e-9);
}

#[test]
fn c44_released_frame_fixtures() {
    let (mut controller, mut target) = selected_pair();
    let offered = full(&mut controller, &target, NOW, 41);
    let offered = String::from_utf8(sent(offered).1.payload.bytes().to_vec()).unwrap();

    // The second place is a controller that speaks only the released protocol.
    let (mut legacy, _) = pair();
    legacy.player.facts.playing = false;
    target.player.quantize_volume = true;
    let selected = peer(legacy.line, &target.own);
    legacy.turn(NOW, |device, turn| assert!(device.steer(selected, turn)));

    let full_look = full(&mut legacy, &target, NOW, 61);
    let full_reply = take_send(&mut target.receive(&legacy.own, full_look, NOW + 1));
    let (line, frame) = sent(full_reply);
    legacy.receive(&target.own, LiveEffect::Send { line, peer: frame.clone() }, NOW + 2);
    let full_reply = LiveEffect::Send { line, peer: frame };
    let brief_look = legacy.turn(NOW + 2, |device, turn| device.ask(selected, LiveAsk::Look(Want::Brief), nonce(62), turn)).unwrap();
    let brief_reply = take_send(&mut target.receive(&legacy.own, brief_look, NOW + 3));
    fn legacy_command(controller: &line::Place, target: &mut Node, number: u64, level: f64) -> LiveEffect {
        let mut events = target.do_from(controller, number, number as u8, Command::Volume { to: level }, target.against());
        if events.iter().any(|effect| matches!(effect, LiveEffect::Work { .. })) {
            take_send(&mut target.finish(work(&events), NOW + 4))
        } else {
            take_send(&mut events)
        }
    }
    let changed = legacy_command(&legacy.own, &mut target, 1, 0.30);
    let already = legacy_command(&legacy.own, &mut target, 2, 0.26);
    target.player.facts.can_set_volume = false;
    let refused = legacy_command(&legacy.own, &mut target, 3, 0.50);
    let recipient = peer(target.line, &legacy.own);
    let notice = target.turn(NOW + 5, |device, turn| device.publish(recipient, nonce(63), Want::Brief, turn)).unwrap();
    let frames = serde_json::Value::Array(std::iter::once(json!({"name": "offered_full_look", "wire": offered}))
        .chain([
            ("legacy_full", full_reply), ("legacy_brief", brief_reply), ("volume_changed", changed),
            ("volume_already_so", already), ("volume_refused", refused), ("legacy_notice", notice),
        ].into_iter().map(|(name, effect)| json!({"name": name, "wire": std::str::from_utf8(sent(effect).1.payload.bytes()).unwrap()})))
        .collect());
    let fixtures: Value = serde_json::from_str(include_str!("fixtures/c44-released.json")).unwrap();
    assert_eq!(frames, fixtures["frames"]);
    let parses: Vec<Value> = frames.as_array().unwrap().iter().map(|frame| {
        let name = frame["name"].as_str().unwrap();
        let payload = Payload::read(frame["wire"].as_str().unwrap().as_bytes()).unwrap();
        if name == "offered_full_look" {
            let (ask, speaks) = LiveAsk::read(&payload).unwrap();
            assert_eq!(ask, LiveAsk::Look(Want::Full));
            json!({"name": name, "look": "full", "speaks": speaks})
        } else if let Some((answer, state)) = LiveAnswer::read_with_state(&payload) {
            json!({"name": name, "answer": answer, "state": state})
        } else {
            json!({"name": name, "state": LiveState::read(&payload).expect("legacy state")})
        }
    }).collect();
    let releases = fixtures["released"].as_array().unwrap();
    assert_eq!(releases.len(), 2);
    for release in releases {
        assert_eq!(json!(parses), release["parses"], "{}", release["commit"]);
    }
}

#[test]
fn c44_r2_success_without_a_measurement_waits_for_a_new_full() {
    let (mut controller, mut target) = confirmed_pair();
    let first = take_send(&mut controller.turn(NOW + 10, |device, turn| device.step_volume(-1, 0.10, nonce(43), turn)));
    controller.turn(NOW + 11, |device, turn| device.step_volume(-1, 0.10, nonce(44), turn));
    let incoming = target.receive(&controller.own, first, NOW + 12);
    let reply = take_send(&mut target.finish(work(&incoming), NOW + 13));
    let bare = change_body(reply, |value| { value["state"].as_object_mut().unwrap().remove("applied"); });
    let effects = controller.receive(&target.own, bare, NOW + 14);
    assert!(!effects.iter().any(|effect| matches!(effect, LiveEffect::Send { .. } | LiveEffect::VolumeApplied { .. })));
    assert_eq!(volume(&controller, NOW + 14), 0.75);
    let look = full(&mut controller, &target, NOW + 15, 55);
    let reply = take_send(&mut target.receive(&controller.own, look, NOW + 16));
    let next = take_send(&mut controller.receive(&target.own, reply, NOW + 17));
    assert_eq!(body(&next)["with"]["to"], 0.55);
}

#[test]
fn c44_r2_cached_look_and_receipt_reuse_the_original_samples() {
    let (mut controller, mut target) = selected_pair();
    let look = full(&mut controller, &target, NOW, 41);
    let (line, look) = sent(look);
    let original = take_send(&mut target.receive(&controller.own, LiveEffect::Send { line, peer: look.clone() }, NOW + 1));
    let cached = take_send(&mut target.receive(&controller.own, LiveEffect::Send { line, peer: look }, NOW + 2));
    assert_eq!(sent(cached).1.payload.bytes(), sent_bytes(&original));
    controller.receive(&target.own, original, NOW + 3);
    let press = take_send(&mut controller.turn(NOW + 10, |device, turn| device.step_volume(-1, 0.1, nonce(43), turn)));
    let (line, press) = sent(press);
    let incoming = target.receive(&controller.own, LiveEffect::Send { line, peer: press.clone() }, NOW + 11);
    let receipt = take_send(&mut target.finish(work(&incoming), NOW + 12));
    target.player.volume = 0.4;
    let replay = take_send(&mut target.receive(&controller.own, LiveEffect::Send { line, peer: press }, NOW + 13));
    assert_eq!(sent(replay).1.payload.bytes(), sent_bytes(&receipt));
}

fn sent_bytes(effect: &LiveEffect) -> &[u8] {
    let LiveEffect::Send { peer, .. } = effect else { panic!("expected wire send") };
    peer.payload.bytes()
}
