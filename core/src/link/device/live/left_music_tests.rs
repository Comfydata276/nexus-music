//! PH1: "Play here" when nobody is the host. A device whose host was closed and started again
//! (or quit, or signed out) is offered that host's restored queue, and "This phone" / "This
//! computer" takes it as it takes from a paused host: paused, at its place, claiming the turn.
//! The restored device itself does nothing: it never starts, claims or wakes.

use super::*;

fn peer_of(place: &line::Place) -> LivePeer {
    LivePeer { line: LINE, place: place.place, device: place.device }
}

/// The host's activation before it was closed.
fn old_act() -> Act {
    Act::new(7).unwrap()
}

/// `taker` followed `giver`, which was paused and then closed (its `leaving` made the server
/// name nobody). `giver` has just started again: a fresh device whose player restored its
/// queue, paused, never started; the server names nobody to it. The taker has looked at it
/// once (its routine brief look).
fn left_by_a_restart(taker: &line::Place, giver: &line::Place) -> (Node, Node) {
    let mut taker_node = Node::new(taker, vec![giver.clone()], Mode::OneHost);
    taker_node.word(Some((giver.device, old_act())), 0);
    taker_node.word(None, 0);
    let mut giver_node = Node::new(giver, vec![taker.clone()], Mode::OneHost);
    giver_node.word(None, 0);
    brief_look(&mut taker_node, &mut giver_node, giver, taker, 40);
    (taker_node, giver_node)
}

fn brief_look(from: &mut Node, to: &mut Node, to_place: &line::Place, from_place: &line::Place, n: u8) {
    let look = from.turn(NOW, |device, turn| device.ask(peer_of(to_place), LiveAsk::Look(Want::Brief), nonce(n), turn)).unwrap();
    let mut reply = to.receive(from_place, look);
    from.receive(to_place, reply.remove(0));
}

fn view(node: &Node) -> HostView {
    node.device.host_view(NOW, &|_, _| true).unwrap()
}

/// "This phone" (or "This computer") pressed on `taker`, carried to the end: the full look the
/// press waits for, the queue asked for and loaded. Returns what finishing the load said.
fn take(taker: &mut Node, giver: &mut Node, taker_place: &line::Place, giver_place: &line::Place) -> Vec<LiveEffect> {
    let pressed = taker.turn(NOW, |device, turn| device.play_here_with_bounded_wait(nonce(50), turn));
    assert!(sends(&pressed).is_empty(), "the press waits for the full view: {pressed:?}");
    assert!(taker.device.take_under_way());
    // The look the take waits for is a full one, though the giver is not followed.
    assert!(taker.device.looks_due(NOW).contains(&(peer_of(giver_place), Want::Full)), "{:?}", taker.device.looks_due(NOW));
    let look = taker.turn(NOW, |device, turn| device.ask(peer_of(giver_place), LiveAsk::Look(Want::Full), nonce(51), turn)).unwrap();
    let mut reply = giver.receive(taker_place, look);
    let mut asked = taker.receive(giver_place, reply.remove(0));
    let ask = take_send(&mut asked);
    let mut reply = giver.receive(taker_place, ask);
    let loaded = taker.receive(giver_place, reply.remove(0));
    let id = loaded.iter().find_map(|effect| match effect {
        LiveEffect::LoadPull { id, .. } => Some(*id),
        _ => None,
    }).expect("the restored queue is handed over");
    taker.turn(NOW, |device, turn| device.finish_pull(id, &LibraryHere, turn))
}

/// The restored device has done nothing of its own: no command carried out, no activation,
/// nothing claimed.
fn untouched(node: &mut Node) {
    assert!(node.player.applies.is_empty(), "{:?}", node.player.applies);
    assert!(!node.player.facts.playing);
    assert_eq!(node.act(), None);
    let state = node.device.host_rule().unwrap().state();
    assert!(!state.claims() && !state.sounding && !state.holding);
}

/// Case (c): the PC was closed and started again with its queue restored, paused. The phone
/// is offered that music and "This phone" takes it as in case (a); the PC then shows the music
/// playing on the phone.
#[test]
fn ph1_c_this_phone_takes_a_restarted_pc_s_restored_queue() {
    let (mut phone_node, mut pc_node) = left_by_a_restart(&phone(), &pc());
    let offered = view(&phone_node);
    assert_eq!(offered.shown, Shown::Nobody);
    assert_eq!(offered.left.as_ref().map(|left| (left.title.as_str(), left.artist.as_str())), Some(("North Arcade", "Pine Atlas")));
    assert_eq!(offered.left.clone().map(|left| left.peer), Some(peer_of(&pc())));
    let row = offered.playing_on.as_ref().expect("the PC's music is offered");
    assert_eq!((row.name.as_str(), row.about.as_str()), ("Den", "Paused on North Arcade"));
    assert!(offered.play_on.iter().all(|row| row.peer.device != pc().device), "the PC is not listed twice");
    assert_eq!((offered.nothing_playing.as_str(), offered.plays_here.as_str()), ("", ""));
    // Nothing else changes: no "Playing on" line, no host, a press here plays here.
    assert_eq!((offered.line.as_str(), offered.host_name.as_deref(), offered.dim), ("", None, false));
    assert_eq!(phone_node.device.steering(), None);
    assert_eq!(phone_node.device.may_take_here(NOW, &|_, _| true), Some(pc().device));
    // The restored PC is offered nothing (it remembers no host) and has done nothing.
    let pc_view = view(&pc_node);
    assert_eq!((pc_view.left, pc_view.playing_on.is_none()), (None, true));
    assert_eq!(pc_view.nothing_playing, "Nothing is playing");
    assert_eq!(pc_node.device.may_take_here(NOW, &|_, _| true), None);
    untouched(&mut pc_node);

    let pressed = NOW;
    let said = take(&mut phone_node, &mut pc_node, &phone(), &pc());
    assert!(sends(&said).is_empty(), "nothing is sent to stop the PC");
    assert!(matches!(phone_node.player.applies.last(), Some((Command::AdoptPaused(_), Who::Here))), "loaded paused");
    assert!(!phone_node.player.facts.playing, "nothing sounds until Play");
    let state = phone_node.device.host_report(NOW).unwrap();
    assert!(state.holding && state.deliberate && !state.sounding && state.started_at_ms == Some(pressed), "{state:?}");
    // As any start here with nobody the host: no longer offered, shown here once named.
    let taken = view(&phone_node);
    assert_eq!((taken.shown, taken.left, taken.playing_on.is_none()), (Shown::Nobody, None, true));
    assert_eq!(phone_node.device.may_take_here(NOW, &|_, _| true), None);
    // The PC gave by answering; it carried nothing out and claims nothing.
    untouched(&mut pc_node);

    // The judge names the phone: the PC shows the music playing on the phone.
    let phone_act = phone_node.act().unwrap();
    let seq = phone_node.report().unwrap_or(phone_node.seq);
    phone_node.word(Some((phone().device, phone_act)), seq);
    pc_node.word(Some((phone().device, phone_act)), 0);
    let pc_view = view(&pc_node);
    assert_eq!(pc_view.shown, Shown::There { device: phone().device, car: false });
    assert_eq!(pc_view.line, "Playing on Pocket");
    assert_eq!(pc_node.device.steering(), Some("Pocket"));
    assert_eq!(pc_node.host_turn(), None, "nothing to stop on the PC");
    untouched(&mut pc_node);
    assert_eq!(view(&phone_node).shown, Shown::Here);
}

/// The mirror: the phone's app started again with its queue restored; the PC, which followed
/// it, takes it with "This computer".
#[test]
fn ph1_c_mirrored_this_computer_takes_a_restarted_phone_s_restored_queue() {
    let (mut pc_node, mut phone_node) = left_by_a_restart(&pc(), &phone());
    let offered = view(&pc_node);
    assert_eq!(offered.left.map(|left| left.peer), Some(peer_of(&phone())));
    assert_eq!(offered.playing_on.as_ref().map(|row| (row.name.as_str(), row.about.as_str())), Some(("Pocket", "Paused on North Arcade")));
    take(&mut pc_node, &mut phone_node, &pc(), &phone());
    assert!(matches!(pc_node.player.applies.last(), Some((Command::AdoptPaused(_), Who::Here))));
    let state = pc_node.device.host_report(NOW).unwrap();
    assert!(state.holding && state.deliberate && !state.sounding);
    untouched(&mut phone_node);
    let pc_act = pc_node.act().unwrap();
    phone_node.word(Some((pc().device, pc_act)), 0);
    assert_eq!(view(&phone_node).line, "Playing on Den");
    untouched(&mut phone_node);
}

/// Both restarted with their queues restored: neither heard who had the music, so both say
/// nothing is playing and neither is offered the other's; "This phone" says what it says
/// today, and each device's Play plays its own queue.
#[test]
fn ph1_both_restarted_offer_nothing_and_agree_nothing_is_playing() {
    let mut pc_node = Node::new(&pc(), vec![phone()], Mode::OneHost);
    let mut phone_node = Node::new(&phone(), vec![pc()], Mode::OneHost);
    pc_node.word(None, 0);
    phone_node.word(None, 0);
    brief_look(&mut phone_node, &mut pc_node, &pc(), &phone(), 40);
    brief_look(&mut pc_node, &mut phone_node, &phone(), &pc(), 41);
    for node in [&pc_node, &phone_node] {
        let view = view(node);
        assert_eq!((view.shown, view.left, view.playing_on.is_none()), (Shown::Nobody, None, true));
        assert_eq!(view.nothing_playing, "Nothing is playing");
        assert_eq!(view.play_on.len(), 1, "the other device is listed, as today");
    }
    let said = phone_node.turn(NOW, |device, turn| device.play_here_with_bounded_wait(nonce(50), turn));
    assert!(matches!(&said[..], [LiveEffect::Say(words)] if words == words::NOT_HERE));
    assert!(!phone_node.device.take_under_way());
    untouched(&mut pc_node);
    untouched(&mut phone_node);
}

/// The PC restarted while the phone really plays something else: the word names the phone,
/// the PC shows it, and the phone (the host) is offered nothing and asked nothing.
#[test]
fn ph1_a_restored_pc_does_not_disturb_a_phone_that_plays() {
    let mut phone_node = Node::new(&phone(), vec![pc()], Mode::OneHost);
    phone_node.word(Some((pc().device, old_act())), 0);
    phone_node.word(None, 0);
    let phone_act = phone_node.host_here();
    let mut pc_node = Node::new(&pc(), vec![phone()], Mode::OneHost);
    pc_node.word(Some((phone().device, phone_act)), 0);
    brief_look(&mut phone_node, &mut pc_node, &pc(), &phone(), 40);
    let phone_view = view(&phone_node);
    assert_eq!((phone_view.shown, phone_view.left, phone_view.playing_on.is_none()), (Shown::Here, None, true));
    assert_eq!(phone_node.device.may_take_here(NOW, &|_, _| true), None);
    let pc_view = view(&pc_node);
    assert_eq!(pc_view.shown, Shown::There { device: phone().device, car: false });
    assert_eq!(pc_view.left, None);
    untouched(&mut pc_node);
    // The phone's own music is not touched by anything the PC did.
    assert!(phone_node.player.facts.playing);
    assert_eq!(phone_node.act(), Some(phone_act));
}

/// Nothing is offered for music that is not there to take: a restored queue that is empty, a
/// left device that is playing (it will be named), or one that has gone.
#[test]
fn ph1_only_a_paused_queue_on_a_live_device_is_offered() {
    // An empty restored queue.
    let mut phone_node = Node::new(&phone(), vec![pc()], Mode::OneHost);
    phone_node.word(Some((pc().device, old_act())), 0);
    phone_node.word(None, 0);
    let mut pc_node = Node::new(&pc(), vec![phone()], Mode::OneHost);
    pc_node.player.empty = true;
    pc_node.player.title = "";
    brief_look(&mut phone_node, &mut pc_node, &pc(), &phone(), 40);
    let empty = view(&phone_node);
    assert_eq!((empty.left, empty.playing_on.is_none(), empty.nothing_playing.as_str()), (None, true, "Nothing is playing"));
    let said = phone_node.turn(NOW, |device, turn| device.play_here_with_bounded_wait(nonce(50), turn));
    assert!(matches!(&said[..], [LiveEffect::Say(words)] if words == words::NOT_HERE));

    // A left device heard playing (not yet named).
    let (mut phone_node, mut pc_node) = left_by_a_restart(&phone(), &pc());
    pc_node.player.facts.playing = true;
    brief_look(&mut phone_node, &mut pc_node, &pc(), &phone(), 41);
    assert_eq!(view(&phone_node).left, None);

    // Not reachable now (not live on this line), or its state too old to trust.
    let (phone_node, _) = left_by_a_restart(&phone(), &pc());
    assert_eq!(phone_node.device.host_view(NOW, &|peer, _| peer.device != pc().device).unwrap().left, None);
    assert_eq!(phone_node.device.host_view(NOW + 60_000, &|_, _| true).unwrap().left, None);
}

/// The take is of music left here: if the music moves to another device before the take goes,
/// it ends with words and nothing is loaded or claimed (a device that really plays keeps it).
#[test]
fn ph1_a_take_of_left_music_ends_when_another_device_starts() {
    let (mut phone_node, _pc_node) = left_by_a_restart(&phone(), &pc());
    phone_node.turn(NOW, |device, turn| device.play_here_with_bounded_wait(nonce(50), turn));
    assert!(phone_node.device.take_under_way());
    // The tablet (not in this phone's roster) starts and is named before the PC answers.
    phone_node.word(Some((tablet().device, Act::new(99).unwrap())), 0);
    assert!(!phone_node.device.take_under_way(), "the waiting take is ended");
    let said = phone_node.turn(NOW + 1, |device, turn| device.poll(None, turn));
    assert!(said.iter().any(|effect| matches!(effect, LiveEffect::Say(words) if words == words::MOVED_ELSEWHERE)), "{said:?}");
    assert!(phone_node.player.applies.is_empty());
    assert!(!phone_node.device.host_rule().unwrap().state().claims());
}

/// The same, with the queue already asked for: its answer loads nothing and claims nothing.
#[test]
fn ph1_a_queue_left_music_answers_after_another_device_started_is_not_loaded() {
    let (mut phone_node, mut pc_node) = left_by_a_restart(&phone(), &pc());
    phone_node.turn(NOW, |device, turn| device.play_here_with_bounded_wait(nonce(50), turn));
    let look = phone_node.turn(NOW, |device, turn| device.ask(peer_of(&pc()), LiveAsk::Look(Want::Full), nonce(51), turn)).unwrap();
    let mut reply = pc_node.receive(&phone(), look);
    let mut asked = phone_node.receive(&pc(), reply.remove(0));
    let ask = take_send(&mut asked);
    let mut reply = pc_node.receive(&phone(), ask);
    // The tablet is named while the queue is on its way.
    phone_node.word(Some((tablet().device, Act::new(99).unwrap())), 0);
    let loaded = phone_node.receive(&pc(), reply.remove(0));
    // The queue arrives and is handed to the app to load: the load is where it stops.
    let id = loaded.iter().find_map(|effect| match effect {
        LiveEffect::LoadPull { id, .. } => Some(*id),
        _ => None,
    }).expect("the queue is handed over to load");
    let said = phone_node.turn(NOW, |device, turn| device.finish_pull(id, &LibraryHere, turn));
    assert!(said.iter().any(|effect| matches!(effect, LiveEffect::Say(words) if words == words::MOVED_ELSEWHERE)), "{said:?}");
    assert!(phone_node.player.applies.is_empty(), "{:?}", phone_node.player.applies);
    assert!(!phone_node.device.host_rule().unwrap().state().claims());
    assert!(!phone_node.device.take_under_way());
}

/// Cases (a) and (b) are not changed: following a paused host, the take is from the host, and
/// the view is the host's ("Playing on"), with nothing called left.
#[test]
fn ph1_a_paused_host_is_taken_from_as_before() {
    let mut pc_node = Node::new(&pc(), vec![phone()], Mode::OneHost);
    let mut phone_node = Node::new(&phone(), vec![pc()], Mode::OneHost);
    let pc_act = pc_node.host_here();
    pc_node.player.facts.playing = false;
    phone_node.word(Some((pc().device, pc_act)), 0);
    let followed = view(&phone_node);
    assert_eq!((followed.left, followed.line.as_str()), (None, "Playing on Den"));
    assert_eq!(phone_node.device.may_take_here(NOW, &|_, _| true), Some(pc().device));
}

/// If the restored device itself is named the host while its queue is on its way (its own
/// Play was pressed), the take goes on as a take from a host does (case a).
#[test]
fn ph1_a_take_of_left_music_goes_on_when_its_device_becomes_the_host() {
    let (mut phone_node, mut pc_node) = left_by_a_restart(&phone(), &pc());
    phone_node.turn(NOW, |device, turn| device.play_here_with_bounded_wait(nonce(50), turn));
    let look = phone_node.turn(NOW, |device, turn| device.ask(peer_of(&pc()), LiveAsk::Look(Want::Full), nonce(51), turn)).unwrap();
    let mut reply = pc_node.receive(&phone(), look);
    let mut asked = phone_node.receive(&pc(), reply.remove(0));
    let ask = take_send(&mut asked);
    let mut reply = pc_node.receive(&phone(), ask);
    phone_node.word(Some((pc().device, Act::new(8).unwrap())), 0);
    let loaded = phone_node.receive(&pc(), reply.remove(0));
    let id = loaded.iter().find_map(|effect| match effect {
        LiveEffect::LoadPull { id, .. } => Some(*id),
        _ => None,
    }).expect("the queue is handed over");
    phone_node.turn(NOW, |device, turn| device.finish_pull(id, &LibraryHere, turn));
    assert!(matches!(phone_node.player.applies.last(), Some((Command::AdoptPaused(_), Who::Here))));
    assert!(phone_node.device.host_report(NOW).unwrap().holding);
}

/// Linking switched off (at the server, or here) forgets the music left here: nothing is
/// offered, then or when linking comes back.
#[test]
fn ph1_linking_switched_off_forgets_the_music_left_here() {
    use crate::nexus::client::LineStatus;
    for off in [LineStatus::Unsupported, LineStatus::Disabled] {
        let (mut phone_node, _pc_node) = left_by_a_restart(&phone(), &pc());
        assert!(view(&phone_node).left.is_some());
        phone_node.device.host_line_status(off);
        assert_eq!(view(&phone_node).left, None, "{off:?}");
        phone_node.device.host_line_status(LineStatus::Ready);
        assert_eq!(view(&phone_node).left, None, "{off:?}: not back with the line");
        assert_eq!(phone_node.device.may_take_here(NOW, &|_, _| true), None);
    }
}

/// A third device named in between: the memory is the newest naming word. Gone, nothing is
/// offered (not the restarted PC either); still here and paused, its music is offered and
/// taken (what is shown is what is taken).
#[test]
fn ph1_a_third_device_named_in_between() {
    // The tablet was named last and has gone (not in the roster): the PC is not offered.
    let mut phone_node = Node::new(&phone(), vec![pc()], Mode::OneHost);
    phone_node.word(Some((pc().device, old_act())), 0);
    phone_node.word(Some((tablet().device, Act::new(9).unwrap())), 0);
    phone_node.word(None, 0);
    let mut pc_node = Node::new(&pc(), vec![phone()], Mode::OneHost);
    pc_node.word(None, 0);
    brief_look(&mut phone_node, &mut pc_node, &pc(), &phone(), 40);
    let gone = view(&phone_node);
    assert_eq!((gone.left, gone.playing_on.is_none(), gone.nothing_playing.as_str()), (None, true, "Nothing is playing"));
    let said = phone_node.turn(NOW, |device, turn| device.play_here_with_bounded_wait(nonce(50), turn));
    assert!(matches!(&said[..], [LiveEffect::Say(words)] if words == words::NOT_HERE));
    untouched(&mut pc_node);

    // The tablet is still here, paused with a queue: the tablet is offered and taken.
    let mut phone_node = Node::new(&phone(), vec![pc(), tablet()], Mode::OneHost);
    phone_node.word(Some((pc().device, old_act())), 0);
    phone_node.word(Some((tablet().device, Act::new(9).unwrap())), 0);
    phone_node.word(None, 0);
    let mut tablet_node = Node::new(&tablet(), vec![phone(), pc()], Mode::OneHost);
    tablet_node.word(None, 0);
    tablet_node.player.title = "Slate Song";
    brief_look(&mut phone_node, &mut tablet_node, &tablet(), &phone(), 41);
    let offered = view(&phone_node);
    assert_eq!(offered.left.as_ref().map(|left| (left.peer, left.title.as_str())), Some((peer_of(&tablet()), "Slate Song")));
    assert_eq!(offered.playing_on.as_ref().map(|row| row.name.as_str()), Some("Slate"));
    take(&mut phone_node, &mut tablet_node, &phone(), &tablet());
    assert!(matches!(phone_node.player.applies.last(), Some((Command::AdoptPaused(_), Who::Here))));
    untouched(&mut tablet_node);
}

/// The taker plays its own music (its own Play, as ruled: a device's own Play plays its own
/// queue) while the offer would show: the offer goes at once, and both screens show what they
/// show for any start with nobody the host: the phone shows itself once named, the PC shows
/// the music playing on the phone; nothing is taken from the PC.
#[test]
fn ph1_the_taker_playing_its_own_music_withdraws_the_offer() {
    let (mut phone_node, mut pc_node) = left_by_a_restart(&phone(), &pc());
    assert!(view(&phone_node).left.is_some());
    let act = phone_node.device.activated(true, false, NOW).unwrap();
    phone_node.player.sound();
    phone_node.device.host_sounding(true);
    let before_named = view(&phone_node);
    assert_eq!((before_named.left, before_named.playing_on.is_none()), (None, true));
    assert_eq!(phone_node.device.may_take_here(NOW, &|_, _| true), None);
    let seq = phone_node.report().unwrap();
    phone_node.word(Some((phone().device, act)), seq);
    pc_node.word(Some((phone().device, act)), 0);
    assert_eq!(view(&phone_node).shown, Shown::Here);
    assert_eq!((view(&pc_node).shown, view(&pc_node).line.as_str()), (Shown::There { device: phone().device, car: false }, "Playing on Pocket"));
    assert!(!phone_node.player.applies.iter().any(|(command, _)| matches!(command, Command::AdoptPaused(_) | Command::Adopt(_))));
    untouched(&mut pc_node);
}

/// The taker's own line drops while the take waits for the PC: nothing is loaded or claimed,
/// and the take ends (it does not wait for the line to come back).
#[test]
fn ph1_the_taker_s_line_dropping_ends_the_take() {
    let (mut phone_node, _pc_node) = left_by_a_restart(&phone(), &pc());
    phone_node.turn(NOW, |device, turn| device.play_here_with_bounded_wait(nonce(50), turn));
    assert!(phone_node.device.take_under_way());
    phone_node.turn(NOW + 1, |device, _| device.host_heard(Heard::Closed(LINE), NOW + 1));
    let closed = phone_node.turn(NOW + 1, |device, _| device.close(LINE, NOW + 1));
    let polled = phone_node.turn(NOW + 2, |device, turn| device.poll(None, turn));
    assert!(!phone_node.device.take_under_way(), "{closed:?} {polled:?}");
    assert!(phone_node.player.applies.is_empty());
    assert!(!phone_node.device.host_rule().unwrap().state().claims());
    assert_eq!(view(&phone_node).left, None);
}

/// Ruled (lead, 23:5x): nothing a person could do before is lost. The left device's row can
/// still be chosen to start its music there, as a "Play on" row is with nobody the host.
#[test]
fn ph1_the_left_device_can_still_be_started_there() {
    let (mut phone_node, mut pc_node) = left_by_a_restart(&phone(), &pc());
    let row = view(&phone_node).playing_on.expect("offered");
    assert!(row.tappable, "the row can be chosen");
    let mut chosen = phone_node.turn(NOW, |device, turn| device.choose(peer_of(&pc()), false, nonce(60), turn));
    let start = take_send(&mut chosen);
    let effects = pc_node.receive(&phone(), start);
    assert!(effects.iter().any(|effect| matches!(effect, LiveEffect::Work { command: Command::Play | Command::Start, .. })), "{effects:?}");
    assert!(!phone_node.device.take_under_way(), "a start there, not a take");
}

/// MARK 2 under PH1's rule: music left here is taken with no list, as today, even when the
/// left device's player names one. Nobody is followed then, and the list is offered only to
/// the host followed (a look to any other device offers nothing), so the left device's list
/// is never heard here; asking for it would change what is sent.
#[test]
fn mark2_left_music_is_taken_with_no_list() {
    let (mut pc_node, mut phone_node) = left_by_a_restart(&pc(), &phone());
    pc_node.device.enable_applied_list();
    phone_node.device.enable_applied_list();
    phone_node.player.applied_source = Some(SourceList::Album { id: "evening".into() });
    take(&mut pc_node, &mut phone_node, &pc(), &phone());
    assert!(matches!(pc_node.player.applies.last(), Some((Command::AdoptPaused(adopt), Who::Here)) if adopt.list.is_none()),
        "{:?}", pc_node.player.applies);
    untouched(&mut phone_node);
}
