use super::*;
use serde_json::{Value, json};

fn body(effect: &LiveEffect) -> Value {
    let LiveEffect::Send { peer, .. } = effect else { panic!("expected send") };
    serde_json::from_slice(peer.payload.bytes()).unwrap()
}

fn copy_frame(effect: &LiveEffect) -> LiveEffect {
    let LiveEffect::Send { line, peer } = effect else { panic!("expected send") };
    LiveEffect::Send { line: *line, peer: peer.clone() }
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
    controller.receive(&target.own, LiveEffect::Send { line, peer: frame }, NOW + 13);
    let slider = take_send(&mut controller.turn(NOW + 14, |device, turn| device.press(None, Press::Volume(0.40), nonce(42), turn)));
    let reply = apply(&controller, &mut target, slider, NOW + 15);
    controller.receive(&target.own, reply, NOW + 17);
    let next = take_send(&mut key(&mut controller, 1, 43, NOW + 18));
    apply(&controller, &mut target, next, NOW + 19);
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
    for index in 0..3u64 {
        let at = NOW + 15 + index * 4;
        let (line, again) = sent(copy_frame(&step));
        let answer = apply(&controller, &mut target, step, at);
        let replay = take_send(&mut target.receive(&controller.own, LiveEffect::Send { line, peer: again }, at + 2));
        assert_eq!(body(&answer), body(&replay));
        if index == 0 { controller.receive(&target.own, copy_frame(&delayed), at + 2); }
        let mut effects = controller.receive(&target.own, answer, at + 3);
        assert!(controller.receive(&target.own, replay, at + 3).is_empty());
        if index == 2 { break; }
        step = take_send(&mut effects);
    }
    assert_eq!(target.player.applies.len(), 3);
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

fn drain_generated_steps(
    controller: &mut Node,
    effects: Vec<LiveEffect>,
    staged: &mut Option<LiveEffect>,
    ledger: &mut [StepLedger],
) {
    for effect in effects.into_iter().chain(controller.device.take_press_outcomes()) {
        let ended = match effect {
            send @ LiveEffect::Send { .. } => {
                assert!(staged.replace(send).is_none());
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
            let at = NOW + 20 + u64::from(index) * 4;
            random ^= random << 13;
            random ^= random >> 7;
            random ^= random << 17;
            let effects = match random % 8 {
                0 | 1 | 2 => {
                    let id = index + 41;
                    ledger.push(StepLedger { nonce: nonce(id), applied: 0, terminal: 0 });
                    key(&mut controller, if random & 8 == 0 { -1 } else { 1 }, id, at)
                }
                3 => {
                    set_here(&mut target, if random & 8 == 0 { 0.4 } else { 0.75 });
                    Vec::new()
                }
                4 => {
                    let read = look(&mut controller, &target, Want::Full, 140 + index, at);
                    let answer = take_send(&mut target.receive(&controller.own, read, at + 1));
                    controller.receive(&target.own, answer, at + 2)
                }
                5 => {
                    if let Some(request) = staged.take() {
                        let command = body(&request);
                        let nonce = sent(copy_frame(&request)).1.nonce;
                        let before = target.player.volume;
                        let presses_before = target.player.applies.len();
                        let mut incoming = target.receive(&controller.own, request, at);
                        let response = if incoming.iter().any(|effect| matches!(effect, LiveEffect::Work { .. })) {
                            take_send(&mut target.finish(work(&incoming), at + 1))
                        } else {
                            take_send(&mut incoming)
                        };
                        if target.player.applies.len() > presses_before {
                            let entry = ledger.iter_mut().find(|key| key.nonce == nonce).unwrap();
                            entry.applied += 1;
                            assert_eq!(entry.applied, 1, "seed {seed}, turn {index}, {entry:?}");
                            let delta = command["with"]["count"].as_i64().unwrap() as f64 * 0.10;
                            assert_volume(&target, (before + delta).clamp(0.0, 1.0));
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
                _ => answered.as_ref().map_or_else(Vec::new, |response| controller.receive(&target.own, copy_frame(response), at)),
            };
            drain_generated_steps(&mut controller, effects, &mut staged, &mut ledger);
        }
        controller.connected = false;
        let effects = controller.poll(NOW + 200);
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
        controller.receive(&target.own, LiveEffect::Send { line, peer: frame }, NOW + 2);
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
        let reverse = take_send(&mut controller.receive(&target.own, LiveEffect::Send { line, peer: frame }, NOW + 14));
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
fn c45_late_step_bound_depends_on_each_press_deadline() {
    let cases: [(u64, bool, &[u8], &[u8]); 3] = [
        (0, false, &[41, 42, 43], &[44, 45]),
        (7_000, false, &[41, 42, 43, 44], &[45]),
        (0, true, &[41, 42, 43, 46], &[44, 45]),
    ];
    for (queued_at, fresh_press, expected_unknown, expected_expired) in cases {
        let (mut controller, mut target) = stepped_pair();
        let start = NOW + 10;
        let first = take_send(&mut key(&mut controller, -1, 41, start));
        for id in 42..46 {
            assert!(key(&mut controller, -1, id, start + queued_at).is_empty());
        }
        let mut late = vec![(0, first)];
        let mut unknown = Vec::new();
        for request in 1..=4 {
            let at = start + request * WAIT_MS;
            if fresh_press && request == 3 {
                assert!(key(&mut controller, -1, 46, at - 1).is_empty());
            }
            for effect in controller.poll(at) {
                match effect {
                    LiveEffect::Unknown(id) => unknown.push(id.nonce),
                    ask @ LiveEffect::Send { .. } if body(&ask)["do"] == "volume_step" => late.push((at - start, ask)),
                    _ => {}
                }
            }
        }
        let count = expected_unknown.len();
        assert_eq!(unknown, expected_unknown.iter().copied().map(nonce).collect::<Vec<_>>());
        assert_eq!(late.iter().map(|(at, _)| *at).collect::<Vec<_>>(),
            (0..count as u64).map(|index| index * WAIT_MS).collect::<Vec<_>>());
        let expired: Vec<_> = controller.device.take_press_outcomes().into_iter().filter_map(|effect| match effect {
            LiveEffect::PressRefused { nonce, reason: PressRefusalReason::Expired, .. } => Some(nonce),
            _ => None,
        }).collect();
        assert_eq!(expired, expected_expired.iter().copied().map(nonce).collect::<Vec<_>>());
        for (index, (_, ask)) in late.into_iter().enumerate() {
            let at = start + 4 * WAIT_MS + 1_000 + 3 * index as u64;
            let response = apply(&controller, &mut target, ask, at);
            assert!(controller.receive(&target.own, response, at + 2).is_empty());
        }
        assert_volume(&target, 0.75 - count as f64 * 0.10);
    }
}
