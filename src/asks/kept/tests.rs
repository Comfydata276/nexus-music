use super::*;
use nexus_core::nexus::asks::{Mbid, RowId, Song, Text};

fn named(title: &str) -> Song {
    Song::named(Text::new(title).unwrap(), Text::new("Saffron Pylon").unwrap())
}

fn fill(title: &str, playlist: &str) -> Fill {
    Fill { what: What::Song(named(title)), playlist: playlist.into(), name: format!("List {playlist}"), added: 5, asked: 1_000 }
}

fn here(title: &str, recording: u64) -> Row {
    let recording_id = Mbid::new(&format!("a5000000-0000-4000-a000-{recording:012}"));
    Row {
        row: RowId(recording.try_into().unwrap()), what: What::Song(Song { recording_id, ..named(title) }), picture: None, asked_ms: 1, state: State::Here,
        why: None, here: 1, of: 1, percent: None, may_take_back: false, may_try_again: false,
    }
}

/// The library names the song otherwise than the imported list did.
fn by_recording(what: &What) -> Option<String> {
    let What::Song(song) = what else { return None };
    song.recording_id.as_ref().map(|recording| format!("song:recording:{}", recording.as_str()))
}

#[test]
fn a_playlist_gets_its_songs_as_they_arrive() {
    let mut kept = Kept::default();
    kept.wait_for([fill("Isobar", "p1"), fill("Halfway Tram", "p1"), fill("Isobar", "p2")]);
    assert!(kept.due(&[], by_recording).is_empty());
    let waiting = Row { state: State::Coming, ..here("Halfway Tram", 2) };
    let due = kept.due(&[here("Isobar", 1), waiting], by_recording);
    let isobar = ("song:recording:a5000000-0000-4000-a000-000000000001".to_string(), 5);
    assert_eq!(due.iter().map(|due| (due.playlist.as_str(), due.name.as_str(), due.songs.clone())).collect::<Vec<_>>(),
        [("p1", "List p1", vec![isobar.clone()]), ("p2", "List p2", vec![isobar])]);
    // Only what was put in is no longer waited for.
    kept.filled(&due[0]);
    assert_eq!(kept.fills, [fill("Halfway Tram", "p1"), fill("Isobar", "p2")]);
}

#[test]
fn a_song_that_came_by_another_way_goes_in_too() {
    let mut kept = Kept::default();
    kept.wait_for([fill("Isobar", "p1")]);
    let due = kept.due(&[], |what| (what.title() == "Isobar").then(|| "song:recording:x".into()));
    assert_eq!(due[0].songs, [("song:recording:x".to_string(), 5)]);
}

#[test]
fn it_is_waited_for_once_until_taken_off_or_too_long_ago() {
    let mut kept = Kept::default();
    kept.wait_for([fill("Isobar", "p1")]);
    kept.wait_for([Fill { asked: 2_000, ..fill("ISOBAR", "p1") }, fill("Halfway Tram", "p1")]);
    assert_eq!(kept.fills.iter().map(|fill| fill.asked).collect::<Vec<_>>(), [2_000, 1_000]);
    kept.tidy(1_000 + WAITED_FOR_S);
    assert_eq!(kept.fills.iter().map(|fill| fill.what.title()).collect::<Vec<_>>(), ["ISOBAR"]);
    kept.forget(&here("Isobar", 1).what);
    assert_eq!(kept, Kept::default());
}

#[test]
fn it_is_read_as_it_was_written_and_a_broken_file_is_not_an_empty_one() {
    let folder = std::env::temp_dir().join(crate::config::temp_for(Path::new("nexus-asks-kept")));
    std::fs::create_dir_all(&folder).unwrap();
    let file = folder.join("asks.json");
    assert_eq!(Kept::read(&file).unwrap(), Kept::default());
    let mut kept = Kept::default();
    kept.wait_for([fill("Isobar", "p1")]);
    kept.arrivals.look(&[Row { state: State::Waiting, ..here("Isobar", 1) }]);
    kept.write(&file).unwrap();
    let mut read = Kept::read(&file).unwrap();
    assert_eq!(read, kept);
    assert_eq!(read.arrivals.look(&[here("Isobar", 1)]).len(), 1, "what came while the app was closed is told");
    std::fs::write(&file, b"{").unwrap();
    assert!(Kept::read(&file).is_err());
    std::fs::remove_dir_all(&folder).unwrap();
}
