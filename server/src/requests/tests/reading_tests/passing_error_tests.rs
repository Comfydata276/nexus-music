//! An error Lidarr answers once: what is read is read again, and a change is never sent again
//! without looking first.

use super::taken_up_tests::{ends_with_all, failing, searched, sent};
use super::*;

const REFUSED: &str = "500 Internal Server Error";

fn line(title: &str, i: i64) -> BatchLine {
    BatchLine { artist: format!("BatchArtist{i:02}"), album: format!("{title}{i:02}"), song: format!("Track {i:02}") }
}

/// An album of a new artist, one of an artist Lidarr has, and a single of another it has.
fn three_kinds() -> Change {
    Change::Batch { singles: true, lines: vec![line("BatchAlbum", 1), line("BatchAlbum", 2), line("BatchSingle", 3)] }
}

fn stumbles(lidarr: &MockLidarr, on: bool) {
    let mut state = lock(&lidarr.state);
    state.reads_stumble = on;
    state.stumbled.clear();
}

fn writes(lidarr: &MockLidarr) -> Vec<String> {
    lock(&lidarr.state).calls.iter().filter(|call| !call.starts_with("GET")).cloned().collect()
}

/// Every read of it, from looking the lines up to putting a setting back.
#[test]
fn s19g_an_import_whose_every_read_is_refused_once_is_done_with_all_of_it() {
    let lidarr = MockLidarr::start();
    let (server, [member, _]) = start(&lidarr, "s19g-import", ReadingIn::new(3, &[2, 3], SECOND));
    stumbles(&lidarr, true);
    lidarr.take_calls();
    let import = begun(server.call(&member, begin(1, three_kinds())));
    ends_with_all(&server, &member, import, 3, 240);
    stumbles(&lidarr, false);
    assert_eq!(kept(&server, import).1, 0, "it went back in line");
    assert_eq!(lidarr_now(&lidarr), (0, vec![201, 202, 403]));
    assert_eq!(lock(&lidarr.state).reading_in.as_mut().unwrap().artist(103).new_releases, "all");
    let mut searched = searched(&lidarr);
    searched.sort_unstable();
    assert_eq!(searched, [202, 403]);
    // Added, marked twice, searched for twice, and the setting off and on again: each once.
    assert_eq!((writes(&lidarr).len(), sent(&lidarr, "POST artist"), sent(&lidarr, MARKED), sent(&lidarr, "PUT artist/103")), (7, 1, 2, 2),
        "{:?}", writes(&lidarr));
}

#[test]
fn s19g_a_request_whose_every_read_is_refused_once_is_done() {
    for (name, title, i, wanted) in [("new", "BatchAlbum", 1, 201), ("known", "BatchAlbum", 2, 202), ("single", "BatchSingle", 2, 402)] {
        let lidarr = MockLidarr::start();
        let (server, [member, _]) = start(&lidarr, &format!("s19g-hand-{name}"), ReadingIn::new(2, &[2], SECOND));
        let request = by_hand(&server, &member, title, i);
        stumbles(&lidarr, true);
        let request = begun(server.call(&member, begin(1, request)));
        assert_eq!(ended(&server, &member, request, 120), Ok(Completed::Requested { placed: true }), "{name}");
        stumbles(&lidarr, false);
        assert_eq!(kept(&server, request).1, 0, "{name}");
        within(60, "Lidarr has only that wanted", || lidarr_now(&lidarr) == (0, vec![wanted]));
    }
}

/// It ends, and soon: the waits are there once, not at every read after the first.
#[test]
fn s19g_an_import_at_a_lidarr_that_goes_on_refusing_to_be_read_ends_as_failed() {
    let lidarr = MockLidarr::start();
    let (server, [member, _]) = start(&lidarr, "s19g-refuses", ReadingIn::new(6, &[1, 2, 3, 4, 5, 6], SECOND));
    for i in 1..=6 {
        for _ in 0..100 { failing(&lidarr, "GET", &format!("album?artistId=10{i}"), REFUSED); }
    }
    lidarr.take_calls();
    let import = begun(server.call(&member, begin(1, import_of(1..=6))));
    let _ = ended(&server, &member, import, 60);
    let lines = in_batch(&server, &member, import);
    assert!(lines.iter().all(|line| matches!(line, BatchLineProgress::Failed { .. })), "{lines:?}");
    assert_eq!(writes(&lidarr), Vec::<String>::new());
    assert!(lidarr_now(&lidarr).1.is_empty());
}

/// The same while it looks its lines up: the waits are there for the first, not for each.
#[test]
fn s19g_an_import_at_a_lidarr_that_refuses_every_look_up_waits_once() {
    const LINES: i64 = 5;
    let lidarr = MockLidarr::start();
    let (server, [member, _]) = start(&lidarr, "s19g-look-ups", ReadingIn::new(LINES, &[], SECOND));
    for i in 1..=LINES {
        for _ in 0..20 { failing(&lidarr, "GET", &format!("album/lookup?term=BatchAlbum{i:02}%20BatchArtist{i:02}"), REFUSED); }
    }
    lidarr.take_calls();
    let import = begun(server.call(&member, begin(1, import_of(1..=LINES))));
    let _ = ended(&server, &member, import, 60);
    let lines = in_batch(&server, &member, import);
    assert!(lines.iter().all(|line| matches!(line, BatchLineProgress::Failed { .. })), "{lines:?}");
    let calls: Vec<_> = lidarr.take_calls().into_iter().filter(|call| call.starts_with("GET album/lookup")).collect();
    let each: HashSet<_> = calls.iter().collect();
    assert_eq!((each.len() as i64, calls.len() as i64), (LINES, LINES + 2), "{calls:?}");
}

/// Each change an import sends, refused once. Lidarr may have made it all the same, so it is
/// not sent a second time: its own line fails, and the rest goes on.
#[test]
fn s19g_a_change_that_is_refused_is_not_sent_again_and_fails_only_its_own_line() {
    for (at, (method, path, lost)) in [("POST", "artist", 0), ("PUT", "album/monitor", 1), ("PUT", "artist/103", 2)].into_iter().enumerate() {
        let lidarr = MockLidarr::start();
        let (server, [member, _]) = start(&lidarr, &format!("s19g-change-{at}"), ReadingIn::new(3, &[2, 3], SECOND));
        failing(&lidarr, method, path, REFUSED);
        lidarr.take_calls();
        let import = begun(server.call(&member, begin(1, three_kinds())));
        assert_eq!(ended(&server, &member, import, 120), Ok(Completed::Batch));
        let lines = in_batch(&server, &member, import);
        for (index, line) in lines.iter().enumerate() {
            let as_expected = if index == lost { matches!(line, BatchLineProgress::Failed { .. }) } else { matches!(line, BatchLineProgress::Done { .. }) };
            assert!(as_expected, "{method} {path}: {lines:?}");
        }
        let all: HashSet<i64> = [201, 202, 403].into();
        let missed = [201, 202, 403][lost];
        assert_eq!(lidarr_now(&lidarr).1.into_iter().collect::<HashSet<_>>(), all.into_iter().filter(|album| *album != missed).collect());
        // The other marking is another album's, and nothing turned the setting off.
        let expected = if path == "album/monitor" { 2 } else { 1 };
        assert_eq!(sent(&lidarr, &format!("{method} {path}")), expected, "{:?}", writes(&lidarr));
    }
}

/// Its own last read: what the setting is by then, before it is put back.
#[test]
fn s19g_an_artists_singles_are_listed_though_every_read_for_it_is_refused_once() {
    let lidarr = MockLidarr::start();
    let (server, [member, _]) = start(&lidarr, "s19g-list", ReadingIn::new(1, &[1], SECOND));
    let Change::Request { offer } = by_hand(&server, &member, "BatchSingle", 1) else { unreachable!() };
    let artist = wire::ArtistTarget { id: LidarrNumber::new(101).unwrap(), artist: wire::MusicBrainzId::new(&artist_id(101)).unwrap() };
    stumbles(&lidarr, true);
    let list = begun(server.call(&member, begin(1, Change::ListSingles { artist, offer })));
    let result = ended(&server, &member, list, 120);
    stumbles(&lidarr, false);
    assert_eq!(result, Ok(Completed::ListedSingles));
    assert_eq!(lock(&lidarr.state).reading_in.as_mut().unwrap().artist(101).new_releases, "all");
}

/// One artist whose releases Lidarr goes on refusing to give, while it answers everything else:
/// while the import settles, the wait is there for the first look at them, not for each.
#[test]
fn s19h_a_read_that_goes_on_being_refused_is_waited_for_once_whatever_is_answered_between() {
    let lidarr = MockLidarr::start();
    let (server, [member, _]) = start(&lidarr, "s19h-goes-on", ReadingIn::new(2, &[], SECOND));
    for _ in 0..7 { failing(&lidarr, "GET", "album?artistId=102", REFUSED); }
    lidarr.take_calls();
    let import = begun(server.call(&member, begin(1, import_of(1..=2))));
    ends_with_all(&server, &member, import, 2, 120);
    let calls = lidarr.take_calls();
    // How often it was asked for in each look: a look begins with Lidarr's jobs.
    let looks: Vec<usize> = calls.split(|call| call == "GET command")
        .map(|look| look.iter().filter(|call| *call == "GET album?artistId=102").count()).filter(|count| *count > 0).collect();
    assert_eq!(looks, [3, 1, 1, 1, 1, 1], "{calls:?}");
}

/// Lidarr refuses to say what it is doing, and answers everything else: whether an album of an
/// artist it has would stay marked can't be told. The import is in line again, not failed.
#[test]
fn s19h_an_import_waits_in_line_while_lidarr_does_not_say_what_it_is_doing() {
    let lidarr = MockLidarr::start();
    let (server, [member, _]) = start(&lidarr, "s19h-no-jobs", ReadingIn::new(6, &[1, 2, 3, 4, 5, 6], SECOND));
    for _ in 0..100 { failing(&lidarr, "GET", "command", REFUSED); }
    lidarr.take_calls();
    let import = begun(server.call(&member, begin(1, import_of(1..=6))));
    within(30, "it is in line again", || kept(&server, import).1 >= 1);
    assert_eq!(queue_state(&server, &member, import), Some(QueueState::BatchQueued { total: 6 }));
    let lines = in_batch(&server, &member, import);
    assert!(lines.iter().all(|line| matches!(line, BatchLineProgress::Found { .. })), "{lines:?}");
    assert_eq!(writes(&lidarr), Vec::<String>::new());
    lock(&lidarr.state).failing.clear();
    ends_with_all(&server, &member, import, 6, 120);
    assert_eq!(lidarr_now(&lidarr).1, (201..=206).collect::<Vec<_>>());
}

/// The same once its albums have been put aside.
#[test]
fn s19h_an_import_with_albums_put_aside_waits_in_line_for_lidarrs_jobs_too() {
    let lidarr = MockLidarr::start();
    let (server, [member, _]) = start(&lidarr, "s19h-no-jobs-aside", ReadingIn::new(2, &[1, 2], 20 * SECOND));
    {
        let mut state = lock(&lidarr.state);
        let reading = state.reading_in.as_mut().unwrap();
        reading.line.push((102, None));
        reading.hold = true;
        reading.go_on();
    }
    let import = begun(server.call(&member, begin(1, import_of(1..=2))));
    within(40, "one is put aside", || matches!(in_batch(&server, &member, import)[..], [BatchLineProgress::Done { .. }, BatchLineProgress::Asked { .. }]));
    for _ in 0..100 { failing(&lidarr, "GET", "command", REFUSED); }
    within(60, "it is in line again", || kept(&server, import).1 >= 1);
    lock(&lidarr.state).failing.clear();
    release_reading(&lidarr, Duration::ZERO);
    ends_with_all(&server, &member, import, 2, 120);
    assert_eq!(lidarr_now(&lidarr).1, [201, 202]);
}
