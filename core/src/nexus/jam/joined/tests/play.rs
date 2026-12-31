//! The apps' own, which no page has: Play now, and a song of one's own library looked for in the
//! host's.

use super::*;

const UP_NEXT: &str = "It's up next: it couldn't be started straight away.";
const FIVE: &str = "You have 5 songs waiting, the most at once. Take one back, or wait until one has played.";
const UNKNOWN: &str = "The host's player didn't say whether that was done. Look at the list before you try again.";

/// One's own `title` in front of what waited.
fn with(n: u64, title: &str) -> View {
    View { queue: queue([mine(title)].into_iter().chain(order())), ..shared(n) }
}

fn holding(n: u64, entries: impl IntoIterator<Item = Entry>) -> View {
    View { queue: queue(entries), ..shared(n) }
}

fn five() -> Vec<Entry> {
    ["a", "b", "c", "d", "e"].map(mine).to_vec()
}

fn tap(app: &mut App, title: &str) {
    app.press(Press::Choose(handle(title)));
}

fn tapped(titles: &[&str]) -> App {
    let mut app = App::steering().searched(titles);
    tap(&mut app, titles[0]);
    app.pass(GAP);
    app
}

/// "One" was tapped, added, and asked to play: its jump is out.
fn jumping() -> App {
    let mut app = tapped(&["One"]);
    app.view(with(3, "One"));
    app.outcome(1, Outcome::Added);
    app.pass(GAP);
    assert_eq!(app.steers(), [sent(2, 13, jump("One"))]);
    app
}

fn own(app: &mut App, title: &str, artist: &str, when: When) {
    app.press(Press::Own { title: title.into(), artist: artist.into(), when });
    app.pass(GAP);
}

fn looked(app: &App) -> Option<Looked> {
    app.jam().own.map(|own| own.is)
}

// ----- Play now ------------------------------------------------------------------------------

#[test]
fn play_now_is_added_next_and_then_jumped_to_as_one() {
    let mut app = tapped(&["One", "Two"]);
    assert_eq!(app.adds(), [Add { n: 1, run: run("r"), generation: 1, handle: handle("One"), next: true }]);
    assert_eq!((app.working().as_str(), app.stands()[0]), ("Playing…", Stands::Adding));
    app.view(with(3, "One"));
    assert_eq!(app.steers(), [], "not before the answer");
    app.outcome(1, Outcome::Added);
    assert_eq!((app.working().as_str(), app.said().as_str()), ("Playing…", ""));
    app.pass(GAP);
    assert_eq!(app.steers(), [sent(2, 13, jump("One"))]);
    app.view(View { now: Some(Now { by: Some(1), name: Some(label("Sam")), ..song("One") }), ..shared(4) });
    app.outcome(2, Outcome::Done);
    assert_eq!((app.working().as_str(), app.said().as_str(), app.stands()[0]), ("", "", Stands::Ready));
    app.answered(30_000);
    assert_eq!((app.adds().len(), app.steers().len()), (1, 1));
    // The menu's Play now is the same.
    let mut app = App::steering().searched(&["One"]);
    app.press(Press::Add(handle("One"), When::Now));
    app.pass(GAP);
    app.view(with(3, "One"));
    app.outcome(1, Outcome::Added);
    assert_eq!(app.acts(), [jump("One")]);
}

#[test]
fn the_new_entry_is_known_by_being_ones_own_and_new_and_not_by_its_title() {
    let mut app = App::steering().searched(&["One"]);
    app.view(holding(3, [mine("Old")]));
    tap(&mut app, "One");
    app.pass(GAP);
    // A long view cuts titles; and somebody else's came in that moment.
    let ours = Entry { title: Text::new("On"), entry: id("cut"), ..mine("One") };
    app.view(holding(4, [pick("One", 2), ours, mine("Old")]));
    app.outcome(1, Outcome::Added);
    assert_eq!(app.acts(), [jump("cut")]);
}

#[test]
fn one_that_has_begun_by_itself_is_not_jumped_to_and_one_that_is_nowhere_is_only_said_to_be_added() {
    let mut app = App::steering_in(View { state: State::Waiting, now: None, queue: Upto::none(), ..shared(2) }).searched(&["One"]);
    tap(&mut app, "One");
    app.pass(GAP);
    app.view(View { now: Some(Now { by: Some(1), ..song("One") }), ..holding(3, []) });
    app.outcome(1, Outcome::Added);
    assert_eq!((app.acts().len(), app.said().as_str(), app.working().as_str()), (0, "", ""));
    let mut app = tapped(&["One"]);
    app.view(shared(3));
    app.outcome(1, Outcome::Added);
    assert_eq!((app.acts().len(), app.said().as_str()), (0, "Added: One"));
}

#[test]
fn a_silent_host_starts_with_it() {
    let waits = |n, entries: Vec<Entry>| View { state: State::Waiting, now: None, ..holding(n, entries) };
    let mut app = App::steering_in(waits(2, vec![])).searched(&["One"]);
    tap(&mut app, "One");
    app.pass(GAP);
    app.view(waits(3, vec![mine("One")]));
    app.outcome(1, Outcome::Added);
    assert_eq!(app.acts(), [jump("One")]);
}

#[test]
fn a_song_that_waits_already_is_jumped_to_whoever_added_it() {
    let mut app = tapped(&["Cloud"]);
    app.outcome(1, Outcome::AlreadyWaiting);
    app.pass(GAP);
    assert_eq!(app.steers(), [sent(2, 12, jump("Cloud"))]);
    app.outcome(2, Outcome::Done);
    assert_eq!(app.working(), "");
    // Further down; and not where only the title is the same.
    let mut app = tapped(&["Lark"]);
    let by_another = Entry { artist: Text::new("Others"), entry: id("not it"), ..pick("Lark", 2) };
    app.view(View { more: 9, later: queue([pick("Lark", 2)]), ..holding(3, [by_another]) });
    app.outcome(1, Outcome::AlreadyWaiting);
    assert_eq!(app.acts(), [jump("Lark")]);
    // In none that is shown: said, and nothing more.
    let mut app = tapped(&["One"]);
    app.outcome(1, Outcome::AlreadyWaiting);
    assert_eq!((app.said().as_str(), app.acts().len()), ("That song is already waiting to play.", 0));
    let mut app = tapped(&["Tune"]);
    app.outcome(1, Outcome::Playing);
    assert_eq!((app.said().as_str(), app.acts().len()), ("That song has already begun.", 0));
    // Refused, it is an ordinary refusal: it is not "up next".
    let mut app = tapped(&["Cloud"]);
    app.outcome(1, Outcome::AlreadyWaiting);
    app.pass(GAP);
    app.outcome(2, Outcome::HostAway);
    assert_eq!(app.said(), "The host is away. Try again when they're back.");
}

#[test]
fn a_title_the_view_has_cut_is_known_by_what_is_left_of_it() {
    // Two bytes to a letter, so that a hundred of them are too much for one view.
    let long = |n: usize| Text::new(&format!("{n:02} {}", "очень длинное название ".repeat(6))).as_str().to_owned();
    let titles: Vec<String> = (0..100).map(long).collect();
    let entries = titles.iter().map(|title| Entry { artist: Text::new(&title[3..]), entry: id(&title[..2]), ..pick(title, 2) });
    let mut cut = holding(3, entries);
    cut = cut.fitted();
    assert!(cut.queue[42].title.as_str().len() < titles[42].len(), "this view is cut");
    let entry = cut.queue[42].entry;
    let mut app = App::steering();
    app.view(cut);
    app.enter("long");
    app.pass(GAP);
    app.told(matches(FIRST, &[(titles[42].as_str(), &titles[42][3..])]));
    app.press(Press::Choose(app.jam().find.results[0].handle));
    app.pass(GAP);
    app.outcome(1, Outcome::AlreadyWaiting);
    assert_eq!(app.acts(), [Act::Jump(OnEntry { entry })]);
    // In a short view nothing was cut: a title that only begins the same is another song.
    let mut app = tapped(&["Cloudless"]);
    app.outcome(1, Outcome::AlreadyWaiting);
    assert_eq!(app.acts(), []);
}

#[test]
fn with_as_many_waiting_as_one_may_have_a_song_among_them_plays_and_any_other_is_refused_unsent() {
    let mut app = App::steering().searched(&["c", "Six", "Cloud"]);
    app.view(holding(3, five().into_iter().chain([pick("Cloud", 2)])));
    tap(&mut app, "Six");
    assert_eq!(app.said(), FIVE);
    tap(&mut app, "c");
    app.pass(GAP);
    assert_eq!(app.steers(), [sent(1, 13, jump("c"))]);
    app.outcome(1, Outcome::Done);
    tap(&mut app, "Cloud");
    assert_eq!((app.acts(), app.adds().len()), (vec![jump("c"), jump("Cloud")], 0));
    // The server's word for it, with the number it gave in its welcome.
    let mut app = tapped(&["Six"]);
    app.outcome(1, Outcome::FiveWaiting);
    assert_eq!((app.said().as_str(), app.acts().len()), (FIVE, 0));
    let mut app = tapped(&["Cloud"]);
    app.outcome(1, Outcome::FiveWaiting);
    assert_eq!(app.acts(), [jump("Cloud")]);
    // The whole list full.
    let mut app = App::steering().searched(&["Six", "x7"]);
    app.view(holding(3, (0..40).map(|n| pick(&format!("x{n}"), 2))));
    tap(&mut app, "Six");
    assert_eq!(app.said(), "The list is full: 40 songs are waiting. Wait until one has played.");
    tap(&mut app, "x7");
    assert_eq!((app.acts(), app.adds().len()), (vec![jump("x7")], 0));
}

#[test]
fn in_a_station_or_where_the_host_chooses_a_tap_adds_and_no_more() {
    for view in [View { state: State::Radio, now: None, queue: Upto::none(), ..shared(2) }, View { steer: false, ..shared(2) }] {
        let mut app = App::steering_in(view).searched(&["One"]);
        tap(&mut app, "One");
        app.pass(GAP);
        assert_eq!((app.adds()[0].next, app.working().as_str()), (false, ""));
        app.outcome(1, Outcome::Added);
        assert_eq!((app.said().as_str(), app.acts().len()), ("Added: One", 0));
    }
}

#[test]
fn an_unknown_add_ends_it_and_what_comes_late_never_starts_a_song() {
    let mut app = tapped(&["One"]);
    app.outcome(1, Outcome::Unknown);
    assert_eq!((app.said().as_str(), app.working().as_str(), app.stands()[0]), (UNKNOWN, "", Stands::Ready));
    app.answered(20_000);
    app.view(with(3, "One"));
    app.outcome(1, Outcome::Added);
    app.answered(20_000);
    assert_eq!((app.steers().len(), app.stands()[0]), (0, Stands::Added));
}

#[test]
fn every_other_refusal_of_the_add_has_its_words_and_no_jump() {
    for outcome in [Outcome::Unavailable, Outcome::SearchAgain, Outcome::HostAway, Outcome::NotAllowed, Outcome::Radio, Outcome::Full] {
        let mut app = tapped(&["One"]);
        app.outcome(1, outcome);
        assert_eq!(app.said(), words::outcome(outcome));
        app.answered(60_000);
        assert_eq!((app.steers().len(), app.adds().len(), app.working().as_str()), (0, 1, ""), "{outcome:?}");
    }
    // One the host was too busy for is made again, and is still a Play now.
    for why in [Outcome::Busy, Outcome::Changed, Outcome::TooFast] {
        let mut app = tapped(&["One"]);
        app.outcome(1, why);
        assert_eq!(app.working(), "Playing…");
        app.answered(7_000);
        assert_eq!(app.adds()[1], Add { n: 2, ..app.adds()[0].clone() });
        app.view(with(3, "One"));
        app.outcome(2, Outcome::Added);
        assert_eq!(app.acts(), [jump("One")], "{why:?}");
    }
}

#[test]
fn a_jump_refused_leaves_the_song_next_and_says_so() {
    for why in [Outcome::HostAway, Outcome::NotAllowed, Outcome::Radio, Outcome::Already] {
        let mut app = jumping();
        app.outcome(2, why);
        assert_eq!((app.said().as_str(), app.working().as_str(), app.stands()[0]), (UP_NEXT, "", Stands::Added), "{why:?}");
        app.answered(60_000);
        assert_eq!(app.steers().len(), 1);
    }
    // Asked for a few times while the host is busy, and then the same.
    for why in [Outcome::Busy, Outcome::Changed, Outcome::TooFast] {
        let mut app = jumping();
        app.outcome(2, why);
        app.answered_by(60_000, |said, _| if let FromGuest::Steer(it) = said { vec![answer(it.n, why)] } else { Vec::new() });
        assert_eq!((app.steers().len(), app.stands()[0], app.working().as_str()), (5, Stands::Added, ""), "{why:?}");
    }
    // What is truer than "up next" is said instead.
    for why in [Outcome::Gone, Outcome::Playing, Outcome::Unknown] {
        let mut app = jumping();
        app.outcome(2, why);
        assert_eq!(app.said(), words::outcome(why));
    }
    // It began by itself meanwhile: nothing need be said.
    for why in [Outcome::Already, Outcome::HostAway] {
        let mut app = jumping();
        app.view(View { now: Some(Now { by: Some(1), name: Some(label("Sam")), ..song("One") }), ..shared(4) });
        app.outcome(2, why);
        assert_eq!((app.said().as_str(), app.working().as_str()), ("", ""), "{why:?}");
    }
    // Tapped again it is jumped to: it waits already.
    let mut app = jumping();
    app.outcome(2, Outcome::HostAway);
    tap(&mut app, "One");
    app.pass(2 * GAP);
    assert_eq!((app.steers().len(), app.steers()[1].r#do.clone(), app.adds().len()), (2, jump("One"), 1));
}

/// The add of a Play now and its jump are answered apart, and each has its own words.
#[test]
fn a_jump_that_cannot_be_done_says_nothing_was_changed_only_where_nothing_was() {
    // It waited already: the jump is all there was.
    let mut app = tapped(&["Cloud"]);
    app.outcome(1, Outcome::AlreadyWaiting);
    app.pass(GAP);
    app.outcome(2, Outcome::Unavailable);
    assert_eq!(app.said(), "That can't be played just now. Nothing was changed.");
    // It was added for this, and is up next.
    let mut app = jumping();
    app.outcome(2, Outcome::Unavailable);
    assert_eq!((app.said().as_str(), app.stands()[0]), (UP_NEXT, Stands::Added));
}

/// Half a minute after the tap the host's song is not cut off any more, however busy the host was:
/// with the add, or with the jump.
#[test]
fn a_play_now_is_for_the_moment_it_was_tapped_in() {
    const HALF: Time = 30_000;
    let slow = |seconds: Time| {
        let mut app = tapped(&["One"]);
        app.answered(seconds * 1_000);
        app.view(with(3, "One"));
        app.outcome(1, Outcome::Added);
        app
    };
    assert_eq!(slow(28).acts(), [jump("One")]);
    let mut app = slow(31);
    assert_eq!((app.acts().len(), app.said().as_str(), app.stands()[0]), (0, UP_NEXT, Stands::Added));
    // Of one that waits already it is only said that it does.
    let mut app = tapped(&["Cloud"]);
    app.answered(31_000);
    app.outcome(1, Outcome::AlreadyWaiting);
    assert_eq!((app.acts().len(), app.said().as_str()), (0, "That song is already waiting to play."));
    // The jump has the tap's time, and not its own: tried again as long as it may be, and no longer.
    let mut app = tapped(&["One"]);
    let tapped_at = app.now;
    app.answered(20_000);
    app.view(with(3, "One"));
    app.outcome(1, Outcome::Added);
    app.answered_by(60_000, |said, now| {
        let FromGuest::Steer(it) = said else { return Vec::new() };
        assert!(now - tapped_at <= HALF, "{}", now - tapped_at);
        vec![answer(it.n, Outcome::Busy)]
    });
    assert!(app.steers().len() > 1, "{:?}", app.steers());
    assert_eq!(app.working(), "");
    // Nor does it go late for having waited its turn behind another press.
    let mut app = App::steering().searched(&["One"]);
    app.press(Press::Skip);
    app.pass(GAP);
    tap(&mut app, "c");
    tap(&mut app, "One");
    app.answered(31_000);
    app.outcome(1, Outcome::Skipped);
    app.pass(GAP);
    app.view(with(3, "One"));
    app.outcome(2, Outcome::Added);
    assert_eq!((app.acts().len(), app.said().as_str()), (1, UP_NEXT), "the skip and no more");
    // A row that was tapped is as patient as every other press.
    let mut app = App::steering();
    app.press(Press::Jump(id("Cloud")));
    app.answered_by(90_000, |said, _| if let FromGuest::Steer(it) = said { vec![answer(it.n, Outcome::Busy)] } else { Vec::new() });
    assert_eq!(app.steers().len(), 6);
}

/// On the half minute itself it still goes, and a millisecond past it no more: when the add is
/// answered, and when the jump has waited its turn after another frame.
#[test]
fn the_half_minute_of_a_play_now_ends_just_past_it() {
    for (late, goes) in [(0, true), (1, false)] {
        for waits in [0, GAP] {
            let mut app = App::steering().searched(&["One"]);
            let tapped_at = app.now;
            tap(&mut app, "One");
            app.answered(30_000 - waits);
            app.pass(late);
            if waits > 0 {
                app.enter("again");
                app.pass(0);
            }
            assert_eq!(app.now - tapped_at, 30_000 - waits + late);
            app.view(with(3, "One"));
            app.outcome(1, Outcome::Added);
            assert!(waits == 0 || app.steers().is_empty(), "it keeps its distance");
            app.pass(waits);
            assert_eq!(app.steers().len(), usize::from(goes), "{late} ms past it, having waited {waits}");
            assert_eq!(app.acts().len(), usize::from(goes), "nor afterwards");
        }
    }
}

#[test]
fn steering_switched_off_in_the_middle_stops_it_where_it_is() {
    // Before the add has gone.
    let mut app = App::steering().searched(&["One"]);
    app.press(Press::Pause);
    app.pass(GAP);
    tap(&mut app, "One");
    app.view(View { steer: false, ..shared(3) });
    app.pass(2 * GAP);
    app.outcome(1, Outcome::Done);
    app.answered(10_000);
    assert_eq!((app.adds().len(), app.steers().len(), app.stands()[0]), (0, 1, Stands::Ready));
    // Between the add and the jump: it stays next.
    let mut app = tapped(&["One"]);
    app.view(View { steer: false, ..with(3, "One") });
    app.outcome(1, Outcome::Added);
    assert_eq!((app.acts().len(), app.said().as_str(), app.working().as_str()), (0, UP_NEXT, ""));
    // And a station put on.
    let mut app = tapped(&["One"]);
    app.view(View { state: State::Radio, now: None, later: queue([mine("One")]), ..holding(3, []) });
    app.outcome(1, Outcome::Added);
    assert_eq!((app.acts().len(), app.said().as_str()), (0, UP_NEXT));
}

/// Sent minutes later it would cut off the host's song.
#[test]
fn the_jump_is_dropped_when_the_line_was_lost_after_the_tap() {
    // The add was never heard: it is made again, next, and not played.
    let mut unheard = tapped(&["One"]);
    unheard.back("p2", 1);
    unheard.view(shared(3));
    unheard.pass(3 * GAP);
    assert_eq!((unheard.adds().len(), unheard.adds()[1].next), (2, true));
    // Or it was, and is asked after.
    let mut heard = tapped(&["One"]);
    heard.back("p2", 2);
    heard.view(shared(3));
    heard.pass(3 * GAP);
    assert_eq!((heard.adds().len(), heard.reads()), (1, vec![Some(1)]));
    for mut app in [unheard, heard] {
        app.view(with(4, "One"));
        app.outcome(1, Outcome::Added);
        assert_eq!((app.said().as_str(), app.stands()[0]), (UP_NEXT, Stands::Added));
        app.answered(60_000);
        assert_eq!(app.steers().len(), 0);
    }
    // Already waiting, it was not put next by this: it is only said to wait.
    let mut app = tapped(&["Cloud"]);
    app.back("p2", 2);
    app.view(shared(3));
    app.outcome(1, Outcome::AlreadyWaiting);
    assert_eq!((app.said().as_str(), app.acts().len()), ("That song is already waiting to play.", 0));
    // The jump itself was out: unheard it is dropped, and heard it is asked after.
    let mut app = jumping();
    app.back("p2", 2);
    app.view(with(4, "One"));
    app.answered(30_000);
    assert_eq!((app.steers().len(), app.reads().len(), app.working().as_str()), (1, 0, ""));
    let mut app = jumping();
    app.back("p2", 2);
    assert_eq!(app.said(), UP_NEXT);
    let mut app = jumping();
    app.back("p2", 3);
    app.view(View { now: Some(song("One")), ..shared(4) });
    app.pass(3 * GAP);
    assert_eq!((app.reads(), app.steers().len()), (vec![Some(2)], 1));
    app.outcome(2, Outcome::Done);
    assert_eq!((app.working().as_str(), app.said() == UP_NEXT), ("", false));
}

/// The jump was heard, and the guest was away when it was refused: it is over, and not asked for
/// again, on return or while nobody looks.
#[test]
fn a_jump_refused_after_the_guest_was_away_is_never_made_again() {
    for why in [Outcome::Busy, Outcome::Changed, Outcome::TooFast] {
        let mut lost = jumping();
        lost.back("p2", 3);
        lost.view(with(4, "One"));
        lost.pass(3 * GAP);
        assert_eq!(lost.reads(), [Some(2)]);
        let mut put_away = jumping();
        put_away.hide();
        let mut and_back = jumping();
        and_back.hide();
        and_back.look();
        for (mut app, at) in [(lost, "lost"), (put_away, "put away"), (and_back, "put away and back")] {
            app.outcome(2, why);
            assert_eq!((app.said().as_str(), app.working().as_str(), app.stands()[0]), (UP_NEXT, "", Stands::Added), "{why:?}, {at}");
            app.answered(20_000);
            app.look();
            app.answered(60_000);
            assert_eq!(app.steers().len(), 1, "{why:?}, {at}");
        }
        // Of one that waited already, "up next" is not said.
        let mut app = tapped(&["Cloud"]);
        app.outcome(1, Outcome::AlreadyWaiting);
        app.pass(GAP);
        app.back("p2", 3);
        app.view(shared(4));
        app.outcome(2, why);
        assert_eq!(app.said(), if why == Outcome::Changed { "The queue changed. Have another look." } else { "That didn't go through. Try again." });
        app.answered(60_000);
        assert_eq!(app.steers().len(), 1);
    }
}

/// With as many waiting as one may have, a Play now of a song of one's own goes straight to the
/// one that waits: and is a Play now all the same.
#[test]
fn a_song_of_ones_own_among_five_waiting_is_not_played_late_either() {
    let pressed = || {
        let mut app = App::steering();
        app.view(holding(3, five()));
        own(&mut app, "c", "Band", When::Now);
        assert_eq!(app.steers(), [sent(1, 13, jump("c"))]);
        app
    };
    // Never heard.
    let mut app = pressed();
    app.back("p2", 1);
    app.view(holding(4, five()));
    app.answered(30_000);
    assert_eq!((app.steers().len(), app.working().as_str()), (1, ""));
    // Heard, and refused after the app was put away.
    let mut app = pressed();
    app.hide();
    app.look();
    app.outcome(1, Outcome::Busy);
    app.answered(30_000);
    assert_eq!(app.steers().len(), 1);
}

/// Two movements of one work, cut to the same few words: neither is played for the other.
#[test]
fn of_two_that_are_cut_alike_neither_is_jumped_to_and_it_is_said_that_the_song_waits() {
    let long = |start: &str, end: &str| Text::new(&format!("{start} {}{end}", "очень длинное название ".repeat(4))).as_str().to_owned();
    let titles: Vec<String> = ["первая часть", "вторая часть"].map(|end| long("симфония", end)).into_iter().chain((2..100).map(|n| long(&format!("{n:02}"), ""))).collect();
    let entries = titles.iter().enumerate().map(|(n, title)| Entry { artist: Text::new(&titles[2]), entry: id(&format!("n{n}")), ..pick(title, if n < 5 { 1 } else { 2 }) });
    let cut = holding(3, entries).fitted();
    assert!(cut.queue[0].title == cut.queue[1].title && titles[0] != titles[1], "the two are cut alike");
    for by_own in [false, true] {
        let mut app = App::steering();
        app.view(cut.clone());
        if by_own {
            own(&mut app, &titles[0], &titles[2], When::Now);
        } else {
            app.enter("long");
            app.pass(GAP);
            app.told(matches(FIRST, &[(titles[0].as_str(), &titles[2])]));
            app.press(Press::Choose(app.jam().find.results[0].handle));
        }
        assert_eq!((app.said().as_str(), app.acts().len(), app.adds().len()), ("That song is already waiting to play.", 0, 0), "{by_own}");
    }
}

#[test]
fn the_jump_is_dropped_when_the_app_was_put_away_after_the_tap() {
    // However short.
    let mut app = tapped(&["One"]);
    app.hide();
    app.look();
    app.view(with(3, "One"));
    app.outcome(1, Outcome::Added);
    assert_eq!((app.said().as_str(), app.acts().len()), (UP_NEXT, 0));
    // Answered, and its jump waiting for its turn on the line.
    let mut app = tapped(&["One"]);
    app.view(with(3, "One"));
    app.told(beat());
    app.enter("else");
    app.outcome(1, Outcome::Added);
    app.hide();
    app.look();
    assert_eq!((app.said().as_str(), app.acts().len(), app.working().as_str()), (UP_NEXT, 0, ""));
    // On its way it cannot be called back, and its answer is its answer.
    let mut app = jumping();
    app.hide();
    app.look();
    app.outcome(2, Outcome::Done);
    assert_eq!((app.said().as_str(), app.working().as_str()), ("", ""));
    // Refused while busy, and hidden before its next try.
    let mut app = jumping();
    app.outcome(2, Outcome::Busy);
    app.hide();
    app.look();
    app.answered(20_000);
    assert_eq!(app.steers().len(), 1);
}

#[test]
fn tapped_twice_it_is_played_once_and_two_songs_go_in_their_order() {
    let mut app = App::steering().searched(&["One", "Two"]);
    tap(&mut app, "One");
    tap(&mut app, "One");
    app.press(Press::Add(handle("One"), When::Later));
    tap(&mut app, "Two");
    app.pass(3 * GAP);
    assert_eq!(app.adds().len(), 1);
    app.view(with(3, "One"));
    app.outcome(1, Outcome::Added);
    app.pass(2 * GAP);
    assert_eq!((app.steers().len(), app.adds().len()), (1, 1), "its jump before the next song's add");
    app.outcome(2, Outcome::Done);
    app.pass(2 * GAP);
    assert_eq!((app.adds().len(), app.adds()[1].n, app.adds()[1].handle), (2, 3, handle("Two")));
}

#[test]
fn nothing_happens_for_a_result_that_is_not_there() {
    let mut app = App::steering().quiet().searched(&["One"]);
    tap(&mut app, "Nothing");
    app.press(Press::Add(handle("Nothing"), When::Later));
    app.pass(3 * GAP);
    assert_eq!((app.adds().len(), app.steers().len(), app.said().as_str()), (0, 0, ""));
}

// ----- A song of one's own library -----------------------------------------------------------

#[test]
fn a_song_of_ones_own_is_looked_for_and_its_match_is_played_added_or_put_next() {
    for (when, next) in [(When::Now, true), (When::Next, true), (When::Later, false)] {
        let mut app = App::steering();
        own(&mut app, "One", "Band", when);
        assert_eq!((app.sought(), looked(&app), app.working().as_str()), (vec!["One Band".to_owned()], Some(Looked::Looking), "Searching…"));
        app.told(matches(FIRST, &[("One more", "Band"), ("One", "Band"), ("One", "Others")]));
        assert_eq!(looked(&app), Some(Looked::Settled));
        app.pass(GAP);
        assert_eq!((app.adds()[0].handle, app.adds()[0].next), (handle("One"), next));
        app.view(with(3, "One"));
        app.outcome(1, Outcome::Added);
        assert_eq!(app.acts(), if when == When::Now { vec![jump("One")] } else { vec![] });
        // What is in Find a song is the person's, and is as it was.
        let find = app.jam().find;
        assert_eq!((find.text.as_str(), find.set, find.results.len(), find.note.as_str()), ("", 0, 0, ""));
    }
}

#[test]
fn capitals_accents_and_marks_make_no_other_song_and_an_artist_does() {
    let mut app = App::steering();
    own(&mut app, "Déjà vu!", "The  Band", When::Later);
    app.told(matches(FIRST, &[("DEJA VU", "the band")]));
    app.pass(GAP);
    assert_eq!(app.adds()[0].handle, handle("DEJA VU"));
    for songs in [&[("One", "Others")][..], &[("One (Live)", "Band")], &[("Another One", "Band")]] {
        let mut app = App::steering();
        own(&mut app, "One", "Band", When::Now);
        app.told(matches(FIRST, songs));
        app.pass(3 * GAP);
        let find = app.jam().find;
        assert_eq!((app.adds().len(), app.searches().len(), looked(&app)), (0, 1, Some(Looked::OpenFind)));
        assert_eq!((find.text.as_str(), find.set > 0, find.results.len(), find.results[0].stands), ("One Band", true, 1, Stands::Ready), "the nearest there are");
    }
}

#[test]
fn nothing_found_it_is_looked_for_once_more_by_title_alone() {
    let mut app = App::steering();
    own(&mut app, "One", "Band feat. Ann", When::Now);
    app.told(matches(FIRST, &[]));
    assert_eq!(looked(&app), Some(Looked::Looking));
    app.pass(GAP);
    assert_eq!(app.sought(), ["One Band feat. Ann", "One"]);
    app.told(matches(FIRST + 1, &[("One", "Band")]));
    assert_eq!((looked(&app), app.jam().find.results.len(), app.jam().find.text.as_str()), (Some(Looked::OpenFind), 1, "One"));
    // Not there either.
    let mut app = App::steering();
    own(&mut app, "One", "Band", When::Now);
    app.told(matches(FIRST, &[]));
    app.pass(GAP);
    app.told(matches(FIRST + 1, &[]));
    app.pass(10 * GAP);
    let find = app.jam().find;
    assert_eq!((looked(&app), find.note.as_str(), find.results.len(), app.searches().len()), (Some(Looked::OpenFind), "No song like that here.", 0, 2));
    // With no artist there is no second way to look.
    let mut app = App::steering();
    own(&mut app, "One", "", When::Now);
    app.told(matches(FIRST, &[]));
    app.pass(10 * GAP);
    assert_eq!((app.sought(), looked(&app)), (vec!["One".to_owned()], Some(Looked::OpenFind)));
}

#[test]
fn a_long_title_is_cut_between_words_to_what_a_search_may_be() {
    let title = "seven letters and then some more of them until it is too long for that";
    let mut app = App::steering();
    own(&mut app, title, "Band", When::Now);
    let sought = app.sought().remove(0);
    assert_eq!(sought, "seven letters and then some more of them until it is too long");
    // The whole of it was the title: by title alone would be the same.
    app.told(matches(FIRST, &[(title, "Band")]));
    app.pass(GAP);
    assert_eq!(app.adds().len(), 1, "and it is the whole title that must be alike");
    // By bytes; one word that is longer than all; and marks that are nothing to look for.
    for (title, chars) in [("שלום ".repeat(30), 64), ("é".repeat(200), 64), ("𝄞𝄞𝄞 ".repeat(40), 60), (format!("One\n\u{202e}{}", "two ".repeat(3)), 64)] {
        let mut app = App::steering();
        own(&mut app, &title, "Band", When::Now);
        let sought = app.sought().remove(0);
        assert!(!sought.is_empty() && sought.chars().count() <= chars && sought.len() <= 192 && !sought.contains(['\n', '\u{202e}']), "{sought}");
        assert_eq!(crate::nexus::jam::text::Query::typed(&sought).unwrap().as_str(), sought);
    }
    // With nothing in it at all there is nothing to send.
    let mut app = App::steering();
    own(&mut app, " ", "", When::Now);
    assert_eq!((app.searches().len(), looked(&app), app.jam().find.note.as_str()), (0, Some(Looked::OpenFind), "Search for a title or an artist."));
}

#[test]
fn where_the_host_chooses_a_song_of_ones_own_opens_find_ready_to_add() {
    for when in [When::Now, When::Next] {
        let mut app = App::steering_in(View { steer: false, ..shared(2) });
        own(&mut app, "One", "Band", when);
        app.told(matches(FIRST, &[("One", "Band")]));
        app.pass(3 * GAP);
        assert_eq!((app.adds().len(), looked(&app), app.jam().find.results.len()), (0, Some(Looked::OpenFind), 1));
        app.add("One");
        app.pass(GAP);
        assert!(!app.adds()[0].next);
    }
    let mut app = App::steering_in(View { steer: false, ..shared(2) });
    own(&mut app, "One", "Band", When::Later);
    app.told(matches(FIRST, &[("One", "Band")]));
    app.pass(GAP);
    assert_eq!((app.adds().len(), looked(&app)), (1, Some(Looked::Settled)));
    // During a station it is added, whatever was pressed.
    // (And whoever chooses what plays: anybody may add.)
    for (when, steer) in [When::Now, When::Next, When::Later].into_iter().flat_map(|when| [(when, true), (when, false)]) {
        let mut app = App::steering_in(View { state: State::Radio, now: None, queue: Upto::none(), steer, ..shared(2) });
        own(&mut app, "One", "Band", when);
        app.told(matches(FIRST, &[("One", "Band")]));
        app.pass(3 * GAP);
        assert_eq!((app.adds().len(), app.adds()[0].next, looked(&app), app.steers().len()), (1, false, Some(Looked::Settled), 0));
    }
}

#[test]
fn a_look_that_fails_goes_on_in_find_where_it_can_be_seen() {
    for (why, note, again) in [(Some(Why::SearchSlow), "Still searching…", false), (Some(Why::Busy), "Still searching…", false), (Some(Why::SearchUnavailable), "Nothing can be searched for just now.", true), (None, "Still searching…", false)] {
        let mut app = App::steering();
        own(&mut app, "One", "Band", When::Now);
        match why {
            Some(why) => app.told(no(why, Some(FIRST))),
            None => app.answered(5_500),
        }
        let find = app.jam().find;
        assert_eq!((looked(&app), find.text.as_str(), find.set > 0, find.note.as_str(), find.again), (Some(Looked::OpenFind), "One Band", true, note, again), "{why:?}");
        // The song is not started by itself, however late it is found.
        if !again {
            app.answered(3_000);
            app.found(&["One"]);
            app.answered(5_000);
            assert_eq!((app.jam().find.results.len(), app.adds().len(), app.sought()), (1, 0, vec!["One Band".to_owned(); 2]));
        }
    }
    // Lost with the line, and out of the minute's searches.
    let mut app = App::steering();
    own(&mut app, "One", "Band", When::Now);
    app.closed();
    app.next_line(2_000);
    app.welcomed(Welcome { next_search: FIRST + 1, ..welcome("p2", "Sam") });
    app.view(shared(3));
    app.pass(3 * GAP);
    assert_eq!((app.sought(), looked(&app)), (vec!["One Band".to_owned(); 2], Some(Looked::OpenFind)));
    let mut app = App::steering();
    for n in 0..13 {
        app.answered(GAP);
        own(&mut app, &format!("Song {n}"), "Band", When::Later);
        if n < 12 {
            app.told(matches(FIRST + n, &[("x", "y")]));
        }
    }
    assert_eq!((app.searches().len(), looked(&app), app.jam().find.note.as_str()), (12, Some(Looked::OpenFind), "That's a lot of searches. The next goes in a moment…"));
}

#[test]
fn the_newest_song_pressed_is_the_one_looked_for_and_each_is_told_apart() {
    let mut app = App::steering();
    own(&mut app, "One", "Band", When::Now);
    let first = app.jam().own.unwrap().n;
    own(&mut app, "One", "Band", When::Now);
    assert_eq!((app.searches().len(), app.jam().own.unwrap().n), (1, first), "the same twice is one");
    own(&mut app, "Two", "Band", When::Now);
    assert!(app.jam().own.unwrap().n > first);
    app.told(matches(FIRST, &[("One", "Band")]));
    app.pass(2 * GAP);
    assert_eq!(app.adds().len(), 0);
    app.told(matches(FIRST + 1, &[("Two", "Band")]));
    app.pass(GAP);
    assert_eq!(app.adds()[0].handle, handle("Two"));
}

#[test]
fn a_look_and_the_persons_own_search_do_not_disturb_each_other() {
    // Typed first, and not yet sent; or sent, and not yet answered.
    for sent in [false, true] {
        let mut app = App::steering();
        app.press(Press::Type("glass".into()));
        if sent {
            app.pass(700);
        }
        own(&mut app, "One", "Band", When::Later);
        let n = app.searches().pop().unwrap();
        assert_eq!(n.1, "One Band");
        app.told(matches(n.0, &[("One", "Band")]));
        app.pass(1_000);
        assert_eq!((app.adds().len(), app.sought().last().unwrap().as_str()), (1, "glass"), "{sent}");
        app.found(&["Glass"]);
        let find = app.jam().find;
        assert_eq!((find.text.as_str(), find.set, find.results.len(), find.note.as_str()), ("glass", 0, 1, ""));
    }
    // Typed while it is looked for: what is typed is not written over.
    let mut app = App::steering();
    own(&mut app, "One", "", When::Later);
    app.press(Press::Type("glass".into()));
    app.pass(1_000);
    assert_eq!(app.searches().len(), 1);
    app.told(matches(FIRST, &[]));
    app.pass(GAP);
    let find = app.jam().find;
    assert_eq!((app.said().as_str(), looked(&app), find.text.as_str(), find.set), ("No song like that here.", Some(Looked::Settled), "glass", 0));
    assert_eq!(app.sought(), ["One", "glass"]);
}

#[test]
fn with_no_room_a_song_of_ones_own_is_refused_before_it_is_looked_for_unless_it_waits() {
    for when in [When::Later, When::Next, When::Now] {
        let mut app = App::steering();
        app.view(holding(3, five()));
        own(&mut app, "One", "Band", when);
        assert_eq!((app.searches().len(), app.said().as_str(), looked(&app)), (0, FIVE, None));
    }
    let mut app = App::steering();
    app.view(holding(3, five()));
    own(&mut app, "C", "band", When::Now);
    assert_eq!((app.acts(), app.searches().len(), looked(&app)), (vec![jump("c")], 0, None));
}

#[test]
fn put_away_while_it_is_looked_for_it_is_not_started() {
    let mut app = App::steering();
    own(&mut app, "One", "Band", When::Now);
    app.hide();
    app.look();
    app.told(matches(FIRST, &[("One", "Band")]));
    app.pass(GAP);
    app.view(with(3, "One"));
    app.outcome(1, Outcome::Added);
    assert_eq!((app.adds()[0].next, app.said().as_str(), app.acts().len()), (true, UP_NEXT, 0));
}

#[test]
fn results_too_old_for_a_song_of_ones_own_are_fetched_into_find() {
    let mut app = App::steering();
    own(&mut app, "One", "Band", When::Now);
    app.told(matches(FIRST, &[("One", "Band")]));
    app.pass(GAP);
    app.outcome(1, Outcome::SearchAgain);
    app.pass(2 * GAP);
    let find = app.jam().find;
    assert_eq!((app.sought(), find.text.as_str(), find.set > 0), (vec!["One Band".to_owned(); 2], "One Band", true));
    assert_eq!((looked(&app), app.said().as_str()), (Some(Looked::OpenFind), "Those results were too old. Here they are again: tap the song once more."));
}

/// With no artist to go by, a title is not enough to play somebody's song: only where it is the
/// one of that name.
#[test]
fn a_song_of_ones_own_without_an_artist_is_never_one_of_several_of_that_name() {
    for when in [When::Now, When::Next, When::Later] {
        for artist in ["", " "] {
            let mut app = App::steering();
            own(&mut app, "One", artist, when);
            app.told(matches(FIRST, &[("One", "Others"), ("One more", "Band"), ("ONE", "Band")]));
            app.pass(3 * GAP);
            assert_eq!((app.adds().len(), looked(&app), app.jam().find.results.len()), (0, Some(Looked::OpenFind), 3), "{when:?}");
            let mut app = App::steering();
            own(&mut app, "One", artist, when);
            app.told(matches(FIRST, &[("One more", "Band"), ("One", "Others")]));
            app.pass(GAP);
            assert_eq!((app.adds().len(), app.adds()[0].handle, looked(&app)), (1, handle("One"), Some(Looked::Settled)), "{when:?}");
        }
    }
    // With an artist two alike are one song, and the first will do.
    let mut app = App::steering();
    own(&mut app, "One", "Band", When::Now);
    app.told(matches(FIRST, &[("One", "Band"), ("ONE", "Band")]));
    app.pass(GAP);
    assert_eq!(app.adds()[0].handle, handle("One"));
}

/// The host's title comes cut, so one's own is known by as much of it; and of two that differ
/// only after that, neither is taken for the other.
#[test]
fn a_title_too_long_to_be_shown_is_known_by_what_is_shown_of_it() {
    let long = |end: &str| format!("Symphony {}{end}", "in many words ".repeat(9));
    let (one, two) = (long("first movement"), long("second movement"));
    assert!(one.chars().count() > 130 && Text::new(&one) == Text::new(&two));
    let mut app = App::steering();
    own(&mut app, &one, "Band", When::Now);
    app.told(matches(FIRST, &[("Symphony", "Band"), (&one, "Band")]));
    app.pass(GAP);
    assert_eq!((app.adds().len(), looked(&app)), (1, Some(Looked::Settled)));
    assert_eq!(app.adds()[0].handle, handle(&one));
    let mut app = App::steering();
    own(&mut app, &two, "Band", When::Now);
    app.told(matches(FIRST, &[(&one, "Band"), (&two, "Band")]));
    app.pass(3 * GAP);
    assert_eq!((app.adds().len(), looked(&app), app.jam().find.results.len()), (0, Some(Looked::OpenFind), 2));
}

/// The host has the song under its plain title: Find opens on it, and nothing starts by itself.
#[test]
fn what_is_tacked_on_to_a_title_is_left_out_when_it_is_looked_for_again() {
    for (title, artist) in [("One (feat. Ann)", "Band"), ("One - 2011 Remaster", "Band"), ("One [Live]", "")] {
        let mut app = App::steering();
        own(&mut app, title, artist, When::Now);
        app.told(matches(FIRST, &[]));
        app.pass(GAP);
        assert_eq!(app.sought().last().unwrap(), "One", "{title}");
        app.told(matches(FIRST + 1, &[("One", "Band")]));
        app.pass(3 * GAP);
        let find = app.jam().find;
        assert_eq!((app.adds().len(), looked(&app), find.results.len(), find.note.as_str(), find.text.as_str()), (0, Some(Looked::OpenFind), 1, "", "One"), "{title}");
    }
}

#[test]
fn a_song_that_was_found_is_not_said_to_be_missing_because_something_was_typed_meanwhile() {
    let mut app = App::steering_in(View { steer: false, ..shared(2) }).quiet();
    own(&mut app, "One", "Band", When::Now);
    app.press(Press::Type("glass".into()));
    app.told(matches(app.searches().last().unwrap().0, &[("One", "Band")]));
    app.pass(GAP);
    let find = app.jam().find;
    assert_eq!((app.said().as_str(), looked(&app), find.text.as_str(), find.set, app.adds().len()), ("", Some(Looked::Settled), "glass", 0, 0));
}

/// The box is the person's: a look that came to nothing neither writes in it nor speaks, and
/// what was typed is looked for.
#[test]
fn a_look_refused_after_something_was_typed_ends_with_nothing_said() {
    for why in [Why::Busy, Why::SearchSlow, Why::TooFast] {
        let mut app = App::steering().quiet();
        own(&mut app, "One", "Band", When::Now);
        app.press(Press::Type("glass".into()));
        app.told(no(why, Some(FIRST)));
        assert_eq!((app.said().as_str(), looked(&app), app.jam().find.text.as_str(), app.jam().find.set), ("", Some(Looked::Settled), "glass", 0), "{why:?}");
        app.answered(3_000);
        assert_eq!((app.sought(), app.adds().len()), (vec!["One Band".to_owned(), "glass".to_owned()], 0), "{why:?}");
    }
}

/// What the machine last put in the box is told from the next by a number, in the next Jam too.
#[test]
fn how_often_the_box_was_filled_is_counted_on_in_a_second_jam() {
    let mut app = App::steering();
    let opens = |app: &mut App| {
        own(app, "One", "Band", When::Now);
        let n = app.searches().last().unwrap().0;
        app.told(matches(n, &[("Another One", "Band")]));
        app.jam().find.set
    };
    let set = opens(&mut app);
    app.press(Press::Leave);
    app.pass(2 * GAP);
    app.join("Sam");
    app.welcomed(welcome("p2", "Sam"));
    app.view(shared(2));
    app.pass(GAP);
    assert!(set > 0);
    assert_eq!((app.jam().find.set, app.jam().find.text.as_str()), (set, ""));
    assert!(opens(&mut app) > set);
}
