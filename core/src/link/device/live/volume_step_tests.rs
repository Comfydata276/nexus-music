use super::*;
use serde_json::{Value, json};

fn body(effect: &LiveEffect) -> Value {
    let LiveEffect::Send { peer, .. } = effect else { panic!("expected send") };
    serde_json::from_slice(peer.payload.bytes()).unwrap()
}

fn copy_frame(effect: &LiveEffect) -> LiveEffect {
    let LiveEffect::Send { line, peer, until_ms } = effect else { panic!("expected send") };
    LiveEffect::Send { line: *line, peer: peer.clone(), until_ms: *until_ms }
}

fn look(controller: &mut Node, target: &Node, want: Want, key: u8, at: u64) -> LiveEffect {
    let remote = peer(controller.line, &target.own);
    controller.turn(at, |device, turn| device.ask(remote, LiveAsk::Look(want), nonce(key), turn)).unwrap()
}

fn refresh(controller: &mut Node, target: &mut Node, want: Want, key: u8, at: u64) -> Value {
    let read = look(controller, target, want, key, at);
    let body = body(&read);
    let answer = take_send(&mut target.receive(&controller.own, read, at + 1));
    controller.receive(&target.own, answer, at + 2);
    body
}

fn selected_pair(controller_steps: bool, target_steps: bool) -> (Node, Node) {
    let (mut controller, mut target) = pair();
    if controller_steps { controller.device.enable_volume_steps(); }
    if target_steps { target.device.enable_volume_steps(); }
    let remote = peer(controller.line, &target.own);
    controller.turn(NOW, |device, turn| assert!(device.steer(remote, turn)));
    (controller, target)
}

fn capable(node: &Node, now: u64) -> bool {
    node.device.volume_steps_ready(now, &|id, at| node.authority(id, at))
}

fn stepped_pair() -> (Node, Node) {
    let (mut controller, mut target) = selected_pair(true, true);
    let first = refresh(&mut controller, &mut target, Want::Full, 31, NOW);
    assert_eq!(first["applied_v1"], 17);
    assert!(capable(&controller, NOW + 2));
    let next = refresh(&mut controller, &mut target, Want::Full, 32, NOW + 3);
    assert!(next.get("applied_v1").is_none());
    (controller, target)
}

fn key(controller: &mut Node, count: i8, id: u8, at: u64) -> Vec<LiveEffect> {
    controller.turn(at, |device, turn| device.step_volume(count, nonce(id), turn))
}

fn set_here(target: &mut Node, level: f64) {
    target.player.volume = level;
    target.device.rule.moved();
}

fn apply(controller: &Node, target: &mut Node, press: LiveEffect, at: u64) -> LiveEffect {
    let request = target.receive(&controller.own, press, at);
    take_send(&mut target.finish(work(&request), at + 1))
}

fn assert_volume(node: &Node, level: f64) {
    assert!((node.player.volume - level).abs() < 1e-7, "{} != {level}", node.player.volume);
}

fn refused(node: &mut Node, nonce_id: u8, expected: PressRefusalReason) {
    assert!(node.device.take_press_outcomes().iter().any(|effect| matches!(effect,
        LiveEffect::PressRefused { nonce: actual, reason, .. } if *actual == nonce(nonce_id) && *reason == expected)));
}

#[test]
fn c45_released_pairs_never_receive_the_second_probe_or_a_step() {
    for (controller_steps, target_steps) in [(true, false), (false, true)] {
        let (mut controller, mut target) = selected_pair(controller_steps, target_steps);
        let hello = look(&mut controller, &target, Want::Full, 31, NOW);
        let text = body(&hello).to_string();
        if controller_steps {
            assert_eq!(text, r#"{"applied_v1":17,"speaks":2,"t":"look","want":"full"}"#);
        } else {
            assert_eq!(text, r#"{"speaks":2,"t":"look","want":"full"}"#);
        }
        let answer = take_send(&mut target.receive(&controller.own, hello, NOW + 1));
        assert!(body(&answer).get("applied").is_none());
        controller.receive(&target.own, answer, NOW + 2);
        assert_eq!(refresh(&mut controller, &mut target, Want::Full, 32, NOW + 3), json!({"speaks":2,"t":"look","want":"full"}));
        assert!(!capable(&controller, NOW + 5));
        assert!(key(&mut controller, -1, 41, NOW + 6).is_empty());
        refused(&mut controller, 41, PressRefusalReason::RouteUnavailable);
        let absolute = take_send(&mut controller.turn(NOW + 7, |device, turn| device.press(None, Press::Volume(0.65), nonce(42), turn)));
        assert_eq!(body(&absolute)["do"], "volume");
        let reply = apply(&controller, &mut target, absolute, NOW + 8);
        assert!(body(&reply)["state"].get("applied").is_none());
        assert_volume(&target, 0.65);
    }
}

#[test]
fn c45_fresh_press_survives_an_older_held_receipt() {
    let (mut controller, mut target) = stepped_pair();
    let first = take_send(&mut key(&mut controller, -1, 41, NOW + 10));
    let held = apply(&controller, &mut target, first, NOW + 11);
    set_here(&mut target, 0.4);
    refresh(&mut controller, &mut target, Want::Full, 33, NOW + 13);
    assert!(key(&mut controller, -1, 42, NOW + 16).is_empty());
    let fresh = take_send(&mut controller.receive(&target.own, held, NOW + 17));
    apply(&controller, &mut target, fresh, NOW + 18);
    assert_volume(&target, 0.30);
}

#[test]
fn c45_a_target_slider_away_and_back_leaves_the_next_key_live() {
    let (mut controller, mut target) = stepped_pair();
    let first = take_send(&mut key(&mut controller, -1, 41, NOW + 10));
    assert!(key(&mut controller, -1, 42, NOW + 11).is_empty());
    let held = apply(&controller, &mut target, first, NOW + 12);
    set_here(&mut target, 0.90);
    set_here(&mut target, 0.65);
    refresh(&mut controller, &mut target, Want::Full, 33, NOW + 14);
    let next = take_send(&mut controller.receive(&target.own, held, NOW + 17));
    apply(&controller, &mut target, next, NOW + 18);
    assert_volume(&target, 0.55);
}

#[test]
fn c45_no_old_wait_survives_a_new_measured_slider_write() {
    let (mut controller, mut target) = stepped_pair();
    let slider = take_send(&mut controller.turn(NOW + 10, |device, turn| device.press(None, Press::Volume(0.60), nonce(41), turn)));
    let reply = apply(&controller, &mut target, slider, NOW + 11);
    let (line, mut frame) = sent(reply);
    let mut body: Value = serde_json::from_slice(frame.payload.bytes()).unwrap();
    body["state"].as_object_mut().unwrap().remove("applied");
    frame.payload = Payload::read(body.to_string().as_bytes()).unwrap();
    controller.receive(&target.own, LiveEffect::Send { line, peer: frame, until_ms: None }, NOW + 13);
    let second = NOW + 10 + ABSOLUTE_VOLUME_SEND_MS;
    let slider = take_send(&mut controller.turn(second, |device, turn| device.press(None, Press::Volume(0.40), nonce(42), turn)));
    let reply = apply(&controller, &mut target, slider, second + 1);
    controller.receive(&target.own, reply, second + 3);
    let next = take_send(&mut key(&mut controller, 1, 43, second + 4));
    apply(&controller, &mut target, next, second + 5);
    assert_volume(&target, 0.50);
}

#[test]
fn c45_unselected_notice_keeps_the_measurement_and_the_next_step_uses_live_volume() {
    let (mut controller, mut target) = stepped_pair();
    controller.device.let_go();
    set_here(&mut target, 0.30);
    let id = peer(target.line, &controller.own);
    let notice = target.turn(NOW + 10, |device, turn| device.publish(id, nonce(59), Want::Brief, turn)).unwrap();
    controller.receive(&target.own, notice, NOW + 11);
    let from = peer(controller.line, &target.own);
    assert_eq!(controller.device.peer(from).unwrap().applied.level, Some(0.75));
    refresh(&mut controller, &mut target, Want::Brief, 33, NOW + 12);
    let id = peer(controller.line, &target.own);
    controller.turn(NOW + 15, |device, turn| assert!(device.steer(id, turn)));
    let step = take_send(&mut key(&mut controller, -1, 42, NOW + 16));
    apply(&controller, &mut target, step, NOW + 17);
    assert_volume(&target, 0.20);
}

#[test]
fn c45_p46_projected_pause_preserves_the_actual_volume_basis() {
    let (mut controller, mut target) = stepped_pair();
    set_here(&mut target, 0.40);
    target.player.sound();
    target.device.rule.moved();
    refresh(&mut controller, &mut target, Want::Full, 33, NOW + 10);
    let pause = take_send(&mut controller.turn(NOW + 13, |device, turn| device.press(None, Press::Play(false), nonce(41), turn)));
    assert!(key(&mut controller, -1, 42, NOW + 14).is_empty());
    let paused = apply(&controller, &mut target, pause, NOW + 15);
    let next = take_send(&mut controller.receive(&target.own, paused, NOW + 17));
    apply(&controller, &mut target, next, NOW + 18);
    assert_volume(&target, 0.30);
}

#[test]
fn c45_p46_three_fast_keys_each_apply_once_despite_a_delayed_full() {
    let (mut controller, mut target) = stepped_pair();
    let mut step = take_send(&mut key(&mut controller, -1, 41, NOW + 10));
    assert!(key(&mut controller, -1, 42, NOW + 11).is_empty());
    assert!(key(&mut controller, -1, 43, NOW + 12).is_empty());
    let look = look(&mut controller, &target, Want::Full, 33, NOW + 13);
    let delayed = take_send(&mut target.receive(&controller.own, look, NOW + 14));
    let mut ended = Vec::new();
    for index in 0..2u64 {
        let at = NOW + 15 + index * 4;
        let (line, again) = sent(copy_frame(&step));
        let answer = apply(&controller, &mut target, step, at);
        let replay = take_send(&mut target.receive(&controller.own, LiveEffect::Send { line, peer: again, until_ms: None }, at + 2));
        assert_eq!(body(&answer), body(&replay));
        if index == 0 { controller.receive(&target.own, copy_frame(&delayed), at + 2); }
        let mut effects = controller.receive(&target.own, answer, at + 3);
        ended.extend(effects.iter().filter_map(|effect| match effect {
            LiveEffect::Answered { id, answer: Some(LiveAnswer::Changed) } => Some(id.nonce),
            _ => None,
        }));
        assert!(controller.receive(&target.own, replay, at + 3).is_empty());
        if index == 1 { break; }
        step = take_send(&mut effects);
    }
    assert_eq!(ended, (41..44).map(nonce).collect::<Vec<_>>());
    assert_eq!(target.player.applies.len(), 2);
    assert_volume(&target, 0.45);
}

#[test]
fn c45_p46_an_older_refusal_does_not_end_later_keys() {
    let (mut controller, mut target) = stepped_pair();
    let step = take_send(&mut key(&mut controller, -1, 41, NOW + 10));
    assert!(key(&mut controller, -1, 42, NOW + 11).is_empty());
    target.player.facts.can_set_volume = false;
    let answer = take_send(&mut target.receive(&controller.own, step, NOW + 12));
    assert_eq!(body(&answer)["refused"], "cannot");
    target.player.facts.can_set_volume = true;
    set_here(&mut target, 0.40);
    controller.receive(&target.own, answer, NOW + 13);
    assert!(controller.device.take_press_outcomes().is_empty());
    let read = look(&mut controller, &target, Want::Full, 33, NOW + 14);
    let answer = take_send(&mut target.receive(&controller.own, read, NOW + 15));
    let next = take_send(&mut controller.receive(&target.own, answer, NOW + 16));
    assert_eq!(sent(copy_frame(&next)).1.nonce, nonce(42));
    apply(&controller, &mut target, next, NOW + 17);
    assert_volume(&target, 0.30);
}

#[test]
fn c45_the_player_turn_uses_the_live_level_after_admission() {
    let (mut controller, mut target) = stepped_pair();
    let step = take_send(&mut key(&mut controller, -1, 41, NOW + 10));
    let incoming = target.receive(&controller.own, step, NOW + 11);
    let admitted = work(&incoming);
    set_here(&mut target, 0.4);
    let reply = take_send(&mut target.finish(admitted, NOW + 12));
    assert!((body(&reply)["state"]["applied"]["volume"].as_f64().unwrap() - 0.30).abs() < 1e-7);
    assert_volume(&target, 0.30);
}

#[test]
fn c45_a_same_place_authority_lapse_does_not_require_a_new_offer() {
    let (mut controller, mut target) = stepped_pair();
    let absolute = take_send(&mut controller.turn(NOW + 10, |device, turn| device.press(None, Press::Volume(0.9), nonce(41), turn)));
    let incoming = target.receive(&controller.own, absolute, NOW + 11);
    target.connected = false;
    assert!(target.finish(work(&incoming), NOW + 12).is_empty());
    assert_volume(&target, 0.75);
    target.connected = true;
    let at = NOW + 10 + WAIT_MS;
    controller.poll(at);
    assert!(capable(&controller, at));
    let step = take_send(&mut key(&mut controller, -1, 42, at + 1));
    apply(&controller, &mut target, step, at + 2);
    assert_volume(&target, 0.65);
}

#[test]
fn c45_a_closed_line_cannot_apply_a_held_step() {
    let (mut controller, mut target) = stepped_pair();
    let request = take_send(&mut key(&mut controller, -1, 41, NOW + 10));
    let (old_line, frame) = sent(request);
    target.device.close(old_line, NOW + 11);
    target.line = NEW_LINE;
    target.device.ready(NEW_LINE, ready(&target.own, vec![controller.own.clone()]), NOW + 12);
    let held = MarkedPeer::at_ingress(old_line, frame.forward(&controller.own));
    assert!(target.receive_marked(held, NOW + 13).is_empty());
    assert_volume(&target, 0.75);
}

#[test]
fn c45_p46_a_fresh_outside_level_is_the_next_keys_live_start() {
    let (mut controller, mut target) = stepped_pair();
    let step = take_send(&mut key(&mut controller, -1, 41, NOW + 10));
    let answer = apply(&controller, &mut target, step, NOW + 11);
    controller.receive(&target.own, answer, NOW + 13);
    set_here(&mut target, 0.40);
    refresh(&mut controller, &mut target, Want::Full, 33, NOW + 15);
    let next = take_send(&mut key(&mut controller, -1, 42, NOW + 18));
    apply(&controller, &mut target, next, NOW + 19);
    assert_volume(&target, 0.30);
}

#[test]
fn c45_a_c44_volume_only_confirmation_keeps_its_fulls_measurement() {
    let (mut controller, mut target) = selected_pair(true, false);
    target.device.enable_applied_volume();
    assert_eq!(refresh(&mut controller, &mut target, Want::Full, 31, NOW)["applied_v1"], 17);
    set_here(&mut target, 0.40);
    assert!(refresh(&mut controller, &mut target, Want::Full, 32, NOW + 3).get("applied_v1").is_none());
    assert!(!capable(&controller, NOW + 5));
    assert_eq!(controller.view(NOW + 5).unwrap().player.full.volume, 0.40);
    assert_eq!(refresh(&mut controller, &mut target, Want::Full, 33, NOW + 6), json!({"speaks":2,"t":"look","want":"full"}));
}

#[test]
fn c45_step_wire_bounds_and_one_host_decoder() {
    let step = LiveAsk::Do {
        command: Command::VolumeStep { count: -16 },
        against: Against { at: At { generation: u64::MAX, minute: u64::MAX }, queue_number: u64::MAX },
    };
    let payload = step.payload().unwrap();
    assert!(payload.bytes().len() <= 256);
    assert_eq!(LiveAsk::read(&payload), Some((step.clone(), SPEAKS)));
    assert!(crate::link::message::read_ask(payload.bytes()).is_none());
    let LiveAsk::Do { command, .. } = &step else { unreachable!() };
    assert_eq!(Command::from_value(&command.value()).as_ref(), Some(command));
    assert!(step.payload_speaking(crate::link::host::SPEAKS_ONE_HOST).is_none());
    for count in [0, -17, 17] {
        let bad = LiveAsk::Do { command: Command::VolumeStep { count }, against: Against {
            at: At { generation: 0, minute: 0 }, queue_number: 0,
        }};
        assert!(bad.payload().is_none());
    }
}

#[derive(Debug)]
struct StepLedger {
    nonce: Nonce,
    applied: usize,
    terminal: usize,
}

struct StagedKeys {
    frame: LiveEffect,
    nonces: Vec<Nonce>,
}

fn drain_generated_steps(
    controller: &mut Node,
    effects: Vec<LiveEffect>,
    staged: &mut Option<StagedKeys>,
    ledger: &mut [StepLedger],
) {
    for effect in effects.into_iter().chain(controller.device.take_press_outcomes()) {
        let ended = match effect {
            send @ LiveEffect::Send { .. } => {
                let peer = controller.device.selected_peer().unwrap();
                let sent = controller.device.peer(peer).unwrap().outgoing.as_ref().unwrap();
                let nonces = sent.press_ids().map(|id| id.nonce).collect();
                assert!(staged.replace(StagedKeys { frame: send, nonces }).is_none());
                continue;
            }
            LiveEffect::Answered { id, .. } | LiveEffect::NotDelivered(id) | LiveEffect::Unknown(id) => id.nonce,
            LiveEffect::PressRefused { nonce, .. } => nonce,
            LiveEffect::PressOutcomesLost => panic!("the model drained every turn"),
            _ => continue,
        };
        if let Some(entry) = ledger.iter_mut().find(|key| key.nonce == ended) {
            entry.terminal += 1;
            assert_eq!(entry.terminal, 1, "{entry:?}");
        }
    }
}

#[test]
fn c45_seeded_live_pairs_keep_the_step_and_c42_ledgers() {
    let mut applied = 0;
    let mut issued = 0;
    for seed in 1..=600u64 {
        let mut random = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        let (mut controller, mut target) = stepped_pair();
        let mut staged = None;
        let mut reply = None;
        let mut answered = None;
        let mut ledger = Vec::new();
        for index in 0..40u8 {
            let at = NOW + 20 + u64::from(index) * 55;
            random ^= random << 13;
            random ^= random >> 7;
            random ^= random << 17;
            let effects = match random % 9 {
                0 | 1 | 2 => {
                    let id = index + 41;
                    ledger.push(StepLedger { nonce: nonce(id), applied: 0, terminal: 0 });
                    key(&mut controller, if random & 8 == 0 { -1 } else { 1 }, id, at)
                }
                3 => {
                    set_here(&mut target, if random & 8 == 0 { 0.4 } else { 0.75 });
                    Vec::new()
                }
                4 if controller.device.ask_at(at) <= at => {
                    let read = look(&mut controller, &target, Want::Full, 140 + index, at);
                    let answer = take_send(&mut target.receive(&controller.own, read, at + 1));
                    controller.receive(&target.own, answer, at + 2)
                }
                5 => {
                    if let Some(StagedKeys { frame: request, nonces }) = staged.take() {
                        let command = body(&request);
                        let before = target.player.volume;
                        let presses_before = target.player.applies.len();
                        let mut incoming = target.receive(&controller.own, request, at);
                        let response = if incoming.iter().any(|effect| matches!(effect, LiveEffect::Work { .. })) {
                            take_send(&mut target.finish(work(&incoming), at + 1))
                        } else {
                            take_send(&mut incoming)
                        };
                        if target.player.applies.len() > presses_before {
                            let count = command["with"]["count"].as_i64().unwrap();
                            assert_eq!(count.unsigned_abs() as usize, nonces.len());
                            for nonce in nonces {
                                let entry = ledger.iter_mut().find(|key| key.nonce == nonce).unwrap();
                                entry.applied += 1;
                                assert_eq!(entry.applied, 1, "seed {seed}, turn {index}, {entry:?}");
                            }
                            assert_volume(&target, (before + count as f64 * 0.10).clamp(0.0, 1.0));
                        } else {
                            assert_volume(&target, before);
                        }
                        assert!(reply.replace(response).is_none());
                    }
                    Vec::new()
                }
                6 => {
                    if let Some(response) = reply.take() {
                        answered = Some(copy_frame(&response));
                        controller.receive(&target.own, response, at)
                    } else {
                        Vec::new()
                    }
                }
                7 => answered.as_ref().map_or_else(Vec::new, |response| controller.receive(&target.own, copy_frame(response), at)),
                _ => controller.poll(at),
            };
            drain_generated_steps(&mut controller, effects, &mut staged, &mut ledger);
        }
        controller.connected = false;
        let effects = controller.poll(NOW + 2_500);
        drain_generated_steps(&mut controller, effects, &mut staged, &mut ledger);
        assert!(ledger.iter().all(|entry| entry.terminal == 1 && entry.applied <= 1), "seed {seed}, {ledger:?}");
        issued += ledger.len();
        applied += ledger.iter().map(|entry| entry.applied).sum::<usize>();
    }
    eprintln!("C45 live link: 600 seeds of 40 turns, {issued} keys, {applied} applies");
}

#[test]
fn c45_r2_an_older_timeout_or_delivery_failure_leaves_a_fresh_key() {
    for delivery_failure in [false, true] {
        let (mut controller, mut target) = stepped_pair();
        let first = take_send(&mut key(&mut controller, -1, 41, NOW + 10));
        if !delivery_failure {
            apply(&controller, &mut target, first, NOW + 11);
        }
        set_here(&mut target, 0.40);
        refresh(&mut controller, &mut target, Want::Full, 33, NOW + 15);
        let at = NOW + 10 + WAIT_MS;
        assert!(key(&mut controller, -1, 42, at - 1).is_empty());
        let mut effects = if delivery_failure {
            controller.device.delivery(controller.line, line::Reply {
                to: target.own.place, nonce: nonce(41), delivery: line::Delivery::NotDelivered,
            })
        } else {
            controller.poll(at)
        };
        assert!(effects.iter().any(|effect| matches!(effect, LiveEffect::Unknown(id) | LiveEffect::NotDelivered(id) if id.nonce == nonce(41))));
        assert!(!controller.device.take_press_outcomes().iter().any(|effect| matches!(effect, LiveEffect::PressRefused { nonce: id, .. } if *id == nonce(42))));
        if delivery_failure {
            effects.extend(controller.poll(at));
        }
        let next = take_send(&mut effects);
        assert_eq!(sent(copy_frame(&next)).1.nonce, nonce(42));
        apply(&controller, &mut target, next, at + 1);
        assert_volume(&target, 0.30);
    }
}

#[test]
fn c45_r2_each_capability_bit_is_independent() {
    for (steps, returned, expected_steps, expected_volume) in [
        (false, APPLIED_VOLUME | APPLIED_STEPS, false, true),
        (true, APPLIED_STEPS | (1 << 8), true, false),
        (true, APPLIED_VOLUME | (1 << 8), false, true),
    ] {
        let (mut controller, mut target) = selected_pair(steps, true);
        controller.device.enable_applied_volume();
        let ask = look(&mut controller, &target, Want::Full, 31, NOW);
        let reply = take_send(&mut target.receive(&controller.own, ask, NOW + 1));
        let (line, mut frame) = sent(reply);
        let mut state: Value = serde_json::from_slice(frame.payload.bytes()).unwrap();
        state["applied"]["mask"] = json!(returned);
        frame.payload = Payload::read(state.to_string().as_bytes()).unwrap();
        controller.receive(&target.own, LiveEffect::Send { line, peer: frame, until_ms: None }, NOW + 2);
        assert_eq!(capable(&controller, NOW + 2), expected_steps);
        assert_eq!(controller.device.steering_volume(NOW + 2, &|id, at| controller.authority(id, at)).is_some(), expected_volume);
        assert!(refresh(&mut controller, &mut target, Want::Full, 32, NOW + 3).get("applied_v1").is_none());
    }
}

#[test]
fn c45_r2_muted_down_uses_the_saved_level_and_native_wheel_action() {
    let (mut controller, mut target) = stepped_pair();
    target.player.muted = true;
    let step = take_send(&mut key(&mut controller, -1, 41, NOW + 10));
    let reply = apply(&controller, &mut target, step, NOW + 11);
    assert_volume(&target, 0.65);
    assert!(!target.player.muted);
    assert_eq!(body(&reply)["state"]["applied"]["volume"], 0.65);
}

#[test]
fn c45_r2_muted_up_uses_the_saved_level_and_native_wheel_action() {
    let (mut controller, mut target) = stepped_pair();
    target.player.muted = true;
    let step = take_send(&mut key(&mut controller, 1, 41, NOW + 10));
    let reply = apply(&controller, &mut target, step, NOW + 11);
    assert_volume(&target, 0.85);
    assert!(!target.player.muted);
    assert_eq!(body(&reply)["state"]["applied"]["volume"], 0.85);
}

#[test]
fn c45_r2_boundary_answer_without_readback_cannot_spend_the_next_key() {
    for (start, outward) in [(0.0, -1), (1.0, 1)] {
        let (mut controller, mut target) = stepped_pair();
        set_here(&mut target, start);
        target.player.quantize_volume = true;
        let step = take_send(&mut key(&mut controller, outward, 41, NOW + 10));
        assert!(key(&mut controller, -outward, 42, NOW + 11).is_empty());
        let boundary = apply(&controller, &mut target, step, NOW + 12);
        assert_eq!(body(&boundary)["already_so"], true);
        assert_eq!(body(&boundary)["state"]["applied"]["volume"], start);
        let (line, mut frame) = sent(boundary);
        let mut state: Value = serde_json::from_slice(frame.payload.bytes()).unwrap();
        state["state"].as_object_mut().unwrap().remove("applied");
        frame.payload = Payload::read(state.to_string().as_bytes()).unwrap();
        let reverse = take_send(&mut controller.receive(&target.own, LiveEffect::Send { line, peer: frame, until_ms: None }, NOW + 14));
        target.player.quantize_volume = false;
        apply(&controller, &mut target, reverse, NOW + 15);
        assert_volume(&target, start - f64::from(outward) * 0.10);
    }
}

#[test]
fn c45_r2_an_older_pause_refusal_keeps_the_c44_refresh_path() {
    let (mut controller, mut target) = stepped_pair();
    target.player.sound();
    target.device.rule.moved();
    refresh(&mut controller, &mut target, Want::Full, 33, NOW + 7);
    let pause = take_send(&mut controller.turn(NOW + 10, |device, turn| device.press(None, Press::Play(false), nonce(41), turn)));
    target.player.facts.accepts_control = false;
    let held = take_send(&mut target.receive(&controller.own, pause, NOW + 11));
    assert_eq!(body(&held)["refused"], "cannot");
    target.player.facts.accepts_control = true;
    set_here(&mut target, 0.4);
    refresh(&mut controller, &mut target, Want::Full, 34, NOW + 12);
    assert!(!controller.view(NOW + 14).unwrap().stale);
    controller.receive(&target.own, held, NOW + 15);
    assert!(controller.view(NOW + 15).unwrap().stale);
    assert!(controller.device.looks_due(NOW + 15).iter().any(|(_, want)| *want == Want::Full));
}

#[test]
fn c46_late_notches_depend_on_each_press_deadline() {
    // The first press can itself carry 16 notches. Following single keys
    // saturate subsequent batches when their individual deadlines allow it.
    let cases = [(0, false, 48, 3), (7_000, false, 64, 4), (0, true, 49, 4)];
    for (queued_at, fresh_press, notches, count) in cases {
        let (mut controller, mut target) = stepped_pair();
        let start = NOW + 10;
        let first = take_send(&mut key(&mut controller, -16, 41, start));
        for id in 42..106 {
            assert!(key(&mut controller, -1, id, start + queued_at).is_empty());
        }
        let mut late = vec![(0, first)];
        let mut unknown = Vec::new();
        for request in 1..=4 {
            let at = start + request * WAIT_MS;
            if fresh_press && request == 3 {
                assert!(key(&mut controller, -1, 106, at - 1).is_empty());
            }
            for effect in controller.poll(at) {
                match effect {
                    LiveEffect::Unknown(id) => unknown.push(id.nonce),
                    ask @ LiveEffect::Send { .. } if body(&ask)["do"] == "volume_step" => late.push((at - start, ask)),
                    _ => {}
                }
            }
        }
        let ended_at = 42 + (if queued_at == 0 { 32 } else { 48 });
        let expected = (41..ended_at).chain(fresh_press.then_some(106)).map(nonce).collect::<Vec<_>>();
        assert_eq!(unknown, expected);
        assert_eq!(late.iter().map(|(at, _)| *at).collect::<Vec<_>>(),
            (0..count).map(|index| index * WAIT_MS).collect::<Vec<_>>());
        let expired: Vec<_> = controller.device.take_press_outcomes().into_iter().filter_map(|effect| match effect {
            LiveEffect::PressRefused { nonce, reason: PressRefusalReason::Expired, .. } => Some(nonce),
            _ => None,
        }).collect();
        assert_eq!(expired, (ended_at..106).map(nonce).collect::<Vec<_>>());
        let mut delivered = 0;
        for (index, (_, ask)) in late.into_iter().enumerate() {
            let at = start + 4 * WAIT_MS + 1_000 + 4 * index as u64;
            let copy = copy_frame(&ask);
            delivered -= body(&ask)["with"]["count"].as_i64().unwrap();
            let response = apply(&controller, &mut target, ask, at);
            let replay = take_send(&mut target.receive(&controller.own, copy, at + 2));
            assert_eq!(body(&response), body(&replay));
            assert!(controller.receive(&target.own, response, at + 3).is_empty());
        }
        assert_eq!(delivered, notches);
        assert_eq!(target.player.applies.len(), count as usize);
    }
}

fn worst_second(frames: &[u64]) -> usize {
    let mut start = 0;
    frames.iter().enumerate().map(|(end, at)| {
        while at - frames[start] >= 1_000 {
            start += 1;
        }
        end - start + 1
    }).max().unwrap_or(0)
}

fn c46_drive_keys(label: &str, keys: &[(u64, i8)], first_answer_ms: u64, answer_ms: u64, run_ms: u64) {
    let sound = label == "held keys and sound";
    let (mut controller, mut target) = if sound {
        let (mut controller, mut target) = selected_pair(true, true);
        controller.device.enable_applied_sound();
        target.device.enable_applied_sound();
        target.player.applied_status = Some(SoundStatus::Starting);
        assert_eq!(refresh(&mut controller, &mut target, Want::Full, 31, NOW)["applied_v1"], 21);
        (controller, target)
    } else {
        stepped_pair()
    };
    let from = controller.own.clone();
    let selected = peer(controller.line, &target.own);
    let watcher = peer(target.line, &controller.own);
    let start = NOW + 100;
    let mut frames = Vec::new();
    let mut target_frames = Vec::new();
    let mut step_frames = Vec::new();
    let mut reads = 0;
    let mut sound_frames = Vec::new();
    let mut replies = BTreeMap::<u64, Vec<LiveEffect>>::new();
    let mut keys = keys.iter().copied().enumerate().peekable();
    let expected: Vec<_> = keys.clone().map(|(index, (_, count))| (nonce(41 + index as u8), count)).collect();
    let mut outcomes = Vec::new();
    let mut applied = Vec::new();
    let mut last_generation = target.device.rule().generation();
    for elapsed in 0..run_ms {
        let at = start + elapsed;
        let mut effects = Vec::new();
        if elapsed % 30_000 == 0 {
            frames.push(at);
            target_frames.push(at);
        }
        while keys.peek().is_some_and(|(_, (due, _))| *due == elapsed) {
            let (index, (_, count)) = keys.next().unwrap();
            effects.extend(key(&mut controller, count, 41 + index as u8, at));
        }
        for reply in replies.remove(&at).unwrap_or_default() {
            effects.extend(controller.receive(&target.own, reply, at));
        }
        if controller.device.next_deadline_ms().is_some_and(|deadline| deadline <= at) {
            effects.extend(controller.poll(at));
        }
        for (peer, want) in controller.device.looks_due(at) {
            let effect = controller.turn(at, |device, turn| device.ask(peer, LiveAsk::Look(want), nonce(250), turn));
            effects.extend(effect);
        }
        for (peer, want) in target.device.looks_due(at) {
            if let Some(ask) = target.turn(at, |device, turn| device.ask(peer, LiveAsk::Look(want), nonce(251), turn)) {
                target_frames.push(at);
                let answer = take_send(&mut controller.receive(&target.own, ask, at));
                frames.push(at);
                target.receive(&from, answer, at);
            }
        }
        for effect in effects.into_iter().chain(controller.device.take_press_outcomes()) {
            match effect {
                LiveEffect::Send { .. } => {
                    frames.push(at);
                    let count = body(&effect)["with"]["count"].as_i64().map(|count| count as i8);
                    let due = if count.is_some() {
                        step_frames.push(at);
                        if step_frames.len() == 1 { at + first_answer_ms } else { at + answer_ms }
                    } else {
                        reads += 1;
                        at + 10
                    };
                    for effect in target.receive(&from, effect, at) {
                        match effect {
                            LiveEffect::Work { id, .. } => {
                                let reply = take_send(&mut target.finish(id, at));
                                applied.extend(std::iter::repeat_n(count.unwrap().signum(), count.unwrap().unsigned_abs() as usize));
                                target_frames.push(at);
                                replies.entry(due).or_default().push(reply);
                            }
                            reply @ LiveEffect::Send { .. } => {
                                target_frames.push(at);
                                replies.entry(due).or_default().push(reply);
                            }
                            _ => {}
                        }
                    }
                }
                LiveEffect::Answered { id, answer: Some(LiveAnswer::Changed | LiveAnswer::AlreadySo) } => outcomes.push(id.nonce),
                LiveEffect::Answered { answer: Some(answer), .. } => panic!("{label}: {answer:?}"),
                LiveEffect::PressRefused { reason, .. } => panic!("{label}: {reason:?}"),
                LiveEffect::PressOutcomesLost | LiveEffect::NotDelivered(_) | LiveEffect::Unknown(_) => panic!("{label}: {effect:?}"),
                _ => {}
            }
        }
        // A normal player publication on the target's tick, in addition to answers.
        let generation = target.device.rule().generation();
        if elapsed % 250 == 0 && last_generation != generation {
            last_generation = generation;
            let notice = target.turn(at, |device, turn| device.publish(watcher, nonce(252), Want::Brief, turn)).unwrap();
            target_frames.push(at);
            replies.entry(at + 10).or_default().push(notice);
        }
        if sound && matches!(elapsed, 15 | 1_015) {
            target.player.applied_status = if elapsed == 15 { Some(SoundStatus::Playing) } else { Some(SoundStatus::Stalled) };
            for notice in target.turn(at, |device, turn| device.publish_sound(|| Some(nonce(253)), &[], turn)) {
                target_frames.push(at);
                sound_frames.push(at);
                replies.entry(at + 10).or_default().push(notice);
            }
        }
    }
    let peak = worst_second(&frames);
    let target_peak = worst_second(&target_frames);
    let step_peak = worst_second(&step_frames);
    eprintln!("C46 {label}: rolling-second frames controller={peak}, target={target_peak}, step={step_peak}; steps={}, looks={reads}", step_frames.len());
    assert_eq!(outcomes, expected.iter().map(|(nonce, _)| *nonce).collect::<Vec<_>>(), "{label}");
    assert_eq!(applied, expected.iter().map(|(_, count)| *count).collect::<Vec<_>>(), "{label}");
    let volume = expected.iter().fold(0.75_f64, |level, (_, count)| (level + f64::from(*count) * 0.10).clamp(0.0, 1.0));
    assert_volume(&target, volume);
    let at = start + run_ms;
    let (controller_volume, _) = controller.device.steering_volume(at, &|id, at| controller.authority(id, at)).unwrap();
    assert!((controller_volume - volume).abs() < 1e-7, "{label}: {controller_volume} != {volume}");
    assert!(controller.view(at).is_some_and(|view| view.peer == selected && !view.stale));
    if sound {
        assert_eq!(sound_frames.len(), 2);
        assert_eq!(worst_second(&sound_frames), 1);
        assert!(peak <= 9 && target_peak <= 14, "held keys plus sound: controller {peak}, target {target_peak}");
        assert_eq!(reads, 0);
    }
    if label == "two-second hold" {
        assert!(peak <= 9 && target_peak <= 13, "held-key rolling-second peak: controller {peak}, target {target_peak}");
        assert_eq!(step_peak, 7);
        assert_eq!(reads, 0);
        assert_eq!(step_frames.len(), 13);
        assert!(step_frames.last().unwrap() - start <= 2_200);
    }
}

#[test]
fn c46_two_second_hold_uses_the_receipts_without_fulls() {
    c46_drive_keys("two-second hold", &(0..40).map(|index| (index * 50, -1)).collect::<Vec<_>>(), 10, 10, 2_500);
}

#[test]
fn c48_sound_notices_alongside_a_held_key_fit_the_relay_limit() {
    c46_drive_keys("held keys and sound", &(0..40).map(|index| (index * 50, -1)).collect::<Vec<_>>(), 10, 10, 2_500);
}

#[test]
fn c46_held_receipt_and_burst_keep_every_key() {
    let held: Vec<_> = (0..34).map(|index| (index * 58, -1)).collect();
    let burst = vec![(0, -1); 200];
    c46_drive_keys("first receipt held", &held, 2_200, 10, 3_500);
    c46_drive_keys("200-key burst", &burst, 10, 10, 4_000);
}

#[test]
fn c46_three_down_then_up_keep_their_order_on_a_slow_line() {
    let keys = [(0, -1), (150, -1), (300, -1), (650, 1)];
    c46_drive_keys("one-second replies", &keys, 1_000, 1_000, 3_500);
}

#[test]
fn c46_a_step_admitted_earlier_adds_one_to_the_targets_rolling_second() {
    for (count, peers) in [(1, 1), (1, 2), (2, 2)] {
        let places = [place(1, "Den"), place(2, "Wren"), place(3, "Finch")];
        let roster = &places[..=peers];
        let mut target = Node::new(&places[0], roster[1..].to_vec());
        target.device.enable_volume_steps();
        let mut controllers: Vec<_> = roster[1..=count].iter().map(|own| {
            Node::new(own, roster.iter().filter(|place| place.device != own.device).cloned().collect())
        }).collect();
        for (index, controller) in controllers.iter_mut().enumerate() {
            controller.device.enable_volume_steps();
            let remote = peer(controller.line, &target.own);
            controller.turn(NOW, |device, turn| assert!(device.steer(remote, turn)));
            refresh(controller, &mut target, Want::Full, 31, NOW + 5 * index as u64);
        }

        let start = NOW + 2_900;
        let mut step_frames = vec![vec![NOW + 100]; count];
        let mut replies_at = Vec::new();
        let mut held_work = None;
        let mut prior_reply = None;
        // Only one target Work can stay pending. With two controllers,
        // finish the other's first Work early and hold just its answer.
        for (index, controller) in controllers.iter_mut().enumerate().rev() {
            let first = take_send(&mut key(controller, -1, 41, NOW + 100));
            let at = if index == 0 { NOW + 105 } else { NOW + 101 };
            let admitted = target.receive(&controller.own, first, at);
            if index == 0 {
                held_work = Some(work(&admitted));
            } else {
                prior_reply = Some(take_send(&mut target.finish(work(&admitted), at + 1)));
                replies_at.push(at + 1);
            }
            for key_index in 0..7 {
                let count = if key_index % 2 == 0 { 1 } else { -1 };
                assert!(key(controller, count, 42 + key_index, NOW + 150 + u64::from(key_index) * 50).is_empty());
            }
        }
        let carried = take_send(&mut target.finish(held_work.unwrap(), start));
        replies_at.push(start);
        let first_replies = std::iter::once(carried).chain(prior_reply);
        let mut staged: Vec<_> = controllers.iter_mut().zip(first_replies).enumerate().map(|(lane, (controller, first))| {
            let at = start + 4 * lane as u64;
            step_frames[lane].push(at);
            Some(take_send(&mut controller.receive(&target.own, first, at)))
        }).collect();

        let mut target_frames = replies_at.clone();
        target_frames.push(start); // A due line heartbeat.
        for (peer, want) in target.device.looks_due(start) {
            assert!(target.turn(start, |device, turn|
                device.ask(peer, LiveAsk::Look(want), nonce(250), turn)).is_some());
            target_frames.push(start);
        }
        let mut notices = (0..4).map(|tick| start + tick * 250).peekable();
        let watcher = peer(target.line, &places[1]);
        for offset in [0, 12, 180, 360, 540, 720, 900] {
            for (lane, controller) in controllers.iter_mut().enumerate() {
                let at = start + offset + 4 * lane as u64;
                while let Some(&due) = notices.peek().filter(|&&due| due <= at) {
                    notices.next();
                    assert!(target.turn(due, |device, turn|
                        device.publish(watcher, nonce(252), Want::Brief, turn)).is_some());
                    target_frames.push(due);
                }
                let command = staged[lane].take().unwrap_or_else(|| {
                    step_frames[lane].push(at);
                    take_send(&mut controller.poll(at))
                });
                let reply = apply(controller, &mut target, command, at);
                replies_at.push(at + 1);
                target_frames.push(at + 1);
                staged[lane] = controller.receive(&target.own, reply, at + 2).into_iter()
                    .find(|effect| matches!(effect, LiveEffect::Send { .. }));
                if staged[lane].is_some() {
                    step_frames[lane].push(at + 2);
                }
            }
        }
        assert!(staged.iter().all(Option::is_none));
        let asks: Vec<_> = step_frames.iter().map(|frames| worst_second(frames)).collect();
        let answers = worst_second(&replies_at);
        let all_target = worst_second(&target_frames);
        assert_eq!(asks, vec![7; count]);
        assert_eq!(answers, 7 * count + 1);
        assert_eq!(all_target, 7 * count + peers + 6);
        eprintln!("C46 carried Work with {count} controller(s) and {peers} peer(s): rolling-second asks {asks:?}, target answers {answers}, all target frames {all_target}");
    }
}

#[test]
fn c46_grouped_keys_share_refusal_or_failed_delivery_without_affecting_the_next_key() {
    for delivered in [false, true] {
        let (mut controller, mut target) = stepped_pair();
        let first = take_send(&mut key(&mut controller, -1, 41, NOW + 10));
        assert!(key(&mut controller, -1, 42, NOW + 11).is_empty());
        assert!(key(&mut controller, -1, 43, NOW + 12).is_empty());
        let reply = apply(&controller, &mut target, first, NOW + 13);
        let group = take_send(&mut controller.receive(&target.own, reply, NOW + 15));
        assert_eq!(body(&group)["with"]["count"], -2);
        let (line_id, message) = sent(copy_frame(&group));
        assert!(key(&mut controller, 1, 44, NOW + 16).is_empty());
        let effects = if delivered {
            target.player.facts.can_set_volume = false;
            let refusal = take_send(&mut target.receive(&controller.own, group, NOW + 17));
            controller.receive(&target.own, refusal, NOW + 18)
        } else {
            controller.turn(NOW + 18, |device, turn| device.delivery_on_turn(line_id, line::Reply {
                to: message.to, nonce: message.nonce, delivery: line::Delivery::NotDelivered,
            }, turn))
        };
        let ended = effects.iter().filter_map(|effect| match effect {
            LiveEffect::NotDelivered(id) if !delivered => Some(id.nonce),
            LiveEffect::Answered { id, answer: Some(LiveAnswer::Refused(Why::Cannot)) } if delivered => Some(id.nonce),
            _ => None,
        }).collect::<Vec<_>>();
        assert_eq!(ended, [nonce(42), nonce(43)]);
        assert!(controller.device.take_press_outcomes().is_empty());
        assert_volume(&target, 0.65);
        target.player.facts.can_set_volume = true;
        if delivered {
            assert!(controller.device.looks_due(NOW + 500).is_empty());
            assert_eq!(controller.device.looks_due(NOW + 1_003), [(peer(controller.line, &target.own), Want::Full)]);
            let read = look(&mut controller, &target, Want::Full, 33, NOW + 1_012);
            let reply = take_send(&mut target.receive(&controller.own, read, NOW + 1_013));
            let next = take_send(&mut controller.receive(&target.own, reply, NOW + 1_014));
            assert_eq!(sent(copy_frame(&next)).1.nonce, nonce(44));
            apply(&controller, &mut target, next, NOW + 1_015);
            assert_volume(&target, 0.75);
        } else {
            assert!(!effects.iter().any(|effect| matches!(effect, LiveEffect::Send { .. })));
            let next = take_send(&mut controller.poll(NOW + 10 + STEP_SEND_MS));
            assert_eq!(sent(copy_frame(&next)).1.nonce, nonce(44));
            apply(&controller, &mut target, next, NOW + 11 + STEP_SEND_MS);
            assert_volume(&target, 0.75);
        }
    }
}

#[test]
fn c46_retiring_a_full_key_queue_reports_every_waiting_nonce() {
    let (mut controller, _) = stepped_pair();
    let _held = take_send(&mut key(&mut controller, -1, 41, NOW + 10));
    let unique = |index: usize| {
        let mut bytes = [255; line::PLACE_BYTES];
        bytes[..8].copy_from_slice(&(index as u64).to_le_bytes());
        Nonce::from_bytes(bytes)
    };
    for index in 0..=MOST_WAITING_STEPS {
        let effects = controller.turn(NOW + 11, |device, turn| device.step_volume(-1, unique(index), turn));
        assert!(effects.iter().all(|effect| matches!(effect, LiveEffect::Say(_))));
    }
    let refused = controller.device.take_press_outcomes();
    assert!(matches!(&refused[..], [LiveEffect::PressRefused { nonce, reason: PressRefusalReason::QueueFull, .. }]
        if *nonce == unique(MOST_WAITING_STEPS)));
    let line = controller.line;
    let effects = controller.device.close(line, NOW + 12);
    assert!(effects.iter().any(|effect| matches!(effect, LiveEffect::Unknown(id) if id.nonce == nonce(41))));
    let queued = controller.device.take_press_outcomes().into_iter().map(|effect| match effect {
        LiveEffect::PressRefused { nonce, reason: PressRefusalReason::SelectionChanged, .. } => nonce,
        _ => panic!("unexpected outcome: {effect:?}"),
    }).collect::<Vec<_>>();
    assert_eq!(queued, (0..MOST_WAITING_STEPS).map(unique).collect::<Vec<_>>());
}

#[test]
fn c46_exact_step_ack_rebases_a_waiting_seek_without_a_full() {
    let (mut controller, mut target) = stepped_pair();
    let shown = controller.view(NOW + 9).unwrap();
    let step = take_send(&mut key(&mut controller, -1, 41, NOW + 10));
    assert!(controller.turn(NOW + 11, |device, turn|
        device.press(Some(&shown), Press::Seek(35.0), nonce(42), turn)).is_empty());
    let answer = apply(&controller, &mut target, step, NOW + 12);
    let mut effects = controller.receive(&target.own, answer, NOW + 14);
    let refused = controller.device.take_press_outcomes();
    assert!(refused.is_empty(), "queued Seek was refused: {refused:?}");
    let seek = take_send(&mut effects);
    let command = body(&seek);
    assert_eq!(command["do"], "seek");
    assert_eq!(command["at"][0], shown.against.at.generation + 1);
    assert_eq!(command["queue_number"], shown.against.queue_number);
    assert!(controller.device.looks_due(NOW + 14).is_empty());
    apply(&controller, &mut target, seek, NOW + 15);
    assert_eq!(target.player.position, 35.0);
}
