//! What a Jam that is recorded leaves, as the server would be given it to write.

use super::host::{Party, track};
use super::*;
use crate::model::Song as Track;
use crate::nexus::jam::app::{Ending, Note, Noted, Record};
use crate::nexus::jam::history::NOTICE;
use crate::nexus::jam::host::Do;
use crate::nexus::jam::host::ends::Event;

/// The entries as one would read them out, each song by the letter it is known by here.
fn read_out(kept: &[Entry]) -> Vec<String> {
    let letter = |title: &Option<Shown>| title.as_ref().map_or(String::new(), |title| title.as_str().trim_start_matches("Title ").to_owned());
    kept.iter().map(|entry| match entry {
        Entry::Began { notice } => format!("began {notice}"),
        Entry::Joined { participant, name } => format!("{participant} {} joined", name.as_str()),
        Entry::Gone { participant, why } => format!("{participant} {why:?}"),
        Entry::Number { song, .. } => format!("number {}", song.as_str()),
        Entry::Over { why, whole } => format!("over {why:?}{}", if *whole { "" } else { ", not whole" }),
        Entry::Event(event) => {
            let who = |number: Option<u64>| number.map_or("-".into(), |number| number.to_string());
            let places = event.before.or(event.after).map_or(String::new(), |_| format!(" {}>{}", who(event.before), who(event.after)));
            format!("{:?} {} by {} for {}{places}", event.what, letter(&event.title), who(event.actor), who(event.participant))
        }
    }).collect()
}

impl Party {
    pub(super) fn recorded() -> Self {
        let mut party = Self::idle();
        party.recorded = true;
        party.start();
        party
    }

    /// What there is to write since the last time.
    pub(super) fn kept(&mut self) -> Vec<String> {
        self.settle();
        self.settle();
        read_out(&std::mem::take(&mut self.rig.kept))
    }

    /// The host drags an entry of the queue to another place in it.
    pub(super) fn drags(&mut self, from: usize, to: usize) {
        let entry = self.deck.entries.remove(self.deck.at + from);
        self.deck.entries.insert(self.deck.at + to, entry);
        self.changed();
    }

    /// The song has been sounding this far.
    fn reaches(&mut self, position_ms: u64) {
        let measure = super::super::host::Measure { position_ms, sounding: true, at: self.rig.now };
        let todo = self.host.measured(measure, self.rig.now);
        self.perform(todo);
        self.settle();
    }
}

#[test]
fn an_evening_is_kept_as_it_was() {
    let mut party = Party::recorded();
    assert!(party.host.is_recorded());
    assert_eq!(party.kept(), ["began 1"]);
    let (mut jo, mut lee) = (party.join("Jo"), party.join("Lee"));
    party.add(&mut jo, "D");
    party.add(&mut lee, "E");
    party.add(&mut lee, "F");
    assert_eq!(party.kept(), [
        "1 Jo joined", "2 Lee joined", "Added D by 1 for 1 ->1", "number id-D", "Added E by 2 for 2 ->2", "number id-E", "Added F by 2 for 2 ->3", "number id-F",
    ]);

    // The host plays its own, which is followed by what was asked for.
    party.play(&["A", "C"]);
    assert_eq!(party.kept(), ["Played A by - for -"]);
    party.drags(3, 1);
    assert_eq!(party.kept(), ["Moved F by 0 for 2 3>1"]);
    let f = party.pick(&lee, "F");
    party.take_back(&mut lee, f);
    assert_eq!(party.kept(), ["Withdrawn F by 2 for 2"]);
    let e = party.pick(&lee, "E");
    let todo = party.host.clear(e, party.rig.now);
    party.perform(todo);
    assert_eq!(party.kept(), ["HostRemoved E by 0 for 2"]);

    // Heard to its end, and the next left in its middle.
    party.reaches(190_000);
    party.next();
    assert_eq!(party.kept(), ["Played D by - for 1"]);
    party.reaches(60_000);
    party.next();
    assert_eq!(party.kept(), ["Skipped D by - for 1", "Played C by - for -"]);

    party.rig.say(lee.conn, FromGuest::Leave(Default::default()));
    party.host.remove(1, party.rig.now);
    assert_eq!(party.kept(), ["2 Left", "1 Removed"]);
    let sam = party.join("Sam");
    party.rig.hall.gone(sam.conn, party.rig.now, &mut party.rig.world);
    party.pass(10 * MINUTE);
    assert_eq!(party.kept(), ["3 Sam joined"], "away for a while is not gone");
    // A full room takes the place of the one away the longest.
    for number in 1..PLACES {
        party.join(&format!("Guest {number}"));
    }
    party.kept();
    party.join("Ann");
    assert_eq!(party.kept(), ["3 NotBack", "23 Ann joined"]);
    party.host.replace_link(party.rig.now);
    // Every place there is let go with the link, each by its own number and why: the nineteen
    // guests who came after Sam (4 to 22) and Ann (23). Sam (3) and those before had gone already.
    let replaced: Vec<String> = std::iter::once("LinkReplaced  by 0 for -".to_owned())
        .chain((4..=23).map(|participant| format!("{participant} LinkReplaced")))
        .collect();
    assert_eq!(replaced.len(), 1 + PLACES);
    assert_eq!(party.kept(), replaced);
    let todo = party.host.happened(Event::Pressed, party.rig.now);
    party.perform(todo);
    assert_eq!(party.kept(), ["over Ended"]);
    assert!(!party.host.is_recorded());
}

/// One whose place is only held for them when it ends is not said to have been there.
#[test]
fn who_had_gone_was_not_there_at_the_end() {
    let mut party = Party::recorded();
    let eve = party.join("Eve");
    party.join("Kim");
    party.rig.hall.gone(eve.conn, party.rig.now, &mut party.rig.world);
    let todo = party.host.happened(Event::Pressed, party.rig.now);
    party.perform(todo);
    assert_eq!(party.kept(), ["began 1", "1 Eve joined", "2 Kim joined", "1 NotBack", "over Ended"]);
}

/// Settled at Start, by what the host was shown there.
#[test]
fn a_jam_that_is_not_recorded_leaves_nothing_and_says_nothing_more() {
    let mut party = Party::playing();
    let mut jo = party.join("Jo");
    party.add(&mut jo, "D");
    party.next();
    party.next();
    let todo = party.host.happened(Event::Pressed, party.rig.now);
    party.perform(todo);
    party.settle();
    assert!(party.rig.kept.is_empty() && !party.host.is_recorded());
    let all = party.sent.concat();
    assert!(all.contains(r#""record":null"#) && !all.contains(r#""record":{"#) && !all.contains("id-"));
    assert!(!all.contains(&format!(r#""record":{NOTICE}"#)));

    // Nor does what a host says unasked make it one.
    let mut rig = Rig::new();
    assert_eq!(rig.hall.is_recorded(&rig.link.invitation(), rig.now), Some(false));
    rig.host(FromHost::Record(Record { run: rig.run, n: 1, notes: Upto::new(vec![played(1)]).unwrap() }));
    assert!(rig.kept.is_empty() && rig.live());
    let rig = Rig::begun(who(1), waiting_view(), Some(1));
    assert_eq!(rig.hall.is_recorded(&rig.link.invitation(), rig.now), Some(true));
}

fn played(number: u8) -> Note {
    Note { what: Noted::Played, pick: song(number), song: None, title: shown("A song"), artist: shown("A band"), by: None, actor: None, before: None, after: None }
}

impl Rig {
    fn recorded() -> Self {
        Self::begun(who(1), waiting_view(), Some(1))
    }

    fn notes(&mut self, n: u64, notes: Vec<Note>) {
        self.host(FromHost::Record(Record { run: self.run, n, notes: Upto::new(notes).unwrap() }));
    }

    /// How often the host has been told that it is not whole.
    fn told_incomplete(&self) -> usize {
        self.seen.iter().filter(|effect| matches!(effect, Effect::Host { say: ToHost::Incomplete(_), .. })).count()
    }

    /// The host ends it, having noted so many things.
    fn end(&mut self, last: u64) -> Vec<String> {
        self.kept.clear();
        self.host(FromHost::End(app::EndRun { ask: 9, run: self.run, record: None, last: Some(last) }));
        read_out(&self.kept)
    }
}

#[test]
fn what_is_said_twice_is_written_once_and_what_is_missing_shows() {
    let mut rig = Rig::recorded();
    rig.kept.clear();
    rig.notes(1, vec![played(1), played(2)]);
    rig.notes(1, vec![played(1), played(2), played(3)]);
    assert_eq!(rig.kept.len(), 3);
    assert_eq!(rig.told_incomplete(), 0);
    rig.notes(5, vec![played(5)]);
    assert_eq!((rig.kept.len(), rig.told_incomplete()), (4, 1));
    rig.notes(9, vec![played(9)]);
    assert_eq!(rig.told_incomplete(), 1, "once");
    assert_eq!(rig.end(9), ["over Ended, not whole"]);

    // One that names a guest there never was is left out.
    let mut rig = Rig::recorded();
    rig.join("Jo");
    rig.kept.clear();
    rig.notes(1, vec![Note { by: Some(1), ..played(1) }, Note { by: Some(2), ..played(2) }]);
    assert_eq!((rig.kept.len(), rig.told_incomplete()), (1, 1));
}

/// The host's own end with the number of its last note, and no other, makes a history whole.
#[test]
fn only_the_hosts_own_end_makes_it_whole() {
    let noted = || {
        let mut rig = Rig::recorded();
        // (So that the quiet does not end it.)
        rig.fact(Fact::Seat(Some(seat(1, 1, true))));
        rig.notes(1, vec![played(1), played(2)]);
        rig
    };
    assert_eq!(noted().end(2), ["over Ended"]);
    assert_eq!(noted().end(3), ["over Ended, not whole"], "the last was lost on the way");
    let mut rig = Rig::recorded();
    assert_eq!(rig.end(0), ["over Ended"]);
    let mut rig = Rig::recorded();
    rig.host(FromHost::End(app::EndRun { ask: 9, run: rig.run, record: None, last: None }));
    assert_eq!(read_out(&rig.kept), ["began 1", "over Ended, not whole"], "it can not say");
    // The last of them may come with it.
    let mut rig = noted();
    rig.kept.clear();
    let record = Some(Record { run: rig.run, n: 3, notes: Upto::new(vec![played(3)]).unwrap() });
    rig.host(FromHost::End(app::EndRun { ask: 9, run: rig.run, record, last: Some(3) }));
    assert_eq!(read_out(&rig.kept), ["Played A song by - for -", "over Ended"]);

    let device = DeviceId::new(1).unwrap();
    for (fact, why) in [
        (Fact::Closed { device, place: place(1), grace: false }, "HostLost"),
        (Fact::Seat(Some(seat(2, 1, false))), "OtherDevice"),
        (Fact::Car(device), "Car"),
        (Fact::Leaving(device), "Left"),
        (Fact::SignedOut(SessionId::new(1).unwrap()), "SignedOut"),
        (Fact::Restored, "Restored"),
    ] {
        let mut rig = noted();
        rig.kept.clear();
        rig.fact(fact);
        assert_eq!(read_out(&rig.kept), [format!("over {why}, not whole")]);
    }
    // The line did not come back; nothing was heard on it; nothing sounded; its time was up.
    for (fact, ms, pulses, why) in [
        (Some(Fact::Closed { device, place: place(1), grace: true }), GRACE_MS, false, "HostLost"),
        (None, EXPIRE_MS, false, "HostLost"),
        (Some(Fact::Seat(None)), QUIET_MS, true, "Quiet"),
        (None, LASTS_MS, true, "TwelveHours"),
    ] {
        let mut rig = noted();
        rig.kept.clear();
        if let Some(fact) = fact {
            rig.fact(fact);
        }
        rig.pass(ms, pulses);
        assert_eq!(read_out(&rig.kept), [format!("over {why}, not whole")]);
    }
}

/// What the app could not say any more: its line was away and there was more than it holds, or
/// the line went with a note on it. Nothing need be noted after that for it to show.
#[test]
fn what_the_app_lost_shows_at_the_end() {
    let end = |party: &mut Party| {
        let todo = party.host.happened(Event::Pressed, party.rig.now);
        party.perform(todo);
        party.kept().pop().unwrap()
    };
    let away = |party: &mut Party| {
        party.rig.fact(Fact::Closed { device: DeviceId::new(1).unwrap(), place: party.rig.who.place, grace: true });
        let todo = party.host.disconnected(party.rig.now);
        party.perform(todo);
    };
    let back = |party: &mut Party| {
        party.rig.who.place = place(2);
        let todo = party.host.connected(party.rig.now);
        party.perform(todo);
        party.settle();
        assert!(party.host.is_on() && !party.host.is_away());
    };
    // Sixty of them wait while the line is away, and go when it is back; seventy do not.
    for (many, whole) in [(30, "over Ended"), (35, "over Ended, not whole")] {
        let mut party = Party::recorded();
        party.play(&["A", "C"]);
        let mut jo = party.join("Jo");
        for id in ["D", "E"] {
            party.add(&mut jo, id);
        }
        party.kept();
        away(&mut party);
        for _ in 0..many * 2 {
            party.deck.entries.swap(party.deck.at + 1, party.deck.at + 2);
            let todo = party.host.player(party.deck.facts(), true, false, party.rig.now);
            party.perform(todo);
        }
        back(&mut party);
        party.pass(20_000);
        assert_eq!(end(&mut party), whole, "{many}");
    }

    // A song was taken back, and the host ended it before that was answered.
    let mut party = Party::recorded();
    let mut jo = party.join("Jo");
    party.add(&mut jo, "D");
    let pick = party.host.requests()[0].pick;
    party.kept();
    party.rig.seen.clear();
    party.rig.say(jo.conn, FromGuest::Withdraw(guest::TakeBack { n: jo.n + 1, run: jo.welcome.run, generation: jo.welcome.generation, pick }));
    for effect in std::mem::take(&mut party.rig.seen) {
        if let Effect::Host { say, .. } = effect {
            let todo = party.host.told(say, party.rig.now);
            party.perform(todo);
        }
    }
    assert!(party.host.requests().is_empty(), "it is off the list");
    assert_eq!(end(&mut party), "over Ended, not whole");

    // The last thing there was to say went on a line that was dead already.
    let mut party = Party::recorded();
    party.play(&["A", "C"]);
    party.kept();
    party.next();
    party.kept();
    party.reaches(60_000);
    party.deck.turn_to(0);
    let todo = party.host.player(party.deck.facts(), true, false, party.rig.now);
    party.perform(todo);
    let lost = loop {
        let Some(said) = party.host.next(party.rig.now) else {
            party.rig.now += 100;
            continue;
        };
        if let FromHost::Record(record) = said {
            break record;
        }
        party.rig.host(said);
    };
    assert!(!lost.notes.is_empty());
    away(&mut party);
    back(&mut party);
    assert_eq!(party.rig.told_incomplete(), 0, "nobody knows yet");
    assert_eq!(end(&mut party), "over Ended, not whole");
}

/// The line may go with a note on it, or with the word that it is not whole.
#[test]
fn a_line_that_is_lost_hides_nothing() {
    let mut rig = Rig::recorded();
    rig.fact(Fact::Closed { device: DeviceId::new(1).unwrap(), place: place(1), grace: true });
    rig.hall.unwritten(rig.who.account, jam(&rig), true, rig.now, &mut rig.world);
    assert_eq!(rig.told_incomplete(), 0, "there is no line to say it on");
    rig.who.place = place(2);
    let (run, proof, view) = (rig.run, rig.proof, rig.view.clone());
    rig.ask(rig.who, FromHost::Attach(app::Attach { ask: 3, run, proof, view }));
    assert_eq!(rig.told_incomplete(), 1);

    // A request is added when it is seen, whatever became of the answer that said so.
    let mut rig = Rig::recorded();
    let mut jo = rig.join("Jo");
    rig.found(&mut jo, &[1]);
    rig.now += 400;
    rig.add(&mut jo, 1);
    rig.kept.clear();
    rig.publish(|view| view.picks = Upto::new(vec![Pick { pick: song(1), by: 1, title: shown("Title D"), artist: shown("Band") }]).unwrap());
    rig.publish(|view| view.revision += 1);
    assert_eq!(read_out(&rig.kept), ["Added D by 1 for 1 ->1"]);
}

fn jam(rig: &Rig) -> crate::nexus::jam::ids::JamId {
    rig.hall.jam_kept(rig.who.account).expect("a recorded Jam")
}

/// A thousand people and four thousand events. Past the first only new people are left out;
/// past the second nothing more is written, and the Jam goes on.
#[test]
fn a_full_history_stops_and_the_jam_does_not() {
    let mut rig = Rig::recorded();
    // (So that the quiet does not end it.)
    rig.fact(Fact::Seat(Some(seat(1, 1, true))));
    let first = rig.join("First");
    for _ in 1..HISTORY_PEOPLE {
        rig.now += 2_000;
        let guest = rig.join("Jo");
        rig.say(guest.conn, FromGuest::Leave(Default::default()));
        if rig.now % 10_000 == 0 {
            rig.pulse();
        }
    }
    assert_eq!(rig.told_incomplete(), 0);
    rig.kept.clear();
    rig.seen.clear();
    rig.now += 2_000;
    let late = rig.join("Late");
    rig.say(late.conn, FromGuest::Leave(Default::default()));
    assert_eq!((read_out(&rig.kept).len(), rig.told_incomplete()), (0, 1));
    rig.say(first.conn, FromGuest::Leave(Default::default()));
    rig.notes(1, vec![played(1)]);
    assert_eq!(read_out(&rig.kept), ["1 Left", "Played A song by - for -"]);
    assert_eq!(rig.end(1), ["over Ended, not whole"]);

    let mut rig = Rig::recorded();
    let jo = rig.join("Jo");
    rig.kept.clear();
    for n in (1..=HISTORY_EVENTS).step_by(NOTES_IN_ONE) {
        rig.notes(n, (0..NOTES_IN_ONE).map(|at| played(at as u8)).collect());
    }
    assert_eq!((rig.kept.len() as u64, rig.told_incomplete()), (HISTORY_EVENTS, 0));
    rig.notes(HISTORY_EVENTS + 1, vec![played(1)]);
    rig.say(jo.conn, FromGuest::Leave(Default::default()));
    assert_eq!((rig.kept.len() as u64, rig.told_incomplete()), (HISTORY_EVENTS, 1));
    assert!(rig.live() && rig.try_join("Sam").is_ok());
    assert!(rig.end(HISTORY_EVENTS + 1).is_empty(), "it stays as one with no end");
}

/// One failed write, and nothing more of that Jam is written or tried.
#[test]
fn what_could_not_be_written_ends_the_history_and_not_the_jam() {
    let mut rig = Rig::recorded();
    let (account, jam) = (rig.who.account, jam(&rig));
    let effects = rig.hall.unwritten(account, crate::nexus::jam::ids::JamId::from_bytes([77; 16]), true, rig.now, &mut rig.world);
    assert!(effects.is_empty(), "another Jam's");
    for _ in 0..2 {
        let effects = rig.hall.unwritten(account, jam, true, rig.now, &mut rig.world);
        rig.saw(effects);
    }
    assert_eq!(rig.told_incomplete(), 1);
    rig.kept.clear();
    rig.join("Jo");
    rig.notes(1, vec![played(1)]);
    assert!(rig.kept.is_empty() && rig.end(1).is_empty());

    // One the host has deleted while it is on is not said to be missing anything.
    let mut rig = Rig::recorded();
    let effects = rig.hall.unwritten(account, self::jam(&rig), false, rig.now, &mut rig.world);
    rig.saw(effects);
    rig.kept.clear();
    rig.join("Jo");
    assert!(rig.kept.is_empty() && rig.told_incomplete() == 0);
}

#[test]
fn deleting_the_listening_data_ends_a_jam_that_is_recorded_and_no_other() {
    let mut rig = Rig::recorded();
    let jo = rig.join("Jo");
    rig.kept.clear();
    let effects = rig.hall.erased(rig.who.account, rig.now, &mut rig.world);
    rig.saw(effects);
    assert_eq!((rig.over(), rig.live()), (Some(Ending::Erased), false));
    assert_eq!(rig.closes(), [(jo.conn, Closing::Ended)]);
    assert!(rig.kept.is_empty(), "there is nothing left to end");

    let mut rig = Rig::new();
    assert!(rig.hall.erased(rig.who.account, rig.now, &mut rig.world).is_empty() && rig.live());
}

#[test]
fn the_host_is_told_once_that_it_is_not_whole() {
    let mut party = Party::recorded();
    let account = party.rig.who.account;
    let jam = jam(&party.rig);
    for line in 2..5 {
        let effects = party.rig.hall.unwritten(account, jam, true, party.rig.now, &mut party.rig.world);
        party.rig.saw(effects);
        // The line goes and comes: the server says it again, and the host has heard it.
        party.settle();
        party.rig.fact(Fact::Closed { device: DeviceId::new(1).unwrap(), place: party.rig.who.place, grace: true });
        let todo = party.host.disconnected(party.rig.now);
        party.perform(todo);
        party.rig.who.place = place(line);
        let todo = party.host.connected(party.rig.now);
        party.perform(todo);
        party.settle();
        assert!(party.host.is_on() && !party.host.is_away());
    }
    assert_eq!(party.news.iter().filter(|news| matches!(news, Do::Incomplete)).count(), 1);
}

/// Edits of the host's and of guests that would be mistaken for one another.
#[test]
fn nothing_is_made_up() {
    // Chosen and not begun, refused by the player, and put in with a whole new queue.
    let mut party = Party::recorded();
    let mut jo = party.join("Jo");
    party.play(&["A", "C"]);
    party.kept();
    party.deck.stuck = true;
    party.add(&mut jo, "D");
    assert!(party.kept().is_empty(), "it never came into the queue");
    party.add(&mut jo, "E");
    party.add(&mut jo, "F");
    party.kept();
    party.play(&["B", "C"]);
    assert_eq!(party.kept(), ["Skipped A by - for -", "Played B by - for -"]);
    party.falls_silent();
    assert!(party.kept().is_empty());

    // A station is no song. Coming back from it, what waited is where it was.
    party.put(vec![Track { radio_url: "https://radio.example.org/live".into(), ..track("Station") }]);
    assert_eq!(party.kept(), ["Skipped B by - for -"]);

    // One that could not be begun is passed over.
    let todo = party.host.measured(super::super::host::Measure::default(), party.rig.now);
    party.perform(todo);
    let at = party.deck.at + 1;
    party.deck.turn_to(at);
    let todo = party.host.player(party.deck.facts(), true, true, party.rig.now);
    party.perform(todo);
    party.next();
    assert_eq!(party.kept(), ["Skipped E by - for 1", "Played F by - for 1"]);
}

/// Asked for while nothing played, so that the player stood on it, and gone before it began.
#[test]
fn what_never_began_was_not_skipped() {
    let stood_on = || {
        let mut party = Party::recorded();
        let mut jo = party.join("Jo");
        party.add(&mut jo, "D");
        let d = party.host.requests()[0].pick;
        let Some(Do::Play(song, None)) = party.host.play(d) else { panic!("it waits") };
        (party.deck.entries, party.deck.at) = (vec![*song, track("C")], 0);
        party.deck.turn_to(0);
        let todo = party.host.carried(party.deck.facts(), false, party.rig.now);
        party.perform(todo);
        party.kept();
        assert_eq!(party.host.requests().len(), 1, "it waits, and the player is on it");
        (party, jo, d)
    };
    for app_tells_first in [false, true] {
        let (mut party, mut jo, d) = stood_on();
        party.deck.tells_first = app_tells_first;
        assert_eq!(party.take_back(&mut jo, d), Outcome::Withdrawn);
        assert_eq!(party.kept(), ["Withdrawn D by 1 for 1"], "{app_tells_first}");

        let (mut party, _, d) = stood_on();
        party.deck.tells_first = app_tells_first;
        let todo = party.host.clear(d, party.rig.now);
        party.perform(todo);
        assert_eq!(party.kept(), ["HostRemoved D by 0 for 1"], "{app_tells_first}");
    }
}

#[test]
fn the_last_of_it_goes_with_the_end() {
    let mut party = Party::recorded();
    party.play(&["A", "C"]);
    party.kept();
    party.deck.turn_to(1);
    let todo = party.host.player(party.deck.facts(), true, false, party.rig.now);
    party.perform(todo);
    let todo = party.host.measured(super::super::host::Measure { position_ms: 1, sounding: true, at: party.rig.now }, party.rig.now);
    party.perform(todo);
    let todo = party.host.happened(Event::Quit, party.rig.now);
    party.perform(todo);
    let kept = party.kept();
    assert_eq!(kept, ["Skipped A by - for -", "Played C by - for -", "over Ended"]);
}

/// A history adds no message to a second: what it has to say waits for those of the Jam's own
/// that there is room for, several together.
#[test]
fn a_history_takes_no_room_on_the_line() {
    let busiest = |recorded: bool| {
        let mut party = Party::idle();
        party.recorded = recorded;
        party.play(&["A", "C"]);
        party.start();
        let mut jo = party.join("Jo");
        for id in ["D", "E", "F", "G", "H"] {
            party.add(&mut jo, id);
        }
        party.line.clear();
        for _ in 0..30 {
            let last = party.deck.at + 5;
            party.deck.entries.swap(party.deck.at + 1, last);
            let todo = party.host.player(party.deck.facts(), true, false, party.rig.now);
            party.perform(todo);
            party.pass(100);
        }
        party.pass(10_000);
        let most = party.line.iter().map(|from| party.line.iter().filter(|at| (*from..from + 1_000).contains(at)).count()).max();
        (most, party.rig.kept.len())
    };
    let ((plain, none), (recorded, some)) = (busiest(false), busiest(true));
    assert!(none == 0 && some > 60, "{some}");
    assert!(recorded <= plain, "{recorded:?} and {plain:?} without");
}

/// J6: what a guest steered is kept as that guest's doing, under its own word; one said to be
/// done by a guest there never was is left out, and the history says it is not whole.
#[test]
fn a_guests_steering_is_kept_as_theirs() {
    let mut rig = Rig::recorded();
    rig.join("Jo");
    rig.kept.clear();
    let did = |what, actor, before, after| Note { what, actor: Some(actor), before, after, ..played(4) };
    // (Eight go in one record at most.)
    rig.notes(1, vec![
        did(Noted::Paused, 1, None, None), did(Noted::Resumed, 1, None, None), did(Noted::Seeked, 1, None, None),
        did(Noted::Skipped, 1, None, None), did(Noted::Jumped, 1, None, None), did(Noted::WentBack, 1, None, None),
        did(Noted::Removed, 1, None, None), did(Noted::Moved, 1, Some(3), Some(1)),
    ]);
    rig.notes(9, vec![did(Noted::Cleared, 1, Some(12), None), did(Noted::Shuffle, 1, None, Some(1)), did(Noted::Repeat, 1, None, Some(2))]);
    assert_eq!(read_out(&rig.kept), [
        "Paused A song by 1 for -", "Resumed A song by 1 for -", "Seeked A song by 1 for -", "Skipped A song by 1 for -",
        "Jumped A song by 1 for -", "WentBack A song by 1 for -", "Removed A song by 1 for -", "Moved A song by 1 for - 3>1",
        "Cleared A song by 1 for - 12>-", "Shuffle A song by 1 for - ->1", "Repeat A song by 1 for - ->2",
    ]);
    assert_eq!(rig.told_incomplete(), 0);
    // The host's own move is the host's, and the player's own skip nobody's, as before.
    rig.kept.clear();
    rig.notes(12, vec![Note { what: Noted::Moved, before: Some(2), after: Some(1), ..played(5) }, Note { what: Noted::Skipped, ..played(6) }]);
    assert_eq!(read_out(&rig.kept), ["Moved A song by 0 for - 2>1", "Skipped A song by - for -"]);
    rig.kept.clear();
    rig.notes(14, vec![did(Noted::Paused, 2, None, None)]);
    assert_eq!((rig.kept.len(), rig.told_incomplete()), (0, 1));
}

/// J6 (the lead's rulings of 16 Dec): a guest's steering kept as it was, at the PC.
mod steered {
    use super::super::host::{Party, arrives, entry_of, pressed, shown_to, steer_on, track};
    use super::*;
    use crate::nexus::jam::app::{MoveTo, OnEntry, OnSong, Repeat, RepeatTo, SeekTo, Switch};
    use crate::nexus::jam::host::Queue;

    /// A Jam kept on record, playing A with B queued by hand and C next on the album, and a guest.
    fn playing() -> (Party, Guest) {
        let mut party = Party::recorded();
        party.play(&["A", "C"]);
        party.queue("B");
        let sam = party.join("Sam");
        party.kept();
        (party, sam)
    }

    /// What the host does by hand while a guest's steer is on its way is the host's, and the
    /// steer alone is the guest's.
    #[test]
    fn the_hosts_own_doing_meanwhile_is_the_hosts() {
        let (mut party, mut sam) = playing();
        let mut lee = party.join("Lee");
        for id in ["D", "E"] {
            assert_eq!(party.add(&mut lee, id), Outcome::Added);
        }
        assert_eq!(party.deck.order(), "A B D E C");
        party.kept();
        let view = shown_to(&mut party, &sam);
        let held = pressed(&mut party, &mut sam, view.revision, guest::Act::Pause(OnSong { song: view.now.map(|now| now.song) }));
        // The app has it to do, and has not done it yet.
        let todo = party.host.told(ToHost::Apply(held), party.rig.now);
        assert!(matches!(&todo[..], [Do::Steer { .. }]));
        party.drags(3, 1);
        party.perform(todo);
        assert_eq!(party.deck.order(), "A E B D C");
        assert_eq!(party.kept(), ["Moved E by 0 for 2 2>1", "Paused A by 1 for -"]);
    }

    /// A song of the host's that a guest takes out is kept by its own title, not the playing one's.
    #[test]
    fn a_host_song_taken_out_is_kept_by_its_own_title() {
        let (mut party, mut sam) = playing();
        let view = shown_to(&mut party, &sam);
        let c = entry_of(&view, "C");
        assert_eq!(steer_on(&mut party, &mut sam, view.revision, guest::Act::Remove(OnEntry { entry: c })), Outcome::Removed);
        assert_eq!(party.kept(), ["Removed C by 1 for -"]);
    }

    /// Nothing of a station is kept: what a guest does to it leaves no title and no address.
    #[test]
    fn nothing_of_a_station_is_kept() {
        let (mut party, mut sam) = playing();
        party.put(vec![Track { radio_url: "https://radio.example.org/live".into(), ..track("Station") }]);
        party.kept();
        for act in [guest::Act::Pause(OnSong { song: None }), guest::Act::Play(OnSong { song: None })] {
            let view = shown_to(&mut party, &sam);
            assert_eq!(steer_on(&mut party, &mut sam, view.revision, act), Outcome::Done);
        }
        let kept = party.kept();
        assert!(kept.is_empty(), "{kept:?}");
        assert!(!format!("{:?}", party.rig.kept).contains("radio.example.org"));
    }

    /// A jump or a back is one note, the guest's, and the song left is not also said to be skipped.
    #[test]
    fn a_jump_or_a_back_is_one_note() {
        let (mut party, mut sam) = playing();
        let view = shown_to(&mut party, &sam);
        let c = entry_of(&view, "C");
        assert_eq!(steer_on(&mut party, &mut sam, view.revision, guest::Act::Jump(OnEntry { entry: c })), Outcome::Done);
        assert_eq!(party.kept(), ["Jumped C by 1 for -"]);
        party.sounds();
        assert_eq!(party.kept(), ["Played C by - for -"]);
        let view = shown_to(&mut party, &sam);
        let back = guest::Act::Back(OnSong { song: view.now.map(|now| now.song) });
        assert_eq!(steer_on(&mut party, &mut sam, view.revision, back), Outcome::Done);
        assert_eq!(party.kept(), ["WentBack A by 1 for -"]);
        party.sounds();
        party.kept();
        // A skip is said as the song is left, and once.
        let view = shown_to(&mut party, &sam);
        let skip = guest::Act::Skip(OnSong { song: view.now.map(|now| now.song) });
        let held = pressed(&mut party, &mut sam, view.revision, skip);
        let (_, answer) = arrives(&mut party, held);
        assert_eq!(answer, Some(Ok(())));
        assert_eq!(party.kept(), ["Skipped A by 1 for -"]);
    }

    /// The nine words J6 writes, as `read_out` begins them.
    const STEERED: [&str; 9] = ["Removed ", "Jumped ", "WentBack ", "Cleared ", "Paused ", "Resumed ", "Seeked ", "Shuffle ", "Repeat "];

    /// The lead's rulings on `jams3` (16 Dec), one: with "Keep a history of my Jams" off, none of
    /// what a guest steers is written, by the rule that keeps the rest out. Not fewer: none.
    #[test]
    fn a_jam_not_kept_keeps_none_of_a_guests_steering() {
        let mut party = Party::playing();
        let mut sam = party.join("Sam");
        for id in ["D", "E", "F"] {
            assert_eq!(party.add(&mut sam, id), Outcome::Added);
        }
        let mut outcomes = Vec::new();
        for step in 0..11 {
            party.pass(6_000);
            let view = shown_to(&mut party, &sam);
            let on = || OnSong { song: view.now.as_ref().map(|now| now.song) };
            let act = match step {
                0 => guest::Act::Pause(on()),
                1 => guest::Act::Play(on()),
                2 => guest::Act::Seek(SeekTo { song: view.now.as_ref().expect("playing").song, to_ms: 30_000 }),
                3 => guest::Act::Skip(on()),
                4 => guest::Act::Back(on()),
                5 => guest::Act::Jump(OnEntry { entry: entry_of(&view, "C") }),
                6 => guest::Act::Remove(OnEntry { entry: entry_of(&view, "D") }),
                7 => guest::Act::Move(MoveTo { entry: entry_of(&view, "F"), after: None }),
                8 => guest::Act::Shuffle(Switch { on: true }),
                9 => guest::Act::Repeat(RepeatTo { mode: Repeat::All }),
                _ => guest::Act::Clear(Default::default()),
            };
            outcomes.push(steer_on(&mut party, &mut sam, view.revision, act));
            if matches!(step, 3 | 4 | 5) {
                party.sounds();
            }
        }
        use Outcome::{Cleared, Done, Moved, Removed, Skipped};
        assert_eq!(outcomes, [Done, Done, Done, Skipped, Done, Done, Removed, Moved, Done, Done, Cleared]);
        party.settle();
        assert!(party.rig.kept.is_empty() && !party.host.is_recorded());
        let all = party.sent.concat();
        assert!(all.contains(r#""record":null"#) && !all.contains(r#""record":{"#), "{all}");
        for word in ["removed", "jumped", "went_back", "cleared", "paused", "resumed", "seeked", "shuffle", "repeat"] {
            assert!(!all.contains(&format!(r#""what":"{word}""#)), "{word}");
        }
    }

    /// Two: what the host does by hand at its own player stays unwritten, as before J6, even
    /// right after a guest's steer. Only release 1's own entries are kept of it: a song played
    /// or passed by the player (nobody's), and a guest's request moved or taken out by the host.
    #[test]
    fn the_hosts_own_steering_is_not_written() {
        let (mut party, mut sam) = playing();
        for id in ["D", "E"] {
            assert_eq!(party.add(&mut sam, id), Outcome::Added);
        }
        assert_eq!(party.deck.order(), "A B D E C");
        party.reaches(20_000);
        party.kept();
        let view = shown_to(&mut party, &sam);
        assert_eq!(steer_on(&mut party, &mut sam, view.revision, guest::Act::Pause(OnSong { song: view.now.map(|now| now.song) })), Outcome::Done);
        assert_eq!(party.kept(), ["Paused A by 1 for -"]);

        // Play, pause and play again, and a move through the song.
        for wants in [true, false, true] {
            let todo = party.host.player(party.deck.facts(), wants, false, party.rig.now);
            party.perform(todo);
            party.settle();
        }
        party.reaches(120_000);
        // Shuffle on, repeat all, and both off again.
        for (shuffle, repeat) in [(true, Repeat::Off), (true, Repeat::All), (false, Repeat::One), (false, Repeat::Off)] {
            let facts = Queue { shuffle, repeat, ..party.deck.facts() };
            let todo = party.host.player(facts, true, false, party.rig.now);
            party.perform(todo);
            party.settle();
        }
        assert_eq!(party.kept(), Vec::<String>::new());
        // A request dragged first: release 1's move, the host's.
        party.drags(3, 1);
        assert_eq!(party.kept(), ["Moved E by 0 for 1 2>1"]);
        // Skip, back and a jump to C.
        party.next();
        assert_eq!(party.kept(), ["Skipped A by - for -", "Played E by - for 1"]);
        party.deck.turn_to(party.deck.at - 1);
        party.sounds();
        assert_eq!(party.kept(), ["Skipped E by - for 1", "Played A by - for -"]);
        // (Played from the queue, as the app does it: brought next, and begun.)
        let c = party.deck.entries.iter().position(|song| song.id == "id-C").expect("C");
        let song = party.deck.entries.remove(c);
        let to = party.deck.at + 1;
        party.deck.entries.insert(to, song);
        party.deck.turn_to(to);
        party.sounds();
        assert_eq!(party.kept(), ["Skipped A by - for -", "Played C by - for -"]);
        // A song of its own taken out, a request taken out, and the rest cleared.
        party.deck.entries.retain(|song| song.id != "id-B");
        party.changed();
        party.deck.entries.retain(|song| song.id != "id-D");
        party.changed();
        let at = party.deck.at;
        party.deck.entries.truncate(at + 1);
        party.changed();
        let kept = party.kept();
        assert!(kept.iter().all(|line| !STEERED.iter().any(|word| line.starts_with(word))), "{kept:?}");
        assert_eq!(kept, ["HostRemoved D by 0 for 1"]);
    }
}
