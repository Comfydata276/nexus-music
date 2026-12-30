//! What the hosting app's player comes to for the rules, and a guest's press at the player: the
//! choices both apps make alike.

use super::host::track;
use crate::model::Song as Track;
use crate::nexus::jam::app::Repeat;
use crate::nexus::jam::host::ends::Event;
use crate::nexus::jam::host::player::{Goes, Takes, clears, clears_standing, goes, lands, repeat_number, repeat_of, takes};
use crate::nexus::jam::host::{Carry, Current, Queue};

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
