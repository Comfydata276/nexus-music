//! A guest in an app ([`Joined`]) against the server's own rules and the hosting app's own, with
//! a player that keeps its queue as the Windows app does: everything in its real form, both ways.

use super::host::Party;
use super::*;
use crate::nexus::jam::joined::shown::{By, Can, End, Jam, Line, Looked, Press, Row, Stage, When};
use crate::nexus::jam::joined::{Do, Heard, Joined, words};

struct App {
    machine: Joined,
    line: Option<(u64, ConnId)>,
}

impl App {
    fn new() -> Self {
        let mut drawn = 1u64 << 60;
        let machine = Joined::new(move |bytes| {
            drawn = drawn.wrapping_mul(0x9e37_79b9_7f4a_7c15).wrapping_add(1);
            bytes.iter_mut().zip(drawn.to_le_bytes().iter().cycle()).for_each(|(byte, drawn)| *byte = *drawn);
            true
        });
        Self { machine, line: None }
    }

    /// In the Jam, by its link alone.
    fn joined(party: &mut Party, name: &str) -> Self {
        let mut app = Self::new();
        let link = party.rig.link.text();
        app.press(party, Press::Join { link, name: name.into() });
        assert_eq!(app.stage(), Stage::In);
        app
    }

    fn does(&mut self, party: &mut Party, todo: Vec<Do>) {
        for what in todo {
            match what {
                Do::Open { line, link } => {
                    assert_eq!(link, party.rig.link);
                    match party.rig.open() {
                        Ok(conn) => {
                            self.line = Some((line, conn));
                            let todo = self.machine.line(line, Heard::Opened, party.rig.now);
                            self.does(party, todo);
                        }
                        // As the door does it: opened, told, and closed.
                        Err(why) => {
                            let no = ToGuest::No(guest::No { why, n: None }).encode().unwrap();
                            for heard in [Heard::Opened, Heard::Message(no.bytes()), Heard::Closed] {
                                let _ = self.machine.line(line, heard, party.rig.now);
                            }
                        }
                    }
                }
                Do::Send { line, text } => {
                    let conn = self.line.filter(|(open, _)| *open == line).expect("a line there is").1;
                    party.rig.say(conn, FromGuest::read(text.as_bytes()).expect("one the server reads"));
                }
                Do::Close { line } => {
                    if let Some((_, conn)) = self.line.take_if(|(open, _)| *open == line) {
                        party.rig.hall.gone(conn, party.rig.now, &mut party.rig.world);
                    }
                }
            }
        }
    }

    /// What the server has said since is heard.
    fn hears(&mut self, party: &mut Party) {
        while let Some((line, conn)) = self.line {
            let for_us = |effect: &Effect| match effect {
                Effect::Guests { to, .. } => to.contains(&conn),
                Effect::Close { conn: closed, .. } => *closed == conn,
                _ => false,
            };
            let Some(at) = party.rig.seen.iter().position(for_us) else { return };
            let effect = party.rig.seen.remove(at);
            let (say, closes) = match effect {
                Effect::Guests { mut to, say } => {
                    to.retain(|other| *other != conn);
                    if !to.is_empty() {
                        party.rig.seen.insert(at, Effect::Guests { to, say: say.clone() });
                    }
                    (say, false)
                }
                Effect::Close { why, .. } => (ToGuest::Over(guest::Over { why }), true),
                _ => return,
            };
            let body = say.encode().expect("a message that fits");
            let todo = self.machine.line(line, Heard::Message(body.bytes()), party.rig.now);
            self.does(party, todo);
            if closes && self.line == Some((line, conn)) {
                self.line = None;
                let todo = self.machine.line(line, Heard::Closed, party.rig.now);
                self.does(party, todo);
            }
        }
    }

    /// Time passes for all three.
    fn pass(&mut self, party: &mut Party, ms: Time) {
        let until = party.rig.now + ms;
        while party.rig.now < until {
            party.pass(20);
            self.hears(party);
            if self.machine.due().is_some_and(|due| due <= party.rig.now) {
                let todo = self.machine.tick(party.rig.now);
                self.does(party, todo);
            }
        }
        self.hears(party);
    }

    /// Pressed, and everybody has had their time over it.
    fn press(&mut self, party: &mut Party, press: Press) {
        self.press_only(party, press);
        self.pass(party, 2_500);
    }

    fn press_only(&mut self, party: &mut Party, press: Press) {
        let todo = self.machine.press(press, party.rig.now);
        self.does(party, todo);
    }

    fn search(&mut self, party: &mut Party, text: &str) {
        self.press_only(party, Press::Type(text.into()));
        self.press(party, Press::Search);
    }

    fn stage(&self) -> Stage {
        self.machine.shown().stage
    }

    fn jam(&self) -> Jam {
        self.machine.shown().jam.expect("in the Jam")
    }

    fn said(&self) -> String {
        self.machine.shown().message.map_or(String::new(), |message| message.words)
    }

    /// The song, and what comes after it, by the ends of their titles.
    fn list(&self) -> String {
        let end = |title: &str| title.trim_start_matches("Title ").to_owned();
        let jam = self.jam();
        let song = jam.song.map_or("-".to_owned(), |song| end(&song.title));
        std::iter::once(song).chain(jam.queue.iter().map(|row| end(&row.title))).collect::<Vec<_>>().join(" ")
    }

    fn row(&self, title: &str) -> Row {
        self.jam().queue.into_iter().find(|row| row.title == format!("Title {title}")).expect("in the queue")
    }

    fn handle(&self) -> Handle {
        self.jam().find.results[0].handle
    }
}

#[test]
fn a_song_is_found_and_played_now_and_everything_else_steers_too() {
    let mut party = Party::playing();
    let mut sam = App::joined(&mut party, "Sam");
    assert_eq!((sam.list().as_str(), sam.said().as_str(), sam.jam().strip.as_str()), ("A B C", "You're in as Sam.", "In a Jam · 2 people here"));
    assert_eq!(sam.jam().song.unwrap().picture.unwrap()[..3], [7, 7, 7]);
    // Play now, from a search.
    sam.search(&mut party, "title d");
    let handle = sam.handle();
    sam.press(&mut party, Press::Choose(handle));
    assert_eq!((sam.list().as_str(), party.deck.order().as_str(), sam.jam().working.as_str(), sam.said().as_str()), ("D B C", "D B C", "", ""));
    assert!(sam.jam().song.unwrap().by == Some(By::You));
    // A song of one's own library, played now, put next, and added.
    let own = |title: &str, when| Press::Own { title: title.into(), artist: format!("artist {}", &title[6..]), when };
    sam.press(&mut party, own("TITLE E", When::Now));
    assert_eq!(sam.list(), "E B C");
    sam.pass(&mut party, 20_000);
    sam.press(&mut party, own("Title F", When::Next));
    sam.pass(&mut party, 20_000);
    sam.press(&mut party, own("Title G", When::Later));
    assert_eq!((sam.list().as_str(), sam.said().as_str(), sam.jam().room.as_str()), ("E F B G C", "Added: Title G", "2 of your 5 songs waiting."));
    // The rows.
    sam.pass(&mut party, 20_000);
    let (f, g, b) = (sam.row("F").entry, sam.row("G").entry, sam.row("B").entry);
    sam.press(&mut party, Press::Move { entry: g, after: None });
    assert_eq!(sam.list(), "E G F B C");
    sam.press(&mut party, Press::TakeBack(g));
    assert_eq!((sam.list().as_str(), sam.said().as_str()), ("E F B C", "Taken back: Title G"));
    sam.pass(&mut party, 20_000);
    sam.press(&mut party, Press::Remove(b));
    sam.press(&mut party, Press::Jump(f));
    assert_eq!(sam.list(), "F C");
    sam.pass(&mut party, 20_000);
    sam.press(&mut party, Press::Skip);
    assert_eq!(sam.list(), "C");
    sam.press(&mut party, Press::Back);
    sam.press(&mut party, Press::Clear);
    assert_eq!((sam.list().as_str(), sam.said().as_str(), sam.jam().controls.clear), (party.deck.order().as_str(), "Queue cleared.", Can::Hidden));
    // The same song once more, and then something the host has not got.
    sam.press(&mut party, own("Title Z", When::Now));
    let find = sam.jam().find;
    assert_eq!((sam.jam().own.unwrap().is, find.note.as_str(), find.text.as_str()), (Looked::OpenFind, "No song like that here.", "Title Z"));
}

#[test]
fn what_waits_already_is_jumped_to_whoever_asked_for_it() {
    let mut party = Party::playing();
    let mut jo = party.join("Jo");
    assert_eq!(party.add(&mut jo, "D"), Outcome::Added);
    let mut sam = App::joined(&mut party, "Sam");
    assert_eq!(sam.list(), "A B D C");
    sam.press(&mut party, Press::Own { title: "Title D".into(), artist: "Artist D".into(), when: When::Now });
    assert_eq!((sam.list().as_str(), sam.jam().working.as_str()), ("D B C", ""));
    assert!(matches!(sam.jam().song.unwrap().by, Some(By::Guest(name)) if name.start == "Jo"));
}

#[test]
fn a_silent_host_begins_with_the_song_that_was_chosen() {
    let mut party = Party::new();
    let mut sam = App::joined(&mut party, "Sam");
    assert_eq!(sam.jam().instead, "Waiting for the first song");
    sam.search(&mut party, "title d");
    let handle = sam.handle();
    sam.press(&mut party, Press::Choose(handle));
    assert_eq!(party.deck.order(), "D");
    // Shown by the host's next pulse at the latest: the state that goes with its answer is made
    // before the new seat's, and the server shows none under that before the host has said so.
    sam.pass(&mut party, PULSE_MS);
    assert_eq!((sam.list().as_str(), sam.jam().working.as_str()), ("D", ""));
}

#[test]
fn where_the_host_chooses_songs_are_added_and_taken_back_and_nothing_else() {
    let mut party = Party::playing();
    let mut sam = App::joined(&mut party, "Sam");
    let todo = party.host.let_steer(false, party.rig.now);
    party.perform(todo);
    sam.pass(&mut party, 1_000);
    let jam = sam.jam();
    assert_eq!((jam.rule.as_str(), jam.controls.skip, jam.controls.rows, jam.controls.add), (words::NOT_ALLOWED, Can::Grey, Can::Hidden, Can::Yes));
    sam.press(&mut party, Press::Skip);
    assert_eq!((sam.said().as_str(), sam.list().as_str()), (words::NOT_ALLOWED, "A B C"));
    sam.search(&mut party, "title d");
    let handle = sam.handle();
    sam.press(&mut party, Press::Choose(handle));
    assert_eq!((sam.said().as_str(), sam.list().as_str()), ("Added: Title D", "A B D C"));
    let d = sam.row("D");
    assert_eq!(d.take_back, Can::Yes);
    sam.press(&mut party, Press::TakeBack(d.entry));
    assert_eq!(sam.list(), "A B C");
}

#[test]
fn a_line_cut_in_the_middle_of_a_play_now_adds_it_once_and_starts_nothing() {
    // Cut before the server heard of it, and just after.
    for heard in [false, true] {
        let mut party = Party::playing();
        let mut sam = App::joined(&mut party, "Sam");
        sam.search(&mut party, "title d");
        let handle = sam.handle();
        sam.press_only(&mut party, Press::Choose(handle));
        if heard {
            sam.pass(&mut party, 20);
        }
        let (line, conn) = sam.line.take().expect("a line");
        party.rig.hall.gone(conn, party.rig.now, &mut party.rig.world);
        let todo = sam.machine.line(line, Heard::Closed, party.rig.now);
        sam.does(&mut party, todo);
        assert_eq!(sam.jam().line, Line::Reconnecting);
        sam.pass(&mut party, 10_000);
        assert_eq!((sam.list().as_str(), sam.jam().line, sam.jam().working.as_str()), ("A D B C", Line::Steady, ""), "{heard}");
        assert_eq!((sam.row("D").take_back, sam.jam().people.len()), (Can::Yes, 2), "the same guest");
        sam.pass(&mut party, 60_000);
        assert_eq!(sam.list(), "A D B C");
    }
}

#[test]
fn out_of_sight_for_an_hour_and_back_as_the_same_guest() {
    let mut party = Party::playing();
    let mut sam = App::joined(&mut party, "Sam");
    let todo = sam.machine.sight(false, party.rig.now);
    sam.does(&mut party, todo);
    sam.pass(&mut party, 31_000);
    assert!(sam.line.is_none());
    party.pass(3_600_000);
    let todo = sam.machine.sight(true, party.rig.now);
    sam.does(&mut party, todo);
    sam.pass(&mut party, 3_000);
    let jam = sam.jam();
    assert_eq!((jam.line, jam.me.whole().as_str(), jam.people.len()), (Line::Steady, "Sam", 2));
}

#[test]
fn every_way_out_is_known_by_its_own_name() {
    let mut party = Party::playing();
    // By the host's hand, and joining again by the same link.
    let mut sam = App::joined(&mut party, "Sam");
    let me = party.host.people()[0].participant;
    party.host.remove(me, party.rig.now);
    sam.pass(&mut party, 2_000);
    assert_eq!((sam.stage(), sam.machine.shown().ended.unwrap().why), (Stage::Over, End::Removed));
    // By one's own: the host is told at once, and the place is free.
    let mut ann = App::joined(&mut party, "Ann");
    ann.press(&mut party, Press::Leave);
    assert_eq!((ann.stage(), ann.said().as_str(), party.host.people().len()), (Stage::Door, "You left the Jam.", 0));
    // The link replaced, while there and while away.
    let (mut here, mut away) = (App::joined(&mut party, "Bo"), App::joined(&mut party, "Cy"));
    let todo = away.machine.sight(false, party.rig.now);
    away.does(&mut party, todo);
    here.pass(&mut party, 200);
    away.pass(&mut party, 31_000);
    party.host.replace_link(party.rig.now);
    here.pass(&mut party, 2_000);
    assert_eq!(here.machine.shown().ended.unwrap().why, End::LinkReplaced);
    let todo = away.machine.sight(true, party.rig.now);
    away.does(&mut party, todo);
    away.pass(&mut party, 3_000);
    assert_eq!(away.machine.shown().ended.unwrap().why, End::EndedOrReplaced);
    // A link that is nobody's any more.
    let mut late = App::new();
    let link = party.rig.link.text();
    late.press(&mut party, Press::Join { link, name: "Di".into() });
    assert_eq!((late.stage(), late.machine.shown().door.link_wrong.as_deref()), (Stage::Door, Some(words::DEAD_LINK)));
    // The end of it.
    party.rig.link = party.host.link().expect("the new one").clone();
    let mut last = App::joined(&mut party, "Ed");
    let todo = party.host.happened(crate::nexus::jam::host::ends::Event::Pressed, party.rig.now);
    party.perform(todo);
    last.pass(&mut party, 3_000);
    assert_eq!(last.machine.shown().ended.unwrap().words, "The Jam has ended.");
}
