use super::*;

fn refused(node: &mut Node, target: LivePeer, key: Nonce, reason: PressRefusalReason) {
    let outcomes = node.device.take_press_outcomes();
    assert!(matches!(&outcomes[..], [LiveEffect::PressRefused { peer: Some(peer), line: Some(line), nonce, reason: actual, .. }]
        if *peer == target && *line == target.line && *nonce == key && *actual == reason), "{outcomes:?}");
    assert!(node.device.take_press_outcomes().is_empty());
}

#[test]
fn pre_stage_queue_full() {
    let (mut controller, player) = pair();
    let target = peer(controller.line, &player.own);
    for n in 0..MOST_PRESSED {
        let out = controller.turn(NOW, |device, turn| device.pause_row(target, nonce(n as u8 + 1), turn));
        assert!(out.is_empty(), "{out:?}");
    }
    let key = nonce(90);
    let out = controller.turn(NOW, |device, turn| device.pause_row(target, key, turn));
    assert!(matches!(&out[..], [LiveEffect::Say(s)] if *s == words::steering_presses_full(player.own.name.as_str())));
    refused(&mut controller, target, key, PressRefusalReason::QueueFull);
}

#[test]
fn pre_stage_older_view() {
    let (mut controller, mut player, target) = c41_steered_pair();
    let before = controller.view(NOW).unwrap();
    player.player.facts.queue_number += 1;
    player.device.rule.moved();
    controller.hear_at(&mut player, Want::Full, NOW + 1);
    let key = nonce(91);
    let out = controller.turn(NOW + 2, |device, turn| device.press(Some(&before), Press::Seek(42.0), key, turn));
    assert!(matches!(&out[..], [LiveEffect::Say(s)] if s == words::STEERING_VIEW_CHANGED));
    refused(&mut controller, target, key, PressRefusalReason::OlderView);
}

#[test]
fn pre_stage_no_volume_permission() {
    let (mut controller, mut player, target) = c41_steered_pair();
    player.player.facts.can_set_volume = false;
    controller.hear_at(&mut player, Want::Full, NOW + 1);
    let key = nonce(92);
    let out = controller.turn(NOW + 2, |device, turn| device.press(None, Press::Volume(0.4), key, turn));
    assert!(matches!(&out[..], [LiveEffect::Say(s)] if *s == words::remote_volume_unavailable(player.own.name.as_str())));
    refused(&mut controller, target, key, PressRefusalReason::NoVolumePermission);
}

#[test]
fn pre_stage_expired() {
    let (mut controller, player) = pair();
    let target = peer(controller.line, &player.own);
    let key = nonce(93);
    assert!(controller.turn(NOW, |device, turn| device.pause_row(target, key, turn)).is_empty());
    assert!(matches!(&controller.poll(NOW + MOVE_MS)[..], [LiveEffect::Say(_)]));
    refused(&mut controller, target, key, PressRefusalReason::Expired);
}

#[test]
fn pre_stage_superseded() {
    let (mut controller, player) = pair();
    let target = peer(controller.line, &player.own);
    assert!(controller.turn(NOW, |device, turn| device.steer(target, turn)));
    let key = nonce(94);
    assert!(controller.turn(NOW, |device, turn| device.press(None, Press::Volume(0.4), key, turn)).is_empty());
    let later = nonce(95);
    assert!(controller.turn(NOW + 1, |device, turn| device.press(None, Press::Volume(0.5), later, turn)).is_empty());
    refused(&mut controller, target, key, PressRefusalReason::Superseded);
}

#[test]
fn pre_stage_earlier_refused() {
    let (mut controller, mut player, target) = c41_steered_pair();
    player.player.can_pause = false;
    let pause = nonce(96);
    let ask = take_send(&mut controller.turn(NOW, |device, turn| device.press(None, Press::Play(false), pause, turn)));
    let volume = nonce(97);
    assert!(controller.turn(NOW + 1, |device, turn| device.press(None, Press::Volume(0.4), volume, turn)).is_empty());
    let work = work(&player.receive(&controller.own, ask, NOW + 2));
    let reply = take_send(&mut player.finish(work, NOW + 3));
    let out = controller.receive(&player.own, reply, NOW + 4);
    assert!(out.iter().any(|effect| matches!(effect, LiveEffect::Answered { id, answer: Some(LiveAnswer::Refused(_)) } if id.nonce == pause)));
    refused(&mut controller, target, volume, PressRefusalReason::EarlierRefused);
}

#[test]
fn pre_stage_selection_changed() {
    for close in [false, true] {
        let (mut controller, player) = pair();
        let target = peer(controller.line, &player.own);
        assert!(controller.turn(NOW, |device, turn| device.steer(target, turn)));
        let key = nonce(98);
        assert!(controller.turn(NOW, |device, turn| device.press(None, Press::Volume(0.4), key, turn)).is_empty());
        if close {
            assert!(matches!(&controller.device.close(controller.line, NOW + 1)[..], [LiveEffect::Say(_)]));
        } else {
            controller.device.let_go();
        }
        let reason = if close { PressRefusalReason::SelectionChanged } else { PressRefusalReason::LetGo };
        refused(&mut controller, target, key, reason);
    }
}

#[test]
fn a_press_without_any_line_still_resolves_under_its_nonce() {
    let mut device = LiveDevice::new(Here::Phone);
    let mut player = Player::new();
    let mut turn = LiveTurn { now_ms: NOW, authorized: &|_, _| false, player: &mut player };
    let key = nonce(99);
    assert!(matches!(&device.press(None, Press::Volume(0.4), key, &turn)[..],
        [LiveEffect::Say(s)] if s == words::NOT_HERE));
    assert!(matches!(&device.take_press_outcomes()[..],
        [LiveEffect::PressRefused { peer: None, line: None, nonce, reason: PressRefusalReason::NoSelection, .. }] if *nonce == key));
    assert!(device.close(NEW_LINE, NOW).is_empty());
    device.play_here(nonce(100), &mut turn);
    assert!(matches!(&device.take_press_outcomes()[..],
        [LiveEffect::PressRefused { peer: None, line: None, reason: PressRefusalReason::NoSelection, .. }]));
    assert!(device.continue_from(DeviceId::new(7).unwrap(), None, &mut turn).is_none());
    assert!(device.take_press_outcomes().is_empty(), "an absent nonce is never filled in");
}

#[test]
fn an_obsoleted_selection_read_resolves_under_its_own_press() {
    let (mut controller, mut player) = pair();
    let target = peer(controller.line, &player.own);
    controller.player.facts.playing = false;
    controller.player.facts.sounding_queue = None;
    player.player.sound();
    controller.hear(&mut player, Want::Brief);
    let choice = nonce(101);
    let look = take_send(&mut controller.turn(NOW + 1, |device, turn| device.choose(target, false, choice, turn)));
    let reply = take_send(&mut player.receive(&controller.own, look, NOW + 2));
    let take = nonce(102);
    assert!(controller.turn(NOW + 3, |device, turn| device.continue_from(target.device, Some(take), turn))
        .unwrap().iter().any(|effect| matches!(effect, LiveEffect::Send { peer, .. } if peer.nonce == take)));
    assert!(matches!(&controller.device.take_press_outcomes()[..],
        [LiveEffect::Unknown(id)] if id.peer == target && id.nonce == choice));
    assert!(controller.receive(&player.own, reply, NOW + 4).is_empty());
    assert!(controller.device.take_press_outcomes().is_empty());
}

/// The steer search uses fresh nonces for presses, discovery and handover asks alike.
/// Only a send with a tracked press nonce moves a client press to the staged phase.
#[derive(Default)]
pub(super) struct PressLedger {
    presses: BTreeMap<Nonce, (ExpectedPress, PressPhase)>,
}

#[derive(Debug)]
enum ExpectedPress {
    Remote { peer: Option<LivePeer>, line: Option<LineId>, refusal: Option<PressRefusalReason> },
    Here,
}

#[derive(PartialEq, Eq)]
enum PressPhase {
    Waiting,
    Staged,
    Ended,
}

impl PressLedger {
    pub(super) fn pressed(&mut self, nonce: Nonce, peer: Option<LivePeer>, line: Option<LineId>, refusal: Option<PressRefusalReason>) {
        self.register(nonce, ExpectedPress::Remote { peer, line: peer.map(|peer| peer.line).or(line), refusal });
    }

    pub(super) fn routed_here(&mut self, nonce: Nonce) {
        self.register(nonce, ExpectedPress::Here);
    }

    fn register(&mut self, nonce: Nonce, expected: ExpectedPress) {
        assert!(self.presses.insert(nonce, (expected, PressPhase::Waiting)).is_none());
    }

    pub(super) fn effect(&mut self, effect: &LiveEffect) {
        match effect {
            LiveEffect::Send { line, peer, .. } if peer.kind == PeerKind::Ask => {
                if let Some((expected, phase)) = self.presses.get_mut(&peer.nonce) {
                    assert!(*phase == PressPhase::Waiting, "second stage for {:?}", peer.nonce);
                    assert!(matches!(expected, ExpectedPress::Remote { peer: Some(target), refusal: None, .. }
                        if target.line == *line && target.place == peer.to), "unexpected send: {effect:?}, {expected:?}");
                    *phase = PressPhase::Staged;
                }
            }
            LiveEffect::Answered { id, .. } | LiveEffect::Unknown(id) | LiveEffect::NotDelivered(id) => {
                if let Some((expected, phase)) = self.presses.get_mut(&id.nonce) {
                    assert!(*phase == PressPhase::Staged, "invalid wire receipt: {effect:?}");
                    assert!(matches!(expected, ExpectedPress::Remote { peer: Some(target), .. } if *target == id.peer),
                        "wrong receipt peer: {effect:?}, {expected:?}");
                    *phase = PressPhase::Ended;
                }
            }
            LiveEffect::PressRefused { peer, line, nonce, reason, .. } => {
                let (expected, phase) = self.presses.get_mut(nonce).expect("refused a nonce never given as a press");
                assert!(*phase == PressPhase::Waiting, "invalid pre-stage refusal: {effect:?}");
                assert!(matches!(expected, ExpectedPress::Remote { peer: target, line: expected_line, refusal }
                    if *target == *peer && *expected_line == *line && refusal.is_none_or(|expected| expected == *reason)),
                    "wrong refusal: {effect:?}, {expected:?}");
                *phase = PressPhase::Ended;
            }
            LiveEffect::PressRoutedHere { nonce } => {
                let (expected, phase) = self.presses.get_mut(nonce).expect("routed a nonce never given as a press");
                assert!(*phase == PressPhase::Waiting && matches!(expected, ExpectedPress::Here),
                    "unexpected local route: {effect:?}, {expected:?}");
                *phase = PressPhase::Ended;
            }
            LiveEffect::PressOutcomesLost => panic!("a drained turn lost outcomes"),
            _ => {}
        }
    }

    pub(super) fn all_ended(&self, seed: u64) {
        let pending: Vec<_> = self.presses.iter().filter_map(|(key, (_, phase))| (*phase != PressPhase::Ended).then_some(key)).collect();
        assert!(pending.is_empty(), "seed {seed}, presses missing outcomes: {pending:?}");
    }
}

#[test]
fn the_resend_receipt_does_not_resolve_the_original_press_again() {
    let (mut controller, mut player, target) = c41_steered_pair();
    let shown = controller.view(NOW).unwrap();
    let key = nonce(110);
    let mut ledger = PressLedger::default();
    ledger.pressed(key, Some(target), None, None);
    let mut out = controller.turn(NOW + 1, |device, turn| device.press(Some(&shown), Press::Play(false), key, turn));
    let pause = take_send(&mut out);
    ledger.effect(&pause);
    player.device.rule.moved();
    let refused = take_send(&mut player.receive(&controller.own, pause, NOW + 2));
    let received = controller.receive(&player.own, refused, NOW + 3);
    assert!(matches!(&received[..],
        [LiveEffect::Answered { id, answer: Some(LiveAnswer::Refused(Why::Changed)) }] if id.nonce == key));
    ledger.effect(&received[0]);
    ledger.all_ended(0);

    let mut looked = busy_witness_look(&mut controller, &mut player, Want::Full, NOW + 3, 111);
    let resend = take_send(&mut looked);
    let LiveEffect::Send { peer: frame, .. } = &resend else { unreachable!() };
    let resend_key = frame.nonce;
    assert_ne!(key, resend_key);
    ledger.effect(&resend);
    for effect in &looked {
        ledger.effect(effect);
    }
    let work = work(&player.receive(&controller.own, resend, NOW + 9));
    let reply = take_send(&mut player.finish(work, NOW + 10));
    let out = controller.receive(&player.own, reply, NOW + 11);
    assert!(matches!(&out[..],
        [LiveEffect::Answered { id, answer: Some(LiveAnswer::Changed) }] if id.peer == target && id.nonce == resend_key));
    ledger.effect(&out[0]);
    assert!(controller.device.take_press_outcomes().is_empty());
    ledger.all_ended(0);

    let view = controller.view(NOW + 11);
    let (summary, _) = controller.device.steering_presentation(view.as_ref(), NOW + 11, &|peer, now| controller.authority(peer, now));
    assert!(summary.is_some_and(|summary| !summary.playing));
}

#[test]
fn c42_r2_invalid_seek_does_not_report_queue_full() {
    let (mut controller, _, target) = c41_steered_pair();
    let view = controller.view(NOW).unwrap();
    let key = nonce(120);
    let out = controller.turn(NOW + 1, |device, turn| device.press(Some(&view), Press::Seek(86_401.0), key, turn));
    assert!(matches!(&out[..], [LiveEffect::Say(s)] if *s == words::steering_presses_dropped("Pocket", 1)));
    assert!(controller.device.peer(target).unwrap().outgoing.is_none());
    refused(&mut controller, target, key, PressRefusalReason::InvalidInput);
}

#[test]
fn c42_r3_an_aged_view_differs_from_an_overtaken_capture() {
    let (mut controller, _, target) = c41_steered_pair();
    let captured = controller.view(NOW).unwrap();
    let at = NOW + FRESH_MS;
    for (view, key, reason) in [
        (None, nonce(125), PressRefusalReason::ViewUnavailable),
        (Some(&captured), nonce(126), PressRefusalReason::OlderView),
    ] {
        let out = controller.turn(at, |device, turn| device.press(view, Press::Toggle, key, turn));
        assert!(matches!(&out[..], [LiveEffect::Say(s)] if s == words::STEERING_VIEW_CHANGED));
        refused(&mut controller, target, key, reason);
    }
}

#[test]
fn c42_r3_give_cannot_build_from_an_aged_full() {
    let (mut controller, mut player) = pair();
    let target = peer(controller.line, &player.own);
    controller.hear(&mut player, Want::Full);
    let key = nonce(127);
    assert!(controller.turn(NOW + FRESH_MS, |device, turn| device.give(target, key, turn)).is_none());
    refused(&mut controller, target, key, PressRefusalReason::ViewUnavailable);
}

#[test]
fn c42_r2_give_reports_local_work_with_a_fresh_remote_full() {
    let (mut controller, mut player) = pair();
    let target = peer(controller.line, &player.own);
    controller.hear(&mut player, Want::Full);
    controller.device.local_wait(NOW, 1_000);
    let key = nonce(121);
    assert!(controller.turn(NOW + 1, |device, turn| device.give(target, key, turn)).is_none());
    refused(&mut controller, target, key, PressRefusalReason::LocalBusy);
}

#[test]
fn c42_r2_held_press_never_inherits_an_unopened_lines_identity() {
    let (mut controller, mut player, target) = c41_steered_pair();
    assert_ne!(target.line, NEW_LINE);
    controller.device.close(NEW_LINE, NOW + 1);
    assert!(controller.device.steering().is_some());
    let key = nonce(122);
    let out = controller.turn(NOW + 2, |device, turn| device.play_here(key, turn));
    assert!(matches!(&out[..], [LiveEffect::Say(s)] if s == words::NOT_HERE));
    let outcomes = controller.device.take_press_outcomes();
    assert!(matches!(&outcomes[..],
        [LiveEffect::PressRefused { peer: None, line: Some(line), nonce, reason: PressRefusalReason::SelectionChanged, .. }]
        if *line == target.line && *nonce == key), "{outcomes:?}");

    let new_line = LineId { line_generation: NEW_LINE.line_generation + 1, ..NEW_LINE };
    controller.line = new_line;
    controller.device.ready(new_line, ready(&controller.own, vec![player.own.clone()]), NOW + 3);
    let new_target = peer(new_line, &player.own);
    assert_eq!(controller.device.selected_peer(), Some(new_target));
    controller.hear_at(&mut player, Want::Full, NOW + 5);
    controller.device.close(new_line, NOW + 6);
    controller.turn(NOW + 7, |device, turn| device.play_here(nonce(124), turn));
    let outcomes = controller.device.take_press_outcomes();
    assert!(matches!(&outcomes[..], [LiveEffect::PressRefused { line: Some(line), .. }] if *line == new_line), "{outcomes:?}");
}

#[test]
fn c42_r2_undrained_outcomes_are_bounded_and_report_loss_once() {
    let mut device = LiveDevice::new(Here::Phone);
    let mut player = Player::new();
    let turn = LiveTurn { now_ms: NOW, authorized: &|_, _| false, player: &mut player };
    let press = |device: &mut LiveDevice, n: usize| {
        let nonce = nonce(n as u8);
        let out = device.press(None, Press::Volume(0.4), nonce, &turn);
        assert!(matches!(&out[..], [LiveEffect::Say(s)] if s == words::NOT_HERE));
    };

    for n in 0..PRESS_OUTCOME_LIMIT {
        press(&mut device, n);
    }
    let full = device.take_press_outcomes();
    assert_eq!(full.len(), PRESS_OUTCOME_LIMIT);
    for (n, effect) in full.iter().enumerate() {
        assert!(matches!(effect, LiveEffect::PressRefused { nonce: key, .. } if *key == nonce(n as u8)));
    }
    assert!(device.take_press_outcomes().is_empty());

    for n in 0..(2 * PRESS_OUTCOME_LIMIT) {
        press(&mut device, n);
    }
    assert_eq!(device.press_outcomes.kept.len(), PRESS_OUTCOME_LIMIT);
    let over = device.take_press_outcomes();
    assert_eq!(over.len(), PRESS_OUTCOME_LIMIT + 1);
    assert!(matches!(over.last(), Some(LiveEffect::PressOutcomesLost)));
    for (n, effect) in over[..PRESS_OUTCOME_LIMIT].iter().enumerate() {
        assert!(matches!(effect, LiveEffect::PressRefused { nonce: key, .. } if *key == nonce(n as u8)));
    }
    assert!(device.take_press_outcomes().is_empty());

    press(&mut device, 220);
    assert!(matches!(&device.take_press_outcomes()[..],
        [LiveEffect::PressRefused { nonce: key, .. }] if *key == nonce(220)));
}

#[test]
fn c42_r2_local_add_play_and_continue_settle_only_as_routed_here() {
    let (mut controller, mut paused) = pair();
    controller.hear(&mut paused, Want::Brief);
    let mut ledger = PressLedger::default();
    let add = nonce(126);
    let play = nonce(127);
    let resume = nonce(128);
    for key in [add, play, resume] {
        ledger.routed_here(key);
    }
    let ids = ["hill".into()];
    assert!(controller.turn(NOW + 1, |device, turn| device.add(&ids, false, add, turn)).is_none());
    assert!(controller.turn(NOW + 2, |device, turn| device.play(&ids, 0, "", play, turn)).is_none());
    assert!(controller.turn(NOW + 3, |device, turn| device.continue_from(paused.own.device, Some(resume), turn)).is_none());
    for effect in controller.device.take_press_outcomes() {
        ledger.effect(&effect);
    }
    ledger.all_ended(0);
    assert!(controller.device.take_press_outcomes().is_empty());
}

#[test]
fn c42_r2_close_of_a_full_roster_keeps_every_queued_outcome() {
    let own = place(1, "This PC");
    let others: Vec<_> = (2..=line::MAX_PLACES as u8).map(|n| place(n, "Phone")).collect();
    let mut controller = Node::new(&own, others.clone());
    let mut ledger = PressLedger::default();
    let mut next = 0;
    for (index, place) in others.iter().enumerate() {
        let target = peer(controller.line, place);
        let key = nonce(next);
        next += 1;
        ledger.pressed(key, Some(target), None, None);
        // Keep all selection reads outstanding while letting the line's
        // Ask window turn over between the two groups.
        let at = NOW + if index < 7 { 0 } else { 1_000 };
        let effects = controller.turn(at, |device, turn| device.choose(target, false, key, turn));
        assert!(matches!(&effects[..], [LiveEffect::Send { .. }]));
        ledger.effect(&effects[0]);
        assert!(controller.device.take_press_outcomes().is_empty());
    }
    for place in &others {
        let target = peer(controller.line, place);
        for _ in 0..MOST_PRESSED {
            let key = nonce(next);
            next += 1;
            ledger.pressed(key, Some(target), None, Some(PressRefusalReason::SelectionChanged));
            assert!(controller.turn(NOW + 1_001, |device, turn| device.pause_row(target, key, turn)).is_empty());
            assert!(controller.device.take_press_outcomes().is_empty());
        }
    }
    for effect in controller.device.close(controller.line, NOW + 1_002) {
        ledger.effect(&effect);
    }
    let outcomes = controller.device.take_press_outcomes();
    assert_eq!(outcomes.len(), (line::MAX_PLACES - 1) * MOST_PRESSED);
    for effect in outcomes {
        ledger.effect(&effect);
    }
    ledger.all_ended(0);
    assert!(controller.device.take_press_outcomes().is_empty());
}

#[test]
fn c42_r2_ledger_checks_retired_peers_across_reopens_and_late_answers() {
    let (mut controller, mut player) = pair();
    controller.player.facts.playing = false;
    controller.player.facts.sounding_queue = None;
    let mut ledger = PressLedger::default();
    for step in 0..12 {
        let now = NOW + step * 100;
        let target = peer(controller.line, &player.own);
        let choice = nonce(step as u8 * 3 + 1);
        let pending = nonce(step as u8 * 3 + 2);
        let lost = nonce(step as u8 * 3 + 3);
        ledger.pressed(choice, Some(target), None, None);
        let send = take_send(&mut controller.turn(now, |device, turn| device.choose(target, false, choice, turn)));
        ledger.effect(&send);
        let late_full = take_send(&mut player.receive(&controller.own, send, now + 1));
        ledger.pressed(pending, Some(target), None, Some(PressRefusalReason::SelectionChanged));
        assert!(controller.turn(now + 2, |device, turn| device.pause_row(target, pending, turn)).is_empty());

        let early = LineId { line_generation: controller.line.line_generation + 1, ..controller.line };
        let mut out = controller.device.close(early, now + 3);
        out.extend(controller.device.take_press_outcomes());
        for effect in &out {
            ledger.effect(effect);
        }
        ledger.pressed(lost, None, Some(target.line), Some(PressRefusalReason::SelectionChanged));
        controller.turn(now + 4, |device, turn| device.play_here(lost, turn));
        for effect in controller.device.take_press_outcomes() {
            ledger.effect(&effect);
        }
        ledger.all_ended(step);

        controller.device.let_go();
        controller.line.line_generation += 2;
        player.line.line_generation += 2;
        controller.device.ready(controller.line, ready(&controller.own, vec![player.own.clone()]), now + 5);
        player.device.ready(player.line, ready(&player.own, vec![controller.own.clone()]), now + 5);
        let (_, frame) = sent(late_full);
        let late = MarkedPeer::at_ingress(target.line, frame.forward(&player.own));
        assert!(controller.receive_marked(late, now + 6).is_empty());
        assert!(controller.device.take_press_outcomes().is_empty());
    }
}
