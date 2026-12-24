use super::*;
use crate::nexus::asks::{Mbid, RowId, Song, Text};

/// The app's copy of the library: recordings and their titles.
struct Copy(Vec<(u64, &'static str)>);

impl Own for Copy {
    fn song(&self, id: &str) -> Option<String> {
        self.0.iter().map(|(n, _)| recording(*n)).find(|own| own == id)
    }
    fn named(&self, title: &str, _: &str) -> Vec<String> {
        self.0.iter().filter(|(_, own)| own.eq_ignore_ascii_case(title)).map(|(n, _)| recording(*n)).collect()
    }
    fn album(&self, _: &str) -> bool {
        false
    }
}

fn recording(n: u64) -> String {
    format!("song:recording:a5000000-0000-4000-a000-{n:012}")
}

fn named(title: &str) -> Song {
    Song::named(Text::new(title).unwrap(), Text::new("Saffron Pylon").unwrap())
}

fn fill(title: &str, playlist: &str) -> Fill {
    Fill { what: What::Song(named(title)), playlist: playlist.into(), name: format!("List {playlist}"), added: 5, asked: 1_000 }
}

fn row(title: &str, n: u64, state: State) -> Row {
    let recording_id = Mbid::new(&format!("a5000000-0000-4000-a000-{n:012}"));
    Row {
        row: RowId(n.try_into().unwrap()), what: What::Song(Song { recording_id, ..named(title) }), picture: None, asked_ms: 1,
        arrived_ms: (state == State::Here).then_some(2), state, why: None, here: 0, of: 1, percent: None, may_take_back: false, may_try_again: false,
    }
}

fn known(rows: Vec<Row>) -> Known {
    let mut known = Known::default();
    known.select(1);
    read(&mut known, rows);
    known
}

fn read(known: &mut Known, rows: Vec<Row>) {
    let look = known.look(0).unwrap();
    assert_eq!(known.took(look, rows, false, 0), None);
}

fn titles(rows: &[Row]) -> Vec<&str> {
    rows.iter().map(|row| row.what.title()).collect()
}

#[test]
fn a_playlist_gets_its_songs_as_they_arrive() {
    let mut kept = Kept::default();
    kept.wait_for([fill("Isobar", "p1"), fill("Halfway Tram", "p1"), fill("Isobar", "p2")]);
    // The library names the song otherwise than the imported list did.
    let own = Copy(vec![(1, "Isobar (2019)")]);
    assert!(kept.due(&known(Vec::new()), &own).is_empty());
    let known = known(vec![row("Halfway Tram", 2, State::Coming), row("Isobar", 1, State::Here)]);
    let due = kept.due(&known, &own);
    let isobar = (recording(1), 5);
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
    let due = kept.due(&known(Vec::new()), &Copy(vec![(7, "ISOBAR")]));
    assert_eq!(due[0].songs, [(recording(7), 5)]);
}

#[test]
fn a_song_is_waited_for_once_until_taken_off_or_too_long_ago() {
    let mut kept = Kept::default();
    kept.wait_for([fill("Isobar", "p1")]);
    kept.wait_for([Fill { asked: 2_000, ..fill("ISOBAR", "p1") }, fill("Halfway Tram", "p1")]);
    assert_eq!(kept.fills.iter().map(|fill| fill.asked).collect::<Vec<_>>(), [2_000, 1_000]);
    assert_eq!(kept.library_read(&Copy(Vec::new()), 1_000 + WAITED_FOR_S), Some(Vec::new()));
    assert_eq!(kept.fills.iter().map(|fill| fill.what.title()).collect::<Vec<_>>(), ["ISOBAR"]);
    kept.taken_off(&row("Isobar", 1, State::TakenBack));
    assert!(kept.fills.is_empty());
}

#[test]
fn undoing_a_take_off_gives_the_playlist_its_song_again() {
    let mut kept = Kept::default();
    kept.wait_for([fill("Isobar", "p1"), fill("Isobar", "p2"), fill("Halfway Tram", "p1")]);
    kept.taken_off(&row("Isobar", 1, State::TakenBack));
    assert_eq!(kept.fills, [fill("Halfway Tram", "p1")]);
    kept.asked(&row("Isobar", 1, State::Asked));
    assert_eq!(kept.fills, [fill("Halfway Tram", "p1"), fill("Isobar", "p1"), fill("Isobar", "p2")]);
}

#[test]
fn a_list_asks_for_each_song_once() {
    let songs = wants(&[fill("Isobar", "p1"), fill("isobar", "p2"), fill("Halfway Tram", "p2")]);
    assert_eq!(songs.iter().map(What::title).collect::<Vec<_>>(), ["Isobar", "Halfway Tram"]);
}

#[test]
fn what_came_while_the_app_was_closed_is_told_once() {
    let mut kept = Kept::read(None).unwrap();
    kept.wait_for([fill("Isobar", "p1")]);
    kept.asked(&row("Isobar", 1, State::Asked));
    assert!(kept.waiting());
    // The app is closed before it could tell, and what it had found is found again.
    let own = Copy(vec![(1, "Isobar")]);
    let known = known(vec![row("Isobar", 1, State::Here)]);
    for told in [false, true] {
        kept = Kept::read(Some(&kept.write())).unwrap();
        assert!(kept.list_read(&known));
        assert!(!kept.list_read(&known), "it waits for the library");
        if told {
            assert_eq!(kept.library_read(&own, 0).map(|rows| titles(&rows).join(", ")), Some("Isobar".into()));
        }
    }
    kept = Kept::read(Some(&kept.write())).unwrap();
    assert!(!kept.list_read(&known) && !kept.waiting());
    assert_eq!(kept.fills.len(), 1, "the playlist waits until it has it");
}

#[test]
fn a_look_at_the_library_from_before_it_came_is_not_the_last_word() {
    let mut kept = Kept::default();
    kept.asked(&row("Isobar", 1, State::Asked));
    assert!(kept.list_read(&known(vec![row("Isobar", 1, State::Here)])));
    let own = Copy(Vec::new());
    assert_eq!(kept.library_read(&own, 0), None, "once more");
    // It says it is there, and this device cannot find it: told, without a button.
    assert_eq!(titles(&kept.library_read(&own, 0).unwrap()), ["Isobar"]);
    assert_eq!(kept.library_read(&own, 0), Some(Vec::new()));
}

#[test]
fn what_is_asked_for_while_something_is_told_is_waited_for_too() {
    let mut kept = Kept::default();
    kept.asked(&row("Isobar", 1, State::Asked));
    let mut known = known(vec![row("Isobar", 1, State::Here)]);
    assert!(kept.list_read(&known));
    kept.asked(&row("Halfway Tram", 2, State::Asked));
    kept.library_read(&Copy(vec![(1, "Isobar")]), 0).unwrap();
    assert!(kept.waiting());
    read(&mut known, vec![row("Halfway Tram", 2, State::Here), row("Isobar", 1, State::Here)]);
    assert!(kept.list_read(&known));
    assert_eq!(titles(&kept.library_read(&Copy(vec![(2, "Halfway Tram")]), 0).unwrap()), ["Halfway Tram"]);
}

#[test]
fn a_broken_file_is_not_an_empty_one() {
    assert!(Kept::read(Some(b"{")).is_err());
    assert_eq!(Kept::read(Some(b"{}")).unwrap(), Kept::default());
}
