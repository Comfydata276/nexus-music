//! Searching the host's library by hand.

use super::*;

fn note(app: &App) -> String {
    app.jam().find.note
}

fn titles(app: &App) -> Vec<String> {
    app.jam().find.results.into_iter().map(|found| found.title).collect()
}

#[test]
fn a_search_goes_after_a_pause_in_the_typing_or_at_once_when_it_is_asked_for() {
    let mut app = App::joined();
    for text in ["c", "co", "cop"] {
        app.press(Press::Type(text.into()));
        app.pass(200);
    }
    assert_eq!((app.searches().len(), note(&app).as_str(), app.jam().find.text.as_str(), app.jam().find.set), (0, "Searching…", "cop", 0));
    app.pass(600);
    assert_eq!(app.searches(), [(FIRST, "cop".to_owned())]);
    app.found(&["Copper One", "Copper Two"]);
    assert_eq!((titles(&app), note(&app).as_str()), (vec!["Copper One".to_owned(), "Copper Two".to_owned()], ""));
    assert_eq!(app.stands(), [Stands::Ready; 2]);
    app.enter("glass");
    app.pass(GAP);
    assert_eq!(app.searches()[1], (FIRST + 1, "glass".to_owned()));
    // Pressed again while it waits it is not sent twice.
    app.enter("glass");
    app.pass(GAP);
    assert_eq!(app.searches().len(), 2);
    // An answer to one before it is nobody's.
    app.told(matches(FIRST, &[("Copper Three", "Band")]));
    assert_eq!(titles(&app)[0], "Copper One");
    app.told(matches(FIRST + 1, &[]));
    assert_eq!((titles(&app).len(), note(&app).as_str()), (0, "No song like that here."));
    // The field emptied, the results go.
    app.enter("copper");
    app.pass(GAP);
    app.found(&["Copper One"]);
    app.press(Press::Type(String::new()));
    assert_eq!((titles(&app).len(), note(&app).as_str()), (0, ""));
    // More than a search may be is said, and not sent.
    app.enter(&"é".repeat(97));
    app.pass(5_000);
    assert_eq!((note(&app).as_str(), app.searches().len()), ("Search for at most 64 characters.", 3));
    // Emptied again, there is nothing wrong with it.
    app.press(Press::Type(" ".into()));
    assert_eq!((note(&app).as_str(), app.jam().find.text.as_str()), ("", " "));
}

#[test]
fn a_search_turned_away_is_made_again_by_itself_with_longer_waits_and_then_is_the_persons() {
    for why in [Some(Why::SearchSlow), Some(Why::Busy), None] {
        let mut app = App::joined();
        app.enter("glass");
        app.pass(GAP);
        app.found(&["Glass One"]);
        app.answered(100);
        app.sockets[0].answers = app.line().said.len();
        app.enter("copper");
        let mut at = Vec::new();
        app.answered_by(90_000, |said, now| {
            let FromGuest::Search(it) = said else { return Vec::new() };
            at.push(now);
            why.map(|why| no(why, Some(it.n))).into_iter().collect()
        });
        assert_eq!(at.len(), 6, "{why:?}");
        let unheard = if why.is_some() { 0 } else { 5_000 };
        for (two, wait) in at.windows(2).zip([2_000, 4_000, 8_000, 8_000, 8_000]) {
            assert!((two[1] - two[0]).abs_diff(wait + unheard) <= 1_500, "{why:?}: {at:?}");
        }
        assert_eq!((note(&app).as_str(), app.jam().find.again), ("The host's player is too busy to search just now.", true));
        assert_eq!(titles(&app), ["Glass One"], "the last results there were stay under it");
        // The button gives it its tries again, and an answer ends it.
        app.press(Press::SearchAgain);
        app.pass(GAP);
        assert_eq!((app.searches().len(), note(&app).as_str(), app.jam().find.again), (8, "Searching…", false));
        app.found(&["Copper One"]);
        assert_eq!((note(&app).as_str(), app.jam().find.again), ("", false));
        app.answered(60_000);
        assert_eq!(app.searches().len(), 8);
    }
}

#[test]
fn a_search_that_cannot_be_made_says_which_it_is() {
    for (why, words, again) in [(Why::Text, "Search for a title or an artist.", false), (Why::SearchUnavailable, "Nothing can be searched for just now.", true)] {
        let mut app = App::joined();
        app.enter("…");
        app.pass(GAP);
        app.told(no(why, Some(FIRST)));
        assert_eq!((note(&app).as_str(), app.jam().find.again), (words, again));
        app.answered(60_000);
        assert_eq!(app.searches().len(), 1);
    }
}

#[test]
fn while_the_line_is_away_a_search_uses_up_none_of_its_tries_and_nobody_is_called_busy() {
    // Quiet for a while, and then it was only slow.
    let mut app = App::joined();
    app.enter("copper");
    app.pass(GAP);
    for _ in 0..8 {
        app.pass(9_000);
        assert!(app.is_away() && !note(&app).contains("too busy"));
        app.told(beat());
    }
    assert!(app.searches().len() <= 2 && !app.jam().find.again, "{:?}", app.searches());
    // One typed meanwhile goes when the line is back, by itself.
    let mut typed = App::joined();
    typed.pass(5_000);
    assert!(typed.is_away());
    typed.enter("glass");
    typed.pass(1_000);
    assert_eq!(typed.searches().len(), 0);
    typed.told(beat());
    typed.pass(GAP);
    assert_eq!(typed.sought(), ["glass"]);
}

#[test]
fn a_newer_search_takes_the_place_of_one_that_waits() {
    let mut app = App::joined();
    app.enter("copper");
    app.pass(GAP);
    app.told(no(Why::SearchSlow, Some(FIRST)));
    app.press(Press::Type("glass".into()));
    app.answered_by(20_000, |said, _| if let FromGuest::Search(it) = said { vec![matches(it.n, &[])] } else { Vec::new() });
    assert_eq!(app.sought(), ["copper", "glass"]);
}

fn within_the_servers_second(times: &[Time]) {
    for five in times.windows(5) {
        assert!(five[4] - five[0] >= 1_000, "five in a second: {five:?}");
    }
}

#[test]
fn never_more_searches_than_the_server_takes_in_a_minute_nor_frames_in_a_second() {
    let none = |said: &FromGuest, _: Time| if let FromGuest::Search(it) = said { vec![matches(it.n, &[])] } else { Vec::new() };
    let mut app = App::joined();
    for n in 0..60 {
        app.enter(&format!("song {n}"));
        app.answered_by(1_000, none);
    }
    assert_eq!(app.searches().len(), 12, "and then it waits");
    assert_eq!(note(&app), "That's a lot of searches. The next goes in a moment…");
    app.answered_by(15_000, none);
    assert_eq!(app.sought().last().unwrap(), "song 59", "the newest goes, when one may");
    within_the_servers_second(&app.line().times);
    let mut quick = App::joined();
    for n in 0..8 {
        quick.enter(&format!("song {n}"));
        quick.pass(50);
    }
    quick.answered(3_500);
    assert_eq!(quick.searches().len(), 8);
    within_the_servers_second(&quick.line().times);
    // One refused before the host heard of it uses nothing up.
    let mut busy = App::joined();
    for n in 0..14 {
        busy.enter(&format!("song {n}"));
        busy.pass(2 * GAP);
        let last = busy.searches().last().unwrap().0;
        busy.told(no(Why::Busy, Some(last)));
    }
    assert_eq!(busy.searches().len(), 14);
}

#[test]
fn a_search_that_the_connection_was_lost_with_is_made_again_on_the_next_one() {
    let mut app = App::joined();
    app.enter("copper");
    app.pass(GAP);
    app.closed();
    app.pass(2_000);
    app.welcomed(Welcome { next_search: FIRST + 1, ..welcome("p2", "Sam") });
    app.pass(2 * GAP);
    assert!(matches!(app.on_line().last(), Some(FromGuest::Search(it)) if it.n == FIRST + 1 && it.text.as_str() == "copper"));
    app.found(&["Copper One"]);
    app.closed();
    app.pass(2_000);
    app.welcomed(Welcome { next_search: FIRST + 2, ..welcome("p3", "Sam") });
    app.pass(2_000);
    assert!(!app.on_line().iter().any(|said| matches!(said, FromGuest::Search(_))), "one that was answered is not");
    assert_eq!(titles(&app), ["Copper One"]);
}

#[test]
fn results_too_old_to_add_from_are_fetched_again() {
    let mut app = App::joined().searched(&["One"]);
    app.add("One");
    app.pass(GAP);
    app.outcome(1, Outcome::SearchAgain);
    app.pass(2 * GAP);
    assert_eq!(app.sought(), ["band", "band"]);
    assert_eq!(app.said(), "Those results were too old. Here they are again: tap the song once more.");
}

#[test]
fn what_is_said_of_a_search_is_not_taken_for_a_change_nor_of_a_change_for_a_search() {
    // The second of each is on its way: numbered alike they would have the same number.
    let both = || {
        let mut app = App::joined().searched(&["One", "Two"]);
        app.add("One");
        app.pass(GAP);
        app.outcome(1, Outcome::Added);
        app.add("Two");
        app.enter("glass");
        app.pass(3 * GAP);
        let (change, search) = (app.adds().last().unwrap().n, app.searches().last().unwrap().0);
        (app, change, search)
    };
    for why in [Why::ReadAgain, Why::TooFast, Why::Busy, Why::SearchSlow, Why::Text, Why::SearchUnavailable] {
        let (mut app, change, search) = both();
        app.told(no(why, Some(search)));
        assert_eq!(app.stands()[1], Stands::Adding, "{why:?}");
        app.outcome(change, Outcome::Added);
        assert_eq!(app.stands()[1], Stands::Added, "{why:?}");
    }
    let (mut app, change, _) = both();
    let before = note(&app);
    app.told(no(Why::TooFast, Some(change)));
    assert_eq!(note(&app), before, "the search goes on as it was");
    app.found(&["Glass"]);
    assert_eq!(titles(&app), ["Glass"]);
}

/// Whatever it is told, and whenever: no faster than its own waits, and nothing left standing.
#[test]
fn no_answer_makes_it_ask_faster_than_it_says_it_does() {
    let whys = [
        Why::Unavailable, Why::PlaceGone, Why::Full, Why::Busy, Why::Name, Why::Terms, Why::TooFast, Why::Text, Why::SearchUnavailable, Why::SearchSlow, Why::ReadAgain, Why::OutOfOrder,
    ];
    for why in whys {
        for stage in ["join", "resume", "in", "search", "change", "both"] {
            let mut app = App::new();
            if stage == "join" {
                app.join("Sam");
            } else {
                app = App::joined().searched(&["One", "Two"]);
                if stage == "resume" {
                    app.closed();
                }
                if stage == "search" || stage == "both" {
                    app.enter("glass");
                }
                if stage == "change" || stage == "both" {
                    app.add("One");
                    app.add("Two");
                }
            }
            let (before, began) = (app.sockets.len(), app.now);
            for socket in &mut app.sockets {
                socket.answers = socket.said.len();
            }
            let mut asked: Vec<&str> = Vec::new();
            // Every line opens; every frame that is not a sign of life is answered with that word.
            while app.now < began + 60_000 {
                let last = app.sockets.len() - 1;
                if app.sockets[last].ready == Ready::Opening {
                    app.opened();
                }
                while app.sockets.len() == last + 1 && app.sockets[last].ready == Ready::Open && app.sockets[last].answers < app.sockets[last].said.len() {
                    let said = app.sockets[last].said[app.sockets[last].answers].clone();
                    app.sockets[last].answers += 1;
                    let (word, n) = match &said {
                        FromGuest::Beat(_) => ("beat", None),
                        FromGuest::Read(it) => ("read", it.n),
                        FromGuest::Search(it) => ("search", Some(it.n)),
                        FromGuest::Add(it) => ("add", Some(it.n)),
                        FromGuest::Resume(_) => ("resume", None),
                        _ => ("join", None),
                    };
                    asked.push(word);
                    let back = match word {
                        "beat" => beat(),
                        "resume" if stage != "resume" => ToGuest::Welcome(Welcome { next: 3, next_search: FIRST + 3, ..welcome("p", "Sam") }),
                        _ => no(why, n),
                    };
                    app.told_on(last, back);
                }
                if stage == "in" && app.now - began < 100 && app.line().ready == Ready::Open {
                    app.told(no(why, None));
                }
                app.pass(100);
            }
            let at = format!("{why:?} at {stage}: {asked:?}");
            // One, two, four, eight and then fifteen seconds apart.
            assert!(app.sockets.len() - before <= 7, "{at}");
            let times = |word: &str| asked.iter().filter(|said| **said == word).count();
            assert!(times("search") <= 12 && times("read") <= 12 && times("add") <= 12 && times("beat") <= 40, "{at}");
            app.sockets.iter().for_each(|socket| within_the_servers_second(&socket.times));
        }
    }
    // And a server that lets it in and then cuts it off, each time.
    let mut app = App::joined();
    let (mut cuts, until) = (0, app.now + 60_000);
    while app.now < until {
        if app.line().ready != Ready::Closed {
            if app.line().ready == Ready::Opening {
                app.welcomed(welcome("p", "Sam"));
            }
            cuts += 1;
            app.closed();
        }
        app.pass(100);
    }
    assert!(cuts <= 7, "{cuts}");
}
