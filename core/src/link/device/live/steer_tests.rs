//! Steering on the live account line. Drive requests through the ingress
//! decoder and keep the player turn separate from the network reply.
use super::*;
use crate::link::notice::{Reason, Said};

fn notice(node: &mut Node, effects: &[LiveEffect], other: &line::Place, words: &str, reason: Reason) -> Said {
    let mut notes = effects.iter().filter_map(|effect| match effect {
        LiveEffect::Say(note) => Some(note),
        _ => None,
    });
    let note = notes.next().expect("the move needs an explanation");
    assert_eq!(note, words);
    assert_eq!(notes.next(), None);
    let said = node.device.said(note);
    assert_eq!((said.about, said.reason), (Some(other.device), Some(reason)));
    said
}

fn give_answer(giver: &mut Node, taker: &mut Node) -> LiveEffect {
    let id = start_give(giver, taker);
    assert!(taker.finish(id, NOW).is_empty());
    taker.player.sound();
    take_send(&mut taker.poll(NOW + 1))
}

#[test]
fn a_marked_give_that_changed_but_kept_playing_undoes_its_own_mark() {
    let (mut giver, mut taker) = pair();
    let answer = give_answer(&mut giver, &mut taker);
    let request = mark_request(&mut giver.receive(&taker.own, answer, NOW + 2));
    let installed = giver.install(&request);
    let key = request.key();
    let written = giver.turn(NOW + 3, |d, t| d.mark_finished(request, MarkResult::Written, t));
    assert!(matches!(&written[..], [LiveEffect::PauseMarked(k)] if *k == key));
    giver.player.moved_still_playing = true;
    let out = giver.turn(NOW + 4, |d, t| d.pause_marked(key, t));
    assert_eq!(giver.player.applies, [(Command::Moved, Who::Nobody)]);
    assert!(giver.player.facts.playing && taker.player.facts.playing);
    assert!(matches!(&out[..], [LiveEffect::UndoMark(k), LiveEffect::Say(_)] if *k == key));
    assert_eq!(installed.compare_and_undo(key, giver.player.facts.queue_number, Some(key)), Some(Some("previous-owner")));
    notice(&mut giver, &out, &taker.own, "Pocket has started, and this PC couldn't be stopped. Both are playing.",
        Reason::here("kept-playing"));
    assert_eq!(giver.device.selected_peer(), None);
    assert!(giver.turn(NOW + 5, |d, t| d.pause_marked(key, t)).is_empty());
    assert_eq!(giver.player.applies.len(), 1);
}

#[test]
fn a_marked_pull_cannot_confirm_a_stop_while_the_source_is_playing() {
    let (mut giver, mut taker) = pair();
    let stop = stop_after_sound(&mut giver, &mut taker);
    let id = work(&giver.receive(&taker.own, stop, NOW + 4));
    let request = mark_request(&mut giver.finish(id, NOW + 5));
    let key = request.key();
    let written = giver.turn(NOW + 6, |d, t| d.mark_finished(request, MarkResult::Written, t));
    assert!(matches!(&written[..], [LiveEffect::PauseMarked(k)] if *k == key));
    giver.player.moved_still_playing = true;
    let mut out = giver.turn(NOW + 7, |d, t| d.pause_marked(key, t));
    assert_eq!(received_answer(&mut out), LiveAnswer::Refused(Why::Cannot));
    assert!(matches!(&out[..], [LiveEffect::UndoMark(k)] if *k == key));
    assert!(giver.player.facts.playing && taker.player.facts.playing);
    assert_eq!(giver.player.applies, [(Command::Moved, Who::Nobody)]);
    assert!(!giver.device.rule().busy(NOW + 7));
}

#[test]
fn a_replacement_queue_is_left_playing_when_the_adoption_expires() {
    let (mut giver, mut taker) = pair();
    let id = start_give(&mut giver, &mut taker);
    assert!(taker.finish(id, NOW).is_empty());
    let adopted = taker.player.facts.queue_number;
    assert!(taker.poll(NOW + START_MS - 1).is_empty());
    // Another queue is starting too. Keep generation fixed to isolate queue identity.
    taker.player.facts.queue_number += 1;
    taker.player.current = "new-track";
    taker.player.queued = vec!["glen".into()];
    let mut out = taker.poll(NOW + START_MS);
    assert_eq!(received_answer(&mut out), LiveAnswer::Refused(Why::Changed));
    assert!(out.is_empty());
    // Also exercise the last guard if the player changed between the two reads.
    taker.turn(NOW + START_MS, |d, t| d.pause_unsounded(id.peer, adopted, t));
    assert!(taker.player.facts.playing);
    assert_eq!(taker.player.current, "new-track");
    assert_eq!(taker.player.queued, ["glen"]);
    assert_eq!(taker.player.applies.len(), 1);
    assert!(!taker.device.rule().busy(NOW + START_MS));
}

fn queue_reply(giver: &mut Node, taker: &mut Node) -> LiveEffect {
    taker.hear(giver, Want::Full);
    let source = peer(taker.line, &giver.own);
    taker.turn(NOW, |d, t| assert!(d.steer(source, t)));
    let ask = take_send(&mut taker.turn(NOW, |d, t| d.play_here(nonce(11), t)));
    let answer = take_send(&mut giver.receive(&taker.own, ask, NOW));
    assert!(matches!(&answer, LiveEffect::Send { peer, .. }
        if LiveState::read(&peer.payload).unwrap().queue.is_some()));
    answer
}

#[test]
fn a_local_choice_protects_the_player_at_each_stage_of_a_pull() {
    for stage in ["in flight", "looking up", "starting"] {
        let (mut giver, mut taker) = pair();
        let choose = |node: &mut Node| node.device.counted(Ways::default().touch(Who::Here, What::Playing));
        let out = match stage {
            "in flight" => {
                let answer = queue_reply(&mut giver, &mut taker);
                choose(&mut taker);
                taker.receive(&giver.own, answer, NOW + 1)
            }
            "looking up" => {
                let load = start_pull(&mut giver, &mut taker);
                choose(&mut taker);
                taker.turn(NOW + 2, |d, t| d.finish_pull(load, &LibraryHere, t))
            }
            _ => {
                let load = start_pull(&mut giver, &mut taker);
                assert!(taker.turn(NOW + 2, |d, t| d.finish_pull(load, &LibraryHere, t)).is_empty());
                choose(&mut taker);
                taker.player.sound();
                taker.poll(NOW + 3)
            }
        };
        assert!(out.iter().all(|e| matches!(e, LiveEffect::Answered { .. } | LiveEffect::Say(_))), "{stage}: {out:?}");
        notice(&mut taker, &out, &giver.own,
            "Something else was chosen here, so Den was left as it is: it is still playing.", Reason::here("this-changed"));
        assert_eq!(taker.player.applies.len(), if stage == "starting" { 1 } else { 0 });
        assert!(giver.player.facts.playing && giver.player.applies.is_empty());
        assert!(taker.poll(NOW + MOVE_MS).is_empty());
    }
}

#[test]
fn a_late_queue_reply_expires_even_without_a_poll() {
    for late in [0, 1] {
        let (mut giver, mut taker) = pair();
        let answer = queue_reply(&mut giver, &mut taker);
        let at = NOW + WAIT_MS + late;
        let out = taker.receive(&giver.own, answer, at);
        assert!(!out.iter().any(|e| matches!(e, LiveEffect::LoadPull { .. } | LiveEffect::Send { .. })));
        notice(&mut taker, &out, &giver.own, &words::queue_never_came("Den"), Reason::here("no-answer"));
        assert!(taker.poll(at).is_empty());
        assert!(taker.player.applies.is_empty() && giver.player.facts.playing);
    }
}

#[test]
fn a_pull_lookup_finishing_at_the_move_deadline_is_too_late_without_a_poll() {
    for late in [0, 1] {
        let (mut giver, mut taker) = pair();
        let load = start_pull(&mut giver, &mut taker);
        let at = NOW + MOVE_MS + late;
        let out = taker.turn(at, |d, t| d.finish_pull(load, &LibraryHere, t));
        assert!(matches!(&out[..], [LiveEffect::Say(_)]));
        notice(&mut taker, &out, &giver.own, &words::queue_never_came("Den"), Reason::here("too-late"));
        assert!(taker.player.applies.is_empty() && giver.player.facts.playing);
        assert!(taker.turn(at, |d, t| d.finish_pull(load, &LibraryHere, t)).is_empty());
    }
}

#[test]
fn a_pull_losing_its_line_reports_whether_the_queue_is_sounding_here() {
    for sounding in [false, true] {
        let (mut giver, mut taker) = pair();
        let load = start_pull(&mut giver, &mut taker);
        assert!(taker.turn(NOW + 2, |d, t| d.finish_pull(load, &LibraryHere, t)).is_empty());
        if sounding { taker.player.sound(); }
        taker.connected = false; // Authority withdrawn, close not yet posted to the player.
        let out = taker.poll(NOW + 3);
        assert!(matches!(&out[..], [LiveEffect::Say(_)]));
        let words = if sounding { words::took_and_linking_ended("Den") } else { words::pull_line_lost("Den") };
        let said = notice(&mut taker, &out, &giver.own, &words, Reason::server("line-lost"));
        assert_eq!(said.plays_here, sounding);
        assert!(!taker.device.rule().busy(NOW + 3));
        assert!(taker.poll(NOW + 4).is_empty());
        assert!(giver.player.applies.is_empty() && giver.player.facts.playing);
    }
}

#[test]
fn a_duplicate_adopt_waits_for_sound_and_replays_the_one_answer() {
    let (mut giver, mut taker) = pair();
    giver.hear(&mut taker, Want::Brief);
    let target = peer(giver.line, &taker.own);
    let send = giver.turn(NOW, |d, t| d.give(target, nonce(14), t)).unwrap();
    let frame = sent(send).1.forward(&giver.own);
    let deliver = |node: &mut Node, at| node.receive_marked(MarkedPeer::at_ingress(node.line, frame.clone()), at);
    let id = work(&deliver(&mut taker, NOW));
    assert!(taker.finish(id, NOW).is_empty());
    assert!(deliver(&mut taker, NOW + 1).is_empty());
    assert!(taker.device.rule().busy(NOW + 1));
    assert!(giver.player.applies.is_empty() && giver.player.facts.playing);
    taker.player.sound();
    let first = sent(take_send(&mut taker.poll(NOW + 2))).1;
    assert_eq!(LiveAnswer::read(&first.payload), Some(LiveAnswer::Changed));
    let again = sent(take_send(&mut deliver(&mut taker, NOW + 3))).1;
    assert_eq!((again.number, again.nonce, again.payload.bytes()), (first.number, first.nonce, first.payload.bytes()));
    assert!(matches!(&taker.player.applies[..], [(Command::Adopt(_), Who::Elsewhere)]));
}

#[test]
fn a_choice_at_either_end_before_the_give_reply_prevents_a_mark() {
    for at_source in [true, false] {
        let (mut giver, mut taker) = pair();
        let id = start_give(&mut giver, &mut taker);
        assert!(taker.finish(id, NOW).is_empty());
        let changed = if at_source { &mut giver } else { &mut taker };
        changed.device.counted(Ways::default().touch(Who::Here, What::Playing));
        taker.player.sound();
        let answer = take_send(&mut taker.poll(NOW + 1));
        let out = giver.receive(&taker.own, answer, NOW + 2);
        let (gave, why) = if at_source {
            (Gave::StartedAndThisChanged, Reason::here("this-changed"))
        } else {
            (Gave::Stayed(Why::Changed), Reason::device(Why::Changed))
        };
        notice(&mut giver, &out, &taker.own, &words::gave(gave, "Pocket", 0, 2, Here::Pc), why);
        assert!(!out.iter().any(|e| matches!(e, LiveEffect::WriteMark(_))));
        assert!(giver.player.applies.is_empty() && giver.player.facts.playing);
        assert!(!taker.device.rule().busy(NOW + 2));
    }
}

#[test]
fn a_delayed_give_needs_a_receipt_before_the_move_deadline() {
    for delivered in [true, false] {
        let (mut giver, mut taker) = pair();
        let answer = give_answer(&mut giver, &mut taker);
        let last = NOW + MOVE_MS - 1;
        assert!(giver.poll(last).is_empty());
        assert!(giver.player.facts.playing && giver.device.mark.is_none());
        if delivered {
            let mut out = giver.receive(&taker.own, answer, last);
            let request = mark_request(&mut out);
            assert!(giver.device.mark.is_some());
            assert_eq!(giver.install(&request).owner(), crate::handover::HANDED);
        } else {
            let out = giver.poll(last + 1);
            notice(&mut giver, &out, &taker.own, &words::gave(Gave::Unknown, "Pocket", 0, 2, Here::Pc),
                Reason::here("no-answer"));
            assert!(out.iter().any(|e| matches!(e, LiveEffect::Unknown(_))));
            assert!(!out.iter().any(|e| matches!(e, LiveEffect::Send { .. } | LiveEffect::WriteMark(_))));
            assert!(giver.receive(&taker.own, answer, last + 2).is_empty());
            assert!(giver.device.mark.is_none());
        }
        assert!(giver.player.facts.playing && giver.player.applies.is_empty());
    }
}

#[test]
fn the_source_leaving_during_start_releases_the_pull_without_a_stop() {
    let (mut giver, mut taker) = pair();
    let id = start_pull(&mut giver, &mut taker);
    assert!(taker.turn(NOW + 2, |d, t| d.finish_pull(id, &LibraryHere, t)).is_empty());
    let out = replace_peer(&mut taker, None, NOW + 3);
    notice(&mut taker, &out, &giver.own, &words::pull_line_lost("Den"), Reason::server("line-lost"));
    assert!(!out.iter().any(|e| matches!(e, LiveEffect::Send { .. })));
    assert!(!taker.device.rule().busy(NOW + 3));
    taker.player.sound();
    assert!(taker.poll(NOW + 4).is_empty());
    assert!(giver.player.facts.playing && giver.player.applies.is_empty());
}

fn stop_after_sound(giver: &mut Node, taker: &mut Node) -> LiveEffect {
    let load = start_pull(giver, taker);
    assert!(taker.turn(NOW + 2, |d, t| d.finish_pull(load, &LibraryHere, t)).is_empty());
    taker.player.sound();
    let stop = take_send(&mut taker.poll(NOW + 3));
    assert!(matches!(&stop, LiveEffect::Send { peer, .. } if
        matches!(LiveAsk::read(&peer.payload), Some((LiveAsk::Do { command: Command::Moved, .. }, _)))));
    stop
}

fn confirm_stop(giver: &mut Node, taker: &Node, stop: LiveEffect) -> LiveEffect {
    let id = work(&giver.receive(&taker.own, stop, NOW + 4));
    let request = mark_request(&mut giver.finish(id, NOW + 5));
    let key = request.key();
    let written = giver.turn(NOW + 6, |d, t| d.mark_finished(request, MarkResult::Written, t));
    assert!(matches!(&written[..], [LiveEffect::PauseMarked(k)] if *k == key));
    take_send(&mut giver.turn(NOW + 7, |d, t| d.pause_marked(key, t)))
}

#[test]
fn a_missing_stop_receipt_leaves_the_source_uncertain_without_a_second_stop() {
    let (mut giver, mut taker) = pair();
    let _lost = stop_after_sound(&mut giver, &mut taker);
    let due = NOW + 3 + WAIT_MS;
    assert!(taker.poll(due - 1).is_empty());
    let out = taker.poll(due);
    let said = notice(&mut taker, &out, &giver.own, &words::took(Outcome::Unknown, "Den"), Reason::here("no-answer"));
    assert!(said.plays_here);
    assert!(out.iter().any(|e| matches!(e, LiveEffect::Unknown(_))));
    assert!(!out.iter().any(|e| matches!(e, LiveEffect::Send { .. })));
    assert!(taker.poll(due + 1).is_empty());
    assert!(taker.player.facts.playing && giver.player.facts.playing);
}

#[test]
fn only_the_unsounded_adoption_is_paused_at_the_start_deadline() {
    let (mut giver, mut taker) = pair();
    let id = start_give(&mut giver, &mut taker);
    assert!(taker.finish(id, NOW).is_empty());
    let due = NOW + START_MS;
    assert!(taker.poll(due - 1).is_empty() && taker.device.rule().busy(due - 1));
    assert!(taker.player.facts.playing);
    let answer = take_send(&mut taker.poll(due));
    assert!(matches!(&taker.player.applies[..], [(Command::Adopt(_), Who::Elsewhere), (Command::Pause, Who::Nobody)]));
    assert!(!taker.player.facts.playing && !taker.device.rule().busy(due));
    let out = giver.receive(&taker.own, answer, due);
    assert!(out.iter().any(|e| matches!(e, LiveEffect::Answered { answer: Some(LiveAnswer::Refused(Why::Cannot)), .. })));
    assert!(giver.player.facts.playing && giver.device.mark.is_none());
    assert!(taker.poll(due + 1).is_empty());
}

#[test]
fn a_phone_can_take_from_another_phone_and_confirm_the_stop() {
    let (source, destination) = (place(2, "Pocket"), place(3, "Spare"));
    let mut giver = Node::new(&source, vec![destination.clone()]);
    let mut taker = Node::new(&destination, vec![source]);
    giver.player.sound();
    let stop = stop_after_sound(&mut giver, &mut taker);
    assert!(giver.player.facts.playing && taker.player.facts.playing);
    let stopped = confirm_stop(&mut giver, &taker, stop);
    let out = taker.receive(&giver.own, stopped, NOW + 8);
    assert!(out.iter().any(|e| matches!(e, LiveEffect::Say(note) if note == "Playing here. Pocket is paused.")));
    assert_eq!(giver.player.applies, [(Command::Moved, Who::Nobody)]);
    assert!(!giver.player.facts.playing && taker.player.facts.playing);
    assert!(taker.device.steering().is_none());
}

fn commands() -> [Command; 14] {
    let (adopt, _) = Adopt::fitted(&["hill".into(), "bay".into()], 0, 1, 12.0, "Evening").unwrap();
    [
        Command::Play, Command::Pause, Command::Next, Command::Previous,
        Command::Seek { to: 22.0 }, Command::Volume { to: 0.5 },
        Command::Jump { at: 1, id: "glen".into() },
        Command::Move { from: 1, to: 0, queued: true, id: "glen".into() },
        Command::Remove { at: 1, id: "glen".into() }, Command::Clear { queued: true },
        Command::Shuffle { on: true }, Command::Repeat { mode: 2 },
        Command::Add { ids: vec!["hill".into()], next: false }, Command::Adopt(adopt),
    ]
}

#[test]
fn each_steering_command_reaches_the_player_once_and_replays_its_receipt() {
    for command in commands() {
        let (mut node, from) = talk();
        if command == Command::Pause { node.player.sound(); }
        let against = node.against();
        // The line supplies the sender. The local place is never an incoming peer.
        let here = node.own.clone();
        assert!(node.do_from(&here, 1, 5, command.clone(), against).is_empty());
        let send = |node: &mut Node| node.do_from(&from, 1, 5, command.clone(), against);
        let id = work(&send(&mut node));
        assert!(send(&mut node).is_empty(), "{command:?}");
        let mut out = node.finish(id, NOW);
        if matches!(command, Command::Adopt(_)) {
            assert!(out.is_empty());
            node.player.sound();
            out = node.poll(NOW);
        }
        let first = sent(take_send(&mut out)).1;
        let answer = if matches!(command, Command::Add { .. }) { LiveAnswer::Added(1) } else { LiveAnswer::Changed };
        assert_eq!(LiveAnswer::read(&first.payload), Some(answer), "{command:?}");
        assert!(out.is_empty());
        let mut replay = send(&mut node);
        let again = sent(take_send(&mut replay)).1;
        assert_eq!((again.number, again.nonce, again.payload.bytes()), (Some(request(1)), nonce(5), first.payload.bytes()));
        assert!(replay.is_empty() && node.finish(id, NOW).is_empty());
        match &command {
            Command::Move { .. } => assert_eq!(node.player.queued, ["glen", "bay", "bay"]),
            Command::Remove { .. } => assert_eq!(node.player.queued, ["bay", "bay"]),
            Command::Clear { .. } => assert!(node.player.queued.is_empty()),
            Command::Repeat { .. } => assert_eq!(node.player.full().repeat, 2),
            Command::Pause => assert!(!node.player.facts.playing),
            Command::Play | Command::Adopt(_) => assert!(node.player.facts.playing),
            Command::Seek { .. } => assert_eq!(node.player.position, 22.0),
            Command::Volume { .. } => assert_eq!(node.player.volume, 0.5),
            Command::Add { .. } => assert_eq!(node.player.last_prepared, Some(Ready::Songs(vec!["hill".into()]))),
            _ => {}
        }
        assert_eq!(node.player.applies, [(command, Who::Elsewhere)]);
        assert_eq!(node.device.rule().generation(), against.at.generation + 1);
        assert!(!node.device.rule().busy(NOW));
    }
}

#[test]
fn every_steering_command_is_fenced_by_local_choice_busy_and_age() {
    for command in commands().into_iter().chain([Command::Moved]) {
        for why in [Why::Changed, Why::Busy, Why::Late] {
            let (mut node, from) = talk();
            let mut against = node.against();
            match why {
                Why::Changed => node.device.counted(Ways::default().touch(Who::Here, What::Playing)),
                Why::Busy => { node.device.local_wait(NOW, OPEN_MS); }
                // Rule::in_time accepts this minute and the preceding one.
                Why::Late => against.at.minute -= 2,
                _ => unreachable!(),
            }
            let before = node.device.rule().generation();
            for _delivery in 0..2 {
                let mut out = node.do_from(&from, 1, 4, command.clone(), against);
                assert_eq!(received_answer(&mut out), LiveAnswer::Refused(why), "{command:?}");
                assert!(out.is_empty());
            }
            assert_eq!(node.device.rule().generation(), before);
            assert!(node.player.applies.is_empty());
        }
    }
}

#[test]
fn a_pause_crossing_a_track_roll_is_refused_at_admission_and_at_commit() {
    for at_admission in [true, false] {
        let (mut node, from) = talk();
        node.player.sound();
        let against = node.against();
        node.player.rolled = at_admission;
        let mut out = node.do_from(&from, 1, 8, Command::Pause, against);
        if !at_admission {
            node.player.rolled = true;
            out = node.finish(work(&out), NOW);
        }
        assert_eq!(received_answer(&mut out), LiveAnswer::Refused(Why::Changed));
        assert_eq!(node.player.current, "new-track");
        assert!(node.player.facts.playing && node.player.applies.is_empty());
        assert_eq!(node.device.rule().generation(), against.at.generation + 1);
        assert!(!node.device.rule().busy(NOW));
        assert_eq!(received_answer(&mut node.do_from(&from, 1, 8, Command::Pause, against)), LiveAnswer::Refused(Why::Changed));
        let fresh = work(&node.do_from(&from, 2, 9, Command::Pause, node.against()));
        assert_eq!(received_answer(&mut node.finish(fresh, NOW)), LiveAnswer::Changed);
        assert_eq!(node.player.applies, [(Command::Pause, Who::Elsewhere)]);
    }
}

#[test]
fn a_held_next_observes_each_way_into_the_live_player() {
    // As in the two-device cases, these are the boundaries reported by
    // the player, not simulations of the buttons themselves.
    use Who::{Guest, Here as Local, Nobody};
    use What::{Manner, Playing};
    #[derive(Clone, Copy)]
    enum Change { Chosen(Who, What), Idle, Lookup(Who), Waiting, Roll, Remote }
    use Change::*;
    let ways = [
        ("transport", Chosen(Local, Playing)), ("empty transport", Idle),
        ("skip", Chosen(Local, Playing)), ("end of queue", Idle),
        ("seek", Chosen(Local, Playing)), ("radio seek", Idle),
        ("volume or mute", Chosen(Local, Manner)), ("shuffle", Chosen(Local, Playing)),
        ("queue edit", Chosen(Local, Playing)), ("missing entry", Idle),
        ("play item", Chosen(Local, Playing)), ("play lookup", Lookup(Local)),
        ("nothing available offline", Idle), ("queue song", Chosen(Local, Playing)),
        ("queue lookup", Lookup(Local)), ("guest request", Lookup(Guest)),
        ("guest search", Waiting), ("remote command", Remote), ("track roll", Roll),
        ("queue drained", Chosen(Nobody, Playing)), ("autoplay", Chosen(Nobody, Playing)),
        ("autoplay lookup", Lookup(Nobody)), ("bad song", Chosen(Nobody, Playing)),
        ("sleep timer", Chosen(Local, Manner)), ("lost output", Chosen(Nobody, Playing)),
        ("lost output while paused", Idle), ("followed playlist", Chosen(Nobody, Playing)),
        ("continue here", Chosen(Local, Playing)), ("initial restore", Idle),
        ("sign out clears player", Chosen(Nobody, Playing)), ("repeat", Chosen(Local, Manner)),
    ];
    for (way, change) in ways {
        let (mut node, from) = talk();
        node.player.sound();
        let before = node.against();
        let wait = match change {
            Chosen(who, what) => { node.device.counted(Ways::default().touch(who, what)); None }
            Roll => { node.player.rolled = true; None }
            Lookup(_) | Waiting => Some(node.device.local_wait(NOW, OPEN_MS)),
            Idle | Remote => None,
        };
        let mut out = node.do_from(&from, 1, 1, Command::Next, before);
        match change {
            Idle | Remote => {
                let id = work(&out);
                assert_eq!(received_answer(&mut node.finish(id, NOW)), LiveAnswer::Changed, "{way}");
                assert_eq!(received_answer(&mut node.do_from(&from, 1, 1, Command::Next, before)), LiveAnswer::Changed);
                assert_eq!(node.player.applies, [(Command::Next, Who::Elsewhere)], "{way}");
            }
            Chosen(..) | Roll => {
                assert_eq!(received_answer(&mut out), LiveAnswer::Refused(Why::Changed), "{way}");
                assert!(node.player.applies.is_empty(), "{way}");
            }
            Lookup(_) | Waiting => {
                assert_eq!(received_answer(&mut out), LiveAnswer::Refused(Why::Busy), "{way}");
                assert!(node.player.applies.is_empty());
                assert_eq!(node.device.rule().generation(), before.at.generation);
                assert!(node.device.rule().busy(NOW));
                node.device.local_done(wait.unwrap());
                if let Lookup(who) = change {
                    node.device.counted(Ways::default().touch(who, Playing));
                }
                let next = work(&node.do_from(&from, 2, 2, Command::Next, node.against()));
                assert_eq!(received_answer(&mut node.finish(next, NOW)), LiveAnswer::Changed, "{way}");
                assert_eq!(node.player.applies, [(Command::Next, Who::Elsewhere)]);
            }
        }
        let advances = if matches!(change, Lookup(_)) { 2 } else { 1 };
        assert_eq!(node.device.rule().generation(), before.at.generation + advances, "{way}");
        assert!(!node.device.rule().busy(NOW));
    }
}

#[test]
fn an_unknown_command_is_refused_and_cannot_be_replaced_under_the_same_number() {
    let (mut node, from) = talk();
    let against = node.against();
    let valid = LiveAsk::Do { command: Command::Next, against }.payload().unwrap();
    let mut body: serde_json::Value = serde_json::from_slice(valid.bytes()).unwrap();
    body["do"] = serde_json::json!("unknown_action");
    let payload = Payload::read(body.to_string().as_bytes()).unwrap();
    let frame = FromPeer {
        from: from.place, device: from.device, nonce: nonce(1), kind: PeerKind::Ask,
        number: Some(request(1)), payload,
    };
    for _ in 0..2 {
        let mut out = node.receive_marked(MarkedPeer::at_ingress(node.line, frame.clone()), NOW);
        assert_eq!(received_answer(&mut out), LiveAnswer::Refused(Why::Invalid));
        assert!(out.is_empty());
    }
    let mut replay = node.do_from(&from, 1, 1, Command::Next, against);
    assert_eq!(received_answer(&mut replay), LiveAnswer::Refused(Why::Invalid));
    assert!(node.player.applies.is_empty() && !node.device.rule().busy(NOW));
    let fresh = work(&node.do_from(&from, 2, 2, Command::Next, against));
    assert_eq!(received_answer(&mut node.finish(fresh, NOW)), LiveAnswer::Changed);
}

#[test]
fn queue_edits_read_the_whole_queue_only_on_an_index_miss() {
    for (at, id, resolved) in [(2, "bay", Some(2)), (1, "bay", Some(0)), (7, "bay", Some(2)), (0, "gone", None)] {
        for command in [
            Command::Jump { at, id: id.into() },
            Command::Move { from: at, to: 1, queued: false, id: id.into() },
            Command::Remove { at, id: id.into() },
        ] {
            let (mut node, from) = talk();
            let work = work(&node.do_from(&from, 1, 3, command.clone(), node.against()));
            let answer = received_answer(&mut node.finish(work, NOW));
            assert_eq!(node.player.ahead_reads.get(), usize::from(at != 2), "{command:?}");
            assert_eq!(node.player.last_prepared, resolved.map(Ready::Entry));
            if resolved.is_some() {
                assert_eq!(answer, LiveAnswer::Changed);
                assert_eq!(node.player.applies, [(command, Who::Elsewhere)]);
            } else {
                assert_eq!(answer, LiveAnswer::Refused(Why::Cannot));
                assert!(node.player.applies.is_empty());
            }
        }
    }
}

#[test]
fn adding_found_and_local_songs_keeps_order_and_checks_the_queue_limit() {
    for left in [2, 3] {
        let (mut node, from) = talk();
        node.player.queued.resize(MOST_TO_COME - left, String::new());
        let ids = vec!["bay".to_string(), "outside".to_string(), "bay".to_string()];
        let command = Command::Add { ids: ids.clone(), next: true };
        let id = work(&node.do_from(&from, 1, 3, command, node.against()));
        let mut out = node.turn(NOW, |d, t| d.finish(id, &LibraryHere, &["outside".into(), "unasked".into()], t));
        let answer = received_answer(&mut out);
        if left == ids.len() {
            assert_eq!(answer, LiveAnswer::Added(ids.len()));
            assert_eq!(node.player.last_prepared, Some(Ready::Songs(ids)));
        } else {
            assert_eq!(answer, LiveAnswer::Refused(Why::Cannot));
            assert!(node.player.applies.is_empty());
        }
        assert!(!node.device.rule().busy(NOW));
    }
}

#[test]
fn an_unfinished_lookup_expires_and_its_late_completion_does_nothing() {
    let (mut node, from) = talk();
    let command = Command::Add { ids: vec!["outside".into()], next: true };
    let id = work(&node.do_from(&from, 1, 4, command, node.against()));
    let at = NOW + OPEN_MS;
    assert!(node.poll(at - 1).is_empty() && node.device.rule().busy(at - 1));
    assert_eq!(received_answer(&mut node.poll(at)), LiveAnswer::Refused(Why::Late));
    assert!(!node.device.rule().busy(at));
    assert!(node.turn(at, |d, t| d.finish(id, &LibraryHere, &["outside".into()], t)).is_empty());
    assert!(node.player.applies.is_empty());
}

fn replace_peer(node: &mut Node, replacement: Option<&line::Place>, at: u64) -> Vec<LiveEffect> {
    let places = ready(&node.own, replacement.into_iter().cloned().collect()).places;
    node.device.places(node.line, places, at)
}

#[test]
fn lost_steering_expires_once_and_a_return_before_the_deadline_cancels_expiry() {
    for returns in [true, false] {
        let (mut pc, mut phone) = pair();
        phone.hear(&mut pc, Want::Full);
        let target = peer(phone.line, &pc.own);
        assert!(phone.turn(NOW, |d, t| d.steer(target, t)));
        let lost = NOW + 1;
        let due = lost + LOST_MS;
        replace_peer(&mut phone, None, lost);
        assert!(phone.poll(due - 1).is_empty());
        assert_eq!(phone.device.steering(), Some("Den"));
        assert!(phone.view(due - 1).unwrap().stale);
        let held = phone.turn(due - 1, |d, t| d.add(&["hill".into()], false, nonce(8), t));
        assert!(held.is_some_and(|out| !out.iter().any(|e| matches!(e, LiveEffect::Send { .. }))));
        assert!(phone.player.applies.is_empty());
        if returns {
            pc.own.place = PlaceId::from_bytes([73; 16]);
            replace_peer(&mut phone, Some(&pc.own), due - 1);
            assert!(phone.poll(due).is_empty());
            assert_eq!(phone.device.selected_peer(), Some(peer(phone.line, &pc.own)));
        } else {
            let out = phone.poll(due);
            assert!(matches!(&out[..], [LiveEffect::Say(note)] if note == &words::gone("Den", Here::Phone)));
            assert_eq!(phone.device.steering(), None);
            assert!(phone.view(due).is_none());
            assert!(phone.poll(due + 1).is_empty());
        }
    }
}

#[test]
fn both_rows_report_the_other_player_and_release_returns_the_next_add_here() {
    let (mut pc, mut phone) = pair();
    pc.hear(&mut phone, Want::Brief);
    phone.hear(&mut pc, Want::Full);
    for (node, other, playing) in [(&pc, &phone, false), (&phone, &pc, true)] {
        let rows = node.rows(NOW);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].peer, peer(node.line, &other.own));
        assert!(rows[0].ready && rows[0].update.is_empty());
        assert_eq!(rows[0].playing, playing);
        assert_eq!(rows[0].about, if playing { "Playing North Arcade" } else { "Paused on North Arcade" });
    }
    let target = peer(phone.line, &pc.own);
    assert!(phone.turn(NOW, |d, t| d.steer(target, t)));
    assert!(phone.view(NOW).is_some());
    phone.device.let_go();
    assert!(phone.view(NOW).is_none() && phone.device.steering().is_none());
    assert!(phone.turn(NOW, |d, t| d.add(&["glen".into()], false, nonce(90), t)).is_none());
    assert!(matches!(&phone.device.take_press_outcomes()[..], [LiveEffect::PressRoutedHere { nonce: n }] if *n == nonce(90)));
}

#[test]
fn a_lookup_still_under_way_is_uncertain_at_the_sender_and_never_resent() {
    let (mut pc, mut phone) = pair();
    phone.hear(&mut pc, Want::Full);
    let target = peer(phone.line, &pc.own);
    assert!(phone.turn(NOW, |d, t| d.steer(target, t)));
    let ask = take_send(&mut phone.turn(NOW, |d, t| d.add(&["outside".into()], false, nonce(37), t)).unwrap());
    let id = work(&pc.receive(&phone.own, ask, NOW));
    let due = NOW + WAIT_MS;
    assert!(phone.poll(due - 1).is_empty());
    assert!(pc.device.rule().busy(due));
    let out = phone.poll(due);
    assert!(out.iter().any(|e| matches!(e, LiveEffect::Unknown(id) if id.nonce == nonce(37))));
    assert!(!out.iter().any(|e| matches!(e, LiveEffect::NotDelivered(_) | LiveEffect::Send { .. })));
    notice(&mut phone, &out, &pc.own, &words::outcome(Outcome::Unknown, "Den"), Reason::here("no-answer"));
    let mut late = pc.turn(due + 1, |d, t| d.finish(id, &LibraryHere, &["outside".into()], t));
    let receipt = take_send(&mut late);
    assert!(matches!(&receipt, LiveEffect::Send { peer, .. } if LiveAnswer::read(&peer.payload) == Some(LiveAnswer::Added(1))));
    assert!(phone.receive(&pc.own, receipt, due + 2).is_empty());
    assert_eq!(pc.player.applies.len(), 1);
    assert!(!pc.device.rule().busy(due + 2));
}

#[test]
fn a_refused_pause_drops_the_next_volume_change_but_already_paused_releases_it() {
    for refused in [true, false] {
        let (mut controller, mut player, _) = c41_steered_pair();
        let pause = take_send(&mut controller.turn(NOW, |d, t| d.press(None, Press::Play(false), nonce(31), t)));
        assert!(controller.turn(NOW + 1, |d, t| d.press(None, Press::Volume(0.4), nonce(32), t)).is_empty());
        let id = work(&player.receive(&controller.own, pause, NOW + 2));
        let before = player.against();
        if refused {
            player.player.can_pause = false;
        } else {
            player.player.facts.playing = false;
            player.player.facts.sounding_queue = None;
        }
        let answer = take_send(&mut player.finish(id, NOW + 3));
        let expected = if refused { LiveAnswer::Refused(Why::Cannot) } else { LiveAnswer::AlreadySo };
        assert!(matches!(&answer, LiveEffect::Send { peer, .. } if LiveAnswer::read(&peer.payload) == Some(expected)));
        assert_eq!(player.against(), before);
        assert!(!player.device.rule().busy(NOW + 3));
        let mut out = controller.receive(&player.own, answer, NOW + 4);
        if refused {
            assert!(!out.iter().any(|e| matches!(e, LiveEffect::Send { .. })));
            assert!(controller.device.take_press_outcomes().iter().any(|e| matches!(e,
                LiveEffect::PressRefused { nonce: n, reason: PressRefusalReason::EarlierRefused, .. } if *n == nonce(32))));
        } else {
            let volume = take_send(&mut out);
            let id = work(&player.receive(&controller.own, volume, NOW + 5));
            assert_eq!(received_answer(&mut player.finish(id, NOW + 6)), LiveAnswer::Changed);
            assert_eq!(player.player.volume, 0.4);
        }
    }
}

#[test]
fn a_new_account_cannot_inherit_the_old_name_view_or_pending_work() {
    let (mut pc, mut phone) = pair();
    phone.hear(&mut pc, Want::Full);
    let target = peer(phone.line, &pc.own);
    assert!(phone.turn(NOW, |d, t| d.steer(target, t)));
    assert_eq!(phone.rows(NOW)[0].name, "Den");
    assert!(phone.view(NOW).is_some());
    let old = phone.line;
    let ask = phone.turn(NOW, |d, t| d.ask(target, LiveAsk::Look(Want::Brief), nonce(52), t)).unwrap();
    let late = sent(take_send(&mut pc.receive(&phone.own, ask, NOW))).1.forward(&pc.own);
    // Reusing both identifiers must not bring a name or a song across accounts.
    let mut replacement = pc.own.clone();
    replacement.name = Name::new("Studio").unwrap();
    phone.line = LineId { account_generation: old.account_generation + 1, line_generation: 1 };
    phone.device.ready(phone.line, ready(&phone.own, vec![replacement]), NOW + 1);
    assert!(phone.receive_marked(MarkedPeer::at_ingress(old, late), NOW + 2).is_empty());
    assert!(phone.device.places(old, ready(&phone.own, vec![pc.own.clone()]).places, NOW + 3).is_empty());
    assert!(phone.device.close(old, NOW + 4).is_empty());
    let rows = phone.rows(NOW + 4);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].name, "Studio");
    assert_eq!(rows[0].about, words::LOOKING_FOR_IT);
    assert!(!rows[0].ready && !rows[0].playing);
    assert!(phone.view(NOW + 4).is_none() && phone.device.steering().is_none());
    assert!(phone.poll(NOW + WAIT_MS).is_empty());
}

#[test]
fn a_foreign_generation_can_look_but_cannot_take_the_queue_or_command_the_player() {
    for speaks in [crate::link::message::SPEAKS_UNSAID, Mode::OneHost.speaks()] {
        let (mut node, from) = talk();
        node.player.sound();
        let against = node.against();
        let send = |node: &mut Node, ask: LiveAsk, n: u8| {
            let frame = FromPeer {
                from: from.place, device: from.device, nonce: nonce(n), kind: PeerKind::Ask,
                number: Some(request(u64::from(n))), payload: ask.payload_speaking(speaks).unwrap(),
            };
            node.receive_marked(MarkedPeer::at_ingress(node.line, frame), NOW)
        };
        let look = sent(take_send(&mut send(&mut node, LiveAsk::Look(Want::Queue), 1))).1;
        let state = LiveState::read(&look.payload).unwrap();
        assert_eq!(state.speaks, SPEAKS);
        assert!(state.playing && state.queue.is_none() && state.full.is_none());
        for (n, command) in [(2, Command::Pause), (3, Command::Moved)] {
            let mut out = send(&mut node, LiveAsk::Do { command, against }, n);
            assert_eq!(received_answer(&mut out), LiveAnswer::Refused(Why::Invalid));
            assert!(out.is_empty());
        }
        assert_eq!(node.against(), against);
        assert!(node.player.applies.is_empty() && node.player.facts.playing);
    }
}

fn one_host_pc(pc: &mut Node, phone: &Node, at: u64) {
    pc.device = LiveDevice::one_host(Here::Pc, 7);
    pc.device.ready(pc.line, ready(&pc.own, vec![phone.own.clone()]), at);
}

#[test]
fn a_one_host_row_is_listed_with_update_words_and_cannot_be_chosen() {
    let (mut pc, mut phone) = pair();
    one_host_pc(&mut pc, &phone, NOW);
    phone.hear(&mut pc, Want::Brief);
    let target = peer(phone.line, &pc.own);
    let rows = phone.rows(NOW);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].peer, target);
    assert!(!rows[0].ready);
    assert_eq!(rows[0].update, "Update Nexus Music on this phone to control it from here");
    assert!(!phone.turn(NOW, |d, t| d.steer(target, t)));
    let out = phone.turn(NOW, |d, t| d.choose(target, false, nonce(1), t));
    assert!(matches!(&out[..], [LiveEffect::Say(note)] if note == "Update Nexus Music on this phone to control Den from here"));
    assert_eq!(phone.device.selected_peer(), None);
    phone.player.sound();
    assert!(phone.turn(NOW, |d, t| d.give(target, nonce(2), t)).is_none());
    assert!(phone.player.applies.is_empty());
}

#[test]
fn a_selected_pc_returning_in_one_host_mode_releases_steering() {
    let (mut pc, mut phone) = pair();
    phone.hear(&mut pc, Want::Full);
    let old = peer(phone.line, &pc.own);
    assert!(phone.turn(NOW, |d, t| d.steer(old, t)));
    replace_peer(&mut phone, None, NOW + 1);
    // Same installation, new place. Its build has changed while it was away.
    pc.own.place = PlaceId::from_bytes([73; 16]);
    pc.line.line_generation += 1;
    one_host_pc(&mut pc, &phone, NOW + 2);
    replace_peer(&mut phone, Some(&pc.own), NOW + 2);
    let target = peer(phone.line, &pc.own);
    let ask = phone.turn(NOW + 3, |d, t| d.ask(target, LiveAsk::Look(Want::Full), nonce(51), t)).unwrap();
    let answer = take_send(&mut pc.receive(&phone.own, ask, NOW + 3));
    let out = phone.receive(&pc.own, answer, NOW + 3);
    assert!(out.iter().any(|e| matches!(e, LiveEffect::Answered { .. })));
    let rows = phone.rows(NOW + 3);
    assert!(!rows[0].ready && !rows[0].update.is_empty());
    assert_eq!(phone.device.steering(), None, "an incompatible player must not keep the local controls");
    assert!(phone.view(NOW + 3).is_none());
    assert!(phone.turn(NOW + 3, |d, t| d.add(&["hill".into()], false, nonce(6), t)).is_none());
}

fn returning_pc(mode: Mode) -> (Node, Node) {
    let (mut pc, mut phone) = pair();
    phone.hear(&mut pc, Want::Full);
    let old = peer(phone.line, &pc.own);
    assert!(phone.turn(NOW, |d, t| d.steer(old, t)));
    assert!(replace_peer(&mut phone, None, NOW + 1).is_empty());
    pc.own.place = PlaceId::from_bytes([73; 16]);
    pc.line.line_generation += 1;
    match mode {
        Mode::OneHost => one_host_pc(&mut pc, &phone, NOW + 2),
        Mode::Steer => {
            pc.device.ready(pc.line, ready(&pc.own, vec![phone.own.clone()]), NOW + 2);
        }
    }
    assert!(replace_peer(&mut phone, Some(&pc.own), NOW + 2).is_empty());
    assert_eq!(phone.device.selected_peer(), Some(peer(phone.line, &pc.own)));
    (pc, phone)
}

#[test]
fn returning_pc_discovery_alone_releases_the_incompatible_selection() {
    let (mut pc, mut phone) = returning_pc(Mode::OneHost);
    let now = NOW + 3;
    let due = phone.device.looks_due(now);
    assert_eq!(due, vec![(peer(phone.line, &pc.own), Want::Full)]);
    phone.hear_at(&mut pc, due[0].1, now);
    assert_eq!(phone.device.steering(), None);
    assert!(phone.view(now).is_none());
    let rows = phone.rows(now);
    assert!(!rows[0].ready);
    assert_eq!(rows[0].update, "Update Nexus Music on this phone to control it from here");
}

#[test]
fn returning_pc_release_leaves_both_players_sounding_on_their_own_queues() {
    let (mut pc, mut phone) = returning_pc(Mode::OneHost);
    phone.player.sound();
    let playback = |node: &Node| {
        let p = &node.player;
        (p.facts, p.queued.clone(), p.current, p.position)
    };
    let before = (playback(&pc), playback(&phone));
    phone.hear_at(&mut pc, Want::Brief, NOW + 3);
    assert_eq!(phone.device.steering(), None);
    assert!(phone.poll(NOW + LOST_MS + 1).is_empty());
    assert!(pc.poll(NOW + LOST_MS + 1).is_empty());
    assert!(pc.player.applies.is_empty() && phone.player.applies.is_empty());
    assert_eq!((playback(&pc), playback(&phone)), before);
}

#[test]
fn returning_pc_release_refuses_a_waiting_press_without_rerouting_it() {
    let (mut pc, mut phone) = returning_pc(Mode::OneHost);
    let target = peer(phone.line, &pc.own);
    let look = phone.turn(NOW + 3, |d, t| d.ask(target, LiveAsk::Look(Want::Full), nonce(51), t)).unwrap();
    assert!(phone.turn(NOW + 4, |d, t| d.press_on_player(None, Press::Next, nonce(52), t)).is_empty());
    let answer = take_send(&mut pc.receive(&phone.own, look, NOW + 5));
    assert!(matches!(&phone.receive(&pc.own, answer, NOW + 6)[..], [LiveEffect::Answered { .. }]));
    assert!(matches!(&phone.device.take_press_outcomes()[..], [
        LiveEffect::PressRefused { peer: Some(id), nonce: n, reason: PressRefusalReason::LetGo, .. }
    ] if *id == target && *n == nonce(52)));
    assert!(phone.player.applies.is_empty() && pc.player.applies.is_empty());
}

#[test]
fn returning_pc_with_compatible_state_keeps_steering_at_the_new_place() {
    let (mut pc, mut phone) = returning_pc(Mode::Steer);
    let target = peer(phone.line, &pc.own);
    let now = NOW + LOST_MS;
    phone.hear_at(&mut pc, Want::Full, now);
    assert!(phone.poll(now + 1).is_empty());
    assert_eq!(phone.device.selected_peer(), Some(target));
    let view = phone.view(now + 1).unwrap();
    assert_eq!(view.peer, target);
    assert!(!view.stale);
    assert!(phone.rows(now + 1)[0].ready);
}

#[test]
fn an_incompatible_bystander_cannot_release_a_selected_player() {
    let (mut pc, mut phone) = pair();
    phone.hear(&mut pc, Want::Full);
    let selected = peer(phone.line, &pc.own);
    assert!(phone.turn(NOW, |d, t| d.steer(selected, t)));
    let mut other = place(3, "Study");
    other.kind = DeviceKind::Pc;
    let mut study = Node::new(&other, vec![phone.own.clone()]);
    one_host_pc(&mut study, &phone, NOW + 1);
    let places = ready(&phone.own, vec![pc.own.clone(), other]).places;
    phone.device.places(phone.line, places, NOW + 1);
    phone.hear_at(&mut study, Want::Brief, NOW + 2);
    assert_eq!(phone.device.selected_peer(), Some(selected));
    assert_eq!(phone.view(NOW + 2).unwrap().peer, selected);
}

#[test]
fn an_answer_from_the_previous_place_cannot_mark_a_give() {
    let (mut giver, mut taker) = pair();
    let answer = give_answer(&mut giver, &mut taker);
    let mut replacement = taker.own.clone();
    replacement.place = PlaceId::from_bytes([73; 16]);
    replace_peer(&mut giver, Some(&replacement), NOW + 2);
    assert!(giver.receive(&taker.own, answer, NOW + 3).is_empty());
    assert!(giver.player.facts.playing && giver.player.applies.is_empty());
    assert!(giver.device.mark.is_none());
}

// Change only the declared generation, keeping the real request's nonce,
// number, place and device. These are contradictory inputs on a single line.
fn incompatible(effect: LiveEffect) -> LiveEffect {
    let (line, mut peer) = sent(effect);
    if let Some((answer, Some(mut state))) = LiveAnswer::read_with_state(&peer.payload) {
        state.speaks = Mode::OneHost.speaks();
        peer.payload = answer.encode(Some(&state)).unwrap();
        assert_eq!(LiveAnswer::read_with_state(&peer.payload).unwrap().1.unwrap().speaks, state.speaks);
    } else {
        let mut state = LiveState::read(&peer.payload).unwrap();
        state.speaks = Mode::OneHost.speaks();
        peer.payload = state.payload().unwrap();
    }
    LiveEffect::Send { line, peer, until_ms: None }
}

#[test]
fn a_queue_reply_from_a_different_generation_cannot_start_a_pull() {
    let (mut giver, mut taker) = pair();
    let answer = incompatible(queue_reply(&mut giver, &mut taker));
    let out = taker.receive(&giver.own, answer, NOW + 1);
    assert!(!out.iter().any(|e| matches!(e, LiveEffect::LoadPull { .. } | LiveEffect::Send { .. })));
    notice(&mut taker, &out, &giver.own,
        &words::update_to_move("Den", Mode::OneHost.speaks(), Here::Phone), Reason::here("needs-update"));
    assert!(taker.player.applies.is_empty() && giver.player.facts.playing);
}

#[test]
#[ignore = "robustness only: version change on one place; ruled 17 Dec not required"]
fn a_give_receipt_with_incompatible_state_cannot_mark_the_source() {
    let (mut giver, mut taker) = pair();
    let answer = incompatible(give_answer(&mut giver, &mut taker));
    let out = giver.receive(&taker.own, answer, NOW + 2);
    assert!(!out.iter().any(|e| matches!(e, LiveEffect::WriteMark(_) | LiveEffect::PauseMarked(_))), "{out:?}");
    assert!(giver.device.mark.is_none());
    assert!(giver.player.facts.playing && giver.player.applies.is_empty());
}

#[test]
#[ignore = "robustness only: version change on one place; ruled 17 Dec not required"]
fn a_pull_never_sends_moved_after_learning_the_source_is_incompatible() {
    let (mut giver, mut taker) = pair();
    let id = start_pull(&mut giver, &mut taker);
    assert!(taker.turn(NOW + 2, |d, t| d.finish_pull(id, &LibraryHere, t)).is_empty());
    let target = peer(taker.line, &giver.own);
    let look = taker.turn(NOW + 3, |d, t| d.ask(target, LiveAsk::Look(Want::Brief), nonce(44), t)).unwrap();
    let answer = take_send(&mut giver.receive(&taker.own, look, NOW + 3));
    taker.receive(&giver.own, incompatible(answer), NOW + 4);
    assert!(!taker.rows(NOW + 4)[0].update.is_empty());
    taker.player.sound();
    let out = taker.poll(NOW + 5);
    assert!(!out.iter().any(|e| matches!(e, LiveEffect::Send { peer, .. }
        if matches!(LiveAsk::read(&peer.payload), Some((LiveAsk::Do { command: Command::Moved, .. }, _))))), "{out:?}");
    assert!(out.iter().any(|e| matches!(e, LiveEffect::Say(_))), "report the unresolved stop");
    assert!(giver.player.facts.playing && giver.player.applies.is_empty());
}

#[test]
#[ignore = "robustness only: version change on one place; ruled 17 Dec not required"]
fn an_incompatible_stop_receipt_does_not_prove_the_source_is_paused() {
    let (mut giver, mut taker) = pair();
    let stop = stop_after_sound(&mut giver, &mut taker);
    let stopped = confirm_stop(&mut giver, &taker, stop);
    assert!(!giver.player.facts.playing);
    let mut out = taker.receive(&giver.own, incompatible(stopped), NOW + 8);
    out.extend(taker.poll(NOW + 3 + WAIT_MS));
    assert!(!out.iter().any(|e| matches!(e, LiveEffect::Say(note) if note == "Playing here. Den is paused.")), "{out:?}");
    assert!(out.iter().any(|e| matches!(e, LiveEffect::Say(_))), "report the unresolved stop");
    assert!(taker.player.facts.playing);
}

// ---- Proposed witnesses for removal slice 2: five rules the old device's tests held alone ----

/// A library that has none of the songs it is asked about.
struct NoneHere;

impl Library for NoneHere {
    fn albums(&self) -> Box<dyn Iterator<Item = AlbumRef<'_>> + '_> { Box::new(std::iter::empty()) }
    fn songs(&self) -> Box<dyn Iterator<Item = SongRef<'_>> + '_> { Box::new(std::iter::empty()) }
    fn artists(&self) -> Box<dyn Iterator<Item = &str> + '_> { Box::new(std::iter::empty()) }
    fn has_songs(&self, ids: &[String]) -> Vec<bool> { vec![false; ids.len()] }
}

/// Old 1029: an Add whose songs this library lacks and the server did not find is refused
/// as `cannot`, changes nothing, and leaves the device free for the next command.
#[test]
fn an_add_of_songs_nobody_has_is_refused_and_leaves_the_device_free() {
    let (mut node, from) = talk();
    let command = Command::Add { ids: vec!["outside".into()], next: false };
    let id = work(&node.do_from(&from, 1, 3, command, node.against()));
    let mut out = node.turn(NOW, |d, t| d.finish(id, &LibraryHere, &[], t));
    assert_eq!(received_answer(&mut out), LiveAnswer::Refused(Why::Cannot));
    assert!(node.player.applies.is_empty() && node.player.last_prepared.is_none());
    assert!(!node.device.rule().busy(NOW));
    let next = work(&node.do_from(&from, 2, 4, Command::Next, node.against()));
    assert_eq!(received_answer(&mut node.finish(next, NOW)), LiveAnswer::Changed);
}

/// Old 947 and 1579: a queue given to a device whose library has none of its songs is
/// refused there before the player is touched; the giver is told and plays on, unmarked.
#[test]
fn a_given_queue_the_taker_has_none_of_is_refused_and_the_giver_plays_on() {
    let (mut giver, mut taker) = pair();
    let id = start_give(&mut giver, &mut taker);
    let queued = taker.player.queued.clone();
    let mut out = taker.turn(NOW, |d, t| d.finish(id, &NoneHere, &[], t));
    let reply = take_send(&mut out);
    assert!(taker.player.applies.is_empty() && taker.player.queued == queued);
    assert!(!taker.device.rule().busy(NOW));
    let effects = giver.receive(&taker.own, reply, NOW + 1);
    assert!(effects.iter().any(|e| matches!(e, LiveEffect::Answered { answer: Some(LiveAnswer::Refused(Why::Cannot)), .. })), "{effects:?}");
    assert!(effects.iter().any(|e| matches!(e, LiveEffect::Say(note) if note == "Pocket couldn't play that. Still playing here.")), "{effects:?}");
    assert!(!effects.iter().any(|e| matches!(e, LiveEffect::WriteMark(_))));
    assert!(giver.player.facts.playing && giver.player.applies.is_empty() && giver.device.mark.is_none());
}

/// Old 1762: "Play here" on a device whose library has none of the songs loads nothing,
/// says so, and never asks the other device to stop.
#[test]
fn play_here_with_none_of_the_songs_loads_nothing_and_stops_nobody() {
    let (mut giver, mut taker) = pair();
    let load = start_pull(&mut giver, &mut taker);
    let out = taker.turn(NOW + 2, |d, t| d.finish_pull(load, &NoneHere, t));
    notice(&mut taker, &out, &giver.own, "This phone's library has none of those songs. Den is still playing.", Reason::here("not-in-library"));
    assert!(taker.player.applies.is_empty() && !taker.device.rule().busy(NOW + 2));
    assert!(taker.poll(NOW + MOVE_MS).is_empty());
    assert!(giver.player.applies.is_empty() && giver.player.facts.playing);
}

/// Old 930, second half: a look that lands after the sound rolled into the next song is
/// answered with the song that is sounding, in the row and in the full view.
#[test]
fn a_look_after_the_sound_rolled_is_answered_with_the_song_that_is_sounding() {
    let (mut den, mut pocket) = pair();
    den.player.rolled = true;
    pocket.hear(&mut den, Want::Brief);
    assert_eq!(pocket.rows(NOW)[0].about, "Playing Harbour Road");
    den.player.rolled = true;
    den.player.current = "hill";
    pocket.hear(&mut den, Want::Full);
    let target = peer(pocket.line, &den.own);
    pocket.turn(NOW, |d, t| assert!(d.steer(target, t)));
    assert_eq!(pocket.view(NOW).unwrap().player.full.now.as_ref().unwrap().id, "new-track");
}

/// Old 1174, last case: a queue taken and not yet sounding when the line ends. The device
/// keeps what it took in its player, is not left busy, and nobody is answered.
#[test]
fn an_adoption_still_starting_when_the_line_ends_frees_the_device_and_answers_nobody() {
    let (mut giver, mut taker) = pair();
    let id = start_give(&mut giver, &mut taker);
    assert!(taker.finish(id, NOW).is_empty());
    assert!(taker.device.rule().busy(NOW + 1));
    let closed = taker.device.close(taker.line, NOW + 1);
    assert!(!closed.iter().any(|e| matches!(e, LiveEffect::Send { .. })), "{closed:?}");
    assert!(!taker.device.rule().busy(NOW + 1));
    assert!(!taker.poll(NOW + START_MS).iter().any(|e| matches!(e, LiveEffect::Send { .. })));
    assert!(matches!(&taker.player.applies[..], [(Command::Adopt(_), Who::Elsewhere)]), "{:?}", taker.player.applies);
}

/// Old 1655, last case: the source has gone quiet without a choice of its own (its version
/// unchanged) when the final stop of "Play here" arrives. It is stopped with nothing to do,
/// its queue is handed on all the same, and the taker is told it is paused.
#[test]
fn a_source_already_quiet_when_the_final_stop_arrives_is_handed_on_and_said_paused() {
    let (mut giver, mut taker) = pair();
    let load = start_pull(&mut giver, &mut taker);
    assert!(taker.turn(NOW + 2, |d, t| d.finish_pull(load, &LibraryHere, t)).is_empty());
    taker.player.sound();
    let stop = take_send(&mut taker.poll(NOW + 4));
    giver.player.facts.playing = false;
    giver.player.facts.sounding_queue = None;
    let stop_work = work(&giver.receive(&taker.own, stop, NOW + 5));
    let request = mark_request(&mut giver.finish(stop_work, NOW + 6));
    let key = request.key();
    assert!(matches!(&giver.turn(NOW + 7, |d, t| d.mark_finished(request, MarkResult::Written, t))[..], [LiveEffect::PauseMarked(got)] if *got == key));
    let answered = take_send(&mut giver.turn(NOW + 8, |d, t| d.pause_marked(key, t)));
    assert_eq!(giver.player.applies, [(Command::Moved, Who::Nobody)]);
    let reported = taker.receive(&giver.own, answered, NOW + 9);
    assert!(reported.iter().any(|e| matches!(e, LiveEffect::Say(note) if note == "Playing here. Den is paused.")), "{reported:?}");
}
