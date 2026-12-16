//! J6: what the server lets a guest steer, before the host is asked, and what it then says.

use super::*;
use crate::nexus::jam::app::{ClearTo, Entry, MoveTo, OnEntry, OnSong, SeekTo, Switch};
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
    rig.applies();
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
        (Steer::Seek(SeekTo { song: song(9), to_ms: 200_001 }), Outcome::Changed),
        (Steer::Pause(on(8)), Outcome::Changed),
    ] {
        rig.seen.clear();
        assert_eq!(outcomes(&steer(&mut rig, &mut sam, act.clone())), [outcome], "{act:?}");
        assert_eq!(rig.applies(), [], "{act:?}");
        rig.now += 6_000;
    }
    // A clear said against a state newer than any the host has sent.
    sam.n += 1;
    let (run, generation) = (sam.welcome.run, sam.welcome.generation);
    let said = rig.say(sam.conn, FromGuest::Steer(guest::Steer { n: sam.n, run, generation, revision: revision + 1, r#do: Steer::Clear(Nothing {}) }));
    assert_eq!(outcomes(&said), [Outcome::Changed]);
    // What is shown is sent on, as it was said; a clear with the revision it was said against.
    rig.now += 6_000;
    rig.seen.clear();
    steer(&mut rig, &mut sam, Steer::Clear(Nothing {}));
    let applies = rig.applies();
    assert!(matches!(&applies[..], [apply] if apply.change == Change::Clear(ClearTo { revision })), "{applies:?}");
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

/// Play, pause and the like have a share of their own beside what is added and moved, and
/// skips over the whole Jam have theirs.
#[test]
fn the_player_has_its_own_share() {
    let (mut rig, mut sam) = steering();
    let mut said = Vec::new();
    for _ in 0..=MEMBER_STEERS_AT_ONCE {
        said.extend(outcomes(&steer(&mut rig, &mut sam, Steer::Pause(on(9)))));
    }
    assert_eq!(said, [Outcome::TooFast], "{} at once, then too fast", MEMBER_STEERS_AT_ONCE);
    // Adding is not slowed by it.
    rig.found(&mut sam, &[4]);
    rig.seen.clear();
    assert!(matches!(rig.add(&mut sam, 4)[..], [ToGuest::Pending(_)]));
}
