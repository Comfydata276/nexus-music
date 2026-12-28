use super::*;
use crate::nexus::asks::{ALBUM_WAIT_MS, Album, Mbid, Refusal, RowId, Song, Text};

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
        arrived_ms: (state == State::Here).then_some(2), state, why: None, here: 0, of: 1, percent: None, held: Vec::new(), may_decide: false, may_take_back: false, may_try_again: false,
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
    kept.filled(&due[0], "p1");
    assert_eq!(kept.fills, [fill("Halfway Tram", "p1"), fill("Isobar", "p2")]);
}

#[test]
fn a_song_that_came_by_another_way_goes_in_too() {
    let mut kept = Kept::default();
    kept.wait_for([fill("Isobar", "p1")]);
    let due = kept.due(&known(Vec::new()), &Copy(vec![(7, "ISOBAR")]));
    assert_eq!(due[0].songs, [(recording(7), 5)]);
}

/// Three songs an import missed; one of them came by another way before the button was pressed.
#[test]
fn an_imported_playlist_gets_every_missing_song_and_none_twice() {
    // Into a playlist there is, and into one that is made for them and that the report has no id for.
    for (id, made) in [("p1", "p1"), ("", "p9")] {
        let missing = vec![fill("Isobar", id), fill("Tidewrack", id), fill("Halfway Tram", id)];
        let mut kept = Kept::default();
        let fills = kept.still_to_give(missing.clone());
        assert_eq!(fills, missing, "also the one that is here");
        kept.wait_for(fills);
        let here = Copy(vec![(1, "Isobar")]);
        let due = kept.due(&known(Vec::new()), &here);
        assert_eq!(due[0].songs, [(recording(1), 5)]);
        kept.filled(&due[0], made);
        // Pressed again for the rest: the person may have taken the first out of it by hand.
        let fills = kept.still_to_give(missing.clone());
        assert_eq!(fills, missing[1..]);
        kept.wait_for(fills);
        assert!(kept.due(&known(Vec::new()), &here).is_empty());
        let due = kept.due(&known(Vec::new()), &Copy(vec![(1, "Isobar"), (2, "Tidewrack")]));
        kept.filled(&due[0], made);
        assert_eq!(kept.still_to_give(missing.clone()), missing[2..]);
        // Nor does a song that was taken out come back if the list is asked for by the playlist's id.
        let by_id: Vec<Fill> = missing.iter().map(|fill| Fill { playlist: made.into(), ..fill.clone() }).collect();
        assert_eq!(kept.still_to_give(by_id.clone()), by_id[2..]);
        // The same song for another playlist is another matter, and so is another import.
        let other = vec![Fill { name: "Winter".into(), ..fill("Isobar", "p2") }];
        assert_eq!(kept.still_to_give(other.clone()), other);
        kept.imported();
        assert_eq!(kept.still_to_give(missing.clone()), missing);
    }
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

/// None of the songs of either were found when they were imported.
#[test]
fn two_playlists_that_are_not_made_yet_each_get_their_own_songs() {
    let to = |name: &str, title| Fill { name: name.into(), ..fill(title, "") };
    let fills = [to("Road Trip", "Isobar"), to("Winter", "Halfway Tram"), to("Winter", "Isobar"), to("Winter", "Tidewrack")];
    let mut kept = Kept::default();
    kept.wait_for(fills.clone());
    kept = Kept::read(Some(&kept.write())).unwrap();
    let due = kept.due(&known(Vec::new()), &Copy(vec![(1, "Isobar"), (2, "Halfway Tram")]));
    let songs = |due: &[Due]| due.iter().map(|due| (due.name.clone(), due.songs.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>())).collect::<Vec<_>>();
    assert_eq!(songs(&due), [("Road Trip".into(), vec![recording(1)]), ("Winter".into(), vec![recording(2), recording(1)])]);
    kept.filled(&due[0], "p1");
    assert_eq!(kept.fills, fills[1..], "the other still waits");
    // It is made now, and its last song goes to it and not to a second one.
    kept.filled(&due[1], "p2");
    assert_eq!(kept.fills, [Fill { playlist: "p2".into(), ..fills[3].clone() }]);
}

/// One with an id goes by that, whatever it was called when each song was asked for.
#[test]
fn a_playlist_that_was_renamed_is_still_one() {
    let mut kept = Kept::default();
    kept.wait_for([fill("Isobar", "p1"), Fill { name: "Winter".into(), ..fill("Halfway Tram", "p1") }, Fill { name: "Winter".into(), ..fill("Isobar", "p1") }]);
    let due = kept.due(&known(Vec::new()), &Copy(vec![(1, "Isobar"), (2, "Halfway Tram")]));
    assert_eq!(due.iter().map(|due| due.songs.len()).collect::<Vec<_>>(), [2]);
}

#[test]
fn songs_asked_for_are_waited_for_unless_all_were_turned_down() {
    let fills = [fill("Isobar", "p1"), fill("Halfway Tram", "p1")];
    let waits = |taken, trouble, rows| {
        let mut kept = Kept::default();
        kept.wait_for([vec![fill("Tidewrack", "p1")], fills.to_vec()].concat());
        kept.went(&Went { songs: true, taken, total: 2, trouble }, &fills, &known(rows));
        kept.fills.iter().map(|fill| fill.what.title().to_owned()).collect::<Vec<_>>()
    };
    let refused = Some(Trouble::Refused { reason: Refusal::SwitchedOff });
    assert_eq!(waits(0, refused, Vec::new()), ["Tidewrack"]);
    assert_eq!(waits(0, refused, vec![row("Isobar", 1, State::Coming), row("Halfway Tram", 2, State::TakenBack)]), ["Tidewrack", "Isobar"], "asked for before");
    for (taken, trouble) in [(0, Some(Trouble::NoAnswer)), (0, Some(Trouble::Stopped)), (1, refused), (1, None)] {
        assert_eq!(waits(taken, trouble, Vec::new()).len(), 3, "{taken} {trouble:?}");
    }
}

#[test]
fn what_came_before_it_could_be_changed_is_still_told() {
    let mut kept = Kept::default();
    kept.wait_for([fill("Isobar", "p1")]);
    kept.asked(&row("Isobar", 1, State::Asked));
    kept.taken_off(&row("Isobar", 1, State::Here));
    kept.asked(&row("Isobar", 1, State::Here));
    assert!(kept.list_read(&known(vec![row("Isobar", 1, State::Here)])));
    assert_eq!(kept.fills.len(), 1);
}

#[test]
fn a_partial_album_waits_for_post_arrival_refresh_and_matches_total_within_bounds() {
    struct AlbumCopy(u32);
    impl Own for AlbumCopy {
        fn song(&self, _: &str) -> Option<String> { None }
        fn named(&self, _: &str, _: &str) -> Vec<String> { Vec::new() }
        fn album(&self, _: &str) -> bool { self.0 > 0 }
        fn album_songs(&self, _: &str) -> Option<u32> { Some(self.0) }
    }
    let mbid = |n: u64| Mbid::new(&format!("a5000000-0000-4000-a000-{n:012}")).unwrap();
    let album_row = |n: u64, state: State, here: u32, of: u32| Row {
        row: RowId(n.try_into().unwrap()),
        what: What::Album(Album { album_id: mbid(100), artist_id: mbid(1), title: Text::new("Tides").unwrap(), artist: Text::new("Saffron Pylon").unwrap() }),
        picture: None, asked_ms: 1, arrived_ms: (state == State::Here).then_some(2), state, why: None, here, of, percent: None,
        held: Vec::new(), may_decide: false, may_take_back: false, may_try_again: false,
    };

    let mut kept = Kept::default();
    kept.asked(&album_row(1, State::Coming, 4, 12));
    let arrived = kept.list_read_after(&known(vec![album_row(1, State::Here, 12, 12)]), 5, 1_000);
    assert_eq!(arrived.len(), 1);
    // Pre-arrival refresh (gen 5 <= 5) does not release or consume a post-arrival check.
    assert_eq!(kept.library_read_after(5, &AlbumCopy(4), 0, 1_500), None);
    // First post-arrival refresh (gen 6) still short (4 of 12): wait once more.
    assert_eq!(kept.library_read_after(6, &AlbumCopy(4), 0, 2_000), None);
    // Second post-arrival refresh (gen 7) complete (12 of 12): announced.
    assert_eq!(titles(&kept.library_read_after(7, &AlbumCopy(12), 0, 3_000).unwrap()), ["Tides"]);

    // First post-arrival refresh (gen 6) already complete (12 of 12): announced at once.
    let mut quick = Kept::default();
    quick.asked(&album_row(3, State::Coming, 4, 12));
    assert_eq!(quick.list_read_after(&known(vec![album_row(3, State::Here, 12, 12)]), 5, 1_000).len(), 1);
    assert_eq!(quick.library_read_after(5, &AlbumCopy(4), 0, 1_500), None);
    assert_eq!(titles(&quick.library_read_after(6, &AlbumCopy(12), 0, 2_000).unwrap()), ["Tides"]);

    // Stalled refresh expires at ALBUM_WAIT_MS.
    let mut kept = Kept::default();
    assert!(!kept.telling_album());
    assert!(!kept.has_expired_telling(1_000 + ALBUM_WAIT_MS));
    kept.asked(&album_row(2, State::Coming, 4, 12));
    assert_eq!(kept.list_read_after(&known(vec![album_row(2, State::Here, 12, 12)]), 1, 1_000).len(), 1);
    assert!(kept.telling_album());
    assert!(!kept.has_expired_telling(1_000 + ALBUM_WAIT_MS - 1));
    assert_eq!(kept.telling_expired(1_000 + ALBUM_WAIT_MS - 1), None);
    assert!(kept.has_expired_telling(1_000 + ALBUM_WAIT_MS));
    assert_eq!(titles(&kept.telling_expired(1_000 + ALBUM_WAIT_MS).unwrap()), ["Tides"]);
    assert!(!kept.telling_album());

    // Song-only pending announcement reports telling_album() == false and stays pending past
    // ALBUM_WAIT_MS so a five-minute library deferral does not announce it before it is playable.
    let mut song_only = Kept::default();
    song_only.asked(&row("Isobar", 10, State::Coming));
    assert_eq!(song_only.list_read_after(&known(vec![row("Isobar", 10, State::Here)]), 1, 1_000).len(), 1);
    assert!(!song_only.telling_album());
    assert!(!song_only.has_expired_telling(1_000 + ALBUM_WAIT_MS));
    assert_eq!(song_only.telling_expired(1_000 + ALBUM_WAIT_MS), None);
    // Pre-arrival refresh past ALBUM_WAIT_MS also keeps the song pending.
    assert_eq!(song_only.library_read_after(1, &AlbumCopy(0), 0, 1_000 + ALBUM_WAIT_MS), None);
}
