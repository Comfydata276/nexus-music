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
    assert_eq!(first["applied_v1"], 1);
    assert!(!capable(&controller, NOW + 2));
    let second = refresh(&mut controller, &mut target, Want::Full, 32, NOW + 3);
    assert_eq!(second["applied_v1"], 17);
    assert!(capable(&controller, NOW + 5));
    (controller, target)
}

fn key(controller: &mut Node, count: i8, size: f64, id: u8, at: u64) -> Vec<LiveEffect> {
    controller.turn(at, |device, turn| device.step_volume(count, size, nonce(id), turn))
}

fn set_here(target: &mut Node, level: f64) {
    target.player.volume = level;
    target.player.volume_revision += 1;
    target.device.rule.moved();
}

fn apply(controller: &Node, target: &mut Node, press: LiveEffect, at: u64) -> LiveEffect {
    let request = target.receive(&controller.own, press, at);
    take_send(&mut target.finish(work(&request), at + 1))
}

fn current_edit(controller: &Node, target: &Node) -> u64 {
    controller.device.peer(peer(controller.line, &target.own)).unwrap().applied.edit.unwrap()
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
            assert_eq!(text, r#"{"applied_v1":1,"speaks":2,"t":"look","want":"full"}"#);
        } else {
            assert_eq!(text, r#"{"speaks":2,"t":"look","want":"full"}"#);
        }
        let answer = take_send(&mut target.receive(&controller.own, hello, NOW + 1));
        assert!(body(&answer).get("applied").is_none());
        controller.receive(&target.own, answer, NOW + 2);
        assert_eq!(refresh(&mut controller, &mut target, Want::Full, 32, NOW + 3), json!({"speaks":2,"t":"look","want":"full"}));
        assert!(!capable(&controller, NOW + 5));
        assert!(key(&mut controller, -1, 0.10, 41, NOW + 6).is_empty());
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
    let first = take_send(&mut key(&mut controller, -1, 0.10, 41, NOW + 10));
    let held = apply(&controller, &mut target, first, NOW + 11);
    set_here(&mut target, 0.4);
    refresh(&mut controller, &mut target, Want::Full, 33, NOW + 13);
    let current = current_edit(&controller, &target);
    assert!(key(&mut controller, -1, 0.10, 42, NOW + 16).is_empty());
    let fresh = take_send(&mut controller.receive(&target.own, held, NOW + 17));
    assert_eq!(body(&fresh)["with"]["edit"], current);
    apply(&controller, &mut target, fresh, NOW + 18);
    assert_volume(&target, 0.30);
}

#[test]
fn c45_a_target_slider_away_and_back_retires_an_old_queued_key() {
    let (mut controller, mut target) = stepped_pair();
    let first = take_send(&mut key(&mut controller, -1, 0.10, 41, NOW + 10));
    assert!(key(&mut controller, -1, 0.10, 42, NOW + 11).is_empty());
    let held = apply(&controller, &mut target, first, NOW + 12);
    set_here(&mut target, 0.90);
    set_here(&mut target, 0.65);
    refresh(&mut controller, &mut target, Want::Full, 33, NOW + 14);
    let effects = controller.receive(&target.own, held, NOW + 17);
    assert!(!effects.iter().any(|effect| matches!(effect, LiveEffect::Send { .. })));
    refused(&mut controller, 42, PressRefusalReason::Superseded);
    assert_volume(&target, 0.65);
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
    let next = take_send(&mut key(&mut controller, 1, 0.10, 43, NOW + 18));
    apply(&controller, &mut target, next, NOW + 19);
    assert_volume(&target, 0.50);
}

#[test]
fn c45_measured_notice_updates_the_guard_while_unselected() {
    let (mut controller, mut target) = stepped_pair();
    let previous = current_edit(&controller, &target);
    controller.device.let_go();
    set_here(&mut target, 0.30);
    let id = peer(target.line, &controller.own);
    let notice = target.turn(NOW + 10, |device, turn| device.publish(id, nonce(59), Want::Brief, turn)).unwrap();
    controller.receive(&target.own, notice, NOW + 11);
    let current = current_edit(&controller, &target);
    assert!(current > previous);
    refresh(&mut controller, &mut target, Want::Brief, 33, NOW + 12);
    let id = peer(controller.line, &target.own);
    controller.turn(NOW + 15, |device, turn| assert!(device.steer(id, turn)));
    let step = take_send(&mut key(&mut controller, -1, 0.10, 42, NOW + 16));
    assert_eq!(body(&step)["with"]["edit"], current);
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
    assert!(key(&mut controller, -1, 1.0 / 15.0, 42, NOW + 14).is_empty());
    let paused = apply(&controller, &mut target, pause, NOW + 15);
    let next = take_send(&mut controller.receive(&target.own, paused, NOW + 17));
    apply(&controller, &mut target, next, NOW + 18);
    assert_volume(&target, 0.40 - 1.0 / 15.0);
}

#[test]
fn c45_p46_three_fast_keys_each_apply_once_despite_a_delayed_full() {
    let (mut controller, mut target) = stepped_pair();
    let mut step = take_send(&mut key(&mut controller, -1, 0.10, 41, NOW + 10));
    assert!(key(&mut controller, -1, 0.10, 42, NOW + 11).is_empty());
    assert!(key(&mut controller, -1, 0.10, 43, NOW + 12).is_empty());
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
fn c45_p46_older_refusal_drops_its_dependents_and_keeps_a_new_key() {
    let (mut controller, mut target) = stepped_pair();
    let step = take_send(&mut key(&mut controller, -1, 0.10, 41, NOW + 10));
    assert!(key(&mut controller, -1, 0.10, 42, NOW + 11).is_empty());
    set_here(&mut target, 0.40);
    refresh(&mut controller, &mut target, Want::Full, 33, NOW + 12);
    assert!(key(&mut controller, -1, 0.10, 43, NOW + 15).is_empty());
    let answer = take_send(&mut target.receive(&controller.own, step, NOW + 16));
    assert_eq!(body(&answer)["refused"], "changed");
    let next = take_send(&mut controller.receive(&target.own, answer, NOW + 17));
    refused(&mut controller, 42, PressRefusalReason::EarlierRefused);
    assert_eq!(sent(copy_frame(&next)).1.nonce, nonce(43));
    apply(&controller, &mut target, next, NOW + 18);
    assert_volume(&target, 0.30);
}

#[test]
fn c45_the_target_rechecks_the_edit_on_the_actual_player_turn() {
    let (mut controller, mut target) = stepped_pair();
    let step = take_send(&mut key(&mut controller, -1, 0.10, 41, NOW + 10));
    let incoming = target.receive(&controller.own, step, NOW + 11);
    let admitted = work(&incoming);
    // A loudness change can have the same scalar and ordinary player generation
    // by the time the admitted work runs. Its local edit is still new.
    target.player.volume_revision += 2;
    let refused = take_send(&mut target.finish(admitted, NOW + 12));
    assert_eq!(body(&refused)["refused"], "changed");
    assert!(target.player.applies.is_empty());
    assert_volume(&target, 0.75);
}

#[test]
fn c45_a_held_step_cannot_cross_revocation_and_a_new_grant_on_the_same_line() {
    let (mut controller, mut target) = stepped_pair();
    let old_step = take_send(&mut key(&mut controller, -1, 0.10, 41, NOW + 10));
    for node in [&mut controller, &mut target] {
        node.connected = false;
        node.poll(NOW + 11);
        node.connected = true;
    }
    let old_stamp = body(&old_step)["with"]["edit"].as_u64().unwrap();
    refresh(&mut controller, &mut target, Want::Full, 35, NOW + 12);
    refresh(&mut controller, &mut target, Want::Full, 36, NOW + 15);
    assert!(current_edit(&controller, &target) > old_stamp);
    let incoming = target.receive(&controller.own, old_step, NOW + 18);
    let reply = take_send(&mut target.finish(work(&incoming), NOW + 19));
    assert_eq!(body(&reply)["refused"], "changed");
    assert!(target.player.applies.is_empty());
    assert!(controller.receive(&target.own, reply, NOW + 20).is_empty());
}

#[test]
fn c45_p46_a_fresh_outside_level_is_the_next_keys_live_start() {
    let (mut controller, mut target) = stepped_pair();
    let step = take_send(&mut key(&mut controller, -1, 0.10, 41, NOW + 10));
    let answer = apply(&controller, &mut target, step, NOW + 11);
    controller.receive(&target.own, answer, NOW + 13);
    set_here(&mut target, 0.40);
    refresh(&mut controller, &mut target, Want::Full, 33, NOW + 15);
    let next = take_send(&mut key(&mut controller, -1, 1.0 / 15.0, 42, NOW + 18));
    apply(&controller, &mut target, next, NOW + 19);
    assert_volume(&target, 0.40 - 1.0 / 15.0);
}

#[test]
fn c45_a_c44_volume_only_confirmation_keeps_its_fulls_measurement() {
    let (mut controller, mut target) = selected_pair(true, false);
    target.device.enable_applied_volume();
    refresh(&mut controller, &mut target, Want::Full, 31, NOW);
    set_here(&mut target, 0.40);
    assert_eq!(refresh(&mut controller, &mut target, Want::Full, 32, NOW + 3)["applied_v1"], 17);
    assert!(!capable(&controller, NOW + 5));
    assert_eq!(controller.view(NOW + 5).unwrap().player.full.volume, 0.40);
    assert_eq!(refresh(&mut controller, &mut target, Want::Full, 33, NOW + 6), json!({"speaks":2,"t":"look","want":"full"}));
}

#[test]
fn c45_step_wire_bounds_and_one_host_decoder() {
    let step = LiveAsk::Do {
        command: Command::VolumeStep { count: -16, size: 0.000000000012345678901234568, edit: u64::MAX },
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
        let bad = LiveAsk::Do { command: Command::VolumeStep { count, size: 0.1, edit: 2 }, against: Against {
            at: At { generation: 0, minute: 0 }, queue_number: 0,
        }};
        assert!(bad.payload().is_none());
    }
}

#[derive(Debug)]
struct StepLedger {
    nonce: Nonce,
    observed_local_write: u64,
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
        let mut observed_local_write = 0;
        let mut ledger = Vec::new();
        for index in 0..40u8 {
            let at = NOW + 20 + u64::from(index) * 4;
            random ^= random << 13;
            random ^= random >> 7;
            random ^= random << 17;
            let effects = match random % 8 {
                0 | 1 | 2 => {
                    let id = index + 41;
                    ledger.push(StepLedger { nonce: nonce(id), observed_local_write, applied: 0, terminal: 0 });
                    key(&mut controller, if random & 8 == 0 { -1 } else { 1 }, 0.10, id, at)
                }
                3 => {
                    set_here(&mut target, if random & 8 == 0 { 0.4 } else { 0.75 });
                    Vec::new()
                }
                4 => {
                    let read = look(&mut controller, &target, Want::Full, 140 + index, at);
                    let answer = take_send(&mut target.receive(&controller.own, read, at + 1));
                    observed_local_write = target.player.volume_revision;
                    controller.receive(&target.own, answer, at + 2)
                }
                5 => {
                    if let Some(request) = staged.take() {
                        let command = body(&request);
                        let nonce = sent(copy_frame(&request)).1.nonce;
                        let local_write = target.player.volume_revision;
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
                            assert_eq!(entry.observed_local_write, local_write, "seed {seed}, turn {index}, {entry:?}");
                            let delta = command["with"]["count"].as_i64().unwrap() as f64 * command["with"]["size"].as_f64().unwrap();
                            assert_volume(&target, (before + delta).clamp(0.0, 1.0));
                        } else {
                            assert_volume(&target, before);
                        }
                        assert!(reply.replace((response, local_write)).is_none());
                    }
                    Vec::new()
                }
                6 => {
                    if let Some((response, local_write)) = reply.take() {
                        answered = Some(copy_frame(&response));
                        let effects = controller.receive(&target.own, response, at);
                        if effects.iter().any(|effect| matches!(effect, LiveEffect::VolumeApplied { .. })) {
                            observed_local_write = observed_local_write.max(local_write);
                        }
                        effects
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
