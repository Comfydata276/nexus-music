//! C58: what of the last Full stays painted while core's summary of a newer display is ahead.
use super::*;
use crate::link::message::Entry;

fn peer(device: u64, line_generation: u64) -> LivePeer {
    LivePeer {
        line: LineId { account_generation: 7, line_generation },
        device: DeviceId::new(device).unwrap(),
        place: PlaceId::from_bytes([device as u8; 16]),
    }
}

fn song(id: &str, title: &str) -> Entry {
    Entry { id: id.into(), title: title.into(), artist: "Wren".into(), album: "Porch".into(), duration: 200, queued: false }
}

/// The Full painted: Copper One playing, Copper Two and Three to come, in queue 4.
fn full() -> RemoteView {
    RemoteView {
        peer: peer(2, 1),
        against: Against { at: At { generation: 9, minute: 0 }, queue_number: 4 },
        can_set_volume: true, stale: true, confirmed_playing: true, pending: false,
        player: View {
            full: Full {
                now: Some(song("c1", "Copper One")),
                queue: vec![song("c2", "Copper Two"), song("c3", "Copper Three")],
                context: "Porch".into(), shuffle: true, repeat: 1, volume: 0.6, ..Full::default()
            },
            playing: true, heard_ms: 0,
        },
    }
}

fn summary(title: &str, entry: Option<&str>, queue_number: u64) -> SteeringSummary {
    SteeringSummary {
        peer: peer(2, 1), against: Against { at: At { generation: 10, minute: 0 }, queue_number },
        title: title.into(), artist: "Wren".into(), playing: false, entry: entry.map(str::to_owned),
    }
}

#[test]
fn a_pause_on_the_same_entry_keeps_the_whole_full() {
    assert_eq!(summary("Copper One", Some("c1"), 4).over_full(&full()), SummaryOverFull::SameEntry);
    // An older player names no song: its title and artist must match.
    assert_eq!(summary("Copper One", None, 4).over_full(&full()), SummaryOverFull::SameEntry);
}

#[test]
fn next_keeps_the_rows_and_finds_the_new_song_among_them() {
    assert_eq!(summary("Copper Two", Some("c2"), 4).over_full(&full()), SummaryOverFull::Moved { row: Some(0) });
    assert_eq!(summary("Copper Three", None, 4).over_full(&full()), SummaryOverFull::Moved { row: Some(1) });
}

#[test]
fn a_song_not_among_the_rows_keeps_the_rows_with_the_summarys_words_only() {
    // Previous: the song is behind, not among the rows to come.
    assert_eq!(summary("Copper Zero", Some("c0"), 4).over_full(&full()), SummaryOverFull::Moved { row: None });
    // The id decides when there is one, whatever the title says.
    assert_eq!(summary("Copper One", Some("other"), 4).over_full(&full()), SummaryOverFull::Moved { row: None });
}

#[test]
fn a_whole_new_queue_keeps_the_rows_until_its_full_but_takes_no_song_from_them() {
    assert_eq!(summary("Copper Two", Some("c2"), 5).over_full(&full()), SummaryOverFull::Moved { row: None });
    assert_eq!(summary("Copper One", Some("c1"), 5).over_full(&full()), SummaryOverFull::Moved { row: None });
}

#[test]
fn another_players_full_is_never_kept() {
    let mut other = summary("Copper One", Some("c1"), 4);
    other.peer = peer(3, 1);
    assert_eq!(other.over_full(&full()), SummaryOverFull::Not);
    // The same device on a line opened since is not the Full's player either.
    other.peer = peer(2, 2);
    assert_eq!(other.over_full(&full()), SummaryOverFull::Not);
}

#[test]
fn a_song_in_the_rows_twice_is_found_at_its_first_place() {
    let mut twice = full();
    twice.player.full.queue = vec![song("c2", "Copper Two"), song("c3", "Copper Three"), song("c2", "Copper Two")];
    assert_eq!(summary("Copper Two", Some("c2"), 4).over_full(&twice), SummaryOverFull::Moved { row: Some(0) });
    assert_eq!(summary("Copper Two", None, 4).over_full(&twice), SummaryOverFull::Moved { row: Some(0) });
    // The playing song again further down: it reads as the same entry (the summary carries no
    // place in the queue).
    twice.player.full.queue.push(song("c1", "Copper One"));
    assert_eq!(summary("Copper One", Some("c1"), 4).over_full(&twice), SummaryOverFull::SameEntry);
}

#[test]
fn the_same_title_by_another_artist_is_another_song() {
    let mut other = summary("Copper One", None, 4);
    other.artist = "Fern".into();
    assert_eq!(other.over_full(&full()), SummaryOverFull::Moved { row: None });
    let mut other = summary("Copper Two", None, 4);
    other.artist = "Fern".into();
    assert_eq!(other.over_full(&full()), SummaryOverFull::Moved { row: None });
}

#[test]
fn another_account_generation_is_another_player() {
    let mut other = summary("Copper One", Some("c1"), 4);
    other.peer.line.account_generation = 8;
    assert_eq!(other.over_full(&full()), SummaryOverFull::Not);
}

#[test]
fn an_empty_summary_title_names_no_song_of_the_full() {
    // A stop, or the end of the queue: nothing playing, by title or by id.
    let stopped = summary("", None, 4);
    assert_eq!(stopped.over_full(&full()), SummaryOverFull::Moved { row: None });
    let stopped = SteeringSummary { artist: String::new(), ..stopped };
    assert_eq!(stopped.over_full(&full()), SummaryOverFull::Moved { row: None });
}
