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
            node.device.enable_applied_list();
            node.device.enable_applied_mute();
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

#[test]
fn c48_the_remote_start_installs_the_list_only_between_confirmed_peers() {
    let list = SourceList::Playlist { id: "evening-list".into() };
    for (controller_on, target_on, injected) in [(true, true, false), (true, false, false), (false, true, true)] {
        let (mut pc, mut phone) = pair();
        if controller_on { pc.device.enable_applied_list(); }
        if target_on { phone.device.enable_applied_list(); }
        let target = peer(pc.line, &phone.own);
        pc.turn(NOW, |device, turn| assert!(device.steer(target, turn)));
        pc.hear(&mut phone, Want::Full);
        let start = take_send(&mut pc.turn(NOW + 10, |device, turn|
            device.play_from(&["hill".into(), "bay".into()], 0, "Evening", Some(list.clone()), nonce(57), turn).unwrap()));
        let (line, mut frame) = sent(start);
        let mut body: serde_json::Value = serde_json::from_slice(frame.payload.bytes()).unwrap();
        let negotiated = controller_on && target_on;
        assert_eq!(body["with"].get("list"), negotiated.then(|| serde_json::to_value(&list).unwrap()).as_ref());
        if injected {
            body["with"]["list"] = serde_json::to_value(&list).unwrap();
            frame.payload = Payload::read(body.to_string().as_bytes()).unwrap();
        }
        let effects = phone.receive(&pc.own, LiveEffect::Send { line, peer: frame, until_ms: None }, NOW + 11);
        phone.finish(work(&effects), NOW + 12);
        assert_eq!(phone.player.applied_source, negotiated.then_some(list.clone()));
        phone.player.sound();
        let answer = take_send(&mut phone.poll(NOW + 13));
        pc.receive(&phone.own, answer, NOW + 14);
        let view = pc.view(NOW + 14);
        let summary = pc.device.steering_presentation(view.as_ref(), NOW + 14, &|_, _| true).0.unwrap();
        assert_eq!(pc.device.remote_player_facts(target, summary.against, NOW + 14, &|_, _| true).list,
            negotiated.then_some(list.clone()));
    }
}

#[test]
fn c48_mute_distinguishes_zero_before_and_after_an_applied_step() {
    let (mut pc, mut phone) = pair();
    for node in [&mut pc, &mut phone] {
        node.device.enable_volume_steps();
        node.device.enable_applied_mute();
    }
    phone.player.muted = true;
    let target = peer(pc.line, &phone.own);
    assert!(pc.turn(NOW, |device, turn| device.steer(target, turn)));
    pc.hear(&mut phone, Want::Full);
    let before = pc.view(NOW).unwrap().against;
    assert_eq!(pc.device.steering_volume(NOW, &|_, _| true), Some((0.0, true)));
    assert_eq!(pc.device.remote_player_facts(target, before, NOW, &|_, _| true).muted, Some(true));
    let step = take_send(&mut pc.turn(NOW + 10, |device, turn| device.step_volume(-1, nonce(56), turn)));
    let effects = phone.receive(&pc.own, step, NOW + 11);
    let answer = take_send(&mut phone.finish(work(&effects), NOW + 12));
    pc.receive(&phone.own, answer, NOW + 13);
    let after = pc.view(NOW + 13).unwrap().against;
    assert_eq!(pc.device.steering_volume(NOW + 13, &|_, _| true), Some((0.65, true)));
    assert_eq!(pc.device.remote_player_facts(target, after, NOW + 13, &|_, _| true).muted, Some(false));
}

#[test]
fn c48_a_mute_without_volume_still_distinguishes_an_unmuted_zero() {
    let (mut pc, mut phone) = pair();
    pc.device.enable_applied_mute();
    phone.device.enable_applied_mute();
    phone.player.volume = 0.0;
    let target = peer(pc.line, &phone.own);
    assert!(pc.turn(NOW, |device, turn| device.steer(target, turn)));
    pc.hear(&mut phone, Want::Full);
    let version = pc.view(NOW).unwrap().against;
    assert_eq!(pc.device.remote_player_facts(target, version, NOW, &|_, _| true).muted, Some(false));
    assert_eq!(pc.device.steering_volume(NOW, &|_, _| true), None);
    phone.player.muted = true;
    let watcher = peer(phone.line, &pc.own);
    let notice = phone.turn(NOW + 1, |device, turn| device.publish(watcher, nonce(55), Want::Brief, turn)).unwrap();
    pc.receive(&phone.own, notice, NOW + 2);
    assert_eq!(pc.device.remote_player_facts(target, version, NOW + 2, &|_, _| true).muted, Some(true));
}

#[test]
fn c48_list_and_mute_decode_independently() {
    let player = serde_json::json!({
        "state_sample": 1, "list": {"kind":"album","id":"not valid"}, "muted": true
    });
    let state = serde_json::json!({
        "speaks": 2, "at": [1,2], "queue_number": 1, "busy": false, "playing": false,
        "title": "Song", "artist": "Artist", "steering": "", "can_set_volume": true, "applied": player
    });
    let state = LiveState::read(&Payload::read(state.to_string().as_bytes()).unwrap()).unwrap().player_applied.unwrap();
    assert_eq!(state.list, None);
    assert_eq!(state.muted, Some(Some(true)));
}

#[test]
fn c48_a_list_press_waiting_for_its_first_full_keeps_its_source() {
    let (mut pc, mut phone) = pair();
    pc.device.enable_applied_list();
    phone.device.enable_applied_list();
    let target = peer(pc.line, &phone.own);
    pc.turn(NOW, |device, turn| assert!(device.steer(target, turn)));
    let list = SourceList::Downloads;
    let waiting = pc.turn(NOW + 1, |device, turn|
        device.play_from(&["hill".into()], 0, "Downloads", Some(list.clone()), nonce(58), turn).unwrap());
    assert!(waiting.iter().all(|effect| !matches!(effect, LiveEffect::Send { .. })));
    let look = pc.turn(NOW + 1, |device, turn| device.ask(target, LiveAsk::Look(Want::Full), nonce(59), turn)).unwrap();
    let reply = take_send(&mut phone.receive(&pc.own, look, NOW + 2));
    let (_, start) = sent(take_send(&mut pc.receive(&phone.own, reply, NOW + 3)));
    assert!(matches!(LiveAsk::read(&start.payload), Some((LiveAsk::Do { command: Command::Adopt(adopt), .. }, SPEAKS))
        if adopt.list == Some(list)));
}

#[test]
fn c48_a_negotiated_start_drops_the_list_before_dropping_songs() {
    // The regular fit reserves room for large generation and minute numbers. Use
    // those numbers here so the serialized command exercises the actual live cap.
    let against = Against {
        at: At { generation: u64::MAX - 1, minute: u64::MAX - 1 },
        queue_number: u64::MAX - 1,
    };
    let list = SourceList::Playlist { id: "p".repeat(64) };
    let songs: Vec<_> = (0..8_500).map(|i| format!("{i:022}")).collect();
    for (whole, mode) in [(true, false), (true, true), (false, false), (false, true)] {
        let tapped = 10;
        let context = "Evening";
        let mut count = songs.len();
        if whole {
            count = (8_370..8_400).rev().find(|&count| {
                let (mut adopt, left) = Adopt::fitted(&songs[..count], tapped, 0, 0.0, context).unwrap();
                adopt.list = Some(list.clone());
                let command = if mode { Command::PlayThis(adopt) } else { Command::Adopt(adopt) };
                let ask = LiveAsk::Do { command, against };
                let speaks = if mode { crate::link::host::SPEAKS_ONE_HOST } else { SPEAKS };
                left == 0 && ask.payload_for_peer(speaks, 0, true).is_none()
                    && ask.payload_for_peer(speaks, 0, false).is_some()
            }).expect("a complete list fits only without its source member");
        }
        let (original, left) = Adopt::fitted(&songs[..count], tapped, 0, 0.0, context).unwrap();
        assert_eq!(left == 0, whole);
        let send_start = |negotiated| {
            let (mut pc, phone) = pair();
            if mode {
                pc.device = LiveDevice::one_host(Here::Pc, 9);
                pc.device.ready(pc.line, ready(&pc.own, vec![phone.own.clone()]), NOW);
            }
            let target = peer(pc.line, &phone.own);
            if mode {
                // As anything heard from the phone tells, and no press is made before that. Its
                // clock shows a large number too, so that the press's time takes all its room.
                pc.device.peer_mut(target).unwrap().clock = Some(press_age::ClockAhead::heard(None, u64::MAX - 1_000_000, NOW, NOW));
            }
            if negotiated {
                let offer = AskId { peer: target, nonce: nonce(61), number: request(1) };
                let applied = &mut pc.device.peer_mut(target).unwrap().applied;
                applied.offered(offer, APPLIED_LIST);
                applied.classify(offer, APPLIED_LIST);
            }
            let mut adopt = original.clone();
            adopt.list = Some(list.clone());
            let command = if mode { Command::PlayThis(adopt) } else { Command::Adopt(adopt) };
            let purpose = Purpose::PlayThere { name: phone.own.name.as_str().into(), sent: original.songs.len(), left };
            let (id, staged) = pc.turn(NOW, |device, turn|
                device.stage(target, LiveAsk::Do { command, against }, nonce(62), purpose, turn).unwrap());
            let (_, packet) = sent(staged.unwrap());
            let reply = if mode { LiveAnswer::Done } else { LiveAnswer::Changed };
            let response = send(peer(pc.line, &pc.own), id.nonce, PeerKind::Answer, Some(id.number), reply.payload().unwrap());
            let effects = pc.receive(&phone.own, response, NOW + 1);
            let phrases: Vec<_> = effects.into_iter().filter_map(|effect| match effect {
                LiveEffect::Say(words) => Some(words),
                _ => None,
            }).collect();
            (packet.payload, phrases)
        };
        let (plain, plain_words) = send_start(false);
        let (negotiated, negotiated_words) = send_start(true);
        let mut exact = original.clone();
        exact.list = None;
        assert!(matches!(LiveAsk::read(&plain), Some((LiveAsk::Do { command: Command::Adopt(adopt) | Command::PlayThis(adopt), .. }, _))
            if adopt == exact && adopt.songs[adopt.index] == songs[tapped]));
        assert_eq!(LiveAsk::read_all(&plain).unwrap().until.is_some(), mode);
        assert!(negotiated.bytes() == plain.bytes(), "mode={mode}, whole={whole}, negotiated length={}, original length={}", negotiated.bytes().len(), plain.bytes().len());
        assert_eq!(negotiated_words, plain_words);
        if whole {
            assert!(plain_words.is_empty());
        } else {
            let (_, phone) = pair();
            assert_eq!(plain_words, [words::sent_part_of_list(original.songs.len(), count, phone.own.name.as_str())]);
        }
    }
}

#[test]
fn c48_next_keeps_the_muted_icon_until_the_owed_full() {
    let (mut pc, mut phone) = pair();
    pc.device.enable_applied_mute();
    phone.device.enable_applied_mute();
    phone.player.muted = true;
    let target = peer(pc.line, &phone.own);
    assert!(pc.turn(NOW, |device, turn| device.steer(target, turn)));
    pc.hear(&mut phone, Want::Full);
    let before = pc.view(NOW).unwrap();
    let next = take_send(&mut pc.turn(NOW + 10, |device, turn|
        device.press_on_player(Some(&before), Press::Next, nonce(63), turn)));
    let work = work(&phone.receive(&pc.own, next, NOW + 11));
    phone.player.current = "new-track";
    let answer = take_send(&mut phone.finish(work, NOW + 12));
    pc.receive(&phone.own, answer, NOW + 13);
    let summary = pc.device.steering_presentation(pc.view(NOW + 13).as_ref(), NOW + 13, &|_, _| true).0.unwrap();
    assert_eq!(summary.title, "Harbour Road");
    assert_ne!(summary.against, before.against);
    assert_eq!(pc.device.remote_player_facts(target, summary.against, NOW + 13, &|_, _| true).muted, Some(true));
}

#[test]
fn c48_absolute_volume_applies_the_mute_fact_from_its_result() {
    let (mut pc, mut phone) = pair();
    for node in [&mut pc, &mut phone] {
        node.device.enable_volume_steps();
        node.device.enable_applied_mute();
    }
    phone.player.muted = true;
    let target = peer(pc.line, &phone.own);
    assert!(pc.turn(NOW, |device, turn| device.steer(target, turn)));
    pc.hear(&mut phone, Want::Full);
    let view = pc.view(NOW).unwrap();
    assert_eq!(pc.device.remote_player_facts(target, view.against, NOW, &|_, _| true).muted, Some(true));
    let volume = take_send(&mut pc.turn(NOW + 10, |device, turn|
        device.press_on_player(Some(&view), Press::Volume(0.6), nonce(64), turn)));
    let work = work(&phone.receive(&pc.own, volume, NOW + 11));
    let answer = take_send(&mut phone.finish(work, NOW + 12));
    let effects = pc.receive(&phone.own, answer, NOW + 13);
    assert!(effects.iter().any(|effect| matches!(effect, LiveEffect::VolumeApplied { level, .. } if *level == 0.6)));
    let version = pc.view(NOW + 13).unwrap().against;
    assert_ne!(view.against, version);
    assert_eq!(pc.device.remote_player_facts(target, version, NOW + 13, &|_, _| true).muted, Some(false));
}

#[test]
fn c48_only_an_unnumbered_notice_is_lost_for_a_malformed_sound_sample() {
    let (mut pc, mut phone) = confirmed_pair();
    let target = peer(pc.line, &phone.own);
    let from = peer(phone.line, &pc.own);
    let extra = serde_json::json!({ "state_sample": 0, "sound_notice": true });
    let corrupt = |frame| {
        let (line, mut packet) = sent(frame);
        let mut value: serde_json::Value = serde_json::from_slice(packet.payload.bytes()).unwrap();
        if value.get("state").is_some() {
            value["state"]["applied"] = extra.clone();
        } else {
            value["applied"] = extra.clone();
        }
        packet.payload = Payload::read(value.to_string().as_bytes()).unwrap();
        LiveEffect::Send { line, peer: packet, until_ms: None }
    };

    phone.player.current = "new-track";
    let frames = pc.device.looks_due(NOW + 5);
    let notice = phone.turn(NOW + 3, |device, turn| device.publish(from, nonce(66), Want::Brief, turn)).unwrap();
    assert!(pc.receive(&phone.own, corrupt(notice), NOW + 5).is_empty());
    assert_eq!(pc.device.looks_due(NOW + 5), frames);
    assert_eq!(pc.view(NOW + 5).unwrap().player.full.now.unwrap().id, "hill");

    let look = pc.turn(NOW + 10, |device, turn| device.ask(target, LiveAsk::Look(Want::Full), nonce(67), turn)).unwrap();
    let reply = take_send(&mut phone.receive(&pc.own, look, NOW + 11));
    assert!(matches!(&pc.receive(&phone.own, corrupt(reply), NOW + 12)[..], [LiveEffect::Answered { answer: None, .. }]));
    let view = pc.view(NOW + 12).unwrap();
    assert_eq!(view.player.full.now.as_ref().unwrap().id, "new-track");
    let play = take_send(&mut pc.turn(NOW + 15, |device, turn|
        device.press_on_player(Some(&view), Press::Play(true), nonce(68), turn)));
    let work = work(&phone.receive(&pc.own, play, NOW + 16));
    let answer = take_send(&mut phone.finish(work, NOW + 17));
    assert!(pc.receive(&phone.own, corrupt(answer), NOW + 18).iter()
        .any(|effect| matches!(effect, LiveEffect::Answered { answer: Some(LiveAnswer::Changed), .. })));
}
