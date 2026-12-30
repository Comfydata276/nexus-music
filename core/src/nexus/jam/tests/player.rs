//! What the hosting app's player comes to for the rules, and a guest's press at the player: the
//! choices both apps make alike.

use super::host::track;
use crate::model::Song as Track;
use crate::nexus::jam::app::Repeat;
use crate::nexus::jam::host::player::{repeat_number, repeat_of};
use crate::nexus::jam::host::{Current, Queue};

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
