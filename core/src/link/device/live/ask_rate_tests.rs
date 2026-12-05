use super::*;

fn target(node: &Node) -> LivePeer {
    LivePeer { line: LINE, place: node.own.place, device: node.me() }
}

fn peak(times: &[u64]) -> usize {
    times.iter().enumerate().map(|(index, end)|
        index + 1 - times.partition_point(|at| at.saturating_add(1_000) <= *end)
    ).max().unwrap_or(0)
}

#[derive(Default)]
struct InstantLine {
    asks: Vec<u64>,
    replies: Vec<u64>,
    volumes: Vec<u64>,
    fulls: usize,
    applied: Vec<f64>,
    answered: Vec<Nonce>,
    next: u64,
}

impl InstantLine {
    fn nonce(&mut self) -> Nonce {
        self.next += 1;
        let mut bytes = [0; 16];
        bytes[..8].copy_from_slice(&self.next.to_be_bytes());
        Nonce::from_bytes(bytes)
    }

    fn deliver(&mut self, controller: &mut Node, player: &mut Node, mut effects: Vec<LiveEffect>, at: u64) {
        while let Some(effect) = effects.pop() {
            let LiveEffect::Send { ref peer, .. } = effect else { continue };
            match LiveAsk::read(&peer.payload) {
                Some((LiveAsk::Look(Want::Full), _)) => self.fulls += 1,
                Some((LiveAsk::Do { command: Command::Volume { .. }, .. }, _)) => self.volumes.push(at),
                _ => {}
            }
            self.asks.push(at);
            // Let the test report the offered load even if the old target's
            // ingress limiter would already have stopped answering.
            player.device.session.as_mut().unwrap().asks = Asks::default();
            let mut replies = player.receive_at(&controller.own, effect, at);
            if let Some(id) = replies.iter().find_map(|effect| match effect {
                LiveEffect::Work { id, .. } => Some(*id),
                _ => None,
            }) {
                let old = player.player.volume;
                replies = player.turn(at, |device, turn| device.finish(id, &LibraryHere, &[], turn));
                if player.player.volume != old {
                    self.applied.push(player.player.volume);
                }
            }
            for reply in replies {
                if let LiveEffect::Send { .. } = reply {
                    self.replies.push(at);
                    let next = controller.receive_at(&player.own, reply, at);
                    self.answered.extend(next.iter().filter_map(|effect| match effect {
                        LiveEffect::Answered { id, answer: Some(LiveAnswer::Changed | LiveAnswer::Done | LiveAnswer::AlreadySo) } => Some(id.nonce),
                        _ => None,
                    }));
                    effects.extend(next);
                }
            }
        }
    }

    fn looks(&mut self, controller: &mut Node, player: &mut Node, at: u64) {
        for (peer, want) in controller.device.looks_due(at) {
            let read = controller.turn(at, |device, turn| device.ask(peer, LiveAsk::Look(want), self.nonce(), turn));
            self.deliver(controller, player, read.into_iter().collect(), at);
        }
    }
}

fn connect(mode: Mode, volume: f64) -> (Node, Node, InstantLine) {
    let mut controller = Node::new(&pc(), vec![phone()], mode);
    let mut player = Node::new(&phone(), vec![pc()], mode);
    player.player.volume = volume;
    for node in [&mut controller, &mut player] {
        node.device.enable_applied_song();
        node.device.enable_applied_sound();
        if mode == Mode::Steer {
            node.device.enable_volume_steps();
        }
    }
    if mode == Mode::OneHost {
        let act = player.host_here();
        controller.word(Some((player.me(), act)), 0);
    } else {
        assert!(controller.turn(NOW, |device, turn| device.steer(target(&player), turn)));
        player.player.sound();
    }
    let mut line = InstantLine::default();
    line.looks(&mut controller, &mut player, NOW);
    (controller, player, line)
}

#[test]
fn c49_held_absolute_volume_has_a_line_budget_and_applies_the_last_target() {
    for mode in [Mode::OneHost, Mode::Steer] {
        for (start, direction) in [(1.0, -1.0_f64), (0.0, 1.0), (0.0, -1.0), (1.0, 1.0)] {
            let (mut controller, mut player, mut line) = connect(mode, start);
            let began = NOW + 1_100;
            let mut last = None;
            let mut state_frames = Vec::new();
            for elapsed in (0..=6_250).step_by(25) {
                let at = began + elapsed;
                let player_changed = matches!(elapsed, 2_200 | 2_500 | 3_550);
                if player_changed {
                    // An ordinary player change. The target keeps its queue,
                    // but needs to reveal a fresh generation and song.
                    player.device.rule.moved();
                    player.player.current_id = "bay";
                    if elapsed != 2_500 {
                        player.player.facts.sounding_queue = None;
                    } else {
                        player.player.sound();
                    }
                    let ordinary = player.turn(at, |device, turn|
                        device.publish(target(&controller), line.nonce(), Want::Brief, turn));
                    if let Some(ordinary) = ordinary {
                        state_frames.push(at);
                        controller.receive_at(&player.own, ordinary, at);
                    }
                }
                let output = player.turn(at, |device, turn|
                    device.publish_sound(|| Some(line.nonce()), &[], turn));
                for notice in output {
                    state_frames.push(at);
                    controller.receive_at(&player.own, notice, at);
                }
                if elapsed < 5_000 && elapsed % 50 == 0 {
                    let base = controller.device.volume_key_base(at, &|_, _| true)
                        .expect("an absolute key uses either a pending target or the known volume");
                    let level = (base + direction / 100.0).clamp(0.0, 1.0);
                    let nonce = line.nonce();
                    last = Some((nonce, level));
                    let view = controller.device.view(at, &|_, _| true);
                    let mut effects = controller.turn(at, |device, turn|
                        device.press_on_player(view.as_ref(), crate::link::view::Press::Volume(level), nonce, turn));
                    let poll = controller.turn(at, |device, turn| device.poll(Some(line.nonce()), turn));
                    effects.extend(poll);
                    line.deliver(&mut controller, &mut player, effects, at);
                } else {
                    let effects = controller.turn(at, |device, turn| device.poll(Some(line.nonce()), turn));
                    line.deliver(&mut controller, &mut player, effects, at);
                }
                line.looks(&mut controller, &mut player, at);
            }
            let (nonce, end) = last.unwrap();
            let ask_peak = peak(&line.asks);
            let mut player_frames = line.replies;
            player_frames.extend(state_frames);
            player_frames.sort_unstable();
            let player_peak = peak(&player_frames);
            println!("{mode:?} start={start} direction={direction} asks={ask_peak} player={player_peak} fulls={} end={}", line.fulls, player.player.volume);
            assert!(ask_peak <= if mode == Mode::OneHost { 5 } else { 7 });
            assert!(player_peak <= if mode == Mode::OneHost { 8 } else { 10 });
            assert!(line.fulls < 10, "the hold needs Fulls only for discovery and ordinary changes");
            assert!(line.answered.contains(&nonce), "the last press must reach the target");
            assert_eq!(player.player.volume, end);
            if (start, direction) == (1.0, -1.0) || (start, direction) == (0.0, 1.0) {
                assert!(line.applied.len() >= 3, "the level must move during the hold");
            }
        }
    }
}

#[test]
fn c49_one_host_repeats_at_both_limits_in_quarter_second_slots() {
    for volume in [0.0, 1.0] {
        let (mut controller, mut player, mut line) = connect(Mode::OneHost, volume);
        let start = NOW + 1_000;
        for elapsed in (0..5_000).step_by(50) {
            let at = start + elapsed;
            let effects = controller.turn(at, |device, turn|
                device.press_on_player(None, crate::link::view::Press::Volume(volume), line.nonce(), turn));
            line.deliver(&mut controller, &mut player, effects, at);
            line.looks(&mut controller, &mut player, at);
        }
        assert_eq!(line.volumes, (0..20).map(|slot| start + slot * 250).collect::<Vec<_>>());
    }
}

#[test]
fn c49_the_first_press_after_a_quiet_second_sends_on_that_turn() {
    use crate::link::view::Press;

    for mode in [Mode::OneHost, Mode::Steer] {
        for (press, command) in [
            (Press::Volume(0.5), Command::Volume { to: 0.5 }),
            (Press::Play(false), Command::Pause),
        ] {
            let (mut controller, mut player, mut line) = connect(mode, 0.75);
            let at = NOW + 1_000;
            let nonce = line.nonce();
            let effects = controller.turn(at, |device, turn| device.press_on_player(None, press, nonce, turn));
            let [LiveEffect::Send { peer, .. }] = &effects[..] else { panic!("expected an immediate Ask: {effects:?}") };
            assert_eq!(peer.nonce, nonce);
            assert!(matches!(LiveAsk::read(&peer.payload), Some((LiveAsk::Do { command: sent, .. }, _)) if sent == command));
            line.deliver(&mut controller, &mut player, effects, at);
        }
    }
}

#[test]
fn c49_a_volume_reply_reuses_the_view_only_when_the_state_fits() {
    for mode in [Mode::OneHost, Mode::Steer] {
        for shape in ["exact", "generation gap", "new queue", "bare"] {
            let (mut controller, mut player, mut line) = connect(mode, 0.3);
            let at = NOW + 1_100;
            let view = controller.device.view(at, &|_, _| true).unwrap();
            let effects = controller.turn(at, |device, turn|
                device.press_on_player(Some(&view), crate::link::view::Press::Volume(0.4), line.nonce(), turn));
            let (id, _) = work(&player.receive_at(&controller.own, effects.into_iter().next().unwrap(), at));
            let mut effects = player.turn(at, |device, turn| device.finish(id, &LibraryHere, &[], turn));
            let real = effects.remove(0);
            let LiveEffect::Send { ref peer, .. } = real else { panic!("volume sends its result") };
            let (answer, state) = LiveAnswer::read_with_state(&peer.payload).unwrap();
            let mut state = state.unwrap();
            match shape {
                "generation gap" => state.against.at.generation += 1,
                "new queue" => state.against.queue_number += 1,
                _ => {}
            }
            let reply = answer_to(id, answer.encode((shape != "bare").then_some(&state)).unwrap());
            controller.receive_at(&player.own, reply, at);
            assert_eq!(controller.device.view(at, &|_, _| true).is_none_or(|view| view.stale),
                shape != "exact", "{mode:?} {shape}");
            assert_eq!(!controller.device.looks_due(at + 249).is_empty(), shape != "exact", "{mode:?} {shape}");
            if shape == "exact" {
                assert_eq!(!controller.device.looks_due(at + 250).is_empty(), mode == Mode::OneHost, "{mode:?}");
            }
        }
    }
}

#[test]
fn c49_a_measured_ack_covered_by_a_newer_sample_owes_no_read() {
    use crate::link::view::Press;

    let (mut controller, mut player, mut line) = connect(Mode::Steer, 0.3);
    let at = NOW + 1_100;
    let ask = controller.turn(at, |device, turn|
        device.press_on_player(None, Press::Volume(0.4), line.nonce(), turn)).remove(0);
    let (id, _) = work(&player.receive_at(&controller.own, ask, at));
    let reply = player.turn(at, |device, turn| device.finish(id, &LibraryHere, &[], turn)).remove(0);
    let LiveEffect::Send { ref peer, .. } = reply else { panic!("reply") };
    let (_, Some(state)) = LiveAnswer::read_with_state(&peer.payload).unwrap() else { panic!("state") };
    let Some(AppliedState::Volume { sample, .. }) = state.applied else { panic!("measurement") };
    assert!(controller.device.observe_volume(target(&player), &state, sample + 1, 0.35));
    controller.receive_at(&player.own, reply, at + 1);
    assert_eq!(controller.device.steering_volume(at + 1, &|_, _| true), Some((0.35, true)));
    assert!(controller.device.looks_due(at + 251).is_empty());
}

#[test]
fn c49_a_ready_full_leaves_before_earlier_pending_work() {
    for mode in [Mode::OneHost, Mode::Steer] {
        let (mut controller, mut player, mut line) = connect(mode, 0.3);
        let now = NOW + 1_100;
        let view = controller.device.view(now, &|_, _| true).unwrap();
        let command_nonce = line.nonce();
        let command = controller.turn(now, |device, turn|
            device.press_on_player(Some(&view), crate::link::view::Press::Volume(0.4), command_nonce, turn)).remove(0);
        let (id, _) = work(&player.receive_at(&controller.own, command, now));
        let look_nonce = line.nonce();
        let look = controller.turn(now + 1, |device, turn|
            device.ask(target(&player), LiveAsk::Look(Want::Full), look_nonce, turn)).unwrap();
        let receive = |effect| match effect {
            LiveEffect::Send { peer, .. } => peer,
            other => panic!("expected a reply, got {other:?}"),
        };
        let first = receive(player.receive_at(&controller.own, look, now + 1).remove(0));
        assert_eq!((first.kind, first.nonce), (PeerKind::Answer, look_nonce));
        assert!(LiveState::read(&first.payload).unwrap().busy);
        let second = receive(player.turn(now + 5, |device, turn| device.finish(id, &LibraryHere, &[], turn)).remove(0));
        assert_eq!((second.kind, second.nonce), (PeerKind::Answer, command_nonce));
        println!("{mode:?}: earlier Volume becomes Work at 0 ms, later Look sends its Busy Full at +1 ms, Volume replies at +5 ms");
    }
}

#[test]
fn c49_unmeasured_absolute_hold_reads_the_applied_level_once_when_quiet() {
    use crate::link::view::Press;
    for mode in [Mode::OneHost, Mode::Steer] {
        // One-host uses the ordinary path. Make the steer target's tag as
        // unmeasured as a released peer's before its first Full.
        let (mut controller, mut player, mut line) = connect(mode, 0.75);
        player.player.quantize_volume = true;
        if mode == Mode::Steer {
            let peer = controller.device.peer_mut(target(&player)).unwrap();
            peer.applied = AppliedVolume::default();
            player.device.applied_serial = None;
        }
        let start = NOW + 1_200;
        let initial_reads = line.fulls;
        for elapsed in (0..1_000).step_by(50) {
            let at = start + elapsed;
            let effects = controller.turn(at, |device, turn|
                device.press_on_player(None, Press::Volume(0.38 - elapsed as f64 / 10_000.0), line.nonce(), turn));
            line.deliver(&mut controller, &mut player, effects, at);
            line.looks(&mut controller, &mut player, at);
            assert_eq!(line.fulls, initial_reads, "{mode:?} at {elapsed}");
        }
        let last_sent = start + 1_000;
        let effects = controller.turn(last_sent, |device, turn| device.poll(Some(line.nonce()), turn));
        line.deliver(&mut controller, &mut player, effects, last_sent);
        let due = last_sent + ABSOLUTE_VOLUME_SEND_MS;
        assert_eq!(controller.device.next_paced_ask_ms(last_sent), Some(due));
        assert!(controller.device.looks_due(due - 1).is_empty());
        for at in [due, due + 249] {
            line.looks(&mut controller, &mut player, at);
            assert_eq!(line.fulls, initial_reads + 1, "{mode:?}");
            assert_eq!(controller.device.view(at, &|_, _| true).unwrap().player.full.volume, 0.25);
            assert_eq!(player.player.volume, 0.25);
        }
    }
}

#[test]
fn c49_pause_releases_the_next_ahead_of_it_at_the_ask_ceiling() {
    use crate::link::view::Press;

    let (mut follower, mut host, mut line) = connect(Mode::OneHost, 0.75);
    let start = NOW + 1_100;
    for offset in [0, 150, 300] {
        let at = start + offset;
        let effects = follower.turn(at, |device, turn|
            device.press_on_player(None, Press::Next, line.nonce(), turn));
        line.deliver(&mut follower, &mut host, effects, at);
        line.looks(&mut follower, &mut host, at);
    }
    assert_eq!(&line.asks[1..], &[start, start, start + 150, start + 150, start + 300]);

    // Both inputs arrive on the same turn. On the unpaced line the Next goes
    // straight out and the Pause goes on its answer, 25 ms later.
    let at = start + 450;
    let next = line.nonce();
    let pause = line.nonce();
    assert!(follower.turn(at, |device, turn|
        device.press_on_player(None, Press::Next, next, turn)).is_empty());
    let mut effects = follower.turn(at, |device, turn|
        device.press_on_player(None, Press::Play(false), pause, turn));
    assert!(matches!(&effects[..], [LiveEffect::Send { peer, .. }] if peer.nonce == next),
        "the Next ahead of Pause must leave on this turn: {effects:?}");
    let (work_id, _) = work(&host.receive_at(&follower.own, effects.remove(0), at + 10));
    let reply = host.turn(at + 12, |device, turn| device.finish(work_id, &LibraryHere, &[], turn)).remove(0);
    line.replies.push(at + 12);
    let effects = follower.receive_at(&host.own, reply, at + 25);
    assert!(effects.iter().any(|effect| matches!(effect, LiveEffect::Send { peer, .. } if peer.nonce == pause
        && matches!(LiveAsk::read(&peer.payload), Some((LiveAsk::Do { command: Command::Pause, .. }, _))))), "{effects:?}");
    line.asks.push(at);
    line.deliver(&mut follower, &mut host, effects, at + 25);
    assert_eq!(&host.player.applies.iter().map(|(command, _)| command.clone()).collect::<Vec<_>>(),
        &[Command::Next, Command::Next, Command::Next, Command::Next, Command::Pause]);
    assert!(line.answered.contains(&pause));
    assert_eq!(peak(&line.asks), 7);
    assert!(peak(&line.asks) + 10 <= 18, "allowing for every report on the follower's line");
    assert!(peak(&line.replies) + 10 <= 18, "allowing for every report on the host's line");
    println!("Next leaves at +450 ms, Pause on its answer at +475 ms. Peak {} follower asks, {} host replies.",
        peak(&line.asks), peak(&line.replies));
}

#[test]
fn c49_a_stop_releases_the_full_already_reserved_for_its_peer() {
    use crate::link::view::Press;

    let (mut follower, mut host, mut line) = connect(Mode::OneHost, 0.75);
    let at = NOW + 1_100;
    let view = follower.device.view(at, &|_, _| true).unwrap();
    for _ in 0..5 {
        follower.device.note_ask_sent(at, AskPace::Ordinary);
    }
    let look = line.nonce();
    let peer = target(&host);
    assert!(follower.turn(at, |device, turn|
        device.ask(peer, LiveAsk::Look(Want::Full), look, turn)).is_none());
    let pause = line.nonce();
    let effects = follower.turn(at + 1, |device, turn|
        device.press_on_host_player(Some(&view), None, Press::Play(false), pause, turn));
    assert!(matches!(&effects[..], [LiveEffect::Send { peer, .. }] if peer.nonce == look));
    line.deliver(&mut follower, &mut host, effects, at + 1);
    assert!(line.answered.contains(&pause));
    assert_eq!(host.player.applies, [(Command::Pause, Who::Elsewhere)]);
}

#[test]
fn c49_the_trailing_volume_read_is_owed_until_a_full_answers() {
    use crate::link::view::Press;

    for (mode, busy) in [(Mode::OneHost, false), (Mode::Steer, false), (Mode::OneHost, true), (Mode::Steer, true)] {
        let (mut controller, mut player, mut line) = connect(mode, 0.75);
        player.player.quantize_volume = true;
        if mode == Mode::Steer {
            controller.device.peer_mut(target(&player)).unwrap().applied = AppliedVolume::default();
            player.device.applied_serial = None;
        }
        let peer = target(&player);
        let at = NOW + 1_200;
        let press = controller.turn(at, |device, turn|
            device.press_on_player(None, Press::Volume(0.32), line.nonce(), turn));
        line.deliver(&mut controller, &mut player, press, at);
        let first = at + ABSOLUTE_VOLUME_SEND_MS;
        assert_eq!(controller.device.looks_due(first), vec![(peer, Want::Full)]);
        let ask = controller.turn(first, |device, turn|
            device.ask(peer, LiveAsk::Look(Want::Full), line.nonce(), turn)).unwrap();
        let mut reply = player.receive_at(&controller.own, ask, first);
        assert!(controller.device.peer(peer).unwrap().volume_read_at.is_some(), "{mode:?}: the send does not settle the level");
        let due = if busy {
            let mut reply = reply.remove(0);
            let LiveEffect::Send { peer, .. } = &mut reply else { panic!("Full reply") };
            let mut state = LiveState::read(&peer.payload).unwrap();
            state.busy = true;
            peer.payload = state.payload().unwrap();
            controller.receive_at(&player.own, reply, first + 1);
            first + LOOK_EVERY_MS
        } else {
            first + WAIT_MS
        };
        assert!(controller.device.looks_due(due - 1).is_empty());
        controller.turn(due, |device, turn| device.poll(None, turn));
        assert_eq!(controller.device.next_paced_ask_ms(due), Some(due));
        assert_eq!(controller.device.looks_due(due), vec![(peer, Want::Full)]);
        line.looks(&mut controller, &mut player, due);
        assert_eq!(controller.device.view(due, &|_, _| true).unwrap().player.full.volume, 0.25);
        assert_eq!(line.fulls, 2, "initial and successful retry");
        assert!(controller.device.peer(peer).unwrap().volume_read_at.is_none());
        assert!(controller.device.looks_due(due + ABSOLUTE_VOLUME_SEND_MS).is_empty());
    }
}
