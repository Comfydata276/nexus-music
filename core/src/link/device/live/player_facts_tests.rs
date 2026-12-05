use super::*;

fn confirmed_pair() -> (Node, Node) {
    let (mut pc, mut phone) = pair();
    for node in [&mut pc, &mut phone] {
        node.device.enable_applied_song();
        node.device.enable_applied_sound();
    }
    phone.player.applied_status = Some(SoundStatus::Paused);
    let target = peer(pc.line, &phone.own);
    assert!(pc.turn(NOW, |device, turn| device.steer(target, turn)));
    pc.hear(&mut phone, Want::Full);
    (pc, phone)
}

#[test]
fn c48_answer_carries_song_and_sound_before_the_full() {
    let (mut pc, mut phone) = confirmed_pair();
    let target = peer(pc.line, &phone.own);
    let stale = pc.view(NOW).unwrap();
    let play = take_send(&mut pc.turn(NOW + 10, |device, turn|
        device.press_on_player(Some(&stale), Press::Play(true), nonce(11), turn)));
    let jobs = phone.receive(&pc.own, play, NOW + 11);
    // Player audio still belongs to no current queue when Play completes.
    phone.player.applied_status = Some(SoundStatus::Starting);
    let result = take_send(&mut phone.finish(work(&jobs), NOW + 12));
    pc.receive(&phone.own, result, NOW + 13);
    let view = pc.view(NOW + 13);
    let summary = pc.device.steering_presentation(view.as_ref(), NOW + 13, &|id, now| pc.authority(id, now)).0.unwrap();
    let facts = pc.device.remote_player_facts(target, summary.against, NOW + 13, &|id, now| pc.authority(id, now));
    assert_eq!(facts.song.as_deref(), Some("hill"));
    assert_eq!(facts.sound.unwrap().status, SoundStatus::Starting);
    assert!(pc.device.remote_player_facts(target, summary.against, NOW + 13, &|_, _| false).song.is_none());
    assert!(phone.turn(NOW + 14, |device, turn| device.publish_sound(|| Some(nonce(20)), &[], turn)).is_empty());
}

#[test]
fn c48_sound_notice_coalesces_per_peer_and_does_not_ask_for_a_look() {
    let (mut pc, mut phone) = confirmed_pair();
    let target = peer(pc.line, &phone.own);
    let against = pc.view(NOW).unwrap().against;
    let looks = pc.device.looks_due(NOW + 30);
    phone.player.sound();
    phone.player.applied_status = Some(SoundStatus::Playing);
    let mut effects = phone.turn(NOW + 20, |device, turn| device.publish_sound(|| Some(nonce(21)), &[], turn));
    assert_eq!(effects.len(), 1);
    pc.receive(&phone.own, take_send(&mut effects), NOW + 30);
    assert_eq!(pc.device.looks_due(NOW + 30), looks);
    let facts = |pc: &Node, now| pc.device.remote_player_facts(target, against, now, &|id, now| pc.authority(id, now));
    assert_eq!(facts(&pc, NOW + 30).sound.unwrap().status, SoundStatus::Playing);
    phone.player.position += 2.0;
    assert!(phone.turn(NOW + 31, |device, turn| device.publish_sound(|| Some(nonce(22)), &[], turn)).is_empty());
    for (ms, status) in [(500, SoundStatus::Buffering), (1019, SoundStatus::Stalled)] {
        phone.player.applied_status = Some(status);
        assert!(phone.turn(NOW + ms, |device, turn| device.publish_sound(|| Some(nonce(23)), &[], turn)).is_empty());
    }
    let stalled = take_send(&mut phone.turn(NOW + 1020, |device, turn| device.publish_sound(|| Some(nonce(24)), &[], turn)));
    let (_, packet) = sent(stalled);
    assert_eq!(LiveState::read(&packet.payload).unwrap().player_applied.unwrap().sound, Some(Some(SoundStatus::Stalled)));
}

fn mixed_exchange(new_pc: bool, new_phone: bool) -> Vec<Vec<u8>> {
    let (mut pc, mut phone) = pair();
    pc.device.enable_volume_steps();
    phone.device.enable_volume_steps();
    for (node, upgraded) in [(&mut pc, new_pc), (&mut phone, new_phone)] {
        if upgraded {
            node.device.enable_applied_song();
            node.device.enable_applied_sound();
            node.player.applied_status = Some(SoundStatus::Paused);
        }
    }
    let target = peer(pc.line, &phone.own);
    let reader = peer(phone.line, &pc.own);
    assert!(pc.turn(NOW, |device, turn| device.steer(target, turn)));
    let mut frames = Vec::new();
    let mut relay = |from: &Node, to: &mut Node, packet: LiveEffect, now| {
        let LiveEffect::Send { peer: frame, .. } = &packet else { panic!("expected a frame") };
        frames.push(serde_json::to_vec(frame).unwrap());
        to.receive(&from.own, packet, now)
    };
    for (at, n) in [(NOW, 31), (NOW + 1_000, 32)] {
        let look = pc.turn(at, |device, turn| device.ask(target, LiveAsk::Look(Want::Full), nonce(n), turn)).unwrap();
        let reply = take_send(&mut relay(&pc, &mut phone, look, at));
        relay(&phone, &mut pc, reply, at);
    }
    let at = NOW + 1_001;
    let step = take_send(&mut pc.turn(at, |device, turn| device.step_volume(-1, nonce(33), turn)));
    let effects = relay(&pc, &mut phone, step, at + 1);
    let reply = take_send(&mut phone.finish(work(&effects), at + 2));
    relay(&phone, &mut pc, reply, at + 3);
    let ordinary = phone.turn(at + 4, |device, turn| device.publish(reader, nonce(34), Want::Brief, turn)).unwrap();
    relay(&phone, &mut pc, ordinary, at + 4);
    assert!(phone.turn(at + 5, |device, turn| device.publish_sound(|| Some(nonce(35)), &[], turn)).is_empty());
    frames
}

#[test]
fn c48_mixed_steer_changes_only_the_initial_probe() {
    let old = mixed_exchange(false, false);
    let new_reader = mixed_exchange(true, false);
    assert_ne!(new_reader[0], old[0]);
    assert_eq!(new_reader[1..], old[1..]);
    assert_eq!(mixed_exchange(false, true), old);
}

#[test]
fn c48_sound_facts_reject_reordered_samples_and_keep_volume_serial_separate() {
    let (mut pc, mut phone) = confirmed_pair();
    let target = peer(pc.line, &phone.own);
    let reader = peer(phone.line, &pc.own);
    let prior = pc.view(NOW).unwrap().against;
    phone.player.applied_status = Some(SoundStatus::Starting);
    let hold = phone.turn(NOW + 10, |device, turn| device.publish(reader, nonce(51), Want::Brief, turn)).unwrap();
    phone.player.applied_status = Some(SoundStatus::Playing);
    let newer = phone.turn(NOW + 11, |device, turn| device.publish(reader, nonce(52), Want::Brief, turn)).unwrap();
    pc.receive(&phone.own, newer, NOW + 12);
    pc.receive(&phone.own, hold, NOW + 13);
    assert_eq!(pc.device.remote_player_facts(target, prior, NOW + 13, &|_, _| true).sound.unwrap().status, SoundStatus::Playing);
    phone.device.enable_applied_volume();
    assert_eq!(phone.device.applied_serial, Some(0));
    let legacy_offer = LiveAsk::Look(Want::Full).payload_with_offer(SPEAKS, APPLIED_VOLUME).unwrap();
    let ask = ToPeer { to: phone.own.place, nonce: nonce(53), kind: PeerKind::Ask, number: Some(request(10)), payload: legacy_offer };
    let (_, reply) = sent(take_send(&mut phone.receive_marked(MarkedPeer::at_ingress(phone.line, ask.forward(&pc.own)), NOW + 14)));
    let state = LiveState::read(&reply.payload).unwrap();
    assert!(matches!(state.applied, Some(AppliedState::Confirmed { sample: 1, mask: APPLIED_VOLUME })));
    assert!(state.player_applied.is_none());
}

#[test]
fn c48_reconnected_reader_drops_sound_until_it_confirms_again() {
    let (mut pc, mut phone) = confirmed_pair();
    let old_line = pc.line;
    pc.line = LineId { line_generation: old_line.line_generation + 1, ..old_line };
    pc.device.ready(pc.line, ready(&pc.own, vec![phone.own.clone()]), NOW + 1);
    let target = peer(pc.line, &phone.own);
    pc.hear_at(&mut phone, Want::Brief, NOW + 2);
    assert!(pc.turn(NOW + 3, |device, turn| device.steer(target, turn)));
    let before = pc.rows(NOW + 4);
    let looks = pc.device.looks_due(NOW + 4);
    phone.device.rule.moved();
    phone.player.sound();
    phone.player.applied_status = Some(SoundStatus::Playing);
    let notice = take_send(&mut phone.turn(NOW + 4, |device, turn| device.publish_sound(|| Some(nonce(61)), &[], turn)));
    assert!(pc.receive(&phone.own, notice, NOW + 4).is_empty());
    let after = pc.rows(NOW + 4);
    assert_eq!((&after[0].about, after[0].playing), (&before[0].about, before[0].playing));
    assert_eq!(pc.device.looks_due(NOW + 4), looks);
    assert!(pc.device.peer(target).unwrap().notice_look_owed.is_none());
    assert!(pc.device.remote_player_facts(target, phone.against(), NOW + 4, &|_, _| true).sound.is_none());
}

#[test]
fn c48_an_unselected_row_uses_the_ordinary_brief_at_the_same_version() {
    let (mut pc, mut phone) = confirmed_pair();
    let reader = peer(phone.line, &pc.own);
    phone.player.sound();
    phone.player.applied_status = Some(SoundStatus::Playing);
    let notice = phone.turn(NOW + 1, |device, turn| device.publish(reader, nonce(62), Want::Brief, turn)).unwrap();
    pc.receive(&phone.own, notice, NOW + 1);
    pc.device.let_go();
    let at = NOW + LOOK_IDLE_MS;
    phone.player.facts.playing = false;
    phone.player.facts.sounding_queue = None;
    pc.hear_at(&mut phone, Want::Brief, at);
    let row = &pc.rows(at)[0];
    assert!(!row.playing, "{}", row.about);
    assert_eq!(row.about, "Paused on North Arcade");
}

#[test]
fn c48_a_newer_sound_notice_leaves_ordinary_discovery_and_full_intact() {
    for (transition_first, ordinary_first) in [(false, true), (true, true), (true, false)] {
        let (mut pc, mut phone) = confirmed_pair();
        let reader = peer(phone.line, &pc.own);
        let target = peer(pc.line, &phone.own);
        phone.device.rule.moved();
        phone.player.current = "new-track";
        phone.player.applied_status = Some(SoundStatus::Starting);
        let at = NOW + 1_000;
        if transition_first {
            let transition = take_send(&mut phone.turn(at, |device, turn| device.publish_sound(|| Some(nonce(63)), &[], turn)));
            pc.receive(&phone.own, transition, at);
            let view = pc.view(at);
            let summary = pc.device.steering_presentation(view.as_ref(), at, &|_, _| true).0.unwrap();
            assert_eq!(summary.title, "Harbour Road");
            assert!(pc.device.peer(target).unwrap().notice_look_owed.is_none());
        }
        if ordinary_first {
            let ordinary = phone.turn(at + 1, |device, turn| device.publish(reader, nonce(64), Want::Brief, turn)).unwrap();
            pc.receive(&phone.own, ordinary, at + 1);
            assert_eq!(pc.device.peer(target).unwrap().notice_look_owed, Some(at + 1));
        }
        pc.hear_at(&mut phone, Want::Full, at + 2);
        let full = pc.view(at + 2).unwrap();
        assert!(!full.stale);
        assert_eq!(full.against, phone.against());
        assert_eq!(full.player.full.now.as_ref().unwrap().title, "Harbour Road");
        assert_eq!(full.player.full.queue.len(), phone.player.queued.len());
    }
}

#[test]
fn c48_ordinary_notice_waiting_for_its_turn_carries_the_transition_once() {
    let (mut pc, mut phone) = confirmed_pair();
    let target = peer(phone.line, &pc.own);
    phone.player.sound();
    phone.player.applied_status = Some(SoundStatus::Playing);
    for at in [NOW + 1, NOW + 250] {
        assert!(phone.turn(at, |device, turn|
            device.publish_sound(|| Some(nonce(65)), &[target], turn)).is_empty());
    }
    let ordinary = phone.turn(NOW + 500, |device, turn|
        device.publish(target, nonce(66), Want::Brief, turn)).unwrap();
    let LiveEffect::Send { peer: packet, .. } = &ordinary else { panic!("expected a notice") };
    let facts = LiveState::read(&packet.payload).unwrap().player_applied.unwrap();
    assert!(!facts.sound_notice);
    assert_eq!(facts.sound, Some(Some(SoundStatus::Playing)));
    pc.receive(&phone.own, ordinary, NOW + 501);
    assert!(phone.turn(NOW + 502, |device, turn|
        device.publish_sound(|| Some(nonce(67)), &[], turn)).is_empty());
}
