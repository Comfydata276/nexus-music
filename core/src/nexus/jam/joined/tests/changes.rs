//! Adding, taking back and steering: what is sent, when it is sent again, and what is said of it.

use super::super::aims::{Aim, Aims, Control};
use super::*;

const HOST_CHOOSES: &str = "The host is choosing what plays. You can still add songs.";
const STATION: &str = "A station is playing: there is no queue to change.";
const CHANGED: &str = "The queue changed. Have another look.";
const FAILED: &str = "That didn't go through. Try again.";
const UNKNOWN: &str = "The host's player didn't say whether that was done. Look at the list before you try again.";
const BUSY: &str = "The host's player is busy, and nothing was changed. Try again in a moment.";
const ENDED: &str = "That song has ended.";
const CLEARS: &str = "The queue can be cleared twice a minute. Try again in a minute.";

fn waiting(n: u64, entries: Vec<Entry>) -> View {
    View { state: State::Waiting, now: None, queue: queue(entries), ..shared(n) }
}

fn station(n: u64) -> View {
    View { state: State::Radio, now: None, queue: Upto::none(), ..shared(n) }
}

fn with_queue(n: u64, entries: impl IntoIterator<Item = Entry>) -> View {
    View { queue: queue(entries), ..shared(n) }
}

/// The host has gone on to another song.
fn on_to(n: u64, title: &str) -> View {
    View { now: Some(song(title)), ..shared(n) }
}

fn clear() -> Act {
    Act::Clear(Nothing {})
}

fn seek(title: &str, to_ms: u64) -> Act {
    Act::Seek(SeekTo { song: id(title), to_ms })
}

fn remove(title: &str) -> Act {
    Act::Remove(OnEntry { entry: id(title) })
}

fn seek_to(app: &mut App, to_ms: u64) {
    app.press(Press::Seek { song: id("Tune"), to_ms });
}

fn add_of(n: u64, title: &str, next: bool) -> Add {
    Add { n, run: run("r"), generation: 1, handle: handle(title), next }
}

// ----- Adding and taking back ----------------------------------------------------------------

#[test]
fn a_song_is_added_when_the_hosts_player_says_so_and_not_before() {
    let mut app = App::joined().searched(&["One", "Two"]);
    app.add("One");
    app.add("One");
    app.pass(GAP);
    assert_eq!(app.adds(), [add_of(1, "One", false)]);
    app.told(ToGuest::Pending(guest::Number { n: 1 }));
    app.view(View { queue: queue([mine("One")]), ..view(2) });
    assert_eq!(app.stands()[0], Stands::Adding);
    assert!(!app.said().contains("Added"));
    app.outcome(1, Outcome::Added);
    assert_eq!((app.stands()[0], app.said().as_str()), (Stands::Added, "Added: One"));
    // Two pressed one after the other go one after the other.
    let mut app = app.searched(&["Three", "Four"]);
    app.add("Three");
    app.add("Four");
    app.pass(3 * GAP);
    assert_eq!(app.adds().len(), 2);
    app.outcome(2, Outcome::Added);
    app.pass(3 * GAP);
    assert_eq!(app.adds()[2], add_of(3, "Four", false));
}

#[test]
fn a_song_taken_back_or_played_can_be_added_again() {
    let mut app = App::joined().searched(&["One", "Two"]);
    for (n, title) in [(1, "One"), (2, "Two")] {
        app.add(title);
        app.pass(GAP);
        app.view(View { queue: queue(["One", "Two"][..n].iter().map(|title| mine(title))), ..view(n as u64 + 1) });
        app.outcome(n as u64, Outcome::Added);
        assert_eq!(app.stands()[n - 1], Stands::Added, "{title}");
    }
    app.view(View { queue: queue([mine("Two")]), ..view(4) });
    assert_eq!(app.stands(), [Stands::Ready, Stands::Added]);
}

#[test]
fn a_change_nobody_was_asked_to_make_is_asked_for_again_and_one_that_may_have_been_made_is_not() {
    // The host put on an album in that moment, or was busy: nothing was done.
    for why in [Outcome::Changed, Outcome::Busy, Outcome::TooFast] {
        let mut app = App::joined().searched(&["One"]);
        app.add("One");
        app.pass(GAP);
        app.outcome(1, why);
        assert_eq!(app.stands()[0], Stands::Adding, "{why:?}");
        app.answered(if why == Outcome::TooFast { 6_500 } else { 2_500 });
        assert_eq!(app.adds().last().unwrap().n, 2, "{why:?}");
        app.outcome(2, Outcome::Added);
        assert_eq!(app.stands()[0], Stands::Added);
        // And a few times at most.
        let mut never = App::joined().searched(&["One"]);
        never.add("One");
        never.answered_by(90_000, |said, _| if let FromGuest::Add(it) = said { vec![answer(it.n, why)] } else { Vec::new() });
        assert_eq!((never.adds().len(), never.stands()[0]), (6, Stands::Ready), "{why:?}: it can be pressed again");
    }
    let mut app = App::joined().searched(&["One"]);
    app.add("One");
    app.pass(GAP);
    app.outcome(1, Outcome::Unknown);
    assert_eq!(app.said(), UNKNOWN);
    app.answered(60_000);
    assert_eq!((app.adds().len(), app.reads()), (1, vec![None]), "and the list is read again");
    // What it turned out to be comes later, once.
    app.outcome(1, Outcome::Added);
    assert_eq!((app.said().as_str(), app.stands()[0]), ("Added: One", Stands::Added));
}

#[test]
fn a_song_that_is_not_there_any_more_is_said_to_be_and_the_list_is_read_again() {
    let mut app = App::joined().searched(&["One"]);
    app.add("One");
    app.pass(GAP);
    app.outcome(1, Outcome::Unavailable);
    app.pass(2 * GAP);
    assert_eq!(app.said(), "That song can't be played just now, so it wasn't added. The list is up to date.");
    assert_eq!((app.reads(), app.stands()[0]), (vec![None], Stands::Ready));
    // Once a second, however often that is.
    app.add("One");
    app.pass(GAP);
    app.outcome(2, Outcome::Unavailable);
    app.pass(3_000);
    let line = app.line();
    let read: Vec<Time> = line.said.iter().zip(&line.times).filter(|(said, _)| matches!(said, FromGuest::Read(_))).map(|(_, at)| *at).collect();
    assert_eq!((read.len(), read[1] - read[0]), (2, 1_100));
}

#[test]
fn every_answer_to_a_change_has_its_words() {
    for outcome in [
        Outcome::AlreadyWaiting, Outcome::Playing, Outcome::Full, Outcome::FiveWaiting, Outcome::Gone, Outcome::NotYours, Outcome::HostAway, Outcome::Unavailable, Outcome::SearchAgain, Outcome::Unknown,
    ] {
        let mut app = App::joined().searched(&["One"]);
        app.add("One");
        app.pass(GAP);
        app.outcome(1, outcome);
        assert!(app.said().len() > 20 && !app.said().contains("Added:") && !app.said().contains('_'), "{outcome:?}");
        assert_eq!(app.said(), words::outcome(outcome));
        app.add("One");
        app.pass(4 * GAP);
        assert_eq!(app.adds().len(), 2, "{outcome:?}: and the next can go");
    }
}

#[test]
fn a_change_lost_with_the_connection_is_neither_made_twice_nor_forgotten() {
    let begun = |next| {
        let mut app = App::joined().searched(&["One"]);
        app.add("One");
        app.pass(GAP);
        app.closed();
        app.pass(2_000);
        app.welcomed(Welcome { next, ..welcome("p2", "Sam") });
        app.pass(3 * GAP);
        app
    };
    // The server never had it: the number it waits for next is still that one.
    let unheard = begun(1);
    assert!(matches!(unheard.on_line().last(), Some(FromGuest::Add(it)) if *it == add_of(1, "One", false)));
    // It had it: it is asked what became of it.
    let mut heard = begun(2);
    assert!(matches!(heard.on_line().last(), Some(FromGuest::Read(it)) if it.n == Some(1)));
    assert_eq!(heard.adds().len(), 1);
    heard.outcome(1, Outcome::Added);
    assert_eq!(heard.stands()[0], Stands::Added);
    // And if that is no longer known, it says so and goes on.
    let mut old = begun(2);
    old.told(no(Why::ReadAgain, Some(1)));
    assert_eq!(old.said(), UNKNOWN);
}

#[test]
fn a_change_given_up_that_the_server_never_had_takes_no_other_ones_answer() {
    let mut app = App::joined().searched(&["One"]);
    app.add("One");
    app.pass(GAP);
    for back in 0..6 {
        assert_eq!(app.adds().len(), back + 1);
        app.told(no(Why::OutOfOrder, Some(1)));
        app.next_line(20_000);
        app.welcomed(welcome("p2", "Sam"));
        app.pass(3 * GAP);
    }
    assert_eq!((app.adds().len(), app.stands()[0]), (6, Stands::Ready), "given up");
    // The number is the next change's now.
    app.outcome(1, Outcome::Added);
    assert_eq!((app.said().as_str(), app.stands()[0]), ("Connected again.", Stands::Ready));
}

#[test]
fn asked_too_soon_what_became_of_a_change_it_asks_again_and_the_next_change_goes() {
    let begun = || {
        let mut app = App::joined().searched(&["One", "Two"]);
        app.add("One");
        app.pass(GAP);
        app.closed();
        app.pass(2_000);
        app.welcomed(Welcome { next: 2, ..welcome("p2", "Sam") });
        app
    };
    let mut app = begun();
    app.pass(3 * GAP);
    assert_eq!(app.reads(), [Some(1)]);
    app.told(no(Why::TooFast, Some(1)));
    app.pass(3_000);
    assert_eq!(app.reads(), [Some(1), Some(1)]);
    app.outcome(1, Outcome::Added);
    assert_eq!(app.stands()[0], Stands::Added);
    app.add("Two");
    app.pass(GAP);
    assert_eq!(app.adds().last().unwrap().n, 2);
    // Never told, it says in the end that it does not know, and goes on.
    let mut never = begun();
    never.answered_by(90_000, |said, _| if let FromGuest::Read(it) = said { vec![no(Why::TooFast, it.n)] } else { Vec::new() });
    assert!(never.reads().len() <= 14, "{:?}", never.reads());
    never.add("Two");
    never.pass(GAP);
    assert_eq!(never.adds().last().unwrap().handle, handle("Two"));
}

#[test]
fn numbers_that_are_not_the_servers_are_put_right_by_coming_back_once() {
    let mut app = App::joined().searched(&["One"]);
    app.add("One");
    app.pass(GAP);
    // It has lost count: what it waits for next is before the number this one had.
    app.outcome(1, Outcome::Busy);
    app.pass(2_500);
    assert_eq!(app.adds().last().unwrap().n, 2);
    app.told(no(Why::OutOfOrder, Some(2)));
    app.pass(2_000);
    app.welcomed(welcome("p2", "Sam"));
    app.answered_by(30_000, |said, _| match said {
        FromGuest::Add(it) => vec![answer(it.n, Outcome::Added)],
        FromGuest::Read(it) => vec![no(Why::OutOfOrder, it.n)],
        _ => Vec::new(),
    });
    assert_eq!(app.sockets.len(), 2);
    assert_eq!(app.adds().iter().map(|add| add.n).collect::<Vec<_>>(), [1, 2, 1]);
    assert_eq!(app.stands()[0], Stands::Added);
}

#[test]
fn ones_own_songs_can_be_taken_back_and_nobody_elses() {
    let mut app = App::joined();
    app.view(View { queue: queue([pick("One", 2), mine("Two"), pick("Three", 2)]), ..view(2) });
    let backs = |app: &App| app.jam().queue.iter().map(|row| row.take_back).collect::<Vec<_>>();
    assert_eq!(backs(&app), [Can::Hidden, Can::Yes, Can::Hidden]);
    app.press(Press::TakeBack(id("One")));
    app.press(Press::TakeBack(id("Two")));
    app.press(Press::TakeBack(id("Two")));
    app.pass(3 * GAP);
    assert_eq!(app.withdraws(), [TakeBack { n: 1, run: run("r"), generation: 1, pick: id("Two") }]);
    assert_eq!((backs(&app)[1], app.jam().queue[1].going), (Can::Grey, true));
    app.view(View { queue: queue([pick("One", 2), pick("Three", 2)]), ..view(3) });
    app.outcome(1, Outcome::Withdrawn);
    assert_eq!((app.said().as_str(), app.jam().queue.len()), ("Taken back: Two", 2));
}

#[test]
fn limits_are_said_before_they_are_met() {
    let mut app = App::joined().searched(&["Six"]);
    let room = |app: &App| app.jam().room;
    assert_eq!(room(&app), "You can have 5 songs waiting at once.");
    let four = || ["a", "b", "c", "d"].map(mine);
    app.view(View { queue: queue(four()), ..view(2) });
    assert_eq!((room(&app).as_str(), app.controls().add), ("4 of your 5 songs waiting.", Can::Yes));
    app.view(View { queue: queue(four().into_iter().chain([mine("e")])), ..view(3) });
    const MOST: &str = "You have 5 songs waiting, the most at once. Take one back, or wait until one has played.";
    assert_eq!((room(&app).as_str(), app.controls().add), (MOST, Can::Grey));
    app.add("Six");
    app.pass(1_000);
    assert_eq!((app.adds().len(), app.said().as_str()), (0, MOST));
    // Play next and Play now stand as Add does, where there are any.
    let mut steers = App::steering();
    for (n, entries, can) in [(3, queue(four()), Can::Yes), (4, queue(four().into_iter().chain([mine("e")])), Can::Grey)] {
        steers.view(View { queue: entries, ..shared(n) });
        assert_eq!((steers.controls().add, steers.controls().next, steers.controls().skip), (can, can, Can::Yes));
    }
    // The whole list nearly full, and then full, with none of one's own.
    let others = |many: usize| (0..many).map(|n| pick(&format!("x{n}"), 2));
    for (n, entries, words) in [
        (4, others(34).collect::<Vec<_>>(), "You can have 5 songs waiting at once."),
        (5, others(35).collect(), "You can have 5 songs waiting at once. The list is nearly full: 35 of 40 songs."),
        (6, others(36).chain([mine("a")]).collect(), "1 of your 5 songs waiting. The list is nearly full: 37 of 40 songs."),
        (7, others(40).collect(), "The list is full: 40 songs are waiting. Wait until one has played."),
    ] {
        app.view(View { queue: queue(entries), ..view(n) });
        assert_eq!(room(&app), words);
    }
    // One on its way counts as one waiting.
    app.view(View { queue: queue(four()), ..view(8) });
    app.add("Six");
    assert_eq!(room(&app), MOST);
    // In the list already, and the answer not here yet, it is one song and not two.
    let mut three = App::joined().searched(&["d"]);
    three.view(View { queue: queue(["a", "b", "c"].map(mine)), ..view(2) });
    three.add("d");
    three.pass(GAP);
    three.view(View { queue: queue(four()), ..view(3) });
    assert_eq!(room(&three), "4 of your 5 songs waiting.");
    // What a person may have is the server's to say.
    let mut app = App::new();
    app.join("Sam");
    app.welcomed(Welcome { picks_max: 3, ..welcome("p1", "Sam") });
    app.view(View { queue: queue(["a", "b", "c"].map(mine)), ..view(1) });
    assert!(room(&app).starts_with("You have 3 songs waiting"));
}

// ----- Steering ------------------------------------------------------------------------------

#[test]
fn play_next_steer_and_take_back_share_the_welcomes_count_and_the_pressed_view() {
    let mut app = App::new();
    app.join("Sam");
    app.welcomed(Welcome { next: 14, ..welcome("p", "Sam") });
    let fresh = |n, revision| View { run: run("fresh"), generation: 3, revision, ..shared(n) };
    app.view(fresh(9, 211));
    app.pass(GAP);
    let mut app = app.searched(&["Aster"]);
    app.press(Press::Add(handle("Aster"), When::Next));
    app.add("Aster");
    app.press(Press::Skip);
    app.press(Press::TakeBack(id("Dawn")));
    app.pass(3 * GAP);
    assert_eq!(app.adds(), [Add { n: 14, run: run("fresh"), generation: 3, handle: handle("Aster"), next: true }]);
    assert_eq!(app.steers(), []);
    app.view(View { now: Some(song("Rain")), queue: queue([mine("Aster")].into_iter().chain(order())), ..fresh(10, 212) });
    app.outcome(14, Outcome::Added);
    app.pass(2 * GAP);
    assert_eq!(app.steers(), [Steer { n: 15, run: run("fresh"), generation: 3, revision: 211, r#do: Act::Skip(on("Tune")) }]);
    app.outcome(15, Outcome::Already);
    app.pass(2 * GAP);
    assert_eq!(app.withdraws(), [TakeBack { n: 16, run: run("fresh"), generation: 3, pick: id("Dawn") }]);
}

#[test]
fn transport_names_the_song_and_only_a_view_changes_what_is_playing() {
    for (press, act, sounding, outcome) in [
        (Press::Play, Act::Play(on("Tune")), false, Outcome::Done),
        (Press::Pause, Act::Pause(on("Tune")), true, Outcome::Done),
        (Press::Back, Act::Back(on("Tune")), true, Outcome::Done),
        (Press::Skip, Act::Skip(on("Tune")), true, Outcome::Skipped),
    ] {
        let mut app = App::steering_in(View { now: Some(Now { sounding, ..song("Tune") }), ..shared(2) });
        app.press(press);
        assert_eq!(app.acts(), std::slice::from_ref(&act));
        app.outcome(1, outcome);
        assert_eq!((app.controls().sounding, app.jam().song.unwrap().title.as_str()), (sounding, "Tune"));
        app.view(View { now: Some(Now { sounding: !sounding, ..song("Rain") }), ..shared(3) });
        // (A song that comes silent after one that played is on its way: `on_its_way` below. One that
        // sounds is shown so at once.)
        if sounding {
            app.answered(LOADS);
        }
        assert_eq!((app.controls().sounding, app.jam().song.unwrap().title.as_str()), (!sounding, "Rain"));
    }
}

/// How long a silent song may be on its way.
const LOADS: Time = 3_000;

/// The next song as the host says it while that is being loaded: silent, from its beginning.
fn on_its_way(title: &str, n: u64) -> View {
    View { now: Some(Now { sounding: false, position_ms: 0, ..song(title) }), ..shared(n) }
}

#[test]
fn a_song_on_its_way_after_one_that_played_is_not_paused() {
    let mut app = App::steering();
    app.view(on_its_way("Rain", 3));
    assert!(app.controls().sounding && app.jam().brief().playing);
    app.answered(1_000);
    assert_eq!((app.controls().sounding, app.position()), (true, 0), "and nothing of it has been heard");
    // What is pressed then is what the button shows.
    assert_eq!(Aims::default().aim(Control::Toggle, &app.jam(), app.now), Aim::Jam(Press::Pause));
    app.view(View { now: Some(Now { position_ms: 200, ..song("Rain") }), ..shared(4) });
    app.answered(20_000);
    assert_eq!((app.controls().sounding, app.position()), (true, 20_200));
    app.view(View { now: Some(Now { sounding: false, position_ms: 20_300, ..song("Rain") }), ..shared(5) });
    assert!(!app.controls().sounding, "a pause is one at once");
}

#[test]
fn skipped_past_or_begun_again_it_is_on_its_way_too() {
    let mut app = App::steering();
    app.view(on_its_way("Rain", 3));
    app.answered(LOADS - 500);
    app.view(on_its_way("Hail", 4));
    app.answered(LOADS - 500);
    assert!(app.controls().sounding, "each has its own time");
    // The same song over again keeps its number.
    app.view(View { now: Some(song("Hail")), ..shared(5) });
    app.view(on_its_way("Hail", 6));
    assert!(app.controls().sounding);
    app.answered(LOADS);
    assert!(!app.controls().sounding);
}

/// The host's own song, paused part way before a request was played, goes on from there: it is said at 0, then where it
/// was left, and is silent until its player has it. That is no pause, whatever else the host says meanwhile.
#[test]
fn one_that_goes_on_from_where_it_was_left_is_on_its_way_too() {
    let from = |sounding, position_ms, n| View { now: Some(Now { sounding, position_ms, ..song("Rain") }), ..shared(n) };
    for left in [900, 15_120] {
        let mut app = App::steering();
        app.view(from(false, 0, 3));
        app.answered(100);
        app.view(from(false, left, 4));
        assert!(app.controls().sounding, "put at {left}");
        app.answered(1_000);
        app.view(from(false, left, 5));
        assert!(app.controls().sounding, "said once more, as another request comes in");
        app.answered(LOADS - 1_200);
        assert!(app.controls().sounding);
        app.answered(200);
        assert!(!app.controls().sounding, "and neither gives it longer");
    }
    // A pause is one at once: after it was heard, and where only its place says that it was.
    for heard in [true, false] {
        let mut app = App::steering();
        app.view(from(false, 15_120, 3));
        if heard {
            app.view(from(true, 15_120, 4));
        }
        app.answered(1_000);
        app.view(from(false, 16_300, 5));   // (its views came nearer to each other than they were said)
        assert!(!app.controls().sounding, "heard: {heard}");
    }
}

#[test]
fn one_that_never_comes_is_silent_after_a_little() {
    let mut app = App::steering();
    app.view(on_its_way("Rain", 3));
    app.answered(LOADS - 100);
    assert!(app.controls().sounding);
    app.answered(200);
    assert!(!app.controls().sounding);
    // The host says the same again: it does not begin anew.
    app.view(on_its_way("Rain", 4));
    assert!(!app.controls().sounding);
    // Nor in the middle of it: that ends nothing, and gives it no longer.
    let mut app = App::steering();
    app.view(on_its_way("Rain", 3));
    app.answered(LOADS - 1_000);
    app.view(on_its_way("Rain", 4));
    assert!(app.controls().sounding);
    app.answered(1_100);
    assert!(!app.controls().sounding);
}

/// The host at the end of its queue: back at its first song, or at its only one, stopped. No more
/// than the few seconds of a song on its way, however often it is said; and pressed, at once.
#[test]
fn at_the_end_of_the_queue_it_is_stopped_after_a_little() {
    for first in ["Rain", "Tune"] {
        let ended = |n| View { queue: queue([]), ..on_its_way(first, n) };
        let mut app = App::steering();
        for n in 3..8 {
            app.view(ended(n));
            assert!(app.controls().sounding, "{first}, {n}");
            app.answered(500);
        }
        app.answered(600);
        assert!(!app.controls().sounding, "{first}");
        assert_eq!(app.position(), 0);
        app.view(ended(8));
        assert!(!app.controls().sounding, "{first}: said once more");
        // Pressed before that: a pause that is there already.
        let mut app = App::steering();
        app.view(ended(3));
        app.press(Press::Pause);
        app.pass(GAP);
        app.outcome(1, Outcome::Done);
        assert!(!app.controls().sounding, "{first}: pressed");
    }
}

#[test]
fn a_pause_long_over_has_no_say_in_the_next_song() {
    let mut app = App::steering();
    app.press(Press::Pause);
    app.pass(GAP);
    app.outcome(1, Outcome::Done);
    app.view(View { now: Some(Now { sounding: false, ..song("Tune") }), ..shared(3) });
    // The host goes on by itself.
    app.view(shared(4));
    app.view(on_its_way("Rain", 5));
    assert!(app.controls().sounding);
}

#[test]
fn a_song_that_comes_silent_where_nothing_played_is_paused() {
    // The host was paused.
    let mut app = App::steering_in(View { now: Some(Now { sounding: false, ..song("Tune") }), ..shared(2) });
    app.view(on_its_way("Rain", 3));
    assert!(!app.controls().sounding);
    // A guest had it paused, and no state said so yet.
    let mut app = App::steering();
    app.press(Press::Pause);
    app.pass(GAP);
    app.outcome(1, Outcome::Done);
    app.view(on_its_way("Rain", 3));
    assert!(!app.controls().sounding);
    // Paused by a guest while it is on its way: at once.
    let mut app = App::steering();
    app.view(on_its_way("Rain", 3));
    app.press(Press::Pause);
    app.pass(GAP);
    assert!(app.controls().sounding);
    app.outcome(1, Outcome::Done);
    assert!(!app.controls().sounding);
    // What came while the line was gone may have been anything.
    let mut app = App::steering();
    app.back("p2", 1);
    app.view(on_its_way("Rain", 1));
    assert!(!app.controls().sounding);
    // Nothing plays, or something else does: there is nothing on its way.
    for state in [State::Waiting, State::HostAway, State::Changing] {
        let mut app = App::steering();
        app.view(View { state, now: None, ..shared(3) });
        app.view(on_its_way("Rain", 4));
        assert!(!app.controls().sounding, "{state:?}");
    }
}

#[test]
fn a_silent_start_shows_just_the_waiting_requests_and_starts_the_first_or_the_one_chosen() {
    for index in [0, 1] {
        let two = [pick("Cloud", 2), mine("Dawn")];
        let mut app = App::steering_in(waiting(2, two.to_vec()));
        let jam = app.jam();
        assert_eq!((jam.song.is_none(), jam.instead.as_str(), jam.queue.len(), jam.queue[1].take_back), (true, "Waiting for the first song", 2, Can::Yes));
        app.press(if index == 1 { Press::Jump(two[1].entry) } else { Press::Play });
        assert_eq!(app.acts(), [if index == 1 { jump("Dawn") } else { Act::Play(OnSong { song: None }) }]);
        app.outcome(1, Outcome::Done);
        assert!(app.jam().song.is_none(), "only a view says so");
        let begun = &two[index];
        app.view(View { now: Some(Now { song: begun.entry, title: begun.title.clone(), by: begun.by, name: begun.name.clone(), ..song("") }), ..with_queue(3, [two[1 - index].clone()]) });
        assert_eq!((app.jam().song.unwrap().title.as_str(), app.jam().queue.len()), (begun.title.as_str(), 1));
        app.press(Press::Pause);
        app.pass(GAP);
        assert_eq!(app.steers()[1], sent(2, 13, Act::Pause(OnSong { song: Some(begun.entry) })));
    }
    // With none waiting there is nothing to begin.
    let mut app = App::steering_in(waiting(2, Vec::new()));
    assert_eq!(app.controls().play_pause, Can::Grey);
    app.press(Press::Play);
    assert_eq!((app.acts().len(), app.said().as_str()), (0, "Waiting for the first song"));
}

/// Play, and "Play now" on the second row, while nothing plays: each may take the host seconds.
fn silent_starts(scenario: impl Fn(Press, &str)) {
    scenario(Press::Play, "Dawn");
    scenario(Press::Jump(id("Cloud")), "Cloud");
}

fn two() -> Vec<Entry> {
    vec![mine("Dawn"), pick("Cloud", 2)]
}

fn begin(press: &Press, delay: Time) -> App {
    let mut app = App::steering_in(waiting(2, two()));
    app.press(press.clone());
    app.answered(delay);
    assert_eq!((app.working().as_str(), app.jam().song.is_none(), app.jam().queue.len()), ("Playing…", true, 2));
    app
}

#[test]
fn a_silent_start_refused_changed_retries_the_same_waiting_request() {
    silent_starts(|press, _| {
        let mut app = begin(&press, 4_900);
        app.view(waiting(3, two()));
        app.outcome(1, Outcome::Changed);
        assert_eq!(app.working(), "Playing…");
        app.answered(3_000);
        let steers = app.steers();
        assert_eq!(steers[1], Steer { n: 2, revision: 13, ..steers[0].clone() });
    });
}

#[test]
fn a_silent_start_that_gets_only_changed_or_quick_busy_stops_after_six_attempts() {
    silent_starts(|press, _| {
        for why in [Outcome::Changed, Outcome::Busy] {
            let mut app = begin(&press, if why == Outcome::Busy { 400 } else { 4_900 });
            for n in 1..=6 {
                assert_eq!(app.steers().len(), n);
                app.view(waiting(2 + n as u64, two()));
                app.outcome(n as u64, why);
                if n < 6 {
                    assert_eq!(app.working(), "Playing…");
                    let until = app.now + 11_000;
                    while app.steers().len() == n && app.now < until {
                        app.answered(100);
                    }
                    if why == Outcome::Changed {
                        app.answered(3_000);
                    }
                }
            }
            assert_eq!((app.working().as_str(), app.said().as_str()), ("", FAILED));
            app.answered(12_000);
            assert_eq!(app.steers().len(), 6);
        }
    });
}

#[test]
fn a_silent_start_slow_to_be_busy_ends_the_wait_within_fifteen_seconds() {
    silent_starts(|press, _| {
        for (first, next) in [(4_900, 4_900), (4_000, 100), (400, 4_000)] {
            let mut app = begin(&press, first);
            let pressed = app.now - first;
            app.luck(99); // Longest first retry delay.
            app.outcome(1, Outcome::Busy);
            assert_eq!(app.working(), "Playing…");
            app.view(waiting(3, two()));
            app.answered(2_500 + next);
            let steers = app.steers();
            assert_eq!(steers[1], Steer { n: 2, revision: 13, ..steers[0].clone() });
            app.outcome(2, Outcome::Busy); // A refusal need not carry a view.
            app.answered(15_000 - (app.now - pressed));
            assert_eq!((app.working().as_str(), app.said().as_str()), ("", FAILED));
            app.answered(40_000);
            assert_eq!((app.steers().len(), app.reads().len()), (2, 0));
        }
    });
}

#[test]
fn a_silent_start_after_one_slow_busy_can_still_succeed_on_its_retry() {
    silent_starts(|press, title| {
        let mut app = begin(&press, 4_900);
        app.outcome(1, Outcome::Busy);
        app.answered(3_000);
        assert_eq!(app.steers().len(), 2);
        app.outcome(2, Outcome::Done);
        assert_eq!(app.working(), "");
        app.view(View { now: Some(song(title)), ..with_queue(3, []) });
        app.answered(20_000);
        assert_eq!(app.steers().len(), 2);
    });
}

#[test]
fn a_silent_start_unknown_settles_by_a_late_answer_without_a_retry() {
    silent_starts(|press, title| {
        for (outcome, said) in [(Outcome::Changed, CHANGED), (Outcome::Busy, BUSY), (Outcome::Done, "")] {
            let mut app = begin(&press, 4_900);
            app.outcome(1, Outcome::Unknown);
            assert_eq!((app.working().as_str(), app.said().as_str()), ("", UNKNOWN));
            app.answered(1_000);
            assert_eq!(app.reads(), [None]);
            app.view(if outcome == Outcome::Done { View { now: Some(song(title)), ..with_queue(3, []) } } else { waiting(3, two()) });
            app.outcome(1, outcome);
            assert_eq!(app.said(), said, "{outcome:?}");
            app.answered(12_000);
            assert_eq!(app.steers().len(), 1);
        }
    });
}

#[test]
fn waiting_play_cannot_retry_when_the_first_request_changes() {
    for why in [Outcome::Busy, Outcome::Changed, Outcome::TooFast] {
        for before in [true, false] {
            let mut app = App::steering_in(waiting(2, two()));
            app.press(Press::Play);
            app.pass(GAP);
            if !before {
                app.outcome(1, why);
            }
            app.view(waiting(3, two().into_iter().rev().collect()));
            if before {
                app.outcome(1, why);
            }
            app.answered(7_000);
            assert_eq!((app.steers().len(), app.working().as_str(), app.said().as_str()), (1, "", CHANGED));
            app.press(Press::Play);
            app.pass(GAP);
            assert_eq!(app.steers()[1], Steer { n: 2, revision: 13, ..app.steers()[0].clone() });
        }
    }
}

#[test]
fn a_play_never_follows_from_a_station_to_a_request_or_from_a_request_to_a_station() {
    let mut app = App::steering_in(station(2));
    app.press(Press::Play);
    app.pass(GAP);
    app.outcome(1, Outcome::Busy);
    app.view(waiting(3, vec![mine("Cloud")]));
    app.answered(7_000);
    assert_eq!((app.steers().len(), app.working().as_str()), (1, ""));
    for to in [waiting(3, vec![mine("Cloud")]), station(3)] {
        let mut app = App::steering_in(waiting(2, vec![mine("Dawn")]));
        app.press(Press::Play);
        app.view(to);
        app.answered(3_000);
        assert_eq!((app.steers().len(), app.working().as_str()), (0, ""));
    }
}

#[test]
fn a_waiting_play_with_the_same_first_entry_or_jump_to_one_that_moved_can_retry() {
    for jumps in [false, true] {
        let mut app = App::steering_in(waiting(2, two()));
        app.press(if jumps { Press::Jump(id("Cloud")) } else { Press::Play });
        app.pass(GAP);
        app.outcome(1, Outcome::Busy);
        app.view(waiting(3, if jumps { two().into_iter().rev().collect() } else { two()[..1].to_vec() }));
        app.answered(3_000);
        assert_eq!(app.steers()[1], Steer { n: 2, revision: 13, ..app.steers()[0].clone() });
    }
}

#[test]
fn remove_behind_a_starting_play_follows_the_same_request_once_after_changed() {
    for view_first in [true, false] {
        let mut app = App::steering_in(waiting(2, two()));
        app.press(Press::Remove(id("Cloud")));
        app.answered(700);
        let changing = View { state: State::Changing, open: false, now: None, ..with_queue(3, [pick("Cloud", 2)]) };
        if view_first {
            app.view(changing.clone());
        }
        app.outcome(1, Outcome::Changed);
        if !view_first {
            app.view(changing);
        }
        assert_eq!(app.working(), "Removing…");
        app.view(View { now: Some(song("Dawn")), ..with_queue(4, [pick("Cloud", 2)]) });
        app.answered(3_000);
        assert_eq!(app.steers(), [sent(1, 12, remove("Cloud")), sent(2, 14, remove("Cloud"))]);
        app.view(with_queue(5, []));
        app.outcome(2, Outcome::Removed);
        app.answered(10_000);
        assert_eq!((app.working().as_str(), app.steers().len(), app.jam().queue.len()), ("", 2, 0));
    }
}

#[test]
fn shuffle_and_repeat_are_grey_while_waiting_without_greying_play_or_the_queue() {
    for (press, act) in [(Press::Shuffle(true), Act::Shuffle(Switch { on: true })), (Press::Repeat(Repeat::All), Act::Repeat(RepeatTo { mode: Repeat::All }))] {
        let mut app = App::steering_in(waiting(2, vec![mine("Dawn")]));
        let can = app.controls();
        assert_eq!((can.shuffle, can.repeat, can.play_pause, can.clear, can.rows), (Can::Grey, Can::Grey, Can::Yes, Can::Yes, Can::Yes));
        assert_eq!((can.skip, can.back, can.seek), (Can::Grey, Can::Grey, Can::Grey));
        app.press(press.clone());
        assert_eq!((app.acts().len(), app.said().as_str()), (0, "Waiting for the first song"));
        app.view(shared(3));
        app.press(press.clone());
        app.pass(2 * GAP);
        assert_eq!(app.steers(), [sent(1, 13, act)]);
        // Refused as the player returns to waiting it leaves no retry and no false setting.
        for answer_first in [false, true] {
            let mut app = App::steering();
            app.press(press.clone());
            app.pass(GAP);
            if answer_first {
                app.outcome(1, Outcome::Changed);
            }
            app.view(waiting(3, Vec::new()));
            if !answer_first {
                app.outcome(1, Outcome::Changed);
            }
            assert_eq!((app.working().as_str(), app.said().as_str()), ("", CHANGED));
            assert_eq!((app.controls().shuffle_on, app.controls().repeat_is), (false, Repeat::Off));
            app.view(shared(4));
            app.answered(32_000);
            assert_eq!((app.steers().len(), app.controls().shuffle), (1, Can::Yes));
        }
    }
}

#[test]
fn returning_to_waiting_drops_both_unsent_settings_without_spending_a_number() {
    let mut app = App::steering();
    app.press(Press::Shuffle(true));
    app.press(Press::Repeat(Repeat::All));
    app.view(waiting(3, vec![mine("Dawn")]));
    app.press(Press::Play);
    app.pass(3 * GAP);
    assert_eq!(app.steers(), [sent(1, 13, Act::Play(OnSong { song: None }))]);
}

#[test]
fn a_seek_names_the_song_it_was_begun_on_and_cannot_cross_into_the_next() {
    let mut app = App::steering();
    seek_to(&mut app, 93_000);
    assert_eq!(app.acts(), [seek("Tune", 93_000)]);
    assert!(app.position() < 15_000, "only a view moves it");
    app.view(View { now: Some(Now { position_ms: 93_000, sounding: false, ago_ms: 900, ..song("Tune") }), ..shared(3) });
    app.answered(2_000);
    assert_eq!(app.position(), 93_000, "paused, what was said ago is where it is");
    app.view(View { now: Some(Now { position_ms: 199_999, ..song("Tune") }), ..shared(4) });
    app.answered(2_000);
    assert_eq!(app.position(), 200_000);
    app.view(View { now: Some(Now { duration_ms: 0, ..song("Tune") }), ..shared(5) });
    assert_eq!(app.controls().seek, Can::Hidden);
    // A new song came while the finger was down.
    let mut app = App::steering();
    app.view(on_to(3, "Rain"));
    seek_to(&mut app, 45_000);
    assert_eq!((app.acts().len(), app.said().as_str()), (0, ENDED));
    // And what is too long is the host's to cut.
    let mut app = App::steering();
    app.view(View { now: Some(Now { duration_ms: 150_000, ..song("Tune") }), ..shared(3) });
    seek_to(&mut app, 180_000);
    assert_eq!(app.acts(), [seek("Tune", 180_000)]);
}

#[test]
fn a_song_that_has_gone_on_since_the_host_said_so_is_further_on() {
    let mut app = App::steering_in(View { now: Some(Now { ago_ms: 300, ..song("Tune") }), ..shared(2) });
    assert_eq!(app.position(), 10_300);
    app.answered(2_000);
    assert_eq!(app.position(), 12_300);
}

#[test]
fn shuffle_and_repeat_report_the_view_until_the_new_settings_arrive() {
    let mut app = App::steering_in(View { shuffle: true, repeat: Repeat::All, ..shared(2) });
    app.press(Press::Repeat(Repeat::One));
    app.press(Press::Shuffle(false));
    app.pass(GAP);
    app.outcome(1, Outcome::Done);
    assert_eq!(app.acts(), [Act::Repeat(RepeatTo { mode: Repeat::One }), Act::Shuffle(Switch { on: false })]);
    assert_eq!((app.controls().repeat_is, app.controls().shuffle_on), (Repeat::All, true));
    app.view(View { repeat: Repeat::One, ..shared(3) });
    assert_eq!((app.controls().repeat_is, app.controls().shuffle_on), (Repeat::One, false));
}

#[test]
fn row_presses_name_their_entries_and_never_move_after_themselves() {
    let to = |entry: &str, after: Option<&str>| (id(entry), after.map(id));
    for (press, act, outcome) in [
        (Press::Jump(id("Cloud")), jump("Cloud"), Outcome::Done),
        (Press::Move { entry: id("Dawn"), after: None }, Act::Move(MoveTo { entry: to("Dawn", None).0, after: None }), Outcome::Moved),
        (Press::Move { entry: id("Echo"), after: Some(id("Cloud")) }, Act::Move(MoveTo { entry: id("Echo"), after: to("Echo", Some("Cloud")).1 }), Outcome::Moved),
        (Press::Remove(id("Bright")), remove("Bright"), Outcome::Removed),
    ] {
        let mut app = App::steering();
        app.press(press);
        assert_eq!(app.acts(), [act]);
        app.outcome(1, outcome);
        assert_eq!((app.jam().queue.len(), app.said().as_str(), app.working().as_str()), (4, "", ""), "only a view changes the list");
    }
    // After itself, or where it is; one that is not there; and behind one that is not.
    for (press, said) in [
        (Press::Move { entry: id("Dawn"), after: Some(id("Dawn")) }, ""),
        (Press::Move { entry: id("Bright"), after: None }, ""),
        (Press::Move { entry: id("Dawn"), after: Some(id("Cloud")) }, ""),
        (Press::Jump(id("Gone")), "That song isn't in the queue any more."),
        (Press::Remove(id("Gone")), "That song isn't in the queue any more."),
        (Press::Move { entry: id("Dawn"), after: Some(id("Gone")) }, CHANGED),
    ] {
        let mut app = App::steering().quiet();
        app.press(press);
        assert_eq!((app.acts().len(), app.said().as_str()), (0, said));
    }
    // One further down: it may be played, taken out, and put next; behind it nothing goes.
    let further = || App::steering_in(View { more: 37, later: queue([mine("Lark")]), ..shared(2) });
    for (press, act) in [
        (Press::Jump(id("Lark")), Some(jump("Lark"))), (Press::Remove(id("Lark")), Some(remove("Lark"))),
        (Press::Move { entry: id("Lark"), after: None }, Some(Act::Move(MoveTo { entry: id("Lark"), after: None }))),
        (Press::Move { entry: id("Dawn"), after: Some(id("Lark")) }, None),
    ] {
        let mut app = further();
        app.press(press);
        assert_eq!(app.acts(), act.into_iter().collect::<Vec<_>>());
    }
}

#[test]
fn steering_off_keeps_add_and_take_back_in_both_stretches_and_no_other_controls() {
    let mut app = App::steering_in(View { steer: false, more: 8, later: queue([mine("After")]), ..shared(2) }).searched(&["Fir"]);
    let jam = app.jam();
    assert_eq!((jam.steering, jam.rule.as_str()), (false, HOST_CHOOSES));
    let can = jam.controls;
    assert_eq!([can.play_pause, can.skip, can.back, can.seek, can.shuffle, can.repeat], [Can::Grey; 6]);
    assert_eq!([can.clear, can.rows, can.next], [Can::Hidden; 3]);
    assert_eq!((can.add, can.sounding, jam.queue[2].take_back, jam.later[0].take_back), (Can::Yes, true, Can::Yes, Can::Yes));
    // Each of them says why, and sends nothing.
    for press in [
        Press::Play, Press::Pause, Press::Skip, Press::Back, Press::Seek { song: id("Tune"), to_ms: 1 }, Press::Shuffle(true), Press::Repeat(Repeat::All), Press::Jump(id("Dawn")), Press::Remove(id("Dawn")),
        Press::Move { entry: id("Dawn"), after: None }, Press::Clear, Press::Add(handle("Fir"), When::Next), Press::Add(handle("Fir"), When::Now),
    ] {
        app.answered(20_000);
        app.press(press);
        assert_eq!(app.said(), HOST_CHOOSES);
        app.view(View { steer: false, more: 8, later: queue([mine("After")]), ..shared(3) });
    }
    assert_eq!((app.acts().len(), app.adds().len()), (0, 0));
    app.add("Fir");
    app.pass(GAP);
    assert!(!app.adds()[0].next);
    app.outcome(1, Outcome::Added);
    app.press(Press::TakeBack(id("After")));
    app.pass(GAP);
    assert_eq!(app.withdraws()[0].pick, id("After"));
}

#[test]
fn a_station_has_play_and_pause_without_a_song_add_and_take_back_and_no_queue_edits() {
    let mut app = App::steering_in(View { later: queue([mine("Reed")]), ..station(2) }).searched(&["Hazel"]);
    let jam = app.jam();
    assert_eq!((jam.song.is_none(), jam.instead.as_str()), (true, STATION));
    let can = jam.controls;
    assert_eq!([can.play_pause, can.add, jam.later[0].take_back], [Can::Yes; 3]);
    assert_eq!([can.skip, can.back, can.shuffle, can.repeat], [Can::Grey; 4]);
    assert_eq!([can.seek, can.clear, can.rows, can.next], [Can::Hidden; 4]);
    for press in [Press::Skip, Press::Shuffle(true), Press::Clear, Press::Remove(id("Reed")), Press::Add(handle("Hazel"), When::Next)] {
        app.press(press);
        assert_eq!(app.said(), STATION);
    }
    // One button: what it is follows the last press that was answered, as nothing else says it.
    assert!(app.controls().sounding);
    app.press(Press::Pause);
    app.pass(GAP);
    assert!(app.controls().sounding);
    app.outcome(1, Outcome::Done);
    assert!(!app.controls().sounding);
    app.press(Press::Play);
    app.pass(GAP);
    app.outcome(2, Outcome::Done);
    assert!(app.controls().sounding);
    assert_eq!(app.acts(), [Act::Pause(OnSong { song: None }), Act::Play(OnSong { song: None })]);
    app.press(Press::Pause);
    app.pass(GAP);
    app.outcome(3, Outcome::Done);
    app.view(shared(3));
    app.view(station(4));
    assert!(app.controls().sounding, "another station is not the one that was paused");
    app.add("Hazel");
    app.pass(GAP);
    assert!(!app.adds()[0].next);
}

#[test]
fn play_next_already_on_the_way_can_be_refused_when_the_host_starts_a_station_or_switches_steering_off() {
    for (why, words, then) in [(Outcome::Radio, STATION, station(3)), (Outcome::NotAllowed, HOST_CHOOSES, View { steer: false, ..shared(3) })] {
        let mut app = App::steering().searched(&["Hazel"]);
        app.press(Press::Add(handle("Hazel"), When::Next));
        app.pass(GAP);
        assert_eq!(app.adds(), [add_of(1, "Hazel", true)]);
        app.view(then);
        app.outcome(1, why);
        assert_eq!(app.said(), words);
        app.answered(32_000);
        assert_eq!(app.adds().len(), 1);
        app.add("Hazel");
        app.pass(2 * GAP);
        assert_eq!(app.adds()[1], add_of(2, "Hazel", false));
    }
}

#[test]
fn colliding_steers_retry_once_with_fresh_numbers_and_the_same_target_even_when_tapped_twice() {
    for why in [Outcome::Changed, Outcome::Busy, Outcome::TooFast] {
        let mut app = App::steering();
        app.press(Press::Skip);
        app.press(Press::Skip);
        app.pass(GAP);
        app.outcome(1, why);
        app.view(View { revision: 98, generation: 2, run: run("new"), ..shared(3) });
        app.press(Press::Skip);
        app.answered(if why == Outcome::TooFast { 5_900 } else { 1_900 });
        assert_eq!(app.steers().len(), 1);
        app.answered(800);
        assert_eq!(app.steers()[1], Steer { n: 2, run: run("new"), generation: 2, revision: 98, r#do: Act::Skip(on("Tune")) });
        app.outcome(2, Outcome::Skipped);
        app.view(on_to(4, "Rain"));
        app.answered(60_000);
        assert_eq!(app.steers().len(), 2);
    }
}

#[test]
fn a_retry_is_dropped_as_soon_as_the_song_either_move_entry_or_permission_vanishes() {
    for (gone, words) in [("song", ENDED), ("entry", CHANGED), ("after", CHANGED), ("off", HOST_CHOOSES)] {
        let mut app = App::steering();
        app.press(if gone == "song" { Press::Back } else { Press::Move { entry: id("Cloud"), after: Some(id("Dawn")) } });
        app.pass(GAP);
        app.outcome(1, Outcome::Changed);
        app.pass(500);
        let left = order().into_iter().filter(|entry| entry.entry != id(if gone == "after" { "Dawn" } else { "Cloud" }));
        app.view(View { steer: gone != "off", now: Some(song("Rain")), ..with_queue(3, left) });
        assert_eq!(app.said(), words, "{gone}");
        app.view(shared(4));
        app.answered(60_000);
        assert_eq!(app.steers().len(), 1);
    }
}

#[test]
fn a_retry_follows_an_entry_into_later_and_repeated_collisions_have_a_bound() {
    let mut app = App::steering();
    app.press(Press::Remove(id("Cloud")));
    app.pass(GAP);
    app.outcome(1, Outcome::Changed);
    app.view(View { more: 5, later: queue([pick("Cloud", 2)]), ..with_queue(3, [host_song("Bright")]) });
    app.answered(3_000);
    assert_eq!(app.steers()[1].r#do, remove("Cloud"));
    for press in [Press::Shuffle(true), Press::Repeat(Repeat::All), Press::Pause, Press::Move { entry: id("Echo"), after: None }] {
        let mut never = App::steering();
        never.press(press);
        never.answered_by(32_000, |said, _| if let FromGuest::Steer(it) = said { vec![answer(it.n, Outcome::Changed)] } else { Vec::new() });
        assert_eq!(never.said(), FAILED);
        never.answered(60_000);
        assert_eq!(never.steers().iter().map(|steer| steer.n).collect::<Vec<_>>(), [1, 2, 3, 4, 5, 6]);
    }
}

#[test]
fn stale_songs_a_missing_entry_and_refusals_have_the_exact_outcome_words() {
    const GONE: &str = "That song isn't in the queue any more.";
    let after = Press::Move { entry: id("Cloud"), after: None };
    for (press, outcome, words) in [
        (Press::Skip, Outcome::Already, "Already skipped."),
        (Press::Back, Outcome::Already, "Somebody else was first."),
        (Press::Pause, Outcome::Changed, ENDED),
        (Press::Play, Outcome::Changed, ENDED),
        (Press::Remove(id("Cloud")), Outcome::Gone, GONE),
        (Press::Jump(id("Cloud")), Outcome::Gone, GONE),
        (after, Outcome::Gone, GONE),
        (Press::Remove(id("Cloud")), Outcome::Playing, "That song has already begun."),
        (Press::Skip, Outcome::NotAllowed, HOST_CHOOSES),
        (Press::Skip, Outcome::Radio, STATION),
        (Press::Skip, Outcome::HostAway, "The host is away. Try again when they're back."),
    ] {
        let mut app = App::steering();
        app.press(press);
        app.pass(GAP);
        if outcome == Outcome::Changed {
            app.view(on_to(3, "Rain"));
        }
        app.outcome(1, outcome);
        assert_eq!(app.said(), words);
        app.answered(60_000);
        assert_eq!(app.steers().len(), 1);
    }
}

#[test]
fn a_play_a_play_now_or_a_skip_that_cannot_be_done_is_not_said_to_be_a_song_that_was_not_added() {
    const NOT_PLAYED: &str = "That can't be played just now. Nothing was changed.";
    let paused = || View { now: Some(Now { sounding: false, ..song("Tune") }), ..shared(2) };
    for (press, view) in [
        (Press::Skip, shared(2)),
        (Press::Jump(id("Cloud")), shared(2)),
        (Press::Play, paused()),
        (Press::Play, waiting(2, two())),
        (Press::Jump(id("Cloud")), waiting(2, two())),
    ] {
        let mut app = App::steering_in(view);
        app.press(press);
        app.pass(GAP);
        app.outcome(1, Outcome::Unavailable);
        assert_eq!(app.said(), NOT_PLAYED);
        // The list is read again, as after every such answer, and the press is not made again.
        app.pass(2 * GAP);
        assert_eq!((app.reads(), app.said().as_str()), (vec![None], NOT_PLAYED));
        app.answered(60_000);
        assert_eq!(app.steers().len(), 1);
    }
    // One that was unknown at first, too.
    let mut late = App::steering();
    late.press(Press::Skip);
    late.pass(GAP);
    late.outcome(1, Outcome::Unknown);
    late.answered(5_000);
    late.outcome(1, Outcome::Unavailable);
    assert_eq!(late.said(), NOT_PLAYED);
}

#[test]
fn unknown_is_read_never_resent_and_a_late_answer_settles_it_once_even_after_another_action() {
    let mut app = App::steering();
    app.press(Press::Clear);
    app.pass(GAP);
    app.outcome(1, Outcome::Unknown);
    assert_eq!(app.said(), UNKNOWN);
    app.answered(5_000);
    assert_eq!(app.reads(), [None]);
    app.press(Press::Skip);
    app.pass(2 * GAP);
    app.outcome(2, Outcome::Already);
    assert_eq!(app.said(), "Already skipped.");
    app.view(with_queue(3, []));
    app.outcome(1, Outcome::Cleared);
    assert_eq!(app.said(), "Queue cleared.");
    app.answered(10_000);
    app.outcome(1, Outcome::Cleared);
    assert_eq!(app.said(), "");
    assert_eq!(app.acts(), [clear(), Act::Skip(on("Tune"))]);
}

#[test]
fn a_reconnect_repeats_only_an_unheard_steer_with_its_original_number_and_target() {
    for next in [1, 2] {
        let mut app = App::steering();
        app.press(Press::Skip);
        app.pass(GAP);
        app.back("p2", next);
        app.view(on_to(4, "Rain"));
        app.pass(3 * GAP);
        let first = sent(1, 12, Act::Skip(on("Tune")));
        assert_eq!(app.steers(), if next == 1 { vec![first.clone(), first] } else { vec![first] });
        assert_eq!(app.reads(), if next == 1 { vec![] } else { vec![Some(1)] });
        app.outcome(1, Outcome::Skipped);
        app.press(Press::Back);
        app.pass(2 * GAP);
        app.outcome(1, Outcome::Already);
        assert_ne!(app.said(), "Already skipped.");
        assert_eq!(app.steers().last().unwrap(), &sent(2, 14, Act::Back(on("Rain"))));
    }
}

#[test]
fn steering_revoked_while_another_change_is_pending_cancels_unnumbered_edits() {
    let mut app = App::steering().searched(&["Flume"]);
    app.press(Press::Pause);
    app.press(Press::Remove(id("Dawn")));
    app.press(Press::Add(handle("Flume"), When::Next));
    app.pass(GAP);
    app.view(View { steer: false, ..shared(3) });
    assert_eq!(app.stands()[0], Stands::Ready);
    app.press(Press::Add(handle("Flume"), When::Next));
    app.outcome(1, Outcome::NotAllowed);
    app.pass(3 * GAP);
    assert_eq!((app.steers().len(), app.adds().len()), (1, 0));
    app.add("Flume");
    app.pass(GAP);
    assert_eq!(app.adds(), [add_of(2, "Flume", false)]);
}

#[test]
fn while_a_retry_waits_behind_a_search_it_still_checks_both_entries_before_sending() {
    let mut app = App::steering();
    app.press(Press::Move { entry: id("Cloud"), after: Some(id("Dawn")) });
    app.pass(GAP);
    app.outcome(1, Outcome::Changed);
    // Put a search in the last slot before the retry falls due.
    app.answered(1_900);
    app.enter("Bell");
    app.pass(120);
    assert_eq!(app.steers().len(), 1);
    app.view(with_queue(3, [pick("Cloud", 2)]));
    app.answered(2_000);
    assert_eq!((app.steers().len(), app.said().as_str()), (1, CHANGED));
}

#[test]
fn a_newer_seek_replaces_a_waiting_one_including_one_refused_in_a_collision() {
    for paused in [true, false] {
        let mut app = App::steering();
        if paused { app.press(Press::Pause) } else { seek_to(&mut app, 30_000) }
        app.pass(GAP);
        seek_to(&mut app, 45_000);
        seek_to(&mut app, 75_000);
        app.outcome(1, if paused { Outcome::Done } else { Outcome::Changed });
        app.answered(3_000);
        assert_eq!(app.steers()[1].r#do, seek("Tune", 75_000));
        app.outcome(2, Outcome::Done);
        app.answered(30_000);
        assert_eq!(app.steers().len(), 2);
    }
    // One awaiting its retry cannot delay or overwrite a newer one.
    let mut app = App::steering();
    seek_to(&mut app, 60_000);
    app.pass(GAP);
    app.outcome(1, Outcome::Changed);
    seek_to(&mut app, 30_000);
    assert_eq!(app.acts(), [seek("Tune", 60_000), seek("Tune", 30_000)]);
    app.view(on_to(3, "Rain"));
    app.outcome(2, Outcome::Changed);
    assert_eq!(app.said(), ENDED);
    app.answered(30_000);
    assert_eq!(app.steers().len(), 2);
}

#[test]
fn pending_words_follow_the_first_waiting_action_until_its_answer_including_retries() {
    for (press, words) in [
        (Press::Skip, "Skipping…"), (Press::Back, "Going back…"), (Press::Pause, "Pausing…"), (Press::Play, "Playing…"), (Press::Move { entry: id("Echo"), after: None }, "Moving…"),
        (Press::Remove(id("Dawn")), "Removing…"), (Press::Jump(id("Dawn")), "Playing…"), (Press::Clear, "Clearing…"), (Press::Shuffle(true), "Working…"), (Press::Repeat(Repeat::One), "Working…"),
        (Press::Seek { song: id("Tune"), to_ms: 20_000 }, "Working…"),
    ] {
        let mut app = App::steering();
        app.press(press.clone());
        assert_eq!(app.working(), words);
        app.pass(GAP);
        app.outcome(1, if press == Press::Clear { Outcome::Cleared } else { Outcome::Done });
        assert_eq!(app.working(), "");
    }
    let mut app = App::steering().searched(&["Acre"]);
    app.add("Acre");
    app.press(Press::Skip);
    assert_eq!(app.working(), "Skipping…", "behind an Add too");
    app.view(View { steer: false, ..shared(3) });
    assert_eq!(app.working(), "", "and gone with the permission");
    let mut app = App::steering();
    app.press(Press::Skip);
    app.pass(GAP);
    app.outcome(1, Outcome::Busy);
    app.press(Press::Pause);
    app.answered(12_000);
    assert_eq!((app.working().as_str(), app.steers().len()), ("Skipping…", 2));
    app.outcome(2, Outcome::Already);
    assert_eq!((app.said().as_str(), app.working().as_str()), ("Already skipped.", "Pausing…"));
}

#[test]
fn a_missed_beat_leaves_every_control_in_place_and_grey() {
    let mut app = App::steering_in(View { more: 7, later: queue([mine("Bent Reed")]), ..shared(2) }).searched(&["Glass Hill"]);
    let before = app.jam();
    app.pass(4_500);
    let jam = app.jam();
    assert_eq!(jam.line, Line::Reconnecting);
    let all = |can: Controls| [can.play_pause, can.skip, can.back, can.seek, can.shuffle, can.repeat, can.clear, can.rows, can.add, can.next];
    assert_eq!((all(before.controls), all(jam.controls)), ([Can::Yes; 10], [Can::Grey; 10]));
    assert_eq!([jam.queue[2].take_back, jam.later[0].take_back], [Can::Grey; 2]);
    for press in [
        Press::Pause, Press::Skip, Press::Seek { song: id("Tune"), to_ms: 5 }, Press::Shuffle(true), Press::Remove(id("Dawn")), Press::TakeBack(id("Dawn")), Press::Clear, Press::Add(handle("Glass Hill"), When::Next),
        Press::Add(handle("Glass Hill"), When::Later), Press::Choose(handle("Glass Hill")),
    ] {
        app.press(press);
        assert_eq!(app.said(), "Reconnecting…");
    }
    app.told(beat());
    assert_eq!((app.said().as_str(), all(app.controls())), ("", [Can::Yes; 10]));
    assert_eq!((app.acts().len(), app.adds().len(), app.withdraws().len()), (0, 0, 0));
}

#[test]
fn across_a_lost_line_nothing_is_steered_until_the_new_view_arrives() {
    let mut app = App::steering_in(station(2));
    app.closed();
    assert_eq!((app.controls().play_pause, app.controls().clear), (Can::Grey, Can::Hidden));
    app.next_line(2_000);
    app.welcomed(welcome("p2", "Sam"));
    assert_eq!((app.jam().line, app.controls().play_pause), (Line::Steady, Can::Grey));
    app.press(Press::Play);
    app.view(View { steer: false, ..station(3) });
    assert_eq!(app.acts().len(), 0);
}

#[test]
fn while_the_music_is_changing_there_is_nothing_to_play_or_skip_and_the_queue_stands() {
    let mut app = App::steering();
    app.view(View { state: State::Changing, open: false, now: None, ..shared(3) });
    let can = app.controls();
    assert_eq!([can.play_pause, can.skip, can.back, can.seek], [Can::Grey; 4]);
    assert_eq!([can.shuffle, can.repeat, can.clear, can.rows, can.add, can.next], [Can::Yes; 6]);
}

#[test]
fn while_the_host_is_away_nothing_can_be_pressed_and_it_is_said_why() {
    let mut app = App::steering().searched(&["Fir"]);
    app.view(View { state: State::HostAway, open: false, now: None, ..shared(3) });
    let jam = app.jam();
    assert_eq!((jam.line, jam.strip.as_str(), jam.instead.as_str()), (Line::HostAway, "Waiting for the host…", "Waiting for the host…"));
    let can = jam.controls;
    assert_eq!([can.play_pause, can.skip, can.back, can.seek, can.shuffle, can.repeat, can.clear, can.rows, can.add, can.next, jam.queue[2].take_back], [Can::Grey; 11]);
    for press in [Press::Play, Press::Skip, Press::Jump(id("Dawn")), Press::Clear, Press::TakeBack(id("Dawn")), Press::Add(handle("Fir"), When::Later), Press::Choose(handle("Fir"))] {
        app.press(press);
        assert_eq!(app.said(), "The host is away. Try again when they're back.");
    }
    assert_eq!((app.acts().len(), app.adds().len(), app.withdraws().len()), (0, 0, 0));
}

// ----- Clear ---------------------------------------------------------------------------------

#[test]
fn clear_names_the_view_it_was_confirmed_on_and_waits_for_the_next() {
    let mut app = App::steering_in(View { more: 37, later: queue([mine("Willow")]), ..shared(2) });
    app.view(with_queue(3, order().into_iter().chain([mine("New")])));
    app.press(Press::Clear);
    app.view(with_queue(4, order()));
    app.pass(3 * GAP);
    assert_eq!((app.steers(), app.jam().queue.len()), (vec![sent(1, 13, clear())], 4));
    app.view(with_queue(5, [mine("After")]));
    app.outcome(1, Outcome::Cleared);
    assert_eq!((app.said().as_str(), app.jam().queue.len()), ("Queue cleared.", 1));
    app.view(with_queue(6, []));
    assert_eq!(app.controls().clear, Can::Hidden, "nothing is left to clear");
}

#[test]
fn a_result_before_the_view_never_announces_a_cleared_queue_early() {
    let mut app = App::steering().quiet();
    app.press(Press::Clear);
    app.pass(GAP);
    app.outcome(1, Outcome::Cleared);
    assert_eq!((app.said().as_str(), app.jam().queue.len()), ("", 4));
    app.view(with_queue(3, []));
    assert_eq!(app.said(), "Queue cleared.");
}

#[test]
fn a_refused_clear_is_never_retried() {
    for (why, words) in [(Outcome::Changed, CHANGED), (Outcome::TooFast, CLEARS), (Outcome::Busy, FAILED)] {
        let mut app = App::steering();
        app.press(Press::Clear);
        app.pass(GAP);
        app.outcome(1, why);
        assert_eq!(app.said(), words);
        app.answered(60_000);
        assert_eq!((app.acts(), app.controls().clear), (vec![clear()], Can::Yes));
    }
}

#[test]
fn why_a_clear_was_refused_stays_to_be_read_when_the_change_pressed_after_it_is_done() {
    let mut app = App::steering();
    app.press(Press::Clear);
    app.pass(GAP);
    app.press(Press::Shuffle(true));
    app.outcome(1, Outcome::TooFast);
    app.pass(GAP);
    assert_eq!(app.acts(), [clear(), Act::Shuffle(Switch { on: true })]);
    app.outcome(2, Outcome::Done);
    assert_eq!(app.said(), CLEARS);
}

#[test]
fn unheard_clear_is_dropped_on_return_whether_numbered_unsent_or_behind_another_change() {
    for when in ["numbered", "unsent", "queued"] {
        let mut app = App::steering();
        if when == "queued" {
            app.press(Press::Skip);
        }
        app.press(Press::Clear);
        if when != "unsent" {
            app.pass(GAP);
        }
        let clears = |app: &App| app.steers().iter().filter(|steer| steer.r#do == clear()).count();
        let before = clears(&app);
        assert_eq!(before, usize::from(when == "numbered"));
        app.back("p2", if when == "queued" { 2 } else { 1 });
        app.view(shared(3));
        app.pass(3 * GAP);
        assert_eq!((app.said().as_str(), clears(&app)), (FAILED, before), "{when}");
        if when == "queued" {
            app.outcome(1, Outcome::Skipped);
        }
        app.press(Press::Pause);
        app.pass(2 * GAP);
        assert_eq!(app.steers().last().unwrap(), &sent(if when == "queued" { 2 } else { 1 }, 13, Act::Pause(on("Tune"))));
    }
    // One above the welcome's next number is unheard too.
    let mut app = App::steering();
    app.press(Press::Skip);
    app.pass(GAP);
    app.outcome(1, Outcome::Already);
    app.press(Press::Clear);
    app.pass(GAP);
    assert_eq!(app.steers()[1].n, 2);
    app.back("p2", 1);
    app.view(shared(3));
    app.answered(12_000);
    assert_eq!((app.reads().len(), app.steers().len(), app.working().as_str()), (0, 2, ""));
}

#[test]
fn a_clear_heard_before_the_line_dropped_is_read_back_exactly_once_and_never_sent_again() {
    let mut app = App::steering();
    app.press(Press::Clear);
    app.pass(GAP);
    app.back("p2", 2);
    app.view(with_queue(3, []));
    app.pass(3 * GAP);
    assert_eq!((app.reads(), app.steers().len()), (vec![Some(1)], 1));
    app.told(ToGuest::Pending(guest::Number { n: 1 }));
    app.answered(3_000);
    assert_eq!((app.working().as_str(), app.steers().len(), app.said().as_str()), ("Clearing…", 1, "Connected again."));
    app.outcome(1, Outcome::Cleared);
    assert_eq!((app.said().as_str(), app.working().as_str()), ("Queue cleared.", ""));
    // Its answer too old to be had: the same uncertainty as of an add.
    let mut app = App::steering();
    app.press(Press::Clear);
    app.pass(GAP);
    app.hide();
    app.closed();
    app.sleep(180_000);
    app.look();
    app.next_line(2_000);
    app.welcomed(Welcome { next: 2, ..welcome("p2", "Sam") });
    app.view(shared(3));
    app.pass(3 * GAP);
    assert_eq!((app.reads(), app.said().as_str()), (vec![Some(1)], "Connected again."));
    app.told(no(Why::ReadAgain, Some(1)));
    assert_eq!((app.said().as_str(), app.working().as_str()), (UNKNOWN, ""));
    app.answered(12_000);
    assert_eq!((app.steers().len(), app.reads()), (1, vec![Some(1), None]));
}

#[test]
fn a_hidden_welcome_speaks_no_steering_words_and_waits_for_a_visible_return_to_settle_clear() {
    for next in [1, 2] {
        let mut app = App::steering();
        app.press(Press::Clear);
        app.pass(GAP);
        app.closed();
        app.next_line(2_000);
        app.opened();
        app.hide();
        app.welcomed(Welcome { next, ..welcome("p2", "Sam") });
        assert_eq!((app.line().closes, app.on_line().len()), (1, 1));
        app.pass(180_000);
        assert_eq!(app.sockets.len(), 2);
        app.look();
        app.next_line(2_000);
        app.welcomed(Welcome { next, ..welcome("p3", "Sam") });
        app.view(shared(3));
        app.pass(4 * GAP);
        assert_eq!((app.steers().len(), app.reads()), (1, if next == 2 { vec![Some(1)] } else { vec![] }));
        if next == 1 {
            assert_eq!(app.said(), FAILED);
        }
    }
}

#[test]
fn a_clear_not_yet_sent_never_outlives_a_hide_or_half_a_minute() {
    // A suspended phone waking on the same socket retires it without a number.
    let mut app = App::steering();
    app.press(Press::Clear);
    app.hide();
    app.sleep(180_000);
    app.look();
    app.pass(GAP);
    assert_eq!((app.sockets.len(), app.steers().len(), app.said().as_str(), app.working().as_str()), (1, 0, FAILED, ""));
    app.press(Press::Skip);
    assert_eq!(app.acts(), [Act::Skip(on("Tune"))]);
    // Even a brief hide, behind another action; and the steer after it goes.
    let mut app = App::steering();
    app.press(Press::Skip);
    app.press(Press::Clear);
    app.press(Press::Pause);
    app.hide();
    app.look();
    app.pass(GAP);
    app.outcome(1, Outcome::Skipped);
    assert_eq!(app.acts(), [Act::Skip(on("Tune")), Act::Pause(on("Tune"))]);
    assert_eq!(app.said(), FAILED);
    // With neither a hide nor a loss: thirty seconds are not too long, and more are.
    for (delay, goes) in [(GAP, true), (30_000, true), (30_001, false)] {
        let mut app = App::steering();
        app.press(Press::Clear);
        app.pass(GAP - 1);
        assert!(app.steers().is_empty());
        app.sleep(delay - GAP + 1);
        app.pass(0);
        assert_eq!(app.steers(), if goes { vec![sent(1, 12, clear())] } else { vec![] }, "{delay}");
        assert_eq!(app.said() == FAILED, !goes);
    }
}

#[test]
fn reading_back_a_successful_earlier_steer_keeps_the_retired_clear_notice_for_its_ordinary_time() {
    let mut app = App::steering();
    app.press(Press::Skip);
    app.press(Press::Clear);
    app.pass(GAP);
    app.back("p2", 2);
    app.view(shared(3));
    app.pass(3 * GAP);
    assert_eq!((app.reads(), app.said().as_str()), (vec![Some(1)], FAILED));
    app.outcome(1, Outcome::Skipped);
    app.answered(8_000);
    assert_eq!(app.said(), FAILED);
    app.answered(200);
    assert_eq!((app.said().as_str(), app.steers().len()), ("", 1));
}

// ----- What is shown -------------------------------------------------------------------------

#[test]
fn one_queue_shows_the_first_hundred_and_later_requests_counting_only_guests_songs() {
    let mut first: Vec<Entry> = (0..100).map(|n| host_song(&format!("Wren {n}"))).collect();
    (first[3], first[4]) = (pick("Snow", 2), mine("Glow"));
    let mut app = App::steering_in(View { more: 37, later: queue(["A", "B", "C", "D"].map(mine)), ..with_queue(2, first.clone()) }).searched(&["Frost"]);
    let jam = app.jam();
    assert_eq!((jam.queue.len(), jam.more, jam.later.len()), (100, 37, 4));
    assert!(jam.queue[0].by.is_none() && jam.queue[3].by == Some(By::Guest(Name { start: "Ann".into(), number: String::new() })) && jam.queue[4].by == Some(By::You));
    assert!(jam.room.contains("most at once"));
    app.press(Press::Add(handle("Frost"), When::Next));
    app.press(Press::TakeBack(id("C")));
    app.pass(2 * GAP);
    assert_eq!((app.adds().len(), app.withdraws()), (0, vec![TakeBack { n: 1, run: run("r"), generation: 1, pick: id("C") }]));
    app.view(with_queue(3, first));
    let jam = app.jam();
    assert_eq!((jam.more, jam.later.len(), jam.room.as_str()), (0, 0, "1 of your 5 songs waiting."));
}

#[test]
fn a_name_is_marked_by_a_place_no_guest_has_and_its_number_is_never_part_of_what_is_cut() {
    let mut app = App::joined();
    let named = |n: u64, name: &str| guest::Person { participant: n, name: label(name) };
    let long = "A very long name in (2)";
    let people = vec![named(1, "Sam"), named(2, long), named(3, "Sam · you"), named(4, "(3)")];
    let by = |title: &str, by: u64, name: Option<&str>| Entry { by: Some(by), name: name.map(label), ..host_song(title) };
    let entries = [by("One", 1, Some("Sam")), by("Two", 2, Some(long)), by("Three", 9, None), host_song("Four")];
    app.view(View { people: Upto::new(people).unwrap(), here: 4, now: Some(Now { by: Some(1), name: Some(label("Sam")), ..song("Tune") }), state: State::Playing, queue: queue(entries), ..view(2) });
    let jam = app.jam();
    let name = |start: &str, number: &str| Name { start: start.into(), number: number.into() };
    assert!(jam.people == [Person::Host, Person::You(name("Sam", "")), Person::Guest(name("A very long name in", " (2)")), Person::Guest(name("Sam · you", "")), Person::Guest(name("(3)", ""))]);
    let marks: Vec<Option<By>> = jam.queue.iter().map(|row| row.by.clone()).collect();
    assert!(marks == [Some(By::You), Some(By::Guest(name("A very long name in", " (2)"))), Some(By::Gone), None]);
    assert!(jam.song.unwrap().by == Some(By::You));
    assert_eq!((jam.strip.as_str(), long), ("In a Jam · 5 people here", name("A very long name in", " (2)").whole().as_str()));
}

/// The server lets none through, and one that did would be a message that cannot be read.
#[test]
fn nothing_in_a_name_or_a_title_turns_the_words_round_it() {
    for turns in ['\u{202e}', '\u{2066}', '\u{200f}', '\u{61c}', '\u{2028}', '\u{7}', '\n'] {
        let wire = ToGuest::View(View { now: Some(song("Tune")), state: State::Playing, ..view(2) }).encode().unwrap();
        let text = String::from_utf8(wire.bytes().to_vec()).unwrap().replace("Tune", &format!("Tu\\u{:04x}ne", turns as u32));
        let mut app = App::joined();
        app.hears(0, Heard::Message(text.as_bytes()));
        assert_eq!(app.shown().ended.map(|ended| ended.why), Some(End::Unreadable), "{turns:?}");
    }
    // Text of any direction stays as it was typed.
    let mut app = App::new();
    app.join("שיר");
    app.welcomed(welcome("p1", "שיר (2)"));
    app.view(view(1));
    assert_eq!(app.said(), "You're in as שיר (2).");
}

#[test]
fn each_state_has_its_words_and_silence_says_what_is_waited_for() {
    let mut app = App::joined();
    for (n, state, words) in [(2, State::Waiting, "Waiting for the first song"), (3, State::Changing, "Changing music…"), (4, State::Radio, STATION), (5, State::HostAway, "Waiting for the host…")] {
        app.view(View { state, ..view(n) });
        assert_eq!((app.jam().instead.as_str(), app.jam().song.is_none()), (words, true));
    }
    app.view(View { now: Some(Now { sounding: false, ..song("Tune") }), ..playing(9) });
    assert_eq!((app.jam().instead.as_str(), app.controls().sounding), ("", false));
    app.answered(5_000);
    assert_eq!(app.position(), 10_000, "paused it stands still");
    // An older state, come late, changes nothing.
    app.view(View { state: State::Radio, ..view(8) });
    assert!(app.jam().song.is_some());
}

#[test]
fn the_picture_is_shown_for_its_own_song_and_for_no_other() {
    let mut app = App::joined();
    let dots: Vec<u8> = (0..Pixels::BYTES).map(|at| (at * 7 % 256) as u8).collect();
    let pixels = Pixels::new(&dots.clone().try_into().unwrap());
    app.view(playing(2));
    assert!(app.jam().song.unwrap().picture.is_none());
    app.told(ToGuest::Cover(guest::Cover { song: id("Tune"), pixels: pixels.clone() }));
    let picture = app.jam().song.unwrap().picture.unwrap();
    assert_eq!(&picture[..], &dots[..]);
    app.view(playing(3));
    assert!(Arc::ptr_eq(&picture, &app.jam().song.unwrap().picture.unwrap()));
    app.view(View { now: Some(song("Rain")), ..playing(4) });
    assert!(app.jam().song.unwrap().picture.is_none());
}

/// So that an app need paint nothing while nothing has changed.
#[test]
fn what_is_shown_is_the_same_from_one_second_to_the_next() {
    let mut app = App::steering();
    app.answered(10_000);
    let before = app.shown();
    app.answered(20_000);
    assert!(app.shown() == before);
}
