//! J6, the first read of slice 1 (16 Dec) and the lead's rulings on it: steering at the edges
//! of `waiting`, what a Clear takes, what the history may say, and the PC's own checks.

use super::host::{Party, arrives, entry_of, pressed, shown_to, steer_on, track};
use super::*;
use crate::model::Song as Track;
use crate::nexus::jam::app::{MoveTo, OnEntry, OnSong, RepeatTo, SeekTo, Switch};
use crate::nexus::jam::host::{Do, Measure, Seat as Place};

/// A steer said against the state the guest is shown now.
fn steer_now(party: &mut Party, guest: &mut Guest, act: guest::Act) -> Outcome {
    let revision = shown_to(party, guest).revision;
    steer_on(party, guest, revision, act)
}

fn clear() -> guest::Act {
    guest::Act::Clear(Default::default())
}

/// A party whose host has a paused queue of its own, which nobody has heard, and then starts a
/// Jam (kept on record if `recorded`).
fn paused(songs: Vec<Track>, recorded: bool) -> Party {
    let mut party = Party::idle();
    party.deck.entries = songs;
    let todo = party.host.player(party.deck.facts(), false, false, party.rig.now);
    party.perform(todo);
    party.recorded = recorded;
    party.start();
    party
}

fn twenty() -> Vec<Track> {
    (1..=20).map(|number| track(&format!("P{number}"))).collect()
}

fn order_of_twenty() -> String {
    (1..=20).map(|number| format!("P{number}")).collect::<Vec<_>>().join(" ")
}

/// Ruling 1: what a Clear takes is only what that guest's view showed. Leo saw only Mia's
/// request while nothing played; the host then plays its own paused queue, and Leo's Clear on
/// what he saw takes the request alone, and none of the twenty songs he never saw.
#[test]
fn a_clear_on_what_waited_takes_none_of_the_hosts_paused_queue() {
    let mut party = paused(twenty(), false);
    let (mut mia, leo) = (party.join("Mia"), party.join("Leo"));
    assert_eq!(party.add(&mut mia, "D"), Outcome::Added);
    let seen = shown_to(&mut party, &leo);
    assert_eq!((seen.state, seen.queue.len()), (State::Waiting, 1));
    // The host presses Play on its own paused queue: Mia's request goes in after the first.
    party.sounds();
    party.settle();
    assert_eq!(party.deck.order(), format!("P1 D {}", order_of_twenty().trim_start_matches("P1 ")));
    let mut leo = leo;
    assert_eq!(steer_on(&mut party, &mut leo, seen.revision, clear()), Outcome::Cleared);
    assert_eq!(party.deck.order(), order_of_twenty(), "only the request went");
}

/// Ruling 2: while nothing plays, shuffle and repeat are the host's own: `changed` at the
/// server, and at the PC if one reached it, and nothing is changed.
#[test]
fn shuffle_and_repeat_while_nothing_plays_are_changed() {
    let mut party = paused(twenty(), false);
    let mut sam = party.join("Sam");
    for act in [guest::Act::Shuffle(Switch { on: true }), guest::Act::Repeat(RepeatTo { mode: app::Repeat::All })] {
        let view = shown_to(&mut party, &sam);
        assert_eq!(steer_on(&mut party, &mut sam, view.revision, act), Outcome::Changed);
    }
    for change in [Change::Shuffle(Switch { on: true }), Change::Repeat(RepeatTo { mode: app::Repeat::One })] {
        let view = shown_to(&mut party, &sam);
        let held = pressed(&mut party, &mut sam, view.revision, guest::Act::Pause(OnSong { song: None }));
        let (did, answer) = arrives(&mut party, Apply { change, ..held });
        assert!(did.is_empty(), "something done at the player");
        assert_eq!(answer, Some(Err(WhyNot::Changed)));
    }
    assert_eq!(party.deck.order(), order_of_twenty());
}

/// Ruling 3: nothing of a song or station that guests have not been shown leaves the PC, in a
/// note or anything else: every steer accepted while nothing plays, history on, beside a paused
/// song of the host's and beside a paused station.
#[test]
fn nothing_paused_of_the_hosts_is_in_what_a_guests_steering_sends() {
    let station = Track { radio_url: "https://radio.example.org/live".into(), ..track("Station") };
    for songs in [vec![track("Paused"), track("Paused Two")], vec![station]] {
        let mut party = paused(songs, true);
        let (mut jo, mut sam) = (party.join("Jo"), party.join("Sam"));
        for id in ["D", "E", "F", "G"] {
            assert_eq!(party.add(&mut jo, id), Outcome::Added);
        }
        let view = shown_to(&mut party, &sam);
        let (e, g) = (entry_of(&view, "E"), entry_of(&view, "G"));
        let pause = guest::Act::Pause(OnSong { song: None });
        assert_eq!(steer_on(&mut party, &mut sam, view.revision, pause), Outcome::Done);
        let moved = guest::Act::Move(MoveTo { entry: g, after: None });
        assert_eq!(steer_now(&mut party, &mut sam, moved), Outcome::Moved);
        assert_eq!(steer_now(&mut party, &mut sam, guest::Act::Remove(OnEntry { entry: e })), Outcome::Removed);
        // (Refused while nothing plays; before ruling 2 they were made, and said with the song.)
        for act in [guest::Act::Shuffle(Switch { on: true }), guest::Act::Repeat(RepeatTo { mode: app::Repeat::All })] {
            assert_eq!(steer_now(&mut party, &mut sam, act), Outcome::Changed);
        }
        // The clear, beside the host's paused song or station.
        assert_eq!(steer_now(&mut party, &mut sam, clear()), Outcome::Cleared);
        assert_eq!(party.add(&mut jo, "H"), Outcome::Added);
        let h = entry_of(&shown_to(&mut party, &sam), "H");
        assert_eq!(steer_now(&mut party, &mut sam, guest::Act::Jump(OnEntry { entry: h })), Outcome::Done);
        party.falls_silent();
        assert_eq!(party.add(&mut jo, "A"), Outcome::Added);
        assert_eq!(steer_now(&mut party, &mut sam, guest::Act::Play(OnSong { song: None })), Outcome::Done);
        party.pass(30_000);
        let all = party.sent.concat();
        assert!(all.contains(r#""record":{"#), "a Jam kept on record");
        for private in ["Paused", "id-P", "Station", "id-Station", "radio.example", "Private album", "art-P"] {
            assert!(!all.contains(private), "{private}");
        }
    }
}

/// Ruling 4: a request is the Jam's wherever it waits. In the host's stopped queue, Remove and
/// Clear take it out and touch nothing else there, Jump begins it as Play would, and Move of it
/// stays `changed`. A guest is never told "cleared" while something they were shown stays.
#[test]
fn a_request_the_stopped_queue_holds_is_the_jams() {
    let mut party = Party::playing();
    let (mut jo, mut sam, mut lee) = (party.join("Jo"), party.join("Sam"), party.join("Lee"));
    for id in ["D", "E"] {
        assert_eq!(party.add(&mut jo, id), Outcome::Added);
    }
    party.falls_silent();
    assert_eq!(party.deck.order(), "A B D E C");
    let view = shown_to(&mut party, &sam);
    assert_eq!(view.state, State::Waiting);
    let (d, e) = (entry_of(&view, "D"), entry_of(&view, "E"));
    assert_eq!(steer_on(&mut party, &mut sam, view.revision, guest::Act::Move(MoveTo { entry: e, after: None })), Outcome::Changed);
    assert_eq!(party.deck.order(), "A B D E C");
    let view = shown_to(&mut party, &sam);
    assert_eq!(steer_on(&mut party, &mut sam, view.revision, guest::Act::Remove(OnEntry { entry: d })), Outcome::Removed);
    assert_eq!(party.deck.order(), "A B E C", "only D, and nothing else of the host's");
    assert_eq!(party.board(&sam), "Waiting: E(Jo)");
    // A request in no queue and one in the stopped queue, both shown: a clear takes both.
    assert_eq!(party.add(&mut lee, "F"), Outcome::Added);
    let view = shown_to(&mut party, &sam);
    assert_eq!(steer_on(&mut party, &mut sam, view.revision, clear()), Outcome::Cleared);
    assert_eq!(party.deck.order(), "A B C");
    assert_eq!(party.board(&sam), "Waiting: ");
    // Jump on one there begins it, as Play would.
    assert_eq!(party.add(&mut jo, "G"), Outcome::Added);
    party.sounds();
    party.settle();
    party.falls_silent();
    let view = shown_to(&mut party, &sam);
    let g = entry_of(&view, "G");
    assert_eq!(steer_on(&mut party, &mut sam, view.revision, guest::Act::Jump(OnEntry { entry: g })), Outcome::Done);
    let view = shown_to(&mut party, &sam);
    assert_eq!((view.state, view.now.map(|now| now.song)), (State::Playing, Some(g)));
}

/// Ruling 4, where the stopped queue stands on a request: a clear takes that one too.
#[test]
fn a_clear_takes_the_request_the_stopped_queue_stands_on() {
    let mut party = Party::playing();
    let (mut jo, mut sam) = (party.join("Jo"), party.join("Sam"));
    assert_eq!(party.add(&mut jo, "D"), Outcome::Added);
    party.next();
    // The player comes to D, paused before a note of it is heard, and is left.
    let to = party.deck.at + 1;
    party.deck.turn_to(to);
    let todo = party.host.player(party.deck.facts(), false, false, party.rig.now);
    party.perform(todo);
    party.falls_silent();
    assert_eq!(party.deck.order(), "D C");
    let view = shown_to(&mut party, &sam);
    assert_eq!(party.board(&sam), "Waiting: D(Jo)");
    assert_eq!(steer_on(&mut party, &mut sam, view.revision, clear()), Outcome::Cleared);
    assert_eq!(party.deck.order(), "C");
    assert_eq!(party.board(&sam), "Waiting: ");
}

/// Ruling 5: a request counts as shown from the first state actually sent with it. Leo's clear
/// on a state from before Mia's request keeps it; on the state that showed it, it takes it.
#[test]
fn a_request_is_first_shown_by_the_state_that_has_it() {
    let mut party = Party::new();
    let (mut mia, mut leo) = (party.join("Mia"), party.join("Leo"));
    assert_eq!(party.add(&mut mia, "D"), Outcome::Added);
    let before = shown_to(&mut party, &leo).revision;
    assert_eq!(party.add(&mut mia, "E"), Outcome::Added);
    let seen = shown_to(&mut party, &leo);
    assert_eq!(seen.queue.len(), 2, "D and E are shown");
    assert_eq!(steer_on(&mut party, &mut leo, before, clear()), Outcome::Cleared);
    assert_eq!(party.board(&leo), "Waiting: E(Mia)", "a clear on a state before E keeps it");
    assert_eq!(steer_on(&mut party, &mut leo, seen.revision, clear()), Outcome::Cleared);
    assert_eq!(party.board(&leo), "Waiting: ");
}

/// Ruling 6: a guest's Play or Jump that begins the music while nothing plays is answered once
/// the player has it, and not before; another's press meanwhile is `changed`; and it is kept in
/// the history under that guest.
#[test]
fn a_press_that_begins_the_music_is_answered_once_it_has() {
    let mut party = Party::recorded();
    let (mut jo, mut sam) = (party.join("Jo"), party.join("Sam"));
    for id in ["D", "E"] {
        assert_eq!(party.add(&mut jo, id), Outcome::Added);
    }
    party.kept();
    let view = shown_to(&mut party, &sam);
    assert_eq!(steer_on(&mut party, &mut sam, view.revision, guest::Act::Play(OnSong { song: None })), Outcome::Done);
    assert_eq!(party.kept(), ["Resumed D by 2 for -", "Played D by - for 1"]);
    // Jump on E once nothing plays again, held at the host while the player is brought to it.
    party.falls_silent();
    let view = shown_to(&mut party, &sam);
    let e = entry_of(&view, "E");
    let held = pressed(&mut party, &mut sam, view.revision, guest::Act::Jump(OnEntry { entry: e }));
    let from = party.sent.len();
    let todo = party.host.told(ToHost::Apply(held.clone()), party.rig.now);
    assert!(matches!(&todo[..], [Do::Jump(_, Some(_), false)]), "the request begun");
    party.pass(1_000);
    let said = |party: &Party, op: u64| party.sent[from..].iter().any(|text| matches!(FromHost::read(text.as_bytes()), Ok(FromHost::Applied(it)) if it.op == op));
    assert!(!said(&party, held.op), "not answered before the player has it");
    // Jo's Play on the same state meanwhile, as the server sends it once it has given up on
    // Sam's: the host is still bringing the player to E, and refuses it.
    let name = Label::typed("Jo").expect("a name");
    let second = Apply { op: held.op + 1, participant: jo.welcome.participant, name, change: Change::Play(OnSong { song: None }), ..held.clone() };
    let (did, answer) = arrives(&mut party, second);
    assert!(did.is_empty(), "something done at the player");
    assert_eq!(answer, Some(Err(WhyNot::Changed)));
    party.perform(todo);
    party.settle();
    assert!(said(&party, held.op), "answered once it has");
    assert_eq!(party.kept(), ["Jumped E by 2 for -", "Played E by - for 1"]);
}

/// Ruling 7: a Clear that takes nothing writes no history line, playing or not.
#[test]
fn a_clear_that_takes_nothing_is_not_kept() {
    let mut party = Party::recorded();
    party.play(&["A"]);
    let mut sam = party.join("Sam");
    party.kept();
    let view = shown_to(&mut party, &sam);
    assert_eq!(view.queue.len(), 0);
    assert_eq!(steer_on(&mut party, &mut sam, view.revision, clear()), Outcome::Cleared);
    assert_eq!(party.kept(), Vec::<String>::new());
    party.falls_silent();
    let view = shown_to(&mut party, &sam);
    assert_eq!(steer_on(&mut party, &mut sam, view.revision, clear()), Outcome::Cleared);
    assert_eq!(party.kept(), Vec::<String>::new());
}

/// Ruling 8: a request moved past those queued by hand is still in the queue: it is kept as
/// moved, and not as taken out.
#[test]
fn a_request_moved_past_the_queued_is_kept_as_moved() {
    let mut party = Party::recorded();
    party.play(&["A", "C"]);
    party.queue("B");
    let (mut jo, mut sam) = (party.join("Jo"), party.join("Sam"));
    assert_eq!(party.add(&mut jo, "D"), Outcome::Added);
    assert_eq!(party.deck.order(), "A B D C");
    party.kept();
    let view = shown_to(&mut party, &sam);
    let (d, c) = (entry_of(&view, "D"), entry_of(&view, "C"));
    assert_eq!(steer_on(&mut party, &mut sam, view.revision, guest::Act::Move(MoveTo { entry: d, after: Some(c) })), Outcome::Moved);
    assert_eq!(party.deck.order(), "A B C D");
    assert_eq!(party.kept(), ["Moved D by 2 for - 2>3"]);
}

/// Ruling 9, as ruled again after the second read: a song whose length is not known has no
/// place in it to go to (the player would begin it again). The seek is refused `changed`, and
/// nothing is done at the player.
#[test]
fn a_seek_in_a_song_of_no_known_length_is_refused() {
    let mut party = Party::idle();
    party.put(vec![Track { duration: 0, ..track("A") }]);
    party.start();
    let mut sam = party.join("Sam");
    let view = shown_to(&mut party, &sam);
    let song = view.now.expect("playing").song;
    let held = pressed(&mut party, &mut sam, view.revision, guest::Act::Seek(SeekTo { song, to_ms: 90_000 }));
    let (did, answer) = arrives(&mut party, held);
    assert!(did.is_empty(), "nothing at the player");
    assert_eq!(answer, Some(Err(WhyNot::Changed)));
}

/// Already so: Play while it plays, and shuffle or repeat as they are, do nothing at the player
/// and say nothing in the history, and are answered as done.
#[test]
fn what_is_already_so_is_done_with_nothing_done() {
    let mut party = Party::recorded();
    party.play(&["A", "C"]);
    let mut sam = party.join("Sam");
    party.kept();
    for act in [guest::Act::Play(OnSong { song: None }), guest::Act::Shuffle(Switch { on: false }), guest::Act::Repeat(RepeatTo { mode: app::Repeat::Off })] {
        let view = shown_to(&mut party, &sam);
        let act = match act {
            guest::Act::Play(_) => guest::Act::Play(OnSong { song: view.now.as_ref().map(|now| now.song) }),
            act => act,
        };
        let held = pressed(&mut party, &mut sam, view.revision, act.clone());
        let (did, answer) = arrives(&mut party, held);
        assert!(did.is_empty(), "{act:?}");
        assert_eq!(answer, Some(Ok(())), "{act:?}");
    }
    assert_eq!(party.kept(), Vec::<String>::new());
}

/// Only the last 256 states are kept for a Clear to be said against; one older is `changed`.
#[test]
fn a_clear_on_a_state_older_than_those_kept_is_changed() {
    let mut party = Party::playing();
    let mut sam = party.join("Sam");
    let first = shown_to(&mut party, &sam).revision;
    for step in 0..300u64 {
        party.pass(1_100);
        let at = party.rig.now;
        let todo = party.host.measured(Measure { position_ms: (step % 2) * 100_000, sounding: true, at }, at);
        party.perform(todo);
    }
    let kept = party.host.kept();
    assert!(kept.iter().all(|(_, held, most)| held <= most), "{kept:?}");
    assert!(shown_to(&mut party, &sam).revision > first + 256);
    assert_eq!(steer_on(&mut party, &mut sam, first, clear()), Outcome::Changed);
    assert_eq!(party.deck.order(), "A B C");
}

/// What the server let through on a state that has moved on is asked again at the PC, each
/// steer by what it names: the song it was pressed on, or an entry that is gone.
#[test]
fn the_pc_asks_each_steer_of_the_player_as_it_is_now() {
    let mut party = Party::playing();
    let (mut jo, mut sam) = (party.join("Jo"), party.join("Sam"));
    assert_eq!(party.add(&mut jo, "D"), Outcome::Added);
    let view = shown_to(&mut party, &sam);
    let playing = view.now.as_ref().expect("playing").song;
    let (b, d) = (entry_of(&view, "B"), entry_of(&view, "D"));
    let on = OnSong { song: Some(playing) };
    let changes = [
        (Change::Pause(on.clone()), WhyNot::Changed),
        (Change::Play(on.clone()), WhyNot::Changed),
        (Change::Seek(SeekTo { song: playing, to_ms: 1_000 }), WhyNot::Changed),
        (Change::Back(on.clone()), WhyNot::Already),
        (Change::Jump(OnEntry { entry: b }), WhyNot::Gone),
        (Change::Remove(OnEntry { entry: b }), WhyNot::Playing),
        (Change::Move(MoveTo { entry: d, after: Some(b) }), WhyNot::Gone),
    ];
    // Each as the server hands it on, on the state Sam saw. (It holds one back while one is out:
    // these are at the host already.)
    let first = pressed(&mut party, &mut sam, view.revision, guest::Act::Pause(on.clone()));
    let held: Vec<(Apply, WhyNot)> = changes.into_iter().enumerate().map(|(at, (change, why))| (Apply { op: first.op + at as u64, change, within_ms: 600_000, ..first.clone() }, why)).collect();
    // Meanwhile the host moves on to B, which takes it out of what is ahead (on the same seat, so
    // the grant all were let through under holds).
    let to = party.deck.at + 1;
    party.deck.turn_to(to);
    party.changed();
    for (apply, why) in held {
        let change = format!("{:?}", apply.change);
        let (did, answer) = arrives(&mut party, apply);
        assert!(did.is_empty(), "{change}");
        assert_eq!(answer, Some(Err(why)), "{change}");
    }
    assert_eq!(party.deck.order(), "B D C");
}

/// A pause, a play on and a move through the song are kept once for each song and guest.
#[test]
fn a_guests_pauses_are_kept_once_for_a_song() {
    let mut party = Party::recorded();
    party.play(&["A", "C"]);
    let mut sam = party.join("Sam");
    party.kept();
    for _ in 0..2 {
        for pause in [true, false] {
            let view = shown_to(&mut party, &sam);
            let on = OnSong { song: view.now.as_ref().map(|now| now.song) };
            let act = if pause { guest::Act::Pause(on) } else { guest::Act::Play(on) };
            assert_eq!(steer_on(&mut party, &mut sam, view.revision, act), Outcome::Done);
            let todo = party.host.player(party.deck.facts(), !pause, false, party.rig.now);
            party.perform(todo);
        }
        let view = shown_to(&mut party, &sam);
        let song = view.now.expect("playing").song;
        assert_eq!(steer_on(&mut party, &mut sam, view.revision, guest::Act::Seek(SeekTo { song, to_ms: 60_000 })), Outcome::Done);
    }
    assert_eq!(party.kept(), ["Paused A by 1 for -", "Resumed A by 1 for -", "Seeked A by 1 for -"]);
}

/// The page engineer's point 1 (16 Dec): the server sends the host one change at a time, so a
/// steer pressed while a guest's Play is being begun waits at the server, not at the host. The
/// music then changes under it: once the PC has begun, the state is `changing` and the server
/// answers every change still waiting `changed`, as it does whenever the music changes. Pressed
/// again on what is shown then, it is judged as the player is. One whose own time runs out
/// while it waits is told `busy`; nothing of either is done.
#[test]
fn a_steer_behind_a_play_being_begun_waits_its_turn_at_the_server() {
    let setup = || {
        let mut party = Party::recorded();
        let (mut jo, mut sam) = (party.join("Jo"), party.join("Sam"));
        for id in ["D", "E"] {
            assert_eq!(party.add(&mut jo, id), Outcome::Added);
        }
        party.kept();
        let view = shown_to(&mut party, &sam);
        let e = entry_of(&view, "E");
        // Sam's Play reaches the host, and the player is slow to be brought to D.
        let held = pressed(&mut party, &mut sam, view.revision, guest::Act::Play(OnSong { song: None }));
        let todo = party.host.told(ToHost::Apply(held), party.rig.now);
        assert!(matches!(&todo[..], [Do::Play(_, Some(_))]), "the request begun");
        // Jo takes E out meanwhile, on the same state.
        party.rig.seen.clear();
        jo.n += 1;
        let (run, generation) = (jo.welcome.run, jo.welcome.generation);
        party.rig.say(jo.conn, FromGuest::Steer(guest::Steer { n: jo.n, run, generation, revision: view.revision, r#do: guest::Act::Remove(OnEntry { entry: e }) }));
        (party, jo, sam, todo)
    };
    let heard = |party: &Party, guest: &Guest| outcomes(&told(&party.rig.seen, guest.conn));
    // (Should-know 2 of the second read: what reached the PC, not only what was answered.)
    let removes_sent = |party: &Party| party.applies.iter().filter(|apply| matches!(apply.change, Change::Remove(_))).count();

    // Begun in a second: Sam is answered first; Jo's was for the music before, and E stays.
    let (mut party, mut jo, sam, todo) = setup();
    party.pass(1_000);
    assert_eq!((heard(&party, &sam), heard(&party, &jo)), (vec![], vec![]), "nobody answered yet");
    assert_eq!(party.deck.order(), "", "nothing done at the player");
    party.perform(todo);
    party.pass(1_500);
    assert_eq!((heard(&party, &sam), heard(&party, &jo)), (vec![Outcome::Done], vec![Outcome::Changed]));
    assert_eq!(removes_sent(&party), 0, "Jo's was never sent on to the PC");
    assert_eq!(party.board(&sam), "D(Jo): E(Jo)");
    let e = party.pick(&sam, "E");
    assert_eq!(steer_now(&mut party, &mut jo, guest::Act::Remove(OnEntry { entry: e })), Outcome::Removed);
    assert_eq!(party.board(&sam), "D(Jo): ");
    assert_eq!(party.kept(), ["Resumed D by 2 for -", "Played D by - for 1", "Removed E by 1 for 1"]);

    // Never begun: the host gives up on it a second before the server would, and Sam is told
    // so (`busy`: not done in its time), not `unknown`. Nothing plays, and Jo's goes on to the
    // host then, and is made on the requests as they are.
    let (mut party, jo, sam, _) = setup();
    party.pass(3_900);
    assert_eq!((heard(&party, &sam), heard(&party, &jo)), (vec![], vec![]), "nobody answered yet");
    party.pass(200);
    assert_eq!((heard(&party, &sam), heard(&party, &jo)), (vec![Outcome::Busy], vec![Outcome::Removed]));
    assert_eq!(removes_sent(&party), 1, "Jo's sent on once, after Sam's");
    assert_eq!(party.board(&sam), "Waiting: D(Jo)");
    assert_eq!(party.kept(), ["Removed E by 1 for 1"]);
    party.pass(10_000);
    assert_eq!(heard(&party, &sam), [], "one answer");
}

// ----- The second read (16 Dec, evening) ------------------------------------------------------

/// Finding 5: a guest's move is kept as the entry the guest named, from its place to where it
/// went, and not guessed from the list of requests: two requests that change places, while
/// music plays and while nothing does.
#[test]
fn two_requests_that_change_places_are_kept_as_the_one_moved() {
    let mut party = Party::recorded();
    party.play(&["A", "B"]);
    let (mut jo, mut liv) = (party.join("Jo"), party.join("Liv"));
    for id in ["D", "E"] {
        assert_eq!(party.add(&mut jo, id), Outcome::Added);
    }
    assert_eq!(party.deck.order(), "A D E B");
    party.kept();
    let view = shown_to(&mut party, &liv);
    let (d, e) = (entry_of(&view, "D"), entry_of(&view, "E"));
    assert_eq!(steer_on(&mut party, &mut liv, view.revision, guest::Act::Move(MoveTo { entry: d, after: Some(e) })), Outcome::Moved);
    assert_eq!(party.deck.order(), "A E D B");
    assert_eq!(party.kept(), ["Moved D by 2 for 1 1>2"]);

    let mut party = paused(Vec::new(), true);
    let (mut jo, mut liv) = (party.join("Jo"), party.join("Liv"));
    for id in ["D", "E"] {
        assert_eq!(party.add(&mut jo, id), Outcome::Added);
    }
    party.kept();
    let view = shown_to(&mut party, &liv);
    assert_eq!(view.state, State::Waiting);
    let (d, e) = (entry_of(&view, "D"), entry_of(&view, "E"));
    assert_eq!(steer_on(&mut party, &mut liv, view.revision, guest::Act::Move(MoveTo { entry: d, after: Some(e) })), Outcome::Moved);
    assert_eq!(party.board(&liv), "Waiting: E(Jo) D(Jo)");
    assert_eq!(party.kept(), ["Moved D by 2 for 1 1>2"]);
}

/// Finding 5: one request moved above the host's own song queued by hand changes nothing in the
/// list of requests, and is kept all the same.
#[test]
fn a_request_moved_above_the_hosts_own_is_kept_as_moved() {
    let mut party = Party::recorded();
    party.play(&["A", "C"]);
    party.queue("B");
    let (mut jo, mut liv) = (party.join("Jo"), party.join("Liv"));
    assert_eq!(party.add(&mut jo, "D"), Outcome::Added);
    assert_eq!(party.deck.order(), "A B D C");
    party.kept();
    let view = shown_to(&mut party, &liv);
    let d = entry_of(&view, "D");
    assert_eq!(steer_on(&mut party, &mut liv, view.revision, guest::Act::Move(MoveTo { entry: d, after: None })), Outcome::Moved);
    assert_eq!(party.deck.order(), "A D B C");
    assert_eq!(party.kept(), ["Moved D by 2 for 1 2>1"]);
    // The host's own moves are seen in the list, as before.
    party.drags(1, 2);
    assert_eq!(party.deck.order(), "A B D C");
    assert_eq!(party.kept(), Vec::<String>::new(), "D's place among the requests is the same");
}

/// The first view: a Clear pressed on the state that went with Start, while music plays, is
/// not refused for want of what that state showed. It showed nothing of the host's, and takes
/// none of it.
#[test]
fn a_clear_on_the_state_that_went_with_start_takes_nothing_of_the_hosts() {
    let mut party = Party::playing();
    party.queue("B");
    let mut sam = party.join("Sam");
    let before = party.deck.order();
    assert_eq!(steer_on(&mut party, &mut sam, 1, clear()), Outcome::Cleared);
    assert_eq!(party.deck.order(), before);
}

/// A party playing A, B queued by hand, then C, kept on record.
fn playing_recorded() -> Party {
    let mut party = Party::idle();
    party.play(&["A", "C"]);
    party.queue("B");
    party.recorded = true;
    party.start();
    party
}

/// The player comes to the request after the song now, paused before a note of it is heard,
/// and is left: the stopped queue stands on it.
fn stopped_on_the_next(party: &mut Party) {
    let to = party.deck.at + 1;
    party.deck.turn_to(to);
    let todo = party.host.player(party.deck.facts(), false, false, party.rig.now);
    party.perform(todo);
    party.falls_silent();
}

/// Finding 6: a request the stopped queue stands on, never heard, that a guest takes out (by
/// Remove or by Clear) was not skipped: the history has the removal or the clear alone.
#[test]
fn a_request_never_heard_that_a_guest_takes_out_was_not_skipped() {
    for clears in [false, true] {
        let mut party = playing_recorded();
        let (mut jo, mut liv) = (party.join("Jo"), party.join("Liv"));
        for id in ["D", "E"] {
            assert_eq!(party.add(&mut jo, id), Outcome::Added);
        }
        party.next();
        stopped_on_the_next(&mut party);
        assert_eq!(party.deck.order(), "D E C");
        party.kept();
        let view = shown_to(&mut party, &liv);
        assert_eq!(party.board(&liv), "Waiting: D(Jo) E(Jo)");
        if clears {
            assert_eq!(steer_on(&mut party, &mut liv, view.revision, clear()), Outcome::Cleared);
            assert_eq!(party.deck.order(), "C");
            assert_eq!(party.kept(), ["Cleared  by 2 for - 2>-"]);
        } else {
            let d = entry_of(&view, "D");
            assert_eq!(steer_on(&mut party, &mut liv, view.revision, guest::Act::Remove(OnEntry { entry: d })), Outcome::Removed);
            assert_eq!(party.deck.order(), "E C");
            assert_eq!(party.kept(), ["Removed D by 2 for 1"]);
        }
    }
}

/// Finding 10: a Clear while nothing plays, beside a paused song of the host's that the guests
/// were never shown, carries no handle of that song to the history: a constant in its place.
#[test]
fn a_clear_beside_a_song_never_shown_carries_none_of_its_handle() {
    let mut party = paused(vec![track("A"), track("B")], true);
    let (mut jo, mut liv) = (party.join("Jo"), party.join("Liv"));
    assert_eq!(party.add(&mut jo, "D"), Outcome::Added);
    party.kept();
    assert_eq!(steer_now(&mut party, &mut liv, clear()), Outcome::Cleared);
    party.settle();
    party.settle();
    let picks: Vec<_> = party.rig.kept.iter().filter_map(|entry| match entry {
        crate::nexus::jam::history::Entry::Event(event) if event.what == crate::nexus::jam::history::Did::Cleared => Some(event.pick),
        _ => None,
    }).collect();
    assert_eq!(picks, [Some(SongId::from_bytes([0; 16]))], "the clear, and no handle of A");
}

/// Every answer the host gave to this press since `from`.
fn answers(party: &Party, from: usize, op: u64) -> Vec<Result<(), WhyNot>> {
    party.sent[from..].iter().filter_map(|text| match FromHost::read(text.as_bytes()).expect("one the server reads") {
        FromHost::Applied(it) if it.op == op => Some(Ok(())),
        FromHost::Refused(it) if it.op == op => Some(Err(it.why)),
        _ => None,
    }).collect()
}

/// The host presses Next at its own player, and the next song sounds: nothing else changes.
fn host_next(party: &mut Party) {
    let to = party.deck.at + 1;
    party.deck.turn_to(to);
    let todo = party.host.player(party.deck.facts(), true, false, party.rig.now);
    party.perform(todo);
    let todo = party.host.measured(Measure { position_ms: 0, sounding: true, at: party.rig.now }, party.rig.now);
    party.perform(todo);
}

/// Findings 1 and 2: the host presses Next after the line took a guest's steer of A and before
/// the window makes it. The window asks again, by the same rule, of the player as it is: B
/// plays now, so nothing is done, and the guest is told what the line would have said.
#[test]
fn a_steer_the_host_got_ahead_of_is_not_made_on_the_next_song() {
    for (act, why) in [
        (guest::Act::Skip as fn(OnSong) -> guest::Act, WhyNot::Already),
        (guest::Act::Pause, WhyNot::Changed),
    ] {
        let mut party = Party::playing();
        let mut sam = party.join("Sam");
        let view = shown_to(&mut party, &sam);
        let a = view.now.as_ref().expect("playing").song;
        let held = pressed(&mut party, &mut sam, view.revision, act(OnSong { song: Some(a) }));
        let from = party.sent.len();
        let todo = party.host.told(ToHost::Apply(held.clone()), party.rig.now);
        assert!(matches!(&todo[..], [Do::Steer { .. }]), "the line took it");
        // The host's own Next, before the window comes to it (B heard by then).
        host_next(&mut party);
        assert_eq!(party.deck.order(), "B C");
        party.perform(todo);
        party.settle();
        assert_eq!(party.deck.order(), "B C", "B is not skipped");
        assert_eq!(answers(&party, from, held.op), [Err(why)]);
    }
    // A seek of A that lands after the host's Next: B is not moved through.
    let mut party = Party::playing();
    let mut sam = party.join("Sam");
    let view = shown_to(&mut party, &sam);
    let a = view.now.as_ref().expect("playing").song;
    let held = pressed(&mut party, &mut sam, view.revision, guest::Act::Seek(SeekTo { song: a, to_ms: 60_000 }));
    let from = party.sent.len();
    let todo = party.host.told(ToHost::Apply(held.clone()), party.rig.now);
    host_next(&mut party);
    party.perform(todo);
    party.settle();
    assert_eq!(answers(&party, from, held.op), [Err(WhyNot::Changed)]);
    // A remove of B that lands after the host's Next has made B the song playing.
    let mut party = Party::playing();
    let mut sam = party.join("Sam");
    let view = shown_to(&mut party, &sam);
    let b = entry_of(&view, "B");
    let held = pressed(&mut party, &mut sam, view.revision, guest::Act::Remove(OnEntry { entry: b }));
    let from = party.sent.len();
    let todo = party.host.told(ToHost::Apply(held.clone()), party.rig.now);
    host_next(&mut party);
    party.perform(todo);
    party.settle();
    assert_eq!(party.deck.order(), "B C", "the song playing is not taken out");
    assert_eq!(answers(&party, from, held.op), [Err(WhyNot::Playing)]);
    // The mode: the host's player falls silent between the line and the window.
    let mut party = Party::playing();
    let mut sam = party.join("Sam");
    let view = shown_to(&mut party, &sam);
    let c = entry_of(&view, "C");
    let held = pressed(&mut party, &mut sam, view.revision, guest::Act::Remove(OnEntry { entry: c }));
    let from = party.sent.len();
    let todo = party.host.told(ToHost::Apply(held.clone()), party.rig.now);
    party.falls_silent();
    party.perform(todo);
    party.settle();
    assert_eq!(party.deck.order(), "A B C", "nothing of the host's stopped queue");
    assert_eq!(answers(&party, from, held.op), [Err(WhyNot::Changed)]);
}

/// Finding 2: a guest's Play while nothing plays, taken by the line, is begun at the window only
/// if it still may be. Switched off, the guest removed, or held past its time: nothing begins,
/// and the guest has one answer, the line's.
#[test]
fn a_play_from_waiting_begins_only_if_it_still_may() {
    let begins = |party: &mut Party, sam: &mut Guest| {
        let view = shown_to(party, sam);
        let held = pressed(party, sam, view.revision, guest::Act::Play(OnSong { song: None }));
        let from = party.sent.len();
        let todo = party.host.told(ToHost::Apply(held.clone()), party.rig.now);
        assert!(matches!(&todo[..], [Do::Play(_, Some(_))]), "the line took it");
        (held.op, from, todo)
    };
    // Switched off between the line and the window.
    let mut party = Party::new();
    let (mut jo, mut sam) = (party.join("Jo"), party.join("Sam"));
    assert_eq!(party.add(&mut jo, "D"), Outcome::Added);
    let (op, from, todo) = begins(&mut party, &mut sam);
    let off = party.host.let_steer(false, party.rig.now);
    party.perform(off);
    party.pump();
    assert_eq!(answers(&party, from, op), [Err(WhyNot::NotAllowed)], "told at the switch, not when the window comes to it");
    party.perform(todo);
    party.settle();
    assert_eq!((party.deck.order(), answers(&party, from, op)), (String::new(), vec![Err(WhyNot::NotAllowed)]));
    assert_eq!(party.board(&sam), "Waiting: D(Jo)");
    // The guest removed between them.
    let mut party = Party::new();
    let (mut jo, mut sam) = (party.join("Jo"), party.join("Sam"));
    assert_eq!(party.add(&mut jo, "D"), Outcome::Added);
    let (op, from, todo) = begins(&mut party, &mut sam);
    party.host.remove(2, party.rig.now);
    party.perform(todo);
    party.settle();
    assert_eq!((party.deck.order(), answers(&party, from, op)), (String::new(), vec![Err(WhyNot::Changed)]));
    // Held past its time at the window: nothing begins, and it is busy.
    let mut party = Party::new();
    let (mut jo, mut sam) = (party.join("Jo"), party.join("Sam"));
    assert_eq!(party.add(&mut jo, "D"), Outcome::Added);
    let (op, from, todo) = begins(&mut party, &mut sam);
    party.rig.now += 4_500;
    party.perform(todo);
    party.settle();
    assert_eq!((party.deck.order(), answers(&party, from, op)), (String::new(), vec![Err(WhyNot::Expired)]));
    // The host began its own music between them: the guest's is not begun over it.
    let mut party = paused(vec![track("A")], false);
    let (mut jo, mut sam) = (party.join("Jo"), party.join("Sam"));
    assert_eq!(party.add(&mut jo, "D"), Outcome::Added);
    let (op, from, todo) = begins(&mut party, &mut sam);
    party.sounds();
    party.perform(todo);
    party.settle();
    assert_eq!(party.deck.entries.first().map(|song| song.id.as_str()), Some("id-A"), "the host's own plays");
    assert_eq!(answers(&party, from, op), [Err(WhyNot::Changed)]);
    // The host took the request out of its stopped queue between them: it is gone, and nothing
    // else is begun in its place.
    let mut party = Party::playing();
    let (mut jo, mut sam) = (party.join("Jo"), party.join("Sam"));
    for id in ["D", "E"] {
        assert_eq!(party.add(&mut jo, id), Outcome::Added);
    }
    party.falls_silent();
    assert_eq!(party.deck.order(), "A B D E C");
    let view = shown_to(&mut party, &sam);
    let d = entry_of(&view, "D");
    let held = pressed(&mut party, &mut sam, view.revision, guest::Act::Jump(OnEntry { entry: d }));
    let from = party.sent.len();
    let todo = party.host.told(ToHost::Apply(held.clone()), party.rig.now);
    assert!(matches!(&todo[..], [Do::Jump(_, Some(_), false)]), "the line took it");
    let at = party.deck.entries.iter().position(|song| song.id == "id-D").expect("D in the stopped queue");
    party.deck.entries.remove(at);
    let news = party.host.player(party.deck.facts(), false, false, party.rig.now);
    party.perform(news);
    party.perform(todo);
    party.settle();
    assert_eq!((party.deck.order(), answers(&party, from, held.op)), ("A B E C".to_owned(), vec![Err(WhyNot::Gone)]));
}

/// A guest's steer the line took, still to be made at the window when the host switches steering
/// off: it is answered `not_allowed` at once, and the window makes nothing of it.
#[test]
fn a_steer_on_its_way_when_steering_is_switched_off_is_not_made() {
    let mut party = Party::playing();
    let mut sam = party.join("Sam");
    let view = shown_to(&mut party, &sam);
    let a = view.now.as_ref().expect("playing").song;
    let held = pressed(&mut party, &mut sam, view.revision, guest::Act::Skip(OnSong { song: Some(a) }));
    let from = party.sent.len();
    let todo = party.host.told(ToHost::Apply(held.clone()), party.rig.now);
    assert!(matches!(&todo[..], [Do::Steer { .. }]), "the line took it");
    let off = party.host.let_steer(false, party.rig.now);
    party.perform(off);
    party.perform(todo);
    party.settle();
    assert_eq!(party.deck.order(), "A B C", "not skipped");
    assert_eq!(answers(&party, from, held.op), [Err(WhyNot::NotAllowed)]);
}

/// What a guest was last shown, and that no pulse of the host's was needed for it.
fn shown_without_a_pulse(party: &Party, guest: &Guest, from: usize) -> (State, bool, Option<String>) {
    assert!(party.sent[from..].iter().all(|text| !matches!(FromHost::read(text.as_bytes()), Ok(FromHost::Pulse(_)))), "too long to say anything of it");
    let view = told(&party.rig.seen, guest.conn).into_iter().filter_map(|told| if let ToGuest::View(view) = told { Some(view) } else { None }).next_back().expect("a view");
    (view.state, view.open, view.now.map(|now| now.title.as_str().to_owned()))
}

/// The server's `show`, as it waits for the host.
fn show_of(party: &mut Party) -> ToHost {
    let show = party.rig.seen.extract_if(.., |effect| matches!(effect, Effect::Host { say: ToHost::Show(_), .. })).last();
    let Some(Effect::Host { say, .. }) = show else { panic!("the seat is another, and the server asks for the state") };
    say
}

/// Begun by a guest, the music takes the seat, and the server asks for the state under it. The
/// answer to the press goes first and has the same state in it, but the server cannot take that
/// for one of the new seat's: the state is said all the same.
#[test]
fn a_press_that_begins_the_music_is_shown_to_everybody_at_once() {
    let mut party = Party::new();
    let (mut jo, mut sam) = (party.join("Jo"), party.join("Sam"));
    assert_eq!(party.add(&mut jo, "D"), Outcome::Added);
    let view = shown_to(&mut party, &sam);
    let held = pressed(&mut party, &mut sam, view.revision, guest::Act::Play(OnSong { song: None }));
    let from = party.sent.len();
    party.prompt = true;
    let (_, answer) = arrives(&mut party, held);
    assert_eq!((party.deck.order().as_str(), answer), ("D", Some(Ok(()))));
    for guest in [&jo, &sam] {
        assert_eq!(shown_without_a_pulse(&party, guest, from), (State::Playing, true, Some("Title D".to_owned())));
    }
}

/// The states the host said as such, each by the grant it was said under.
fn published(party: &Party, from: usize) -> Vec<u64> {
    party.sent[from..].iter().filter_map(|text| if let Ok(FromHost::Publish(it)) = FromHost::read(text.as_bytes()) { Some(it.grant) } else { None }).collect()
}

/// A song takes a moment to be heard. The answer to the press that began it shows the new queue,
/// and so there is one state besides, the one the server asks for: another would take the place
/// on the line of the one that says the song is on.
#[test]
fn a_song_that_takes_a_moment_is_told_of_once_besides_the_answer() {
    let mut party = Party::new();
    let (mut jo, mut sam) = (party.join("Jo"), party.join("Sam"));
    assert_eq!(party.add(&mut jo, "D"), Outcome::Added);
    let view = shown_to(&mut party, &sam);
    let held = pressed(&mut party, &mut sam, view.revision, guest::Act::Play(OnSong { song: None }));
    let from = party.sent.len();
    party.slow = true;
    let (_, answer) = arrives(&mut party, held);
    assert_eq!((party.deck.order().as_str(), answer), ("D", Some(Ok(()))));
    party.rig.fact(Fact::Seat(Some(seat(1, 77, true))));
    party.settle();
    assert_eq!(published(&party, from), [party.rig.grant], "before it is heard");
    // Heard: said once more, and shown to everybody.
    let now = party.rig.now;
    for todo in [party.host.seated(Place::Mine, now), party.host.measured(Measure { position_ms: 0, sounding: true, at: now }, now)] {
        party.perform(todo);
    }
    party.settle();
    assert_eq!(published(&party, from).len(), 2);
    for guest in [&jo, &sam] {
        assert_eq!(shown_without_a_pulse(&party, guest, from), (State::Playing, true, Some("Title D".to_owned())));
    }
}

/// The same of a press that is refused, as one is that crossed with the new seat.
#[test]
fn a_press_refused_as_the_seat_changes_leaves_nobody_waiting_for_the_state() {
    let mut party = Party::playing();
    let mut sam = party.join("Sam");
    let view = shown_to(&mut party, &sam);
    let a = view.now.as_ref().expect("playing").song;
    let held = pressed(&mut party, &mut sam, view.revision, guest::Act::Skip(OnSong { song: Some(a) }));
    let from = party.sent.len();
    party.rig.fact(Fact::Seat(Some(seat(1, 77, true))));
    let show = show_of(&mut party);
    party.host.told(show, party.rig.now);
    let (did, answer) = arrives(&mut party, held);
    assert_eq!((did.len(), answer), (0, Some(Err(WhyNot::Changed))));
    assert_eq!(shown_without_a_pulse(&party, &sam, from), (State::Playing, true, Some("Title A".to_owned())));
}

/// Asked twice before it could answer, the host says it once, and under the newer seat.
#[test]
fn asked_for_the_state_twice_the_host_says_it_once() {
    let mut party = Party::playing();
    let sam = party.join("Sam");
    party.settle();
    let from = party.sent.len();
    for act in [77, 78] {
        party.rig.fact(Fact::Seat(Some(seat(1, act, true))));
        let show = show_of(&mut party);
        party.host.told(show, party.rig.now);
    }
    party.settle();
    assert_eq!(published(&party, from), [party.rig.grant]);
    assert_eq!(shown_without_a_pulse(&party, &sam, from), (State::Playing, true, Some("Title A".to_owned())));
}
