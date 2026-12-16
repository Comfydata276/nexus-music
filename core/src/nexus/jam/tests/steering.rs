//! J6: what the server lets a guest steer, before the host is asked, and what it then says.

use super::*;
use crate::nexus::jam::app::{Entry, MoveTo, OnEntry, OnSong, SeekTo, Switch};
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
