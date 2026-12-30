//! What the hosting app's player comes to for the rules, and a guest's press at the player: the
//! choices both apps make alike.

use super::host::{Party, arrives, pressed, seen_revision, track};
use super::*;
use crate::model::Song as Track;
use crate::nexus::jam::app::Repeat;
use crate::nexus::jam::form::Nothing;
use crate::nexus::jam::host::ends::Event;
use crate::nexus::jam::host::player::{Begin, Goes, Look, Takes, Told, clears, clears_standing, goes, lands, repeat_number, repeat_of, takes};
use crate::nexus::jam::host::{Carry, Current, Do, Measure, Queue, Seat as Place};

// ----- What the rules are told of the queue --------------------------------------------------

/// So many ahead, numbered from 1, the first `by_hand` of them queued by hand.
fn ahead(count: u64, by_hand: u64) -> Vec<Track> {
    (1..=count).map(|entry| Track { entry, queued: entry <= by_hand, ..track(&entry.to_string()) }).collect()
}

fn told_of(ahead: &[Track]) -> Queue {
    Queue::of(Some(Current { turn: 3, song: track("on") }), ahead.iter(), 900, true, 1)
}

#[test]
fn the_stretch_the_guests_are_shown_is_told_and_the_rest_is_counted() {
    for (count, told, more) in [(0, 0, 0), (99, 99, 0), (100, 100, 0), (101, 100, 1), (450, 100, 350)] {
        let queue = told_of(&ahead(count, 0));
        assert_eq!((queue.ahead.len(), queue.more), (told, more), "{count} ahead");
        assert!(queue.ahead.iter().zip(1..).all(|(ahead, entry)| ahead.entry == entry && !ahead.queued));
    }
    let queue = told_of(&ahead(2, 1));
    assert_eq!(queue.now.map(|now| (now.turn, now.song.id)), Some((3, "id-on".into())));
    assert_eq!((queue.newest, queue.shuffle, queue.repeat), (900, true, Repeat::All));
    assert_eq!((queue.ahead[0].id.as_str(), queue.ahead[0].title.as_str(), queue.ahead[0].artist.as_str()), ("id-1", "Title 1", "Artist 1"));
    assert!(Queue::of(None, [].iter(), 0, false, 0).now.is_none());
}

#[test]
fn everything_queued_by_hand_is_told_however_much_it_is() {
    let queue = told_of(&ahead(130, 120));
    assert_eq!((queue.ahead.len(), queue.more), (120, 10));
    assert!(queue.ahead.iter().all(|ahead| ahead.queued));
    let queue = told_of(&ahead(130, 40));
    assert_eq!((queue.ahead.len(), queue.more), (100, 30));
    assert_eq!(queue.ahead.iter().filter(|ahead| ahead.queued).count(), 40);
}

#[test]
fn a_request_is_told_wherever_it_waits() {
    let mut songs = ahead(200, 0);
    songs[149].request = 7;
    let queue = told_of(&songs);
    assert_eq!((queue.ahead.len(), queue.more), (101, 99));
    assert_eq!(queue.ahead.last().map(|ahead| (ahead.entry, ahead.mark, ahead.queued)), Some((150, 7, false)));
}

/// Shuffled in among the list, a song that was queued by hand is one of the list's.
#[test]
fn queued_by_hand_are_only_those_straight_after_the_song_playing() {
    let mut songs = ahead(5, 2);
    songs[3].queued = true;
    assert_eq!(told_of(&songs).ahead.iter().map(|ahead| ahead.queued).collect::<Vec<_>>(), [true, true, false, false, false]);
    songs[0].queued = false;
    assert!(told_of(&songs).ahead.iter().all(|ahead| !ahead.queued));
}

#[test]
fn an_artist_is_named_as_the_app_names_them() {
    let song = Track { artist: "Fern Hollow".into(), display_artist: "Fern Hollow & Juniper".into(), ..track("1") };
    assert_eq!(told_of(&[song]).ahead[0].artist, "Fern Hollow & Juniper");
}

#[test]
fn repeat_is_the_players_number_both_ways() {
    for (number, repeat) in [(0, Repeat::Off), (1, Repeat::All), (2, Repeat::One)] {
        assert_eq!((repeat_of(number), repeat_number(repeat)), (repeat, number));
    }
    assert_eq!(repeat_of(3), Repeat::Off);
}

// ----- A guest's press -----------------------------------------------------------------------

/// A list as a player holds it, with one entry taken out and put in where it lands.
fn moved(list: &str, queued: usize, entry: char, after: Option<char>) -> (String, bool) {
    let place = |entry: char| list.chars().position(|there| there == entry).expect("ahead");
    let (to, by_hand) = lands(place(entry), after.map(place), queued);
    let mut left: Vec<char> = list.chars().filter(|there| *there != entry).collect();
    left.insert(to, entry);
    (left.into_iter().collect(), by_hand)
}

#[test]
fn a_moved_song_lands_straight_after_the_one_it_was_put_behind() {
    // A and B are queued by hand; C, D and E are the list's.
    for (entry, after, list, by_hand) in [
        ('D', None, "DABCE", true), ('A', None, "ABCDE", true),
        ('D', Some('A'), "ADBCE", true), ('D', Some('B'), "ABDCE", true),
        ('E', Some('C'), "ABCED", false), ('D', Some('C'), "ABCDE", false),
        ('A', Some('B'), "BACDE", true), ('A', Some('C'), "BCADE", false), ('A', Some('E'), "BCDEA", false),
    ] {
        assert_eq!(moved("ABCDE", 2, entry, after), (list.into(), by_hand), "{entry} after {after:?}");
    }
    assert_eq!(moved("ABC", 0, 'C', Some('A')), ("ACB".into(), false), "nothing is queued by hand");
}

#[test]
fn a_clear_takes_what_was_there_and_what_it_names_and_nothing_without_a_number() {
    for (entry, taken) in [(0, false), (1, true), (6, true), (7, false), (8, false), (9, true)] {
        assert_eq!(clears(entry, 6, &[9, 0]), taken, "{entry}");
    }
    assert!(!clears(1, 0, &[]));
}

#[test]
fn a_clear_takes_what_the_player_stands_on_only_stopped_and_named() {
    let on = Track { request: 4, entry: 12, ..track("on") };
    assert_eq!(clears_standing(&on, false, &[11, 12]), Some(4));
    assert_eq!(clears_standing(&on, true, &[11, 12]), None, "it plays");
    assert_eq!(clears_standing(&on, false, &[11]), None, "it is not named");
    assert_eq!(clears_standing(&Track { entry: 0, ..on }, false, &[0]), None, "it has no number");
}

#[test]
fn a_play_goes_before_the_paused_song_and_a_jump_to_its_place() {
    for (at, on, playing, before, comes_to) in [
        (Some(5), false, false, true, Goes::Before(5)),
        (Some(5), false, true, true, Goes::To(5)),
        (Some(5), false, false, false, Goes::To(5)),
        (Some(5), false, true, false, Goes::To(5)),
        // (A second copy ahead goes first.)
        (Some(5), true, false, true, Goes::Before(5)),
        (None, true, false, true, Goes::On),
        (None, true, true, false, Goes::On),
        (None, false, false, true, Goes::Gone),
        (None, false, true, false, Goes::Gone),
    ] {
        assert_eq!(goes(at, on, playing, before), comes_to, "{at:?}, on it {on}, playing {playing}, a play {before}");
    }
}

#[test]
fn what_plays_is_never_taken_and_what_the_stopped_player_stands_on_is() {
    for (ahead, on, playing, comes_to) in [
        (true, false, true, Takes::Ahead), (true, false, false, Takes::Ahead), (true, true, false, Takes::Ahead),
        (false, true, false, Takes::Standing), (false, true, true, Takes::Gone),
        (false, false, false, Takes::Gone), (false, false, true, Takes::Gone),
    ] {
        assert_eq!(takes(ahead, on, playing), comes_to, "ahead {ahead}, on it {on}, playing {playing}");
    }
}

#[test]
fn another_account_or_none_ends_it_and_so_does_a_server_with_no_jams() {
    for (before, now, offered, comes_to) in [
        (Some(1), Some(1), true, None),
        (Some(1), Some(1), false, Some(Event::NotOffered)),
        (Some(1), Some(2), true, Some(Event::AccountChanged)),
        (Some(1), Some(2), false, Some(Event::AccountChanged)),
        (None, Some(2), true, Some(Event::AccountChanged)),
        (Some(1), None, false, Some(Event::SignedOut)),
        (Some(1), None, true, Some(Event::SignedOut)),
        (None, None, false, Some(Event::SignedOut)),
    ] {
        assert_eq!(Event::of_account(before, now, offered), comes_to, "{before:?} to {now:?}, offered {offered}");
    }
}

// ----- The requests that go along ------------------------------------------------------------

/// Were an ordinary song one of them, the host's own would be thrown out of the queue.
#[test]
fn an_ordinary_song_is_never_one_of_the_requests_that_go_along() {
    let request = |mark| Track { request: mark, ..track(&mark.to_string()) };
    assert!(!Carry::default().has(0));
    let carry = Carry { first: 0, songs: vec![request(5), request(6)] };
    assert_eq!([0, 4, 5, 6, 7].map(|mark| carry.has(mark)), [false, false, true, true, false]);
    let carry = Carry { first: 4, songs: vec![request(5)] };
    assert_eq!([0, 4, 5, 6].map(|mark| carry.has(mark)), [false, true, true, false]);
    // (One with no mark among them would still be nobody's.)
    assert!(!Carry { first: 0, songs: vec![request(0)] }.has(0));
}

#[test]
fn the_song_chosen_goes_in_first_and_the_requests_queued_by_hand_behind_it() {
    let kept = |songs: Vec<Track>| songs.into_iter().map(|song| (song.id, song.request, song.queued)).collect::<Vec<_>>();
    let waiting = || vec![Track { request: 5, ..track("B") }, Track { request: 6, queued: true, ..track("C") }];
    let chosen = Track { request: 9, queued: true, ..track("A") };
    assert_eq!(
        kept(Carry { first: 4, songs: waiting() }.before(chosen.clone())),
        [("id-A".into(), 4, false), ("id-B".into(), 5, true), ("id-C".into(), 6, true)],
    );
    // None of theirs: it carries no mark, whatever it had.
    assert_eq!(kept(Carry::default().before(chosen)), [("id-A".into(), 0, false)]);
}

// ----- Whether it is changing ----------------------------------------------------------------

/// Every look there can be. "Changing" is kept from a new queue on, while it means to play and
/// has something to play; waiting for more songs is told as changing and never kept.
#[test]
fn a_queue_is_changing_from_the_moment_it_is_chosen_while_it_means_to_play() {
    for look in 0..32 {
        let is = |bit: u32| look & 1 << bit != 0;
        let look = Look { whole: is(0), changing: is(1), wants: is(2), loaded: is(3), waits_for_more: is(4) };
        let keeps = match look {
            Look { wants: false, .. } | Look { loaded: false, .. } => false,
            Look { whole: true, .. } => true,
            Look { changing, .. } => changing,
        };
        let changing = keeps || look.waits_for_more;
        assert_eq!(look.told(), Told { whole: look.whole, wants: look.wants, changing, keeps }, "{look:?}");
    }
}

/// Look after look, as the app keeps it: chosen, loading, heard, the next song, paused, and gone
/// on with; and a queue that runs out and waits.
#[test]
fn the_next_song_is_no_change_and_neither_is_going_on_after_a_pause() {
    let mut keeps = false;
    let mut look = |whole: bool, sounded: bool, wants: bool, loaded: bool, waits_for_more: bool| {
        let changing = keeps && !sounded;
        let told = Look { whole, changing, wants, loaded, waits_for_more }.told();
        keeps = told.keeps;
        told.changing
    };
    assert!(look(true, false, true, true, false), "chosen");
    assert!(look(false, false, true, true, false), "and not heard yet");
    assert!(!look(false, true, true, true, false), "heard");
    assert!(!look(false, false, true, true, false), "the next song");
    assert!(!look(true, false, false, true, false), "another, paused");
    assert!(!look(false, false, true, true, false), "and gone on with");
    assert!(look(false, false, true, false, true), "it ran out, and more are on their way");
    assert!(!look(false, false, true, true, false), "they are here");
}

/// A party with a queue put in the place of the last, which the rules have not been told of.
fn replaced() -> (Party, Guest, Apply, Queue) {
    let mut party = Party::playing();
    let mut sam = party.join("Sam");
    let seen = seen_revision(&mut party, &sam);
    let clear = pressed(&mut party, &mut sam, seen, guest::Act::Clear(Nothing {}));
    (party.deck.entries, party.deck.at) = (vec![track("D"), track("E")], 0);
    party.deck.turn_to(0);
    let queue = party.deck.facts();
    (party, sam, clear, queue)
}

/// Said to be another queue: what was pressed on the one before is refused, and it is changing
/// until it is heard. In one turn, and in that order.
#[test]
fn a_queue_that_took_the_place_of_another_shuts_out_what_was_pressed_on_that_one() {
    for whole in [true, false] {
        let (mut party, _sam, clear, queue) = replaced();
        let todo = party.host.plays(queue, Told { whole, wants: true, changing: true, keeps: true }, party.rig.now);
        party.perform(todo);
        assert_eq!(party.host.state(), Playing::Changing);
        // Heard, by the same player: the grant the press was let through under holds still.
        party.changed();
        assert_eq!(party.host.state(), Playing::Playing);
        let (did, answer) = arrives(&mut party, clear);
        // (Not said to be another, it is taken as meant for this one, though it finds nothing.)
        assert_eq!((did.len(), answer), if whole { (0, Some(Err(WhyNot::Changed))) } else { (1, Some(Ok(()))) }, "another queue: {whole}");
        assert_eq!(party.deck.order(), "D E");
    }
}

#[test]
fn the_player_is_told_of_as_it_was_in_two_calls_by_hand() {
    let by = |hand: bool, whole: bool| {
        let (mut party, _sam, _, queue) = replaced();
        let (told, now) = (Told { whole, wants: true, changing: true, keeps: true }, party.rig.now);
        let from = party.sent.len();
        let todo = if hand {
            let mut todo = if whole { party.host.carried(queue.clone(), true, now) } else { Vec::new() };
            todo.extend(party.host.player(queue, true, true, now));
            todo
        } else {
            party.host.plays(queue, told, now)
        };
        party.perform(todo);
        party.settle();
        party.sounds();
        party.sent.split_off(from)
    };
    for whole in [true, false] {
        let said = by(false, whole);
        assert!(!said.is_empty());
        assert_eq!(said, by(true, whole), "another queue: {whole}");
    }
}

/// All that is said before Start is known as it is asked for: the state that goes with it has the
/// song playing, and the guests not steering.
#[test]
fn a_jam_begins_with_how_the_player_the_seat_and_the_setting_stand() {
    let begun = |steer: bool, recorded: bool| {
        let mut party = Party::idle();
        party.rig.fact(Fact::Seat(Some(seat(1, 1, true))));
        (party.deck.entries, party.deck.at) = (vec![track("A"), track("B")], 0);
        party.deck.turn_to(0);
        let (queue, now) = (party.deck.facts(), party.rig.now);
        let measure = Measure { position_ms: 4_000, sounding: true, at: now };
        let todo = party.host.begin(Begin { queue, wants: true, measure, seat: Place::Mine, recorded, steer }, now);
        assert!(todo.is_empty() && party.host.is_starting());
        party.pass(4_000);
        assert!(party.host.is_on() && party.news.is_empty());
        let start = party.sent.iter().find_map(|text| match FromHost::read(text.as_bytes()).expect("one the server reads") {
            FromHost::Start(start) => Some(start),
            _ => None,
        }).expect("a start");
        (start.view.state, start.view.now.is_some_and(|now| now.position_ms == 4_000 && now.sounding), start.view.steer, start.record.is_some())
    };
    assert_eq!(begun(true, false), (Playing::Playing, true, true, false));
    assert_eq!(begun(false, true), (Playing::Playing, true, false, true));
}

/// The music is another device's by now: nothing of it is lost, as there is no Jam to end yet.
#[test]
fn a_start_while_another_device_has_the_music_is_the_servers_to_refuse() {
    let mut party = Party::idle();
    let begin = Begin { queue: party.deck.facts(), wants: false, measure: Measure::default(), seat: Place::Other, recorded: false, steer: true };
    let todo = party.host.begin(begin, party.rig.now);
    assert!(!todo.iter().any(|what| matches!(what, Do::Over(_) | Do::NotStarted(_))) && party.host.is_starting());
}
