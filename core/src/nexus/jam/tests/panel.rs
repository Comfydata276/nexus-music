//! What the host's own panel shows.

use super::host::Party;
use super::*;
use crate::link::words::Here;
use crate::nexus::jam::app::Why;
use crate::nexus::jam::host::panel::{Panel, apart};
use crate::nexus::jam::host::{Blocked, Host, NotStarted, words};

fn picks(host: &Host, now: Time) -> Vec<(String, String, String)> {
    host.panel(now).picks.into_iter().map(|pick| (pick.title, pick.artist, pick.by)).collect()
}

#[test]
fn with_no_jam_there_is_nothing_in_the_panel_but_that_one_is_starting() {
    let mut party = Party::idle();
    let waits = Panel { waiting: true, ..Panel::default() };
    assert!(party.host.panel(party.rig.now) == waits);
    party.host.start(false, party.rig.now);
    assert!(party.host.panel(party.rig.now) == Panel { starting: true, ..waits });
}

#[test]
fn the_panel_shows_who_is_there_what_they_asked_for_and_whose_plays() {
    let mut party = Party::playing();
    let (mut jo, lee) = (party.join("Jo"), party.join("Lee"));
    party.add(&mut jo, "D");
    let panel = party.host.panel(party.rig.now);
    assert!(panel.on && !panel.starting && !panel.away && !panel.waiting && !panel.changing);
    assert_eq!(panel.link, Some(party.rig.link.text()));
    assert_eq!(panel.people, [(jo.welcome.participant, "Jo".to_owned(), true), (lee.welcome.participant, "Lee".to_owned(), true)]);
    assert_eq!(picks(&party.host, party.rig.now), [("Title D".to_owned(), "Artist D".to_owned(), "Jo".to_owned())]);
    assert_eq!(panel.asked_for, None, "the host's own song");
    // A, then B, and then what Jo asked for.
    party.next();
    party.next();
    let panel = party.host.panel(party.rig.now);
    assert_eq!((panel.asked_for.as_deref(), panel.picks.len()), (Some("Jo"), 0));
    // The line goes: it is all still there, and is said to be away.
    party.host.disconnected(party.rig.now);
    let away = party.host.panel(party.rig.now);
    assert!(away == Panel { away: true, quiet_min: None, ..panel });
}

#[test]
fn two_of_one_name_are_told_apart_wherever_they_are_named() {
    let mut party = Party::playing();
    let mut jo = party.join("Jo");
    party.add(&mut jo, "D");
    let (run, first) = (jo.welcome.run, jo.welcome.participant);
    let person = |participant, name: &str, here| app::Person { participant, name: Label::typed(name).expect("a name"), here };
    let mut n = 1 << 30;
    let mut there = |party: &mut Party, people: Vec<app::Person>| {
        n += 1;
        party.host.told(ToHost::People(app::People { run, n, people: Upto::new(people).expect("few") }), party.rig.now);
    };
    there(&mut party, vec![person(first, "Jo", true), person(first + 1, "Jo", false), person(first + 2, "Ann", true)]);
    let names: Vec<_> = party.host.panel(party.rig.now).people.into_iter().map(|(_, name, here)| (name, here)).collect();
    assert_eq!(names, [(format!("Jo ({first})"), true), (format!("Jo ({})", first + 1), false), ("Ann".to_owned(), true)]);
    assert_eq!(picks(&party.host, party.rig.now)[0].2, format!("Jo ({first})"));
    // Alone again, and then gone: the name stays with what they asked for.
    there(&mut party, vec![person(first, "Jo", true)]);
    assert_eq!(picks(&party.host, party.rig.now)[0].2, "Jo");
    there(&mut party, Vec::new());
    assert_eq!(picks(&party.host, party.rig.now)[0].2, "Jo");
}

/// Whole minutes, a begun one counted: it never says none are left while some of one is.
#[test]
fn what_is_left_is_said_in_whole_minutes_rounded_up() {
    let mut party = Party::playing();
    let now = party.rig.now;
    let (lasts, quiet) = party.host.left(now).expect("on");
    assert_eq!(quiet, None);
    let left = |before: Time| party.host.panel(now + lasts - before).lasts_min;
    assert_eq!([0, 1, MINUTE - 1, MINUTE, MINUTE + 1, 30 * MINUTE].map(left), [0, 1, 1, 1, 2, 30]);
    assert_eq!(party.host.panel(now).quiet_min, None, "it plays");
    party.falls_silent();
    let now = party.rig.now;
    let (_, quiet) = party.host.left(now).expect("on");
    let quiet = quiet.expect("nothing plays");
    let panel = party.host.panel(now);
    assert!(panel.waiting);
    assert_eq!(panel.quiet_min, Some(15));
    let left = |before: Time| party.host.panel(now + quiet - before).quiet_min;
    assert_eq!([0, 1, MINUTE, MINUTE + 1].map(left), [Some(0), Some(1), Some(1), Some(2)]);
}

#[test]
fn a_new_queue_is_said_to_be_changing_until_it_is_heard() {
    let mut party = Party::playing();
    let queue = party.deck.facts();
    party.host.player(queue, true, true, party.rig.now);
    let panel = party.host.panel(party.rig.now);
    assert!(panel.changing && !panel.waiting);
}

#[test]
fn the_number_that_tells_two_of_one_name_apart_is_never_cut_off_with_it() {
    for (name, parts) in [
        ("Wilhelmina Featherst (2)", ("Wilhelmina Featherst", "(2)")), ("Jo (2) (14)", ("Jo (2)", "(14)")), ("Jo", ("Jo", "")), ("Jo (two)", ("Jo (two)", "")),
        ("Jo ()", ("Jo ()", "")), (" (2)", (" (2)", "")), ("", ("", "")), ("Åsa 🎈 (3)", ("Åsa 🎈", "(3)")),
    ] {
        assert_eq!(apart(name), parts);
    }
}

// ----- The words -----------------------------------------------------------------------------

#[test]
fn what_keeps_a_jam_from_being_started_is_said_of_the_device_it_stands_on() {
    let same = [
        (Blocked::NotOffered, false, "Your server doesn't offer Jams."),
        (Blocked::SignedOut, false, "Sign in to start a Jam."),
        (Blocked::Offline, false, "Offline mode is on. A Jam needs your server."),
        (Blocked::Car, false, "Music is playing in the car."),
        (Blocked::NoLine, false, "Waiting for the connection to your server."),
        (Blocked::NoLibrary, true, "Your library is empty, so there's nothing to search. Add music first, then start a Jam."),
        (Blocked::NoLibrary, false, "Your library isn't ready to search yet. Give it a moment."),
    ];
    for (why, read, said) in same {
        assert_eq!([Here::Pc, Here::Phone].map(|here| words::blocked(why, read, here)), [said, said]);
    }
    let other = |here| words::blocked(Blocked::OtherDevice, true, here);
    assert_eq!(other(Here::Pc), "The music is on another device. Bring it to this computer first, then start the Jam.");
    assert_eq!(other(Here::Phone), "The music is on another device. Bring it to this phone first, then start the Jam.");
}

#[test]
fn why_no_jam_was_started_is_said_and_nothing_of_what_the_host_did() {
    use app::Ending;
    for (why, said) in [
        (NotStarted::NoAnswer, "Your server didn't answer, so no Jam was started. Try again."),
        (NotStarted::Refused(Why::Busy), "Your server has as many Jams as it can hold. Try again later."),
        (NotStarted::Refused(Why::Already), "Your server couldn't start a Jam just now. Try again."),
        (NotStarted::Refused(Why::OtherDevice), "Your server couldn't start a Jam just now. Try again."),
        (NotStarted::Over(Ending::OtherDevice), "The music moved to another device, so no Jam was started."),
        (NotStarted::Over(Ending::Ended), ""), (NotStarted::Over(Ending::Left), ""), (NotStarted::Over(Ending::SignedOut), ""),
        (NotStarted::Over(Ending::HostLost), "No Jam was started. Try again."),
    ] {
        assert_eq!(words::not_started(why), said, "{why:?}");
    }
}

#[test]
fn why_the_jam_is_over_is_said_unless_the_host_ended_it() {
    use app::Ending;
    for (why, said) in [
        (Ending::Ended, None), (Ending::Left, None), (Ending::SignedOut, None),
        (Ending::OtherDevice, Some("Your Jam has ended: the music moved to another device.")),
        (Ending::Car, Some("Your Jam has ended: the music moved to the car.")),
        (Ending::Quiet, Some("Your Jam has ended: nothing had played for 15 minutes.")),
        (Ending::TwelveHours, Some("Your Jam has ended after 12 hours. You can start another.")),
        (Ending::HostLost, Some("Your Jam has ended: the connection to your server was lost.")),
        (Ending::Erased, Some("Your Jam has ended: your listening history was deleted, and this Jam’s with it.")),
        (Ending::Restored, Some("Your Jam has ended.")),
    ] {
        assert_eq!(words::over(why), said, "{why:?}");
    }
    // The two that say how long are true.
    assert_eq!((QUIET_MS, LASTS_MS), (15 * MINUTE, 12 * 60 * MINUTE));
}

#[test]
fn what_is_left_is_said_only_once_it_matters() {
    for (lasts, quiet, said) in [
        (720, None, ""), (31, None, ""), (30, None, "Ends in 30 minutes."), (1, None, "Ends in 1 minute."), (0, None, "Ends in 1 minute."),
        (700, Some(15), "Ends in 15 minutes if nothing plays."), (700, Some(1), "Ends in 1 minute if nothing plays."), (700, Some(0), "Ends in 1 minute if nothing plays."),
        (5, Some(15), "Ends in 15 minutes if nothing plays."),
    ] {
        assert_eq!(words::left(lasts, quiet), said, "{lasts}, {quiet:?}");
    }
}

#[test]
fn where_no_song_plays_the_panel_says_what_is_waited_for() {
    let said = |changing, waiting| words::state(&Panel { changing, waiting, ..Panel::default() });
    assert_eq!([said(true, false), said(false, true), said(false, false)], ["Changing music…", "Waiting for the first song", ""]);
}

#[test]
fn moving_the_music_is_asked_of_the_device_by_its_name() {
    assert_eq!(words::moving("Fern"), "Moving the music to Fern ends your Jam. Everyone leaves it and the link stops working.");
    assert_eq!(words::moving(""), "Moving the music to another device ends your Jam. Everyone leaves it and the link stops working.");
}
