//! Coming in, coming back, going out of sight, and every way out.

use super::*;

const UNREACHED: &str = "The Jam's server can't be reached. Check the link and your connection, then try again.";

// ----- Coming in -----------------------------------------------------------------------------

#[test]
fn a_name_joins_is_sent_only_then_and_everyones_name_for_it_is_shown() {
    let mut app = App::new();
    app.machine.account("Sam");
    app.pass(60_000);
    assert_eq!((app.stage(), app.sockets.len()), (Stage::Door, 0), "nothing is opened or said before Join");
    app.join("  Sam ");
    assert_eq!(app.stage(), Stage::Joining);
    assert_eq!((app.line().link.text(), app.line().link.origin()), (LINK.to_owned(), "https://jams.example.org"));
    app.welcomed(welcome("p1", "Sam (2)"));
    assert_eq!((app.stage(), app.said().as_str()), (Stage::Joining, ""), "there is nothing to show yet, nor is it known what guests may do");
    app.view(view(1));
    let FromGuest::Join(join) = &app.on_line()[0] else { panic!("a join") };
    assert_eq!((join.name.as_str(), join.terms), ("Sam", 1));
    assert_eq!(app.stage(), Stage::In);
    assert_eq!(app.said(), "You're in as Sam (2).");
    assert_eq!(app.jam().me, Name { start: "Sam".into(), number: " (2)".into() });
}

#[test]
fn a_name_that_is_too_long_is_refused_in_words_and_never_cut() {
    let (a, note, marks) = ("a".repeat(24), "🎵".repeat(24), "e\u{301}".repeat(13));
    for (name, fits) in [(a.clone(), true), (a.clone() + "a", false), (note.clone(), true), (note + "🎵", false), (marks, false), ("  ".into(), false), (format!(" {a} "), true)] {
        let mut app = App::new();
        app.join(&name);
        assert_eq!(app.sockets.len(), usize::from(fits), "{name}");
        if !fits {
            let long = if name.trim().is_empty() { "Type a name first." } else { "That name is too long. Use 24 characters or fewer." };
            let door = app.shown().door;
            assert_eq!((app.stage(), door.name_wrong.as_deref(), door.link_wrong, door.wrong), (Stage::Door, Some(long), None, None));
        }
    }
}

#[test]
fn a_link_that_is_none_is_said_under_its_box_and_a_name_beside_it_under_its_own() {
    for wrong in ["", "hello", "http://jams.example.org/jam/0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a", &LINK[..LINK.len() - 1], &format!("{LINK}/live")] {
        let mut app = App::new();
        app.press(Press::Join { link: wrong.into(), name: "Sam".into() });
        assert_eq!((app.stage(), app.sockets.len()), (Stage::Door, 0), "{wrong}");
        assert_eq!((app.shown().door.link_wrong.as_deref(), app.shown().door.name_wrong), (Some("That isn't a Jam link."), None));
    }
    let mut app = App::new();
    app.press(Press::Join { link: String::new(), name: String::new() });
    let door = app.shown().door;
    assert!(door.link_wrong.is_some() && door.name_wrong.is_some());
    // Pasted with space round it, it is one; and what was wrong is not said any more.
    app.press(Press::Join { link: format!("  {LINK}\n"), name: "Sam".into() });
    let door = app.shown().door;
    assert_eq!((app.stage(), door.link_wrong, door.name_wrong, door.link), (Stage::Joining, None, None, LINK.to_owned()));
}

#[test]
fn the_box_starts_with_the_accounts_name_where_that_may_be_one_here() {
    for (name, starts) in [
        ("Sam", "Sam"), ("  Sam  Reed ", "Sam Reed"), ("", ""), ("Host", ""), ("you", ""), ("sam@example.org", ""), ("A name that is longer than any here may be", ""), ("\u{202e}", ""),
    ] {
        let mut app = App::new();
        app.machine.account(name);
        assert_eq!(app.shown().door.name, starts, "{name}");
    }
    // One that was typed is kept while the same person is signed in, and until the app closes.
    let mut app = App::new();
    app.machine.account("Sam");
    app.join("Sammy");
    app.welcomed(welcome("p1", "Sammy"));
    app.machine.account("Sam");
    app.press(Press::Leave);
    app.press(Press::Dismiss);
    assert_eq!(app.shown().door.name, "Sammy");
    app.machine.account("Ann");
    assert_eq!(app.shown().door.name, "Ann");
}

#[test]
fn one_press_of_join_is_one_socket_and_refused_it_can_be_pressed_again() {
    let mut app = App::new();
    app.join("Sam");
    app.join("Sam");
    assert_eq!(app.sockets.len(), 1);
    app.opened();
    app.told(no(Why::Name, None));
    let door = app.shown().door;
    assert_eq!((app.stage(), door.name_wrong.as_deref(), door.name.as_str()), (Stage::Door, Some("That name can't be used here. Pick another."), "Sam"));
    app.join("Ann");
    assert_eq!((app.sockets.len(), app.shown().door.name_wrong), (2, None));
    app.opened();
    app.closed();
    assert_eq!((app.stage(), app.shown().door.wrong.as_deref()), (Stage::Door, Some("The connection was lost. Join again.")));
    assert_eq!(app.shown().door.link, LINK);
    app.join("Ann");
    assert_eq!(app.sockets.len(), 3);
}

/// Nothing there answers: no such name, a refusal, or no internet here.
#[test]
fn a_server_never_reached_is_said_to_be_so_and_not_a_connection_lost() {
    let mut app = App::new();
    app.join("Sam");
    app.closed();
    let door = app.shown().door;
    assert_eq!((app.stage(), door.link_wrong, door.name_wrong), (Stage::Door, None, None));
    assert_eq!(door.wrong.as_deref(), Some(UNREACHED));
    assert_eq!((door.link.as_str(), door.name.as_str(), door.browser), (LINK, "Sam", None));
    app.pass(60_000);
    assert_eq!(app.sockets.len(), 1, "it is for the person to press again");
    app.join("Sam");
    assert_eq!((app.sockets.len(), app.shown().door.wrong), (2, None));
    app.welcomed(welcome("p1", "Sam"));
    app.view(view(1));
    // With a place held it is a line lost, as any other.
    app.closed();
    app.next_line(2_000);
    app.closed();
    assert!(app.is_away());
}

#[test]
fn an_opening_that_gave_way_is_tried_again_and_then_may_be_pressed_again() {
    fn gave_way(app: &mut App) {
        app.opened();
        app.told(over(Closing::TooSlow));
        app.closed();
    }
    let mut app = App::new();
    app.join("Ann");
    for (tries, wait) in [(1, 2_000), (2, 4_000), (3, 8_000)] {
        gave_way(&mut app);
        assert_eq!(app.stage(), Stage::Joining);
        app.pass(wait - 1);
        assert_eq!(app.sockets.len(), tries);
        app.pass(1);
        assert_eq!(app.sockets.len(), tries + 1);
    }
    gave_way(&mut app);
    assert_eq!((app.stage(), app.shown().door.wrong.as_deref()), (Stage::Door, Some("Too many people are joining. Try again in a minute.")));
    app.pass(60_000);
    assert_eq!(app.sockets.len(), 4);
    // Pressed again it has its tries again, and what it says is as it was.
    app.join("Ann");
    gave_way(&mut app);
    app.pass(2_000);
    app.opened();
    assert_eq!((app.on_line().len(), app.joins().last().unwrap().as_str()), (1, "Ann"));
    // A connection lost with no such word may have been a joining: it is not made twice.
    app.closed();
    assert_eq!(app.shown().door.wrong.as_deref(), Some("The connection was lost. Join again."));
    app.pass(60_000);
    assert_eq!(app.sockets.len(), 6);
}

#[test]
fn a_line_that_opens_and_says_nothing_is_not_waited_for() {
    for (opens, words) in [(false, UNREACHED), (true, "The connection was lost. Join again.")] {
        let mut app = App::new();
        app.join("Sam");
        if opens {
            app.opened();
        }
        app.pass(15_000);
        assert_eq!((app.stage(), app.shown().door.wrong.as_deref()), (Stage::Door, Some(words)));
        assert_eq!((app.sockets.len(), app.line().closes), (1, 1));
    }
}

#[test]
fn refused_at_the_door_what_can_be_tried_again_and_what_can_not() {
    const DEAD: &str = "This link no longer works. Ask the host for a new one.";
    const NEWER: &str = "This Jam needs a newer Nexus Music. You can still join in a browser.";
    for (why, link, other, browser) in [
        (Why::Full, None, Some("This Jam is full. Try again when somebody has left."), false),
        (Why::Busy, None, Some("Too many people are joining. Try again in a minute."), false),
        (Why::Terms, None, Some(NEWER), true),
        (Why::Unavailable, Some(DEAD), None, false),
    ] {
        let mut app = App::new();
        app.join("Sam");
        app.opened();
        app.told(no(why, None));
        app.pass(60_000);
        let door = app.shown().door;
        assert_eq!((app.sockets.len(), app.line().closes, app.stage()), (1, 1, Stage::Door), "{why:?}");
        assert_eq!((door.link_wrong.as_deref(), door.wrong.as_deref(), door.browser.is_some()), (link, other, browser), "{why:?}");
    }
}

/// The door's own answers, before any socket opens.
#[test]
fn each_status_at_the_door_has_its_words_and_with_a_place_held_each_is_a_line_lost() {
    for (status, link, other, browser) in [
        (404, Some("This link no longer works. Ask the host for a new one."), None, false),
        (429, None, Some("Too many people are joining. Try again in a minute."), false),
        (503, None, Some("Too many people are joining. Try again in a minute."), false),
        (400, None, Some("This Jam can't be joined from the app."), true),
        (403, None, Some("This Jam can't be joined from the app."), true),
        (200, None, Some("The connection was lost. Join again."), false),
        (302, None, Some("The connection was lost. Join again."), false),
        (500, None, Some("The connection was lost. Join again."), false),
        // What stands before the Jam's server answers, and that server does not.
        (502, None, Some(UNREACHED), false),
        (504, None, Some(UNREACHED), false),
    ] {
        let mut app = App::new();
        app.join("Sam");
        app.sockets[0].ready = Ready::Closed;
        app.hears(0, Heard::Refused(status));
        let door = app.shown().door;
        assert_eq!((app.stage(), door.link_wrong.as_deref(), door.wrong.as_deref()), (Stage::Door, link, other), "{status}");
        assert_eq!(door.browser.as_deref(), browser.then_some(LINK), "{status}");
        app.pass(60_000);
        assert_eq!(app.sockets.len(), 1);

        let mut app = App::joined();
        app.closed();
        app.next_line(2_000);
        app.sockets[1].ready = Ready::Closed;
        app.hears(1, Heard::Refused(status));
        assert!(app.is_away(), "{status}: its place is held");
        app.next_line(5_000);
        app.welcomed(welcome("p2", "Sam"));
        assert_eq!((app.said().as_str(), app.resumes()), ("Connected again.", vec![proof("p1")]));
    }
}

#[test]
fn leave_while_joining_is_the_door_again_with_nothing_wrong() {
    for opens in [false, true] {
        let mut app = App::new();
        app.join("Sam");
        if opens {
            app.opened();
        }
        app.press(Press::Leave);
        app.pass(60_000);
        let shown = app.shown();
        assert_eq!((shown.stage, shown.door.wrong, shown.message, shown.door.link.as_str(), app.sockets.len(), app.line().closes), (Stage::Door, None, None, LINK, 1, 1));
    }
}

// ----- The way back --------------------------------------------------------------------------

/// The same scenario with each of the host's permissions.
fn both(scenario: impl Fn(fn(u64) -> View)) {
    scenario(playing);
    scenario(shared);
}

#[test]
fn a_lost_connection_comes_back_as_the_same_guest_and_says_at_once_that_it_has() {
    both(|playing| {
        let mut app = App::joined();
        app.view(playing(2));
        let before = app.jam();
        app.closed();
        let jam = app.jam();
        assert_eq!((jam.line, jam.strip.as_str(), &jam.queue.len()), (Line::Reconnecting, "Reconnecting…", &before.queue.len()), "what was there stays there");
        assert!(!jam.song.unwrap().position.runs);
        app.pass(2_000);
        app.welcomed(welcome("p2", "Sam"));
        app.pass(GAP);
        assert_eq!((app.resumes(), app.on_line().len()), (vec![proof("p1")], 2));
        assert!(matches!(app.on_line()[1], FromGuest::Beat(_)), "being heard from says that the new proof has come");
        assert_eq!((app.said().as_str(), app.jam().line), ("Connected again.", Line::Steady));
        app.closed();
        app.pass(2_000);
        app.opened();
        assert_eq!(app.resumes(), [proof("p1"), proof("p2")]);
    });
}

#[test]
fn busy_on_the_way_back_is_tried_again_with_the_same_proof_and_the_same_waits() {
    let tries = |refuse: bool| {
        let mut app = App::joined();
        app.closed();
        let (mut at, until, mut seen) = (Vec::new(), app.now + 13 * 3_600_000, 1);
        while app.stage() == Stage::In {
            assert!(app.now < until, "still inside after 13 hours, with {} tries", at.len());
            app.pass(250);
            if app.sockets.len() == seen {
                continue;
            }
            seen += 1;
            at.push(app.now);
            if refuse {
                app.opened();
                app.told(no(Why::Busy, None));
                assert!(app.stage() == Stage::In || app.now - 1_000_000 > 12 * 3_600_000, "its place is still held");
            } else {
                app.closed();
            }
        }
        (at, app)
    };
    let ((busy, mut app), (lost, _)) = (tries(true), tries(false));
    assert_eq!(busy, lost);
    assert!(app.resumes().iter().all(|with| *with == proof("p1")));
    // For as long as a Jam can last, a few times a minute at most, and then it is asked to join again.
    let last = busy.last().unwrap() - 1_000_000;
    assert!((12 * 3_600_000..12 * 3_600_000 + 10 * 60_000).contains(&last), "{last}");
    let gaps: Vec<Time> = busy.windows(2).map(|two| two[1] - two[0]).collect();
    assert!(gaps.iter().all(|gap| (750..=19_000).contains(gap)), "{:?} {:?}", gaps.iter().min(), gaps.iter().max());
    assert!(gaps[4..].iter().all(|gap| *gap >= 11_000));
    assert!(busy.iter().filter(|at| *at - busy[0] < 60_000).count() <= 8, "at most eight in the first minute");
    assert!(busy.len() > 2_000 && busy.len() <= 12 * 3_600_000 / 11_250 + 10, "{}", busy.len());
    let ended = app.shown().ended.unwrap();
    assert_eq!((ended.why, ended.words.as_str(), ended.again), (End::Lost, "The connection was lost. Join again.", true));
    app.join("Sam");
    app.opened();
    assert!(matches!(app.on_line(), [FromGuest::Join(_)]));
}

#[test]
fn no_two_apps_come_back_at_the_same_moment() {
    let waits = [0, 50, 99].map(|luck| {
        let mut app = App::joined();
        app.luck(luck);
        app.closed();
        let was = app.now;
        while app.sockets.len() == 1 {
            app.pass(10);
        }
        app.now - was
    });
    assert!(waits[0] < waits[1] && waits[1] < waits[2] && waits[0] >= 700 && waits[2] <= 1_250, "{waits:?}");
}

#[test]
fn a_place_that_was_given_up_offers_to_join_and_a_link_that_is_nobodys_does_not() {
    let back = |why| {
        let mut app = App::joined();
        app.closed();
        app.pass(2_000);
        app.opened();
        app.told(no(why, None));
        app.pass(200_000);
        assert_eq!(app.sockets.len(), 2, "{why:?}");
        app
    };
    let mut gone = back(Why::PlaceGone);
    let ended = gone.shown().ended.unwrap();
    assert_eq!((ended.why, ended.words.as_str(), ended.again), (End::PlaceGone, "Your place in this Jam was let go while you were away. Join again.", true));
    let door = gone.shown().door;
    assert_eq!((door.link.as_str(), door.name.as_str()), (LINK, "Sam"), "back in is one press");
    gone.press(Press::Join { link: door.link, name: door.name });
    gone.opened();
    assert!(matches!(gone.on_line(), [FromGuest::Join(_)]), "as somebody new");
    let dead = back(Why::Unavailable).shown();
    let ended = dead.ended.unwrap();
    assert_eq!((ended.why, ended.words.as_str(), ended.again), (End::EndedOrReplaced, "The Jam has ended, or its link was replaced.", false));
    assert_eq!(dead.door.link, "");
}

#[test]
fn out_of_sight_it_lets_go_of_the_line_after_a_little_and_in_sight_again_it_has_its_place_back() {
    let mut app = App::joined();
    app.hide();
    app.answered(20_000);
    assert_eq!(app.line().closes, 0, "a glance elsewhere costs nothing");
    app.look();
    app.answered(60_000);
    assert_eq!(app.sockets.len(), 1);
    app.hide();
    app.answered(29_900);
    assert_eq!(app.at(0).closes, 0);
    app.answered(1_100);
    assert_eq!(app.at(0).closes, 1);
    app.pass(60_000);
    assert_eq!(app.sockets.len(), 1, "and asks for nothing while nobody looks");
    assert_eq!(app.machine.due(), None, "nor wakes the phone");
    app.look();
    assert!(app.is_away());
    app.pass(1_000);
    app.welcomed(welcome("p2", "Sam"));
    assert_eq!((app.resumes(), app.stage(), app.jam().line), (vec![proof("p1")], Stage::In, Line::Steady));
}

/// Windows, minimised or in the tray, never says that it is out of sight.
#[test]
fn one_that_never_says_it_is_hidden_keeps_its_line() {
    let mut app = App::joined();
    app.answered(3 * 3_600_000);
    assert_eq!((app.sockets.len(), app.line().closes, app.jam().line), (1, 0, Line::Steady));
}

#[test]
fn a_phone_in_a_pocket_for_an_hour_comes_back_as_the_same_guest_however_many_tries_it_takes() {
    let mut app = App::joined();
    app.hide();
    app.answered(31_000);
    app.pass(3_600_000);
    app.look();
    // The network is slow to wake, and the first tries are lost.
    for lost in 0..6 {
        app.next_line(20_000);
        app.closed();
        assert!(app.is_away(), "{lost}");
    }
    app.next_line(20_000);
    app.welcomed(welcome("p2", "Sam"));
    assert_eq!((app.resumes(), app.jam().line), (vec![proof("p1")], Line::Steady));
}

#[test]
fn woken_from_sleep_it_asks_whether_its_line_is_still_there_and_does_not_wait_to_be_told() {
    // The line was cut while nothing of the app ran, and nobody said so.
    let mut app = App::joined();
    app.view(playing(2));
    app.hide();
    app.sleep(90_000);
    app.look();
    app.pass(GAP);
    assert!(matches!(app.on_line().last(), Some(FromGuest::Beat(_))));
    app.pass(5_000);
    assert!(app.is_away());
    app.pass(10_000);
    assert!(app.sockets.len() > 1);
    app.opened();
    assert_eq!(app.resumes(), [proof("p1")]);
    // The end was seen while it slept: it comes back as soon as it is looked at.
    let mut told = App::joined();
    told.hide();
    told.closed();
    told.sleep(600_000);
    told.look();
    told.pass(1_000);
    assert_eq!((told.sockets.len(), told.stage()), (2, Stage::In), "its place is the server's to give up, not the clock's");
}

/// A PC that slept says nothing of being hidden: the clock alone has gone on.
#[test]
fn a_pc_woken_from_sleep_tries_the_line_it_had_and_then_another() {
    let mut app = App::joined();
    app.answered(5_000);
    app.sleep(8 * 3_600_000);
    app.next_line(15_000);
    app.welcomed(welcome("p2", "Sam"));
    assert_eq!((app.resumes(), app.jam().line), (vec![proof("p1")], Line::Steady));
}

#[test]
fn with_no_network_it_says_so_at_once_and_comes_back_with_it() {
    let mut app = App::joined();
    app.network(false);
    assert!(app.is_away());
    app.next_line(8_000);
    app.closed();
    let before = app.sockets.len();
    app.network(true);
    app.pass(1_000);
    assert_eq!(app.sockets.len(), before + 1);
    // At the door, and out again, neither is anything.
    for mut app in [App::new(), { let mut app = App::joined(); app.press(Press::Leave); app.pass(GAP); app }] {
        let before = app.sockets.len();
        app.network(false);
        app.network(true);
        app.pass(60_000);
        assert_eq!(app.sockets.len(), before);
    }
}

#[test]
fn it_asks_every_two_seconds_and_shows_nothing_as_live_for_long_that_is_not() {
    both(|playing| {
        let mut app = App::joined();
        app.view(playing(2));
        app.answered(60_000);
        assert!(app.beats() >= 25, "{}", app.beats());
        assert_eq!((app.sockets.len(), app.position()), (1, 70_000));
        // Nothing more is heard.
        app.pass(9_000);
        assert!(app.is_away());
        let stood = app.position();
        assert!((70_000..76_000).contains(&stood), "{stood}");
        app.pass(1_500);
        assert_eq!(app.position(), stood, "and it does not go on");
        // It was only slow.
        app.told(beat());
        assert_eq!((app.jam().line, app.said().as_str(), app.sockets.len()), (Line::Steady, "", 1));
        assert_eq!(app.position(), 80_500);
        app.pass(25_000);
        assert!(app.sockets.len() > 1, "or it was not");
    });
}

#[test]
fn a_line_gone_quiet_is_said_to_be_within_about_four_seconds_and_one_that_is_cut_is_tried_again_after_one() {
    for phase in [0, 300, 700, 1_100, 1_900] {
        let mut app = App::joined();
        app.answered(10_000 + phase);
        let quiet = app.now;
        while !app.is_away() && app.now - quiet <= 5_000 {
            app.pass(50);
        }
        assert!(app.now - quiet <= 4_600, "{phase}: {}", app.now - quiet);
        app.next_line(15_000);
        assert!((9_000..=14_000).contains(&(app.now - quiet)), "{phase}: {}", app.now - quiet);
    }
    // An answer that takes a second and a half is no loss.
    let mut slow = App::joined();
    for _ in 0..40 {
        let (asked, until) = (slow.beats(), slow.now + 3_000);
        while slow.beats() == asked {
            assert!(slow.now < until, "a beat every two seconds");
            slow.pass(50);
        }
        slow.pass(1_500);
        assert!(!slow.is_away());
        slow.told(beat());
    }
    let mut cut = App::joined();
    cut.closed();
    cut.pass(999);
    assert_eq!(cut.sockets.len(), 1);
    cut.pass(1);
    assert_eq!(cut.sockets.len(), 2);
}

#[test]
fn looked_at_and_away_again_before_its_way_back_is_taken_it_asks_for_nothing_until_it_is_looked_at() {
    for drop in [false, true] {
        let mut app = App::joined();
        if drop {
            // The network drops in sight, and the phone goes in a pocket while it waits to try again.
            app.closed();
            app.hide();
        } else {
            app.hide();
            app.answered(31_000);
            assert_eq!(app.at(0).closes, 1);
            // A look, and away again at once: the way back was due within the second.
            app.look();
            app.hide();
        }
        let beats = app.beats();
        app.pass(10 * 60_000);
        assert_eq!((app.sockets.len(), app.beats()), (1, beats), "{drop}: nothing opened or said while hidden");
        assert_eq!(app.stage(), Stage::In, "its place is still its own");
        app.look();
        app.next_line(2_000);
        app.welcomed(welcome("p2", "Sam"));
        app.answered(60_000);
        assert_eq!((app.sockets.len(), app.resumes()), (2, vec![proof("p1")]), "one return, as the same guest");
    }
}

#[test]
fn the_network_coming_and_going_while_it_is_hidden_does_not_keep_it_here() {
    for events in [&[true][..], &[false, true], &[true, true, true]] {
        let mut app = App::joined();
        app.hide();
        app.answered(10_000);
        for up in events {
            app.network(*up);
            app.answered(1_000);
        }
        // The server answers every beat: only being out of sight lets it go.
        app.answered(19_500);
        assert_eq!(app.at(0).closes, 1, "{events:?}: let go half a minute after it was hidden");
        app.answered(10 * 60_000);
        assert_eq!(app.sockets.len(), 1, "{events:?}: and nothing opened while hidden");
        app.look();
        app.next_line(2_000);
        assert!(app.on_line().is_empty());
        app.welcomed(welcome("p2", "Sam"));
        assert_eq!(app.resumes(), [proof("p1")]);
    }
}

#[test]
fn a_line_that_opens_while_it_is_hidden_says_nothing_and_a_welcome_heard_hidden_is_let_go_at_once() {
    // Unlocked, the line starts to open, and it is locked again before it has.
    let mut opening = App::joined();
    opening.closed();
    opening.next_line(2_000);
    opening.hide();
    opening.opened();
    assert!(opening.on_line().is_empty(), "no resume while hidden");
    assert_eq!(opening.line().closes, 1);
    opening.pass(10 * 60_000);
    assert_eq!((opening.sockets.len(), opening.stage()), (2, Stage::In), "nothing opened while hidden, and its place its own");
    opening.look();
    opening.next_line(2_000);
    opening.welcomed(welcome("p2", "Sam"));
    assert_eq!((opening.resumes(), opening.said().as_str()), (vec![proof("p1")], "Connected again."));

    // The resume went out in sight, and the answer comes after the phone was put away: with a song
    // being added that the welcome would have asked after.
    let mut app = App::joined().searched(&["One"]);
    app.add("One");
    app.pass(GAP);
    assert_eq!(app.adds().len(), 1);
    app.closed();
    app.next_line(2_000);
    app.opened();
    app.hide();
    app.welcomed(welcome("p2", "Sam"));
    assert_eq!((app.line().closes, app.on_line().len()), (1, 1), "let go at once: no beat, no change said again");
    app.pass(10 * 60_000);
    assert_eq!(app.sockets.len(), 2, "and nothing opened while hidden");
    app.look();
    app.next_line(2_000);
    app.welcomed(welcome("p3", "Sam"));
    assert_eq!(app.resumes(), [proof("p1"), proof("p2")], "back once, with the proof it was given");
    app.pass(2 * GAP);
    assert_eq!(app.on_line().iter().filter(|said| matches!(said, FromGuest::Add(_))).count(), 1, "and the song is asked for once more, now");
}

#[test]
fn a_first_join_that_never_went_out_waits_to_be_seen_and_joins_once_when_it_is() {
    let slow = || {
        let mut app = App::new();
        app.join("Ann");
        app.opened();
        app.told(over(Closing::TooSlow));
        app.closed();
        app
    };
    // Put away while it waits to try again.
    let mut waits = slow();
    waits.hide();
    waits.pass(10 * 60_000);
    assert_eq!((waits.sockets.len(), waits.stage()), (1, Stage::Joining), "no line opened while hidden");
    waits.look();
    assert_eq!(waits.sockets.len(), 2, "at once when it is seen");
    waits.welcomed(welcome("p1", "Ann"));
    waits.view(view(1));
    assert_eq!(waits.stage(), Stage::In);
    // Seen again before its wait is over: it waits for the rest of it, as before.
    let mut glance = slow();
    glance.hide();
    glance.pass(500);
    glance.look();
    assert_eq!(glance.sockets.len(), 1);
    glance.pass(1_500);
    assert_eq!(glance.sockets.len(), 2);
    // Its line was opening when it was put away: the Join is not sent from the pocket.
    let mut opening = slow();
    opening.pass(2_000);
    opening.hide();
    opening.opened();
    assert_eq!((opening.on_line().len(), opening.line().closes), (0, 1));
    opening.pass(10 * 60_000);
    assert_eq!(opening.sockets.len(), 2);
    opening.look();
    opening.opened();
    assert_eq!(opening.joins(), ["Ann", "Ann"], "one Join a try, and none from the pocket");
    // The Join went out in sight, and its welcome comes hidden: kept, let go, and back once as Ann.
    let mut answered = App::new();
    answered.join("Ann");
    answered.opened();
    answered.hide();
    answered.welcomed(welcome("p1", "Ann"));
    assert_eq!((answered.line().closes, answered.on_line().len()), (1, 1), "no beat");
    answered.pass(10 * 60_000);
    assert_eq!(answered.sockets.len(), 1);
    answered.look();
    answered.next_line(2_000);
    answered.welcomed(welcome("p2", "Ann"));
    answered.view(view(1));
    assert_eq!((answered.resumes(), answered.joins().len()), (vec![proof("p1")], 1), "the same guest, not a second one");
    assert_eq!(answered.said(), "You're in as Ann.");
}

// ----- The end -------------------------------------------------------------------------------

#[test]
fn the_end_is_the_end() {
    for (why, end, words, again) in [
        (Closing::Ended, End::Ended, "The Jam has ended.", false),
        (Closing::LinkReplaced, End::LinkReplaced, "This link no longer works. Ask the host for a new one.", false),
        (Closing::Removed, End::Removed, "The host removed you from the Jam.", false),
        (Closing::Replaced, End::PlaceGone, "Your place in this Jam was let go while you were away. Join again.", true),
    ] {
        let mut app = App::steering();
        app.told(over(why));
        app.hide();
        app.look();
        app.network(true);
        app.pass(200_000);
        let shown = app.shown();
        let ended = shown.ended.unwrap();
        assert_eq!((app.sockets.len(), app.line().closes, shown.stage), (1, 1, Stage::Over), "{why:?}");
        assert_eq!((ended.why, ended.words.as_str(), ended.again, ended.browser), (end, words, again, None));
        assert_eq!(shown.door.link.is_empty(), !again);
        assert_eq!(app.machine.due(), None, "nothing goes on");
        app.press(Press::Dismiss);
        assert_eq!((app.stage(), app.shown().door.wrong), (Stage::Door, None));
        // By the same link, as somebody new.
        app.join("Sam");
        app.opened();
        assert!(matches!(app.on_line(), [FromGuest::Join(_)]), "{why:?}");
        app.welcomed(welcome("p7", "Sam"));
        app.view(view(1));
        let jam = app.jam();
        assert_eq!((jam.queue.len(), jam.song, jam.find.results.len(), jam.find.text), (0, None, 0, String::new()), "nothing is left of the last one");
    }
    // One who has left, by whichever word it is known, is back at the door with one line to read.
    let mut app = App::steering();
    app.told(over(Closing::Left));
    let shown = app.shown();
    assert_eq!((shown.stage, app.said().as_str(), shown.door.link.as_str(), shown.door.wrong), (Stage::Door, "You left the Jam.", LINK, None));
    app.pass(9_000);
    assert_eq!((app.said().as_str(), app.machine.due()), ("", None));
    // Any other is a connection lost.
    for why in [Closing::Silent, Closing::TooMany, Closing::TooSlow] {
        let mut app = App::joined();
        app.told(over(why));
        app.closed();
        app.pass(2_000);
        assert_eq!((app.sockets.len(), app.stage()), (2, Stage::In), "{why:?}");
    }
}

#[test]
fn leave_works_whatever_the_connection_is_doing() {
    let mut open = App::joined();
    open.press(Press::Leave);
    assert_eq!((open.stage(), open.said().as_str()), (Stage::Door, "You left the Jam."));
    open.pass(GAP);
    assert!(matches!(open.on_line().last(), Some(FromGuest::Leave(_))));
    assert_eq!(open.line().closes, 1);
    open.pass(200_000);
    assert_eq!(open.sockets.len(), 1);
    for opening in [false, true] {
        let mut app = App::joined();
        app.closed();
        if opening {
            app.pass(2_000);
        }
        let before = app.sockets.len();
        app.press(Press::Leave);
        assert_eq!(app.stage(), Stage::Door);
        app.pass(200_000);
        assert_eq!(app.sockets.len(), before, "and does not come back by itself");
        assert_eq!(app.line().ready, Ready::Closed);
    }
    // Pressed in the moment after another frame, its goodbye keeps the gap, and goes before all
    // else that waited.
    let mut app = App::steering();
    app.press(Press::Skip);
    app.press(Press::Pause);
    let sent = app.on_line().len();
    app.press(Press::Leave);
    assert_eq!(app.on_line().len(), sent);
    app.pass(GAP);
    assert!(matches!(&app.on_line()[sent..], [FromGuest::Leave(_)]));
}

/// Another account, no line at all, or the end of the app: what comes next would cut a goodbye
/// that waits.
#[test]
fn parting_says_the_goodbye_at_once() {
    for left in [false, true] {
        let mut app = App::steering();
        app.press(Press::Skip);
        let sent = app.on_line().len();
        if left {
            app.press(Press::Leave);
            assert_eq!(app.on_line().len(), sent, "a Leave waits its turn");
        }
        let todo = app.machine.part(app.now);
        app.does(todo);
        assert!(matches!(&app.on_line()[sent..], [FromGuest::Leave(_)]));
        assert_eq!((app.at(0).closes, app.stage()), (1, Stage::Door));
        app.pass(200_000);
        assert_eq!((app.on_line().len(), app.sockets.len()), (sent + 1, 1), "once, and it does not come back");
    }
}

/// Out, and into another by the next press: the goodbye is still said, on its own line.
#[test]
fn joining_another_at_once_does_not_cost_the_first_its_goodbye() {
    let mut app = App::steering();
    app.press(Press::Skip);
    app.press(Press::Leave);
    app.sockets[0].ready = Ready::Closed; // Two lines may be open for a moment: the harness has one.
    app.join("Ann");
    app.sockets[0].ready = Ready::Open;
    assert_eq!((app.sockets.len(), app.at(0).closes), (2, 0));
    app.pass(GAP);
    assert!(matches!(app.at(0).said.last(), Some(FromGuest::Leave(_))));
    assert_eq!((app.at(0).closes, app.stage()), (1, Stage::Joining));
    app.welcomed(welcome("p2", "Ann"));
    app.view(view(1));
    assert_eq!((app.said().as_str(), app.jam().queue.len()), ("You're in as Ann.", 0));
}

#[test]
fn leave_is_leaving_on_a_line_that_is_dead_and_nobody_has_said_so() {
    for quiet in [0, 1_000, 5_000, 9_000] {
        let mut app = App::joined();
        app.pass(quiet);
        assert_eq!(app.sockets.len(), 1);
        app.press(Press::Leave);
        assert_eq!(app.stage(), Stage::Door);
        // Nothing brings it back: not the clock, nor the network, nor being looked at, nor the old line.
        app.told_on(0, beat());
        app.told_on(0, over(Closing::Silent));
        app.network(true);
        app.hide();
        app.look();
        app.pass(200_000);
        assert_eq!(app.sockets.len(), 1, "{quiet}");
        assert!(matches!(app.at(0).said.last(), Some(FromGuest::Leave(_))));
        assert_eq!(app.at(0).closes, 1);
        app.join("Ann");
        app.opened();
        assert_eq!(app.joins(), ["Sam", "Ann"]);
    }
}

/// The apps' own: they meet servers older and newer than themselves.
#[test]
fn a_message_that_cannot_be_read_ends_in_the_browser_and_never_in_a_loop() {
    let strange: [&[u8]; 6] = [b"", b"{", br#"{"welcome":{}}"#, br#"{"beat":{"x":1}}"#, br#"{"news":{}}"#, br#"{"over":{"why":"tired"}}"#];
    const NEWER: &str = "This Jam needs a newer Nexus Music. You can still join in a browser.";
    for body in strange {
        // Before the welcome.
        let mut app = App::new();
        app.join("Sam");
        app.opened();
        app.hears(0, Heard::Message(body));
        let door = app.shown().door;
        assert_eq!((app.stage(), door.wrong.as_deref(), door.browser.as_deref()), (Stage::Door, Some(NEWER), Some(LINK)));
        // In the middle; and on the way back.
        for away in [false, true] {
            let mut app = App::steering();
            if away {
                app.closed();
                app.next_line(2_000);
                app.opened();
            }
            let last = app.sockets.len() - 1;
            app.hears(last, Heard::Message(body));
            let ended = app.shown().ended.unwrap();
            assert_eq!((ended.why, ended.words.as_str(), ended.browser.as_deref(), ended.again), (End::Unreadable, NEWER, Some(LINK), false));
            app.pass(200_000);
            assert_eq!((app.sockets.len(), app.line().closes), (last + 1, 1));
        }
    }
    // The server cannot read what this app says: an older one, and no line lost.
    let mut app = App::joined();
    app.told(over(Closing::Unreadable));
    assert_eq!(app.shown().ended.unwrap().why, End::Unreadable);
    app.pass(200_000);
    assert_eq!(app.sockets.len(), 1);
    // What an old line says is of the past, whatever it is.
    let mut app = App::joined();
    app.back("p2", 1);
    app.hears(0, Heard::Message(b"{"));
    app.hears(0, Heard::Closed);
    assert_eq!((app.stage(), app.jam().line), (Stage::In, Line::Steady));
}

#[test]
fn what_was_said_while_nobody_looked_is_there_to_read_when_somebody_does() {
    let mut app = App::joined().quiet().searched(&["One"]);
    app.add("One");
    app.pass(GAP);
    app.outcome(1, Outcome::Added);
    app.hide();
    app.answered(20_000);
    app.look();
    app.answered(8_000);
    assert_eq!(app.said(), "Added: One");
    app.answered(1_500);
    assert_eq!(app.said(), "");
}
