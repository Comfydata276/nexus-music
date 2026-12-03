use super::*;

fn refused(node: &mut Node, target: LivePeer, key: Nonce, reason: PressRefusalReason) {
    let outcomes = node.device.take_press_outcomes();
    assert!(matches!(&outcomes[..], [LiveEffect::PressRefused { peer: Some(peer), line: Some(line), nonce, reason: actual }]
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
        refused(&mut controller, target, key, PressRefusalReason::SelectionChanged);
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
        [LiveEffect::PressRefused { peer: None, line: None, nonce, reason: PressRefusalReason::SelectionChanged }] if *nonce == key));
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
    presses: BTreeMap<Nonce, PressPhase>,
}

#[derive(PartialEq, Eq)]
enum PressPhase {
    Waiting,
    Staged,
    Ended,
}

impl PressLedger {
    pub(super) fn pressed(&mut self, nonce: Nonce) {
        assert!(self.presses.insert(nonce, PressPhase::Waiting).is_none());
    }

    pub(super) fn effect(&mut self, effect: &LiveEffect) {
        match effect {
            LiveEffect::Send { peer, .. } if peer.kind == PeerKind::Ask => {
                if let Some(phase) = self.presses.get_mut(&peer.nonce) {
                    assert!(*phase == PressPhase::Waiting, "second stage for {:?}", peer.nonce);
                    *phase = PressPhase::Staged;
                }
            }
            LiveEffect::Answered { id, .. } | LiveEffect::Unknown(id) | LiveEffect::NotDelivered(id) => {
                if let Some(phase) = self.presses.get_mut(&id.nonce) {
                    assert!(*phase == PressPhase::Staged, "invalid wire receipt: {effect:?}");
                    *phase = PressPhase::Ended;
                }
            }
            LiveEffect::PressRefused { nonce, .. } => {
                let phase = self.presses.get_mut(nonce).expect("refused a nonce never given as a press");
                assert!(*phase == PressPhase::Waiting, "invalid pre-stage refusal: {effect:?}");
                *phase = PressPhase::Ended;
            }
            _ => {}
        }
    }

    pub(super) fn all_ended(&self, seed: u64) {
        let pending: Vec<_> = self.presses.iter().filter_map(|(key, phase)| (*phase != PressPhase::Ended).then_some(key)).collect();
        assert!(pending.is_empty(), "seed {seed}, presses missing outcomes: {pending:?}");
    }
}

#[test]
fn the_resend_receipt_does_not_resolve_the_original_press_again() {
    let (mut controller, mut player, target) = c41_steered_pair();
    let shown = controller.view(NOW).unwrap();
    let key = nonce(110);
    let mut ledger = PressLedger::default();
    ledger.pressed(key);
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
