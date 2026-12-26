//! A start carried out here for another device, and the news that somebody else has the music
//! read right behind it: a device that slept reads both when it wakes, the press first
//! (`link/host.rs`, "A start carried out for another device").

use super::*;

fn a_song() -> Command {
    Command::PlayThis(Adopt::fitted(&["hill".into()], 0, 0, 0.0, "").unwrap().0)
}

fn jump() -> Command {
    Command::Jump { at: 0, id: "bay".into() }
}

fn elsewhere(device: &line::Place) -> Option<(DeviceId, Act)> {
    Some((device.device, Act::new(99).unwrap()))
}

/// The host, paused, as the server and the other devices know it.
fn paused(own: &line::Place, peers: Vec<line::Place>) -> Node {
    let mut host = Node::new(own, peers, Mode::OneHost);
    host.host_here();
    host.player.facts.playing = false;
    host.player.facts.sounding_queue = None;
    host.device.host_paused();
    host.report().expect("the pause is told");
    host
}

fn paused_pc() -> Node {
    paused(&pc(), vec![phone(), tablet()])
}

/// `from`'s press is carried out at `host`, whose newest word still lets it; the start it makes.
fn carried(host: &mut Node, from: &line::Place, command: Command) -> Act {
    let before = host.act();
    let (id, _) = work(&host.ask(from, 1, command, 3));
    let said = answer(&host.finish(id));
    assert!(matches!(said, Some(LiveAnswer::Done | LiveAnswer::Added(_))), "{said:?}");
    let act = host.act().expect("a start");
    assert_ne!(Some(act), before, "a start of its own");
    assert!(host.player.facts.playing);
    act
}

fn turn(host: &mut Node) -> Option<(crate::link::host::Stop, Vec<LiveEffect>)> {
    let claims = host.claims.clone();
    let latest = move |_: LineId, a: Act, _| claims.iter().find(|(known, _)| *known == a).map(|(_, seq)| *seq);
    host.turn(NOW, |device, turn| device.host_turn(turn, &latest))
}

/// It stops before it has sounded, says nothing, and never claims the music.
fn gives_way(host: &mut Node, act: Act, why: &str) {
    let (stop, said) = turn(host).unwrap_or_else(|| panic!("{why}: it goes on, and will take the music back"));
    assert_eq!((stop.act, stop.lost), (act, false), "{why}");
    assert!(said.is_empty(), "{why}: {said:?}");
    assert!(!host.player.facts.playing, "{why}");
    assert_eq!(host.act(), None, "{why}");
    assert!(host.device.host_report(NOW).is_none_or(|state| !state.claims()), "{why}: claimed");
    assert!(host.claims.iter().all(|(claimed, _)| *claimed != act), "{why}: claimed");
}

/// L28: the phone pressed something for the PC, then took the music itself. The PC wakes.
#[test]
fn a_pc_that_wakes_to_an_old_press_and_then_the_news_stops() {
    for (name, command) in [("a song from the queue", jump()), ("Play", Command::Play), ("a song", a_song())] {
        let mut host = paused_pc();
        let act = carried(&mut host, &phone(), command);
        let seen = host.seq;
        host.word(elsewhere(&phone()), seen);
        gives_way(&mut host, act, name);
    }
    // It was playing when it fell asleep: another song is loaded over the one that sounded.
    let mut host = host_node();
    host.host_here();
    let act = carried(&mut host, &phone(), a_song());
    let seen = host.seq;
    host.word(elsewhere(&phone()), seen);
    gives_way(&mut host, act, "a song, over one that played");
    // Whoever has the music now.
    let mut host = paused_pc();
    let act = carried(&mut host, &phone(), jump());
    let seen = host.seq;
    host.word(elsewhere(&tablet()), seen);
    gives_way(&mut host, act, "the tablet has it");
}

/// The other way about: the phone was the host and slept, and the PC's press waited for it.
#[test]
fn a_phone_that_wakes_to_an_old_press_and_then_the_news_stops() {
    for (name, command) in [("a song from the queue", jump()), ("Play", Command::Play), ("a song", a_song())] {
        let mut host = paused(&phone(), vec![pc(), tablet()]);
        let act = carried(&mut host, &pc(), command);
        let seen = host.seq;
        host.word(elsewhere(&pc()), seen);
        gives_way(&mut host, act, name);
    }
}

/// b9: `start` from the list, where the newest word named nobody.
#[test]
fn a_late_start_from_the_list_gives_way_too() {
    let mut host = host_node();
    host.word(None, 0);
    let act = carried(&mut host, &phone(), Command::Start);
    host.word(elsewhere(&tablet()), 0);
    gives_way(&mut host, act, "start");
}

/// Only the news that somebody else has it: not that nobody has, nor that this device still
/// has it under the start before, nor that the one who had it is out of reach.
#[test]
fn other_news_does_not_stop_a_carried_start() {
    let mut host = paused_pc();
    let old = host.act().unwrap();
    carried(&mut host, &phone(), jump());
    let (me, seen) = (host.me(), host.seq);
    host.word(Some((me, old)), seen);
    assert!(turn(&mut host).is_none(), "still this device");
    host.word(None, seen);
    assert!(turn(&mut host).is_none(), "nobody");
    host.word_away(elsewhere(&phone()), seen, true);
    assert!(turn(&mut host).is_none(), "out of reach");
    assert!(host.player.facts.playing);
}

/// Its claim is on its way: the judge may have given it the music by now, so the word stops it
/// only once that word has seen the claim, as ever. (Else both devices could end up silent.)
#[test]
fn a_carried_start_that_has_claimed_is_stopped_only_by_a_word_that_saw_the_claim() {
    let mut host = paused_pc();
    let act = carried(&mut host, &phone(), jump());
    host.player.sound();
    host.device.host_sounding(true);
    let claim = host.report().expect("claimed once it sounds");
    host.word(elsewhere(&phone()), claim - 1);
    assert!(turn(&mut host).is_none(), "the word had not seen the claim");
    host.word(elsewhere(&phone()), claim);
    assert_eq!(turn(&mut host).map(|(stop, _)| stop.act), Some(act));
}

/// A start carried out at `host`, sounding already, and its claim handed to the line, which has
/// not written it: it writes a report every 100 ms at most, and the start itself was one.
fn carried_and_sounding(host: &mut Node, from: &line::Place, command: Command) -> (Act, u64) {
    let act = carried(host, from, command);
    host.report().expect("the start is told, not sounding yet");
    host.player.sound();
    host.device.host_sounding(true);
    let claim = host.report().expect("claimed once it sounds");
    host.claims.retain(|(_, seq)| *seq != claim);
    (act, claim)
}

/// The player's turn while the line holds the claim of `act` unwritten, as it answers for it.
fn turn_unwritten(host: &mut Node, act: Act, claim: u64) -> Option<(crate::link::host::Stop, Vec<LiveEffect>)> {
    use crate::link::host::ClaimHold;
    let claims = host.claims.clone();
    let latest = move |_: LineId, a: Act, hold| {
        if a != act {
            return claims.iter().find(|(known, _)| *known == a).map(|(_, seq)| *seq);
        }
        match hold {
            ClaimHold::Bounded | ClaimHold::UntilWritten => Some(claim),
            ClaimHold::GiveWay => None,
            // Asked to take it back, the line does: it has not written it.
            ClaimHold::TakeBack => Some(0),
        }
    };
    host.turn(NOW, |device, turn| device.host_turn(turn, &latest))
}

/// A1's walk on train 10 (26 Dec, 08:00:46, 08:03:11, 08:04:49 and 08:05:50). The word naming
/// the phone had waited in the PC's line since long before the PC woke. But the player sounded
/// before the PC had read as far as that word, and the claim was handed to the line. It was
/// written only some 60 ms after the word had been read: nobody had been told of it, and the
/// PC took the music back all the same.
#[test]
fn a_carried_start_that_sounds_before_the_news_is_read_still_gives_way() {
    for (own, from) in [(pc(), phone()), (phone(), pc())] {
        for (name, command) in [("a song from the queue", jump()), ("Play", Command::Play), ("a song", a_song())] {
            let mut host = paused(&own, vec![from.clone(), tablet()]);
            let seen = host.seq;
            let (act, claim) = carried_and_sounding(&mut host, &from, command);
            host.word(elsewhere(&from), seen);
            let (stop, said) = turn_unwritten(&mut host, act, claim).unwrap_or_else(|| panic!("{name}: it plays on"));
            assert_eq!((stop.act, stop.lost), (act, false), "{name}");
            assert!(said.is_empty(), "{name}: {said:?}");
            assert!(!host.player.facts.playing, "{name}");
            let told = host.device.host_report(NOW).expect("the claim is taken back");
            assert!(!told.claims() && told.act.is_none(), "{name}: {told:?}");
        }
    }
}

/// The phone, woken to an old press, hands its claim to the line by another thread. If the turn
/// for the word comes first, the line knows of no claim, and the start goes on. The device must
/// ask for another turn, soon, and stop then.
#[test]
fn a_carried_start_whose_claim_is_on_its_way_to_the_line_asks_for_another_turn() {
    let mut host = paused(&phone(), vec![pc(), tablet()]);
    let seen = host.seq;
    let (act, claim) = carried_and_sounding(&mut host, &pc(), jump());
    host.word(elsewhere(&pc()), seen);
    assert!(turn(&mut host).is_none(), "the line knows of no claim yet");
    let at = host.device.host_deadline().expect("another turn is asked for");
    assert!(at > NOW && at <= NOW + 250, "soon: {}", at - NOW);
    assert!(host.device.next_deadline_ms().is_some_and(|next| next <= at));
    host.device.host_tick(at);
    assert_eq!(turn_unwritten(&mut host, act, claim).map(|(stop, _)| stop.act), Some(act));
    assert!(!host.player.facts.playing);
}

/// The same over a press on the PC itself, whose own claim is out: that one may win, so the
/// word must have seen it, though the start's claim is not written.
#[test]
fn a_carried_start_that_sounds_still_waits_for_the_answer_to_the_claim_before_it() {
    let mut host = host_node();
    host.host_here();
    let before = host.seq;
    host.device.activated(false, false, NOW).unwrap();
    host.device.host_sounding(true);
    let first = host.report().expect("the press here is claimed");
    let (act, claim) = carried_and_sounding(&mut host, &tablet(), a_song());
    host.word(elsewhere(&phone()), before);
    assert!(turn_unwritten(&mut host, act, claim).is_none(), "the claim on its way may win");
    assert!(host.player.facts.playing);
    host.word(elsewhere(&phone()), first);
    assert_eq!(turn_unwritten(&mut host, act, claim).map(|(stop, _)| stop.act), Some(act), "it lost");
}

/// Two starts here in a moment: a press on the PC itself, which has claimed, and another
/// device's press carried out over it. The first claim is still on its way, and may win: the
/// word that had not seen it stops nothing. The one that had does.
#[test]
fn a_carried_start_waits_for_the_answer_to_the_claim_before_it() {
    let started = |unwritten: bool| {
        let mut host = host_node();
        host.host_here();
        let before = host.seq;
        host.device.activated(false, false, NOW).unwrap();
        host.device.host_sounding(true);
        let claim = host.report().expect("the press here is claimed");
        if unwritten {
            // Handed to the line, which has not written it.
            host.claims.retain(|(_, seq)| *seq != claim);
        }
        let act = carried(&mut host, &tablet(), a_song());
        (host, act, before, claim)
    };
    let (mut host, act, before, claim) = started(false);
    host.word(elsewhere(&phone()), before);
    assert!(turn(&mut host).is_none(), "the claim on its way may win");
    assert!(host.player.facts.playing);
    host.word(elsewhere(&phone()), claim);
    gives_way(&mut host, act, "the claim before it lost");

    // The same while the line still holds the claim, as the line client answers for it.
    let (mut host, _, before, claim) = started(true);
    host.word(elsewhere(&phone()), before);
    let latest = move |_: LineId, _: Act, hold: crate::link::host::ClaimHold| {
        (hold == crate::link::host::ClaimHold::UntilWritten).then_some(claim)
    };
    assert!(host.turn(NOW, |device, turn| device.host_turn(turn, &latest)).is_none(), "unwritten");
}

/// Paused before it sounded: it is not playing, so the news has nothing to stop.
#[test]
fn a_carried_start_paused_since_is_left_as_it_is() {
    let mut host = paused_pc();
    let act = carried(&mut host, &phone(), jump());
    host.player.facts.playing = false;
    host.device.host_paused();
    let seen = host.seq;
    host.word(elsewhere(&phone()), seen);
    assert!(turn(&mut host).is_none());
    assert_eq!(host.act(), Some(act));
}

/// A press on the device itself still argues its case: it sounds, and the judge decides.
#[test]
fn a_press_made_here_does_not_give_way() {
    let mut host = paused_pc();
    host.player.facts.playing = true;
    let act = host.device.activated(false, false, NOW).unwrap();
    let seen = host.seq;
    host.word(elsewhere(&phone()), seen);
    assert!(turn(&mut host).is_none());
    host.player.sound();
    host.device.host_sounding(true);
    host.report().expect("claimed");
    assert!(host.claims.iter().any(|(claimed, _)| *claimed == act));
}

/// A move put here by the host is made while the word names that host, and more of its words
/// may come before the music sounds here.
#[test]
fn a_move_is_not_stopped_by_the_giver_s_word() {
    let adopt = || Adopt::fitted(&["hill".into()], 0, 0, 0.0, "").unwrap().0;
    for command in [Command::Adopt(adopt()), Command::AdoptPaused(adopt())] {
        let mut taker = host_node();
        taker.word(Some((phone().device, Act::new(7).unwrap())), 0);
        let act = carried_move(&mut taker, &command);
        taker.word(Some((phone().device, Act::new(7).unwrap())), 0);
        assert!(turn(&mut taker).is_none(), "{command:?}");
        assert_eq!(taker.act(), Some(act), "{command:?}");
    }
}

fn carried_move(taker: &mut Node, command: &Command) -> Act {
    taker.device.carried_activation(command, false, false, NOW, phone().device, NOW);
    taker.act().expect("loading the move")
}
