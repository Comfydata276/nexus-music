//! Lidarr ends reading an artist in by writing their albums back as they were when it began:
//! what is marked meanwhile is lost, and it says nothing.

use super::taken_up_tests::{ends_with_all, searched};
use super::*;

/// A Lidarr with three artists, that takes `seconds` to read one in again.
fn one_read_in(name: &str, seconds: u32) -> (MockLidarr, TestServer, [Person; 2]) {
    let lidarr = MockLidarr::start();
    let (server, people) = start(&lidarr, name, ReadingIn::new(3, &[1, 2, 3], seconds * SECOND));
    (lidarr, server, people)
}

fn read_in(lidarr: &MockLidarr, artist: i64) {
    let mut state = lock(&lidarr.state);
    let state = state.reading_in.as_mut().unwrap();
    state.line.push((artist, None));
    state.go_on();
}

fn target(artist: i64) -> wire::ArtistTarget {
    wire::ArtistTarget { id: LidarrNumber::new(artist).unwrap(), artist: wire::MusicBrainzId::new(&artist_id(artist)).unwrap() }
}

/// The other lines go on at once, and the row says what it is while it waits.
#[test]
fn s19h_an_import_marks_an_album_when_lidarr_has_read_its_artist_in_and_the_others_at_once() {
    let (lidarr, server, [member, _]) = one_read_in("s19h-import", 8);
    read_in(&lidarr, 102);
    let import = begun(server.call(&member, begin(1, import_of(1..=3))));
    within(6, "the other two marked", || lidarr_now(&lidarr).1 == [201, 203]);
    within(2, "the rows", || matches!(in_batch(&server, &member, import)[..],
        [BatchLineProgress::Done { .. }, BatchLineProgress::Asked { .. }, BatchLineProgress::Done { .. }]));
    assert_eq!(lidarr_now(&lidarr), (1, vec![201, 203]), "marked while Lidarr still reads the artist in");
    ends_with_all(&server, &member, import, 3, 60);
    assert_eq!((lidarr_now(&lidarr), searched(&lidarr)), ((0, vec![201, 202, 203]), vec![201, 203, 202]));
}

/// The server stopped while one album waits: nothing was marked, so it is asked for anew.
#[test]
fn s19h_an_album_put_aside_is_asked_for_after_a_restart() {
    let lidarr = MockLidarr::start();
    let (mut server, [member, _]) = start_to_restart(&lidarr, "s19h-restart", ReadingIn::new(2, &[1, 2], 12 * SECOND));
    read_in(&lidarr, 102);
    let import = begun(server.call(&member, begin(1, import_of(1..=2))));
    within(8, "the row put aside", || matches!(in_batch(&server, &member, import)[..], [BatchLineProgress::Done { .. }, BatchLineProgress::Asked { .. }]));
    server.kill_child();
    server.launch(lidarr.address);
    ends_with_all(&server, &member, import, 2, 90);
    assert_eq!((lidarr_now(&lidarr), searched(&lidarr)), ((0, vec![201, 202]), vec![201, 202]));
}

#[test]
fn s19h_releases_chosen_by_hand_are_still_wanted_when_lidarr_has_read_the_artist_in() {
    let (lidarr, server, [member, _]) = one_read_in("s19h-chosen", 5);
    read_in(&lidarr, 102);
    let Answer::KnownArtist { .. } = server.call(&member, Call::KnownArtist { artist: target(102).artist }) else { panic!("not known") };
    let Answer::Listed { releases, .. } = server.call(&member, Call::Listed { artist: target(102).id, after: None }) else { panic!("nothing listed") };
    let albums: Vec<_> = releases.iter().map(|row| wire::AlbumTarget { id: row.id, release: row.album.clone() }).collect();
    assert_eq!(albums.len(), 2);
    let chosen = begun(server.call(&member, begin(1, Change::Want { artist: target(102), albums })));
    assert_eq!(ended(&server, &member, chosen, 30), Ok(Completed::Wanted));
    within(20, "Lidarr has read them in", || lidarr_now(&lidarr).0 == 0);
    assert_eq!((lidarr_now(&lidarr), searched(&lidarr)), ((0, vec![202, 302]), vec![202, 302]));
}

#[test]
fn s19h_everything_from_an_artist_is_still_wanted_when_lidarr_has_read_them_in() {
    let (lidarr, server, [member, _]) = one_read_in("s19h-everything", 5);
    let search = Search::new("BatchArtist02").unwrap();
    let Answer::FoundArtists { .. } = server.call(&member, Call::FindArtists { search, after: None }) else { panic!("no artist") };
    read_in(&lidarr, 102);
    let all = begun(server.call(&member, begin(1, Change::AddArtist { artist: target(102).artist })));
    assert_eq!(ended(&server, &member, all, 30), Ok(Completed::ArtistAdded { count: 2 }));
    within(20, "Lidarr has read them in", || lidarr_now(&lidarr).0 == 0);
    assert_eq!(lidarr_now(&lidarr), (0, vec![202, 302]));
}
