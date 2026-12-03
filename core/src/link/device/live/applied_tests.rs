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
fn c44_malformed_or_unoffered_confirmation_has_no_presentation_effect() {
    for extension in [json!({"mask": 3, "sample": 1}), json!({"mask": 1, "sample": "wrong"}), Value::Null] {
        let (mut controller, mut target) = selected_pair();
        let look = full(&mut controller, &target, NOW, 41);
        assert_eq!(body(&look)["applied_v1"], 1);
        let reply = take_send(&mut target.receive(&controller.own, look, NOW + 1));
        let invalid = change_body(reply, |value| {
            if extension.is_null() {
                value["at"] = json!(false);
            } else {
                value["applied"] = extension;
            }
        });
        controller.receive(&target.own, invalid, NOW + 2);
        assert!(controller.view(NOW + 2).is_none());
        let _ = controller.poll(NOW + WAIT_MS + 1);
        let look = full(&mut controller, &target, NOW + WAIT_MS + 2, 42);
        assert!(body(&look).get("applied_v1").is_none());
    }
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
fn c44_full_renews_the_lease_and_expired_serving_returns_legacy_bytes() {
    let (mut controller, mut target) = confirmed_pair();
    let renewed = full(&mut controller, &target, NOW + 5_000, 44);
    assert_eq!(body(&renewed)["applied_v1"], 1);
    let reply = take_send(&mut target.receive(&controller.own, renewed, NOW + 5_001));
    controller.receive(&target.own, reply, NOW + 5_002);
    let before_expiry = volume_answer(&mut controller, &mut target, 0.3, NOW + 10_500);
    assert_eq!(body(&before_expiry)["state"]["applied"]["volume"], 0.3);
    controller.receive(&target.own, before_expiry, NOW + 10_502);
    let after_expiry = volume_answer(&mut controller, &mut target, 0.2, NOW + 15_002);
    assert!(body(&after_expiry)["state"].get("applied").is_none());
}
