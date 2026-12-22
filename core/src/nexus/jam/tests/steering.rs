//! J6: what the server lets a guest steer, before the host is asked, and what it then says.

use super::*;
use crate::nexus::jam::app::{Entry, MoveTo, OnEntry, OnSong, Repeat, RepeatTo, SeekTo, Switch};
use crate::nexus::jam::form::Nothing;
use crate::nexus::jam::guest::Act as Steer;

fn entry(number: u8) -> Entry {
    Entry { entry: song(number), title: shown("A song"), artist: shown("A band"), by: None }
}

/// A Jam playing song 9, with songs 1, 2 and 3 ahead, which the guests may steer.
fn steering() -> (Rig, Guest) {
    let mut rig = Rig::new();
    let guest = rig.join("Sam");
    rig.fact(Fact::Seat(Some(seat(1, 1, true))));
    rig.publish(|view| {
        (view.state, view.now) = (Playing::Playing, playing(9));
        view.queue = Upto::new(vec![entry(1), entry(2), entry(3)]).unwrap();
    });
    rig.seen.clear();
    (rig, guest)
}

/// The guest steers, against the state it was last shown.
fn steer(rig: &mut Rig, guest: &mut Guest, act: Steer) -> Vec<ToGuest> {
    guest.n += 1;
    let (run, generation, revision) = (guest.welcome.run, guest.welcome.generation, rig.view.revision);
    rig.say(guest.conn, FromGuest::Steer(guest::Steer { n: guest.n, run, generation, revision, r#do: act }))
}

fn on(number: u8) -> OnSong {
    OnSong { song: Some(song(number)) }
}

#[test]
fn steering_is_the_hosts_to_allow() {
    let (mut rig, mut sam) = steering();
    rig.publish(|view| view.steer = false);
    rig.seen.clear();
    assert_eq!(outcomes(&steer(&mut rig, &mut sam, Steer::Pause(on(9)))), [Outcome::NotAllowed]);
    assert_eq!(rig.applies(), []);
    // Adding stays, but not to play next.
    rig.found(&mut sam, &[4]);
    sam.n += 1;
    let (run, generation) = (sam.welcome.run, sam.welcome.generation);
    let said = rig.say(sam.conn, FromGuest::Add(guest::Add { n: sam.n, run, generation, handle: handle(4), next: true }));
    assert_eq!(outcomes(&said), [Outcome::NotAllowed]);
    rig.seen.clear();
    assert!(matches!(rig.add(&mut sam, 4)[..], [ToGuest::Pending(_)]));
    let applies = rig.applies();
    rig.do_it(&applies[0]);
    rig.publish(|view| view.steer = true);
    rig.seen.clear();
    steer(&mut rig, &mut sam, Steer::Pause(on(9)));
    let applies = rig.applies();
    assert!(matches!(&applies[..], [apply] if apply.change == Change::Pause(on(9))), "{applies:?}");
}

#[test]
fn what_is_not_shown_is_not_steered() {
    let (mut rig, mut sam) = steering();
    let revision = rig.view.revision;
    for (act, outcome) in [
        (Steer::Remove(OnEntry { entry: song(7) }), Outcome::Gone),
        (Steer::Jump(OnEntry { entry: song(7) }), Outcome::Gone),
        (Steer::Move(MoveTo { entry: song(1), after: Some(song(7)) }), Outcome::Gone),
        (Steer::Move(MoveTo { entry: song(7), after: None }), Outcome::Gone),
        (Steer::Remove(OnEntry { entry: song(9) }), Outcome::Playing),
        (Steer::Skip(on(8)), Outcome::Already),
        (Steer::Back(OnSong { song: None }), Outcome::Already),
        (Steer::Seek(SeekTo { song: song(8), to_ms: 1_000 }), Outcome::Changed),
        (Steer::Pause(on(8)), Outcome::Changed),
    ] {
        rig.seen.clear();
        assert_eq!(outcomes(&steer(&mut rig, &mut sam, act.clone())), [outcome], "{act:?}");
        assert_eq!(rig.applies(), [], "{act:?}");
        rig.now += 6_000;
        rig.pulse();
    }
    // A clear said against a state newer than any the host has sent.
    sam.n += 1;
    let (run, generation) = (sam.welcome.run, sam.welcome.generation);
    let said = rig.say(sam.conn, FromGuest::Steer(guest::Steer { n: sam.n, run, generation, revision: revision + 1, r#do: Steer::Clear(Nothing {}) }));
    assert_eq!(outcomes(&said), [Outcome::Changed]);
    // What is shown is sent on, as it was said, with the revision it was said against.
    rig.now += 6_000;
    rig.seen.clear();
    steer(&mut rig, &mut sam, Steer::Clear(Nothing {}));
    let applies = rig.applies();
    assert!(matches!(&applies[..], [apply] if apply.change == Change::Clear(Nothing {}) && apply.revision == revision), "{applies:?}");
}

#[test]
fn a_station_is_played_and_paused_and_no_more() {
    let (mut rig, mut sam) = steering();
    rig.publish(|view| (view.state, view.now) = (Playing::Radio, None));
    rig.seen.clear();
    for act in [Steer::Skip(OnSong { song: None }), Steer::Remove(OnEntry { entry: song(1) }), Steer::Shuffle(Switch { on: true })] {
        assert_eq!(outcomes(&steer(&mut rig, &mut sam, act.clone())), [Outcome::Radio], "{act:?}");
        rig.now += 6_000;
    }
    rig.seen.clear();
    steer(&mut rig, &mut sam, Steer::Pause(OnSong { song: None }));
    assert_eq!(rig.applies().len(), 1);
}

#[test]
fn each_steer_is_told_by_what_it_did() {
    let (mut rig, mut sam) = steering();
    for (act, outcome) in [
        (Steer::Move(MoveTo { entry: song(3), after: None }), Outcome::Moved),
        (Steer::Remove(OnEntry { entry: song(2) }), Outcome::Removed),
        (Steer::Skip(on(9)), Outcome::Skipped),
        (Steer::Pause(on(9)), Outcome::Done),
        (Steer::Clear(Nothing {}), Outcome::Cleared),
    ] {
        rig.now += 6_000;
        rig.seen.clear();
        steer(&mut rig, &mut sam, act.clone());
        let applies = rig.applies();
        let [apply] = &applies[..] else { panic!("{act:?}: {applies:?}") };
        rig.do_it(apply);
        assert_eq!(outcomes(&told(&rig.seen, sam.conn)), [outcome], "{act:?}");
    }
}

/// Time goes by, and the host is heard from as it is every few seconds.
fn wait(rig: &mut Rig, ms: Time) {
    for _ in 0..ms / 5_000 {
        rig.now += 5_000;
        rig.pulse();
    }
}

/// Each steer is settled before the next, as a page waits for its answer, with time enough
/// between that the host may be asked again; and the host is heard from meanwhile.
fn press(rig: &mut Rig, guest: &mut Guest, act: Steer) -> Outcome {
    rig.now += 400;
    rig.pulse();
    rig.seen.clear();
    let said = outcomes(&steer(rig, guest, act.clone()));
    if let [outcome] = said[..] {
        return outcome;
    }
    let applies = rig.applies();
    let [apply] = &applies[..] else { panic!("{act:?}: {applies:?}") };
    rig.do_it(apply);
    let told = outcomes(&told(&rig.seen, guest.conn));
    rig.seen.clear();
    told[0]
}

/// Play, pause and the like have a share of their own beside what is added and moved; and the
/// whole Jam has its own share of skips and of clears, whoever presses.
#[test]
fn the_player_has_its_own_share() {
    let (mut rig, mut sam) = steering();
    let said: Vec<Outcome> = (0..=MEMBER_STEERS_AT_ONCE).map(|_| press(&mut rig, &mut sam, Steer::Pause(on(9)))).collect();
    let mut expected = vec![Outcome::Done; MEMBER_STEERS_AT_ONCE as usize];
    expected.push(Outcome::TooFast);
    assert_eq!(said, expected, "{} at once, then too fast", MEMBER_STEERS_AT_ONCE);
    // Adding is not slowed by it.
    rig.found(&mut sam, &[4]);
    rig.seen.clear();
    assert!(matches!(rig.add(&mut sam, 4)[..], [ToGuest::Pending(_)]));
    let applies = rig.applies();
    rig.do_it(&applies[0]);
    // Twenty skips and backs a minute over the whole Jam: the next is too fast, though its guest
    // has a share left; and the minute after, it goes.
    wait(&mut rig, MINUTE);
    let mut guests: Vec<Guest> = (0..7).map(|number| rig.join(&format!("Guest {number}"))).collect();
    let mut skips = Vec::new();
    for round in 0..3 {
        for guest in &mut guests {
            skips.push(press(&mut rig, guest, if round == 1 { Steer::Back(on(9)) } else { Steer::Skip(on(9)) }));
        }
    }
    let mut expected = vec![Outcome::Skipped; 7];
    expected.extend([Outcome::Done; 7]);
    expected.extend([Outcome::Skipped; 6]);
    expected.push(Outcome::TooFast);
    assert_eq!(skips, expected, "{SKIPS_PER_MINUTE} skips and backs a minute in all");
    wait(&mut rig, MINUTE);
    assert_eq!(press(&mut rig, &mut guests[0], Steer::Skip(on(9))), Outcome::Skipped);
    // Two clears a minute, whoever presses.
    let clears: Vec<Outcome> = guests.iter_mut().take(3).map(|guest| press(&mut rig, guest, Steer::Clear(Nothing {}))).collect();
    assert_eq!(clears, [Outcome::Cleared, Outcome::Cleared, Outcome::TooFast]);
}

/// What one guest presses about a second apart, each settled before the next.
fn burst(rig: &mut Rig, guest: &mut Guest, acts: impl IntoIterator<Item = Steer>) -> Vec<Outcome> {
    acts.into_iter().map(|act| {
        rig.now += 600;
        press(rig, guest, act)
    }).collect()
}

/// WIN-FIX1 C, as walked in x37: a guest's Clear a second after two quick changes was refused,
/// and a page never makes a Clear again by itself. It is in no guest's share of changes.
#[test]
fn a_clear_after_two_quick_changes_goes_the_first_time() {
    let (mut rig, mut jo) = steering();
    let acts = [Steer::Shuffle(Switch { on: true }), Steer::Repeat(RepeatTo { mode: Repeat::All }), Steer::Clear(Nothing {})];
    assert_eq!(burst(&mut rig, &mut jo, acts), [Outcome::Done, Outcome::Done, Outcome::Cleared]);
}

/// Nor does it use that share up: two changes go beside it, and the third is too fast as ever.
#[test]
fn a_clear_uses_up_none_of_a_guests_changes() {
    let (mut rig, mut jo) = steering();
    let shuffle = |on| Steer::Shuffle(Switch { on });
    let acts = [shuffle(true), Steer::Clear(Nothing {}), shuffle(false), shuffle(true)];
    assert_eq!(burst(&mut rig, &mut jo, acts), [Outcome::Done, Outcome::Cleared, Outcome::Done, Outcome::TooFast]);
}

/// Every other change of the queue is in the one share, two at once and one more each six
/// seconds, as before; and so is a song added or taken back.
#[test]
fn every_other_change_keeps_the_one_share() {
    let shuffle = || Steer::Shuffle(Switch { on: true });
    let kinds = [
        (shuffle(), Outcome::Done),
        (Steer::Repeat(RepeatTo { mode: Repeat::All }), Outcome::Done),
        (Steer::Move(MoveTo { entry: song(3), after: None }), Outcome::Moved),
        (Steer::Remove(OnEntry { entry: song(2) }), Outcome::Removed),
    ];
    for (act, outcome) in kinds {
        let (mut rig, mut sam) = steering();
        rig.found(&mut sam, &[4]);
        let said = burst(&mut rig, &mut sam, [act.clone(), shuffle(), act.clone()]);
        assert_eq!(said, [outcome, Outcome::Done, Outcome::TooFast], "{act:?}");
        assert_eq!(outcomes(&rig.add(&mut sam, 4)), [Outcome::TooFast], "added after {act:?}");
        sam.n += 1;
        let (run, generation) = (sam.welcome.run, sam.welcome.generation);
        let back = rig.say(sam.conn, FromGuest::Withdraw(guest::TakeBack { n: sam.n, run, generation, pick: song(1) }));
        assert_eq!(outcomes(&back), [Outcome::TooFast], "taken back after {act:?}");
        rig.now += 4_000;
        assert_eq!(press(&mut rig, &mut sam, act.clone()), outcome, "six seconds after the first: {act:?}");
        assert_eq!(press(&mut rig, &mut sam, act.clone()), Outcome::TooFast, "{act:?}");
    }
}

/// Two clears a minute over the whole Jam: one guest's third is refused, and so is another
/// guest's first; a minute after the first of them one goes again.
#[test]
fn a_third_clear_in_a_minute_is_too_fast_whoever_presses() {
    let (mut rig, mut jo) = steering();
    let mut sam = rig.join("Sam");
    assert_eq!(burst(&mut rig, &mut jo, [Steer::Clear(Nothing {}), Steer::Clear(Nothing {}), Steer::Clear(Nothing {})]),
        [Outcome::Cleared, Outcome::Cleared, Outcome::TooFast]);
    assert_eq!(press(&mut rig, &mut sam, Steer::Clear(Nothing {})), Outcome::TooFast);
    wait(&mut rig, 50_000);
    assert_eq!(press(&mut rig, &mut jo, Steer::Clear(Nothing {})), Outcome::TooFast, "not a minute yet");
    wait(&mut rig, 10_000);
    assert_eq!(press(&mut rig, &mut jo, Steer::Clear(Nothing {})), Outcome::Cleared);
}

/// While nothing plays, shuffle and repeat are the host's own: the server refuses them, and the
/// host is not asked.
#[test]
fn shuffle_and_repeat_while_nothing_plays_are_not_sent_on() {
    let (mut rig, mut sam) = steering();
    rig.publish(|view| (view.state, view.now) = (Playing::Waiting, None));
    for act in [Steer::Shuffle(Switch { on: true }), Steer::Repeat(crate::nexus::jam::app::RepeatTo { mode: app::Repeat::All })] {
        rig.seen.clear();
        assert_eq!(outcomes(&steer(&mut rig, &mut sam, act)), [Outcome::Changed]);
        assert!(rig.applies().is_empty(), "the host is not asked");
    }
}

/// A jump is in the Jam's share of skips with skip and back: twenty a minute, whoever presses.
#[test]
fn a_jump_is_in_the_share_of_skips() {
    let (mut rig, _) = steering();
    let mut guests: Vec<Guest> = (0..7).map(|number| rig.join(&format!("Guest {number}"))).collect();
    let mut said = Vec::new();
    for round in 0..3 {
        for guest in &mut guests {
            said.push(press(&mut rig, guest, if round == 1 { Steer::Jump(OnEntry { entry: song(1) }) } else { Steer::Skip(on(9)) }));
        }
    }
    let mut expected = vec![Outcome::Skipped; 7];
    expected.extend([Outcome::Done; 7]);
    expected.extend([Outcome::Skipped; 6]);
    expected.push(Outcome::TooFast);
    assert_eq!(said, expected, "{SKIPS_PER_MINUTE} skips, backs and jumps a minute in all");
}

/// Every one of the eleven, said against a state the host never sent, is refused before the
/// host is asked: each names the state it was pressed on, and that one is not yet.
#[test]
fn a_steer_on_a_state_never_sent_is_changed() {
    let every = [
        Steer::Play(on(9)), Steer::Pause(on(9)), Steer::Skip(on(9)), Steer::Back(on(9)), Steer::Seek(SeekTo { song: song(9), to_ms: 1_000 }),
        Steer::Jump(OnEntry { entry: song(2) }), Steer::Remove(OnEntry { entry: song(2) }), Steer::Move(MoveTo { entry: song(3), after: None }),
        Steer::Clear(Nothing {}), Steer::Shuffle(Switch { on: true }), Steer::Repeat(crate::nexus::jam::app::RepeatTo { mode: crate::nexus::jam::app::Repeat::All }),
    ];
    for act in every {
        let (mut rig, mut sam) = steering();
        sam.n += 1;
        let (run, generation, revision) = (sam.welcome.run, sam.welcome.generation, rig.view.revision + 1);
        let said = rig.say(sam.conn, FromGuest::Steer(guest::Steer { n: sam.n, run, generation, revision, r#do: act.clone() }));
        assert_eq!(outcomes(&said), [Outcome::Changed], "{act:?}");
        assert_eq!(rig.applies(), [], "{act:?}");
        // On the state it was shown, the same goes to the host with that state's number.
        let shown = rig.view.revision;
        rig.now += 6_000;
        rig.pulse();
        rig.publish(|view| view.clock += 1);
        rig.seen.clear();
        sam.n += 1;
        rig.say(sam.conn, FromGuest::Steer(guest::Steer { n: sam.n, run, generation, revision: shown, r#do: act.clone() }));
        let applies = rig.applies();
        assert!(matches!(&applies[..], [apply] if apply.revision == shown && shown < rig.view.revision), "{act:?}: {applies:?}");
    }
}

/// A steer for another Jam, or for this one before its line was given again, is refused and
/// never sent on.
#[test]
fn a_steer_for_another_run_or_generation_is_changed() {
    let (mut rig, mut sam) = steering();
    let revision = rig.view.revision;
    for (run, generation) in [(RunId::from_bytes([9; 16]), sam.welcome.generation), (sam.welcome.run, sam.welcome.generation + 1), (sam.welcome.run, 0)] {
        rig.seen.clear();
        sam.n += 1;
        let said = rig.say(sam.conn, FromGuest::Steer(guest::Steer { n: sam.n, run, generation, revision, r#do: Steer::Pause(on(9)) }));
        assert_eq!(outcomes(&said), [Outcome::Changed]);
        assert_eq!(rig.applies(), []);
    }
}

/// A station has no queue to put a song first in: an add to play next is `radio`, and one to
/// the end goes on as ever.
#[test]
fn a_station_has_nothing_to_play_next() {
    let (mut rig, mut sam) = steering();
    rig.publish(|view| (view.state, view.now) = (Playing::Radio, None));
    rig.found(&mut sam, &[4]);
    rig.seen.clear();
    sam.n += 1;
    let (run, generation) = (sam.welcome.run, sam.welcome.generation);
    let said = rig.say(sam.conn, FromGuest::Add(guest::Add { n: sam.n, run, generation, handle: handle(4), next: true }));
    assert_eq!(outcomes(&said), [Outcome::Radio]);
    assert_eq!(rig.applies(), []);
    rig.now += 6_000;
    rig.seen.clear();
    assert!(matches!(rig.add(&mut sam, 4)[..], [ToGuest::Pending(_)]));
    assert!(matches!(&rig.applies()[..], [apply] if matches!(&apply.change, Change::Add(add) if !add.next)));
}

/// A steer said again with its own number, as a page does after a lost line, is done once and
/// answered with what it did: a clear or a skip is not made twice, and says nothing of what the
/// queue is now. Said again it spends no share.
#[test]
fn a_steer_said_again_is_done_once() {
    for (act, outcome) in [(Steer::Clear(Nothing {}), Outcome::Cleared), (Steer::Skip(on(9)), Outcome::Skipped)] {
        let (mut rig, mut sam) = steering();
        let revision = rig.view.revision;
        let (run, generation) = (sam.welcome.run, sam.welcome.generation);
        let again = |rig: &mut Rig, sam: &Guest| rig.say(sam.conn, FromGuest::Steer(guest::Steer { n: sam.n, run, generation, revision, r#do: act.clone() }));
        assert!(matches!(&steer(&mut rig, &mut sam, act.clone())[..], [ToGuest::Pending(pending)] if pending.n == sam.n));
        let applies = rig.applies();
        let [apply] = &applies[..] else { panic!("{act:?}: {applies:?}") };
        // Before the answer: still on its way, and not sent again.
        assert!(matches!(&again(&mut rig, &sam)[..], [ToGuest::Pending(pending)] if pending.n == sam.n), "{act:?}");
        assert_eq!(rig.applies(), [], "{act:?}");
        rig.do_it(apply);
        assert_eq!(outcomes(&told(&rig.seen, sam.conn)), [outcome], "{act:?}");
        // The queue is another now; said again, it is the same answer, and nothing is sent.
        rig.publish(|view| view.queue = Upto::new(vec![entry(5)]).unwrap());
        for _ in 0..5 {
            rig.now += 1_000;
            rig.seen.clear();
            assert_eq!(outcomes(&again(&mut rig, &sam)), [outcome], "{act:?}");
            assert_eq!(rig.applies(), [], "{act:?}");
        }
        // And read on a line of its own by its number.
        let told = rig.say(sam.conn, FromGuest::Read(guest::Read { n: Some(sam.n) }));
        assert_eq!(outcomes(&told), [outcome], "{act:?}");
        // Its shares were spent once: the next is let through.
        rig.now += 6_000;
        rig.pulse();
        rig.seen.clear();
        steer(&mut rig, &mut sam, Steer::Pause(on(9)));
        assert_eq!(rig.applies().len(), 1, "{act:?}");
    }
}
