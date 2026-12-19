//! An artist's "new releases" setting, turned off so that Lidarr lists their singles without
//! taking them all. It may be put back only when Lidarr has read the artist in, whatever
//! became of the request meanwhile.

use super::taken_up_tests::{GAVE_WAY, ends_with_all, failing, searched, sent};
use super::*;

const TURNED_OFF: &str = "PUT artist/101";
const MARKED: &str = "PUT album/monitor";

fn set(lidarr: &MockLidarr, to: &str) {
    lock(&lidarr.state).reading_in.as_mut().unwrap().artist(101).new_releases = to.into();
}

/// The setting now, once Lidarr has done what it had to do by now.
fn setting(lidarr: &MockLidarr) -> String {
    let mut state = lock(&lidarr.state);
    let state = state.reading_in.as_mut().unwrap();
    state.go_on();
    state.artist(101).new_releases.clone()
}

/// What can come between while Lidarr reads the artist in.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Cut {
    Restart,
    Call,
}

impl Cut {
    fn now(self, lidarr: &MockLidarr, server: &mut TestServer) {
        match self {
            Cut::Restart => {
                server.kill_child();
                server.launch(lidarr.address);
            }
            Cut::Call => {
                failing(lidarr, "GET", "command", GAVE_WAY);
                within(30, "a call had no answer", || lock(&lidarr.state).failing.is_empty());
            }
        }
    }
}

/// Artist 1, whom Lidarr has without their singles and takes `seconds` to read in again.
fn one_known(name: &str, to: &str, seconds: u32) -> (MockLidarr, TestServer, [Person; 2]) {
    let lidarr = MockLidarr::start();
    let (server, people) = start_to_restart(&lidarr, name, ReadingIn::new(1, &[1], seconds * SECOND));
    set(&lidarr, to);
    lidarr.take_calls();
    (lidarr, server, people)
}

/// Off for as long as Lidarr reads the artist in; then as it was, with no more than `wanted`
/// on Lidarr's list.
fn put_back_after_reading(lidarr: &MockLidarr, to: &str, wanted: &[i64]) {
    within(60, "Lidarr has read the artist in", || {
        let now = setting(lidarr);
        let reading = lidarr_now(lidarr).0 > 0;
        assert!(!reading || now == "none", "put back to {now:?} while Lidarr read the artist in");
        !reading
    });
    within(40, "the setting is put back", || setting(lidarr) == to);
    assert!(lidarr_now(lidarr).1.iter().all(|album| wanted.contains(album)), "more than was asked for: {:?}", lidarr_now(lidarr).1);
}

/// The look for the single's listing, and the one for whether Lidarr is done with the artist.
fn away_for_two_calls(lidarr: &MockLidarr) {
    for path in ["album?artistId=101", "command"] { failing(lidarr, "GET", path, GAVE_WAY); }
}

fn no_way_back_left(server: &TestServer) -> bool {
    let db = Connection::open(server.root.join("data/nexus.db")).unwrap();
    db.query_row("SELECT COUNT(*) FROM requests_way_back", [], |row| row.get::<_, i64>(0)).unwrap() == 0
}

fn import_of_single(title: &str) -> Change {
    Change::Batch { singles: true, lines: vec![BatchLine { artist: "BatchArtist01".into(), album: format!("{title}01"), song: "Track 01".into() }] }
}

fn an_import_of_a_single(cut: Cut, to: &str) {
    let (lidarr, mut server, [member, _]) = one_known(&format!("s19e-import-{cut:?}-{to}"), to, 12);
    hold_reading(&lidarr);
    let import = begun(server.call(&member, begin(1, import_of_single("BatchSingle"))));
    within(40, "it waits for Lidarr", || matches!(in_batch(&server, &member, import)[..], [BatchLineProgress::Asked { .. }]));
    cut.now(&lidarr, &mut server);
    release_reading(&lidarr, SECOND);
    put_back_after_reading(&lidarr, to, &[401]);
    ends_with_all(&server, &member, import, 1, 120);
    assert_eq!((lidarr_now(&lidarr).1, sent(&lidarr, MARKED), searched(&lidarr)), (vec![401], 1, vec![401]));
    within(20, "nothing is left to put back", || no_way_back_left(&server));
}

#[test]
fn s19e_an_imports_single_and_no_other_is_asked_for_after_a_restart() {
    for to in ["all", "none"] { an_import_of_a_single(Cut::Restart, to); }
}

#[test]
fn s19e_an_imports_single_and_no_other_is_asked_for_after_a_call_without_an_answer() {
    for to in ["all", "none"] { an_import_of_a_single(Cut::Call, to); }
}

/// Lidarr has nothing to do for the artist when the server is there again, and begins a little
/// later: the single it doesn't list yet has not failed, and the setting stays off.
#[test]
fn s19e_a_single_is_waited_for_if_lidarr_begins_with_the_artist_late() {
    for hand in [false, true] {
        let (lidarr, mut server, [member, _]) = one_known(&format!("s19e-late-{hand}"), "all", 3);
        let wanted = if hand { by_hand(&server, &member, "BatchSingle", 1) } else { import_of_single("BatchSingle") };
        let job = begun(server.call(&member, begin(1, wanted)));
        lidarr.wait_for_call(TURNED_OFF);
        let line = |now: Vec<(i64, Option<(Instant, Duration)>)>| lock(&lidarr.state).reading_in.as_mut().unwrap().line = now;
        server.kill_child();
        line(Vec::new());
        assert_eq!(setting(&lidarr), "none");
        server.launch(lidarr.address);
        thread::sleep(6 * SECOND);
        assert_eq!(setting(&lidarr), "none");
        line(vec![(101, None)]);
        put_back_after_reading(&lidarr, "all", &[401]);
        if hand {
            assert_eq!(ended(&server, &member, job, 60), Ok(Completed::Requested { placed: true }));
        } else {
            ends_with_all(&server, &member, job, 1, 60);
        }
        assert_eq!((lidarr_now(&lidarr).1, searched(&lidarr)), (vec![401], vec![401]));
    }
}

/// The request had changed the artist, and not yet named the single to Lidarr.
#[test]
fn s19e_a_single_by_hand_and_no_other_is_asked_for_after_a_restart() {
    for to in ["all", "none"] {
        let (lidarr, mut server, [member, _]) = one_known(&format!("s19e-hand-{to}"), to, 12);
        hold_reading(&lidarr);
        let single = by_hand(&server, &member, "BatchSingle", 1);
        let single = begun(server.call(&member, begin(1, single)));
        lidarr.wait_for_call(TURNED_OFF);
        Cut::Restart.now(&lidarr, &mut server);
        release_reading(&lidarr, SECOND);
        put_back_after_reading(&lidarr, to, &[401]);
        assert_eq!(ended(&server, &member, single, 60), Ok(Completed::Requested { placed: true }));
        assert_eq!((lidarr_now(&lidarr).1, sent(&lidarr, MARKED), searched(&lidarr)), (vec![401], 1, vec![401]));
        assert!(no_way_back_left(&server));
    }
}

/// The same for an album of an artist Lidarr did not have: they are not added again.
#[test]
fn s19e_an_album_by_hand_of_an_artist_just_added_is_asked_for_after_a_restart() {
    let lidarr = MockLidarr::start();
    let (mut server, [member, _]) = start_to_restart(&lidarr, "s19e-added", ReadingIn::new(1, &[], 8 * SECOND));
    let album = by_hand(&server, &member, "BatchAlbum", 1);
    let album = begun(server.call(&member, begin(1, album)));
    lidarr.wait_for_call("POST artist");
    Cut::Restart.now(&lidarr, &mut server);
    assert_eq!(ended(&server, &member, album, 60), Ok(Completed::Requested { placed: true }));
    assert_eq!((lidarr_now(&lidarr).1, sent(&lidarr, "POST artist"), searched(&lidarr)), (vec![201], 1, vec![201]));
}

/// The setting is put back all the same.
#[test]
fn s19e_a_single_cut_short_is_not_asked_for_if_its_person_may_no_longer_ask() {
    let lidarr = MockLidarr::start();
    lock(&lidarr.state).reading_in = Some(ReadingIn::new(1, &[1], 4 * SECOND));
    let (mut server, [admin, member, _]) = TestServer::start_child("s19e-off", lidarr.address);
    let page = server.redeem(admin, 1, TEST_PAGE);
    server.configure(&page);
    let member = server.redeem(member, 2, "");
    let single = by_hand(&server, &member, "BatchSingle", 1);
    let single = begun(server.call(&member, begin(1, single)));
    lidarr.wait_for_call(TURNED_OFF);
    server.set_switch(&page, &member, false);
    server.kill_child();
    server.launch(lidarr.address);
    put_back_after_reading(&lidarr, "all", &[]);
    within(20, "the request has ended", || kept(&server, single).0 == FINISHED);
    let db = Connection::open(server.root.join("data/nexus.db")).unwrap();
    let result: String = db.query_row("SELECT result FROM requests_jobs WHERE id = ?1", [row_id(single).unwrap()], |row| row.get(0)).unwrap();
    assert!(matches!(read_job_result(&result).unwrap(), JobResult::Failed(Refusal::SwitchedOff)), "{result}");
    assert_eq!((lidarr_now(&lidarr).1, sent(&lidarr, MARKED)), (vec![], 0));
}

/// Such a request has failed, as it says, and Lidarr takes nothing of the artist by itself.
#[test]
fn s19e_a_single_by_hand_that_lost_two_calls_leaves_nothing_asked_for_and_can_be_asked_for_again() {
    for to in ["all", "none"] {
        let (lidarr, server, [member, _]) = one_known(&format!("s19e-hand-call-{to}"), to, 12);
        hold_reading(&lidarr);
        let single = by_hand(&server, &member, "BatchSingle", 1);
        let first = begun(server.call(&member, begin(1, single.clone())));
        lidarr.wait_for_call(TURNED_OFF);
        away_for_two_calls(&lidarr);
        assert!(ended(&server, &member, first, 40).is_err());
        assert!(lidarr_now(&lidarr).0 > 0, "Lidarr was done by then");
        // Asked for again at once: it waits its turn, and fails no more.
        let again = begun(server.call(&member, begin(2, single)));
        release_reading(&lidarr, SECOND);
        put_back_after_reading(&lidarr, to, &[401]);
        assert_eq!(ended(&server, &member, again, 60), Ok(Completed::Requested { placed: true }));
        assert_eq!((lidarr_now(&lidarr).1, sent(&lidarr, MARKED), searched(&lidarr)), (vec![401], 1, vec![401]));
    }
}

/// "List their singles" by itself asks for none of them.
#[test]
fn s19e_listing_an_artists_singles_asks_for_none_after_a_restart_or_a_call_without_an_answer() {
    for cut in [Cut::Restart, Cut::Call] {
        let (lidarr, mut server, [member, _]) = one_known(&format!("s19e-list-{cut:?}"), "all", 12);
        hold_reading(&lidarr);
        let Change::Request { offer } = by_hand(&server, &member, "BatchSingle", 1) else { unreachable!() };
        let artist = wire::ArtistTarget { id: LidarrNumber::new(101).unwrap(), artist: MusicBrainzId::new(&artist_id(101)).unwrap() };
        begun(server.call(&member, begin(1, Change::ListSingles { artist, offer })));
        lidarr.wait_for_call(TURNED_OFF);
        cut.now(&lidarr, &mut server);
        release_reading(&lidarr, SECOND);
        put_back_after_reading(&lidarr, "all", &[]);
        within(20, "nothing is left to put back", || no_way_back_left(&server));
        assert!(lidarr_now(&lidarr).1.is_empty());
    }
}

/// Two more requests for the artist meanwhile: they wait, and what "everything from this
/// artist" sets is not taken back. Another artist's album is not held up.
#[test]
fn s19e_requests_for_the_artist_wait_until_the_setting_is_put_back_and_others_do_not() {
    let lidarr = MockLidarr::start();
    let (mut server, [member, other]) = start_to_restart(&lidarr, "s19e-wait", ReadingIn::new(2, &[1, 2], 20 * SECOND));
    set(&lidarr, "new");
    hold_reading(&lidarr);
    let single = by_hand(&server, &member, "BatchSingle", 1);
    begun(server.call(&member, begin(1, single)));
    lidarr.wait_for_call(TURNED_OFF);
    server.kill_child();
    server.launch(lidarr.address);
    let album = by_hand(&server, &other, "BatchAlbum", 2);
    let search = Search::new("BatchArtist01").unwrap();
    assert!(matches!(server.call(&other, Call::FindArtists { search, after: None }), Answer::FoundArtists { .. }));
    let everything = begun(server.call(&other, begin(1, Change::AddArtist { artist: MusicBrainzId::new(&artist_id(101)).unwrap() })));
    let album = begun(server.call(&other, begin(2, album)));
    // (Core asks for an album once Lidarr reads nobody in: before the setting is put back.)
    assert_eq!(ended(&server, &other, album, 60), Ok(Completed::Requested { placed: true }));
    assert_eq!(setting(&lidarr), "none");
    assert_eq!(lidarr_now(&lidarr).1, [202]);
    release_reading(&lidarr, Duration::ZERO);
    assert!(matches!(ended(&server, &other, everything, 120), Ok(Completed::ArtistAdded { .. })));
    thread::sleep(3 * SECOND);
    assert_eq!(setting(&lidarr), "all", "the artist's later releases would not come");
    assert!(no_way_back_left(&server));
}

/// A setting another request left is the one to put back, not the one Lidarr has meanwhile.
#[test]
fn s19e_an_import_takes_over_the_setting_a_request_left() {
    let (lidarr, server, [member, other]) = one_known("s19e-over", "all", 4);
    let single = by_hand(&server, &other, "BatchSingle", 1);
    let single = begun(server.call(&other, begin(1, single)));
    lidarr.wait_for_call(TURNED_OFF);
    away_for_two_calls(&lidarr);
    assert!(ended(&server, &other, single, 20).is_err());
    within(10, "Lidarr has read the artist in", || lidarr_now(&lidarr).0 == 0);
    // Someone chose the other profile again in Lidarr: the import has to change it once more.
    {
        let mut state = lock(&lidarr.state);
        let artist = state.reading_in.as_mut().unwrap().artist(101);
        artist.profile = 1;
        artist.albums.iter_mut().filter(|album| album.number > 400).for_each(|album| album.listed = false);
    }
    let import = begun(server.call(&member, begin(1, import_of_single("BatchFlip"))));
    put_back_after_reading(&lidarr, "all", &[501]);
    ends_with_all(&server, &member, import, 1, 60);
    assert_eq!((lidarr_now(&lidarr).1, searched(&lidarr), sent(&lidarr, TURNED_OFF)), (vec![501], vec![501], 3));
    assert!(no_way_back_left(&server));
}

/// Lidarr refuses the setting for a while: only a request for that artist fails with it, and
/// it is put back in the end.
#[test]
fn s19e_a_setting_lidarr_refuses_stops_only_the_artists_own_requests() {
    let lidarr = MockLidarr::start();
    let (mut server, [member, other]) = start_to_restart(&lidarr, "s19e-refused", ReadingIn::new(2, &[1, 2], 2 * SECOND));
    let first = by_hand(&server, &member, "BatchSingle", 1);
    begun(server.call(&member, begin(1, first)));
    lidarr.wait_for_call(TURNED_OFF);
    server.kill_child();
    for _ in 0..40 { failing(&lidarr, "PUT", "artist/101", "400 Bad Request"); }
    server.launch(lidarr.address);
    let wanted = [("BatchFlip", 1), ("BatchAlbum", 1), ("BatchSingle", 2)].map(|(title, i)| by_hand(&server, &other, title, i));
    let mut number = 0;
    let [again, album, others] = wanted.map(|change| {
        number += 1;
        begun(server.call(&other, begin(number, change)))
    });
    for job in [album, others] {
        assert_eq!(ended(&server, &other, job, 30), Ok(Completed::Requested { placed: true }));
    }
    assert_eq!(ended(&server, &other, again, 60), Err(Refusal::LidarrRefused));
    assert_eq!(lidarr_now(&lidarr).1, [201, 402]);
    lock(&lidarr.state).failing.clear();
    put_back_after_reading(&lidarr, "all", &[201, 401, 402]);
}

/// Two refusals in a row are not yet one for those who wait: the next try is taken.
#[test]
fn s19f_a_setting_lidarr_refuses_twice_fails_nobody() {
    let lidarr = MockLidarr::start();
    let (mut server, [member, other]) = start_to_restart(&lidarr, "s19f-twice", ReadingIn::new(1, &[1], SECOND));
    let first = by_hand(&server, &member, "BatchSingle", 1);
    let first = begun(server.call(&member, begin(1, first)));
    lidarr.wait_for_call(TURNED_OFF);
    server.kill_child();
    for status in ["500 Internal Server Error", "503 Service Unavailable"] { failing(&lidarr, "PUT", "artist/101", status); }
    server.launch(lidarr.address);
    let again = by_hand(&server, &other, "BatchFlip", 1);
    let again = begun(server.call(&other, begin(1, again)));
    for (who, job) in [(&member, first), (&other, again)] {
        assert_eq!(ended(&server, who, job, 60), Ok(Completed::Requested { placed: true }));
    }
    assert!(lock(&lidarr.state).failing.is_empty());
    put_back_after_reading(&lidarr, "all", &[401, 501]);
}

/// Cut short after its album was named to Lidarr: "the album was requested" is true of it.
/// It is at work for as long as it waits, and can't be taken off.
#[test]
fn s19f_a_request_whose_album_was_asked_for_keeps_the_words_for_that() {
    let lidarr = MockLidarr::start();
    let (mut server, [member, _]) = start_to_restart(&lidarr, "s19f-named", ReadingIn::new(1, &[1], SECOND));
    let single = by_hand(&server, &member, "BatchSingle", 1);
    lidarr.hold_response(Some(("PUT", "/api/v1/album/monitor")));
    let single = begun(server.call(&member, begin(1, single)));
    within(30, "its album is marked", || sent(&lidarr, MARKED) == 1);
    server.kill_child();
    lidarr.hold_response(None);
    for _ in 0..40 { failing(&lidarr, "PUT", "artist/101", "400 Bad Request"); }
    server.launch(lidarr.address);
    assert_eq!(queue_state(&server, &member, single), Some(QueueState::Working));
    assert!(matches!(server.call(&member, Call::CancelQueued { job: single }), Answer::Refused { reason: Refusal::NoLongerListed }));
    assert_eq!(ended(&server, &member, single, 60), Err(Refusal::LidarrCouldNotRestore));
    assert_eq!((lidarr_now(&lidarr).1, sent(&lidarr, MARKED)), (vec![401], 1));
}

/// A request cut short before its album was named waits in line, and says so. Taken off the
/// list it asks for nothing, and the setting is put back all the same.
#[test]
fn s19f_a_request_cut_short_before_its_album_was_named_can_be_taken_off() {
    let (lidarr, mut server, [member, _]) = one_known("s19f-off", "all", 15);
    hold_reading(&lidarr);
    let single = by_hand(&server, &member, "BatchSingle", 1);
    let single = begun(server.call(&member, begin(1, single)));
    lidarr.wait_for_call(TURNED_OFF);
    Cut::Restart.now(&lidarr, &mut server);
    within(30, "it waits in line", || queue_state(&server, &member, single) == Some(QueueState::Queued));
    let writes = |lidarr: &MockLidarr| lock(&lidarr.state).calls.iter().filter(|call| !call.starts_with("GET ")).count();
    let before = writes(&lidarr);
    assert!(matches!(server.call(&member, Call::CancelQueued { job: single }), Answer::QueueCancelled));
    assert_eq!(queue_state(&server, &member, single), None);
    assert_eq!(ended(&server, &member, single, 1), Err(Refusal::JobNotFound));
    assert_eq!(writes(&lidarr), before);
    release_reading(&lidarr, SECOND);
    put_back_after_reading(&lidarr, "all", &[]);
    within(5, "nothing is left to put back", || no_way_back_left(&server));
    assert_eq!((sent(&lidarr, MARKED), searched(&lidarr)), (0, vec![]));
}

/// Lidarr is at the artist for an hour. The setting waits for that; a request does for half an
/// hour, and the same person's next import no longer.
#[test]
fn s19f_a_request_does_not_wait_for_the_setting_for_ever() {
    let lidarr = MockLidarr::start();
    let (server, [member, other]) = start(&lidarr, "s19f-long", ReadingIn::new(2, &[1, 2], 3600 * SECOND));
    let first = by_hand(&server, &other, "BatchSingle", 1);
    let first = begun(server.call(&other, begin(1, first)));
    lidarr.wait_for_call(TURNED_OFF);
    away_for_two_calls(&lidarr);
    assert!(ended(&server, &other, first, 20).is_err());
    let single = by_hand(&server, &member, "BatchFlip", 1);
    let single = begun(server.call(&member, begin(1, single)));
    let import = begun(server.call(&member, begin(2, import_of(2..=2))));
    let service = requests_of(&server);
    let waits = || lock(&service.left).waits(row_id(single).unwrap());
    within(20, "it waits for the setting", waits);
    lock(&service.left).has_waited(row_id(single).unwrap(), 29 * 60 * SECOND);
    // Something new, such as another artist's setting put back: it asks, and waits again.
    lock(&service.left).let_go();
    assert!(!waits());
    service.wake.notify_one();
    within(20, "it waits again", waits);
    thread::sleep(11 * SECOND);
    assert!(waits());
    assert_eq!(queue_state(&server, &member, import), Some(QueueState::BatchQueued { total: 1 }));
    lock(&service.left).has_waited(row_id(single).unwrap(), 60 * SECOND);
    assert_eq!(ended(&server, &member, single, 10), Err(Refusal::Busy));
    assert_eq!(ended(&server, &member, import, 60), Ok(Completed::Batch));
    assert_eq!((setting(&lidarr).as_str(), lidarr_now(&lidarr).1), ("none", vec![202]));
    lock(&lidarr.state).reading_in.as_mut().unwrap().line = vec![(101, Some((Instant::now(), SECOND)))];
    within(30, "the setting is put back", || setting(&lidarr) == "all");
    assert_eq!(lidarr_now(&lidarr).1, [202]);
}

/// One whose album is marked, and whether it is searched for could not be told: after the half
/// hour it is looked at as ever, and not said to have failed.
#[test]
fn s19f_a_request_whose_album_was_asked_for_is_looked_at_after_the_longest_wait() {
    let lidarr = MockLidarr::start();
    let (server, [member, _]) = start(&lidarr, "s19f-long-named", ReadingIn::new(1, &[1], SECOND));
    let single = by_hand(&server, &member, "BatchSingle", 1);
    lidarr.hold_response(Some(("PUT", "/api/v1/album/monitor")));
    let single = begun(server.call(&member, begin(1, single)));
    within(30, "its album is marked", || sent(&lidarr, MARKED) == 1);
    lock(&lidarr.state).reading_in.as_mut().unwrap().line.push((101, Some((Instant::now(), 3600 * SECOND))));
    for (method, path) in [("POST", "command"), ("GET", "command"), ("GET", "command")] { failing(&lidarr, method, path, GAVE_WAY); }
    lidarr.hold_response(None);
    let service = requests_of(&server);
    within(30, "it waits for the setting", || lock(&service.left).waits(row_id(single).unwrap()));
    assert_eq!(queue_state(&server, &member, single), Some(QueueState::Working));
    assert!(matches!(server.call(&member, Call::CancelQueued { job: single }), Answer::Refused { reason: Refusal::NoLongerListed }));
    assert!(searched(&lidarr).is_empty());
    lock(&service.left).has_waited(row_id(single).unwrap(), 30 * 60 * SECOND);
    assert_eq!(ended(&server, &member, single, 20), Ok(Completed::Requested { placed: true }));
    assert_eq!((sent(&lidarr, MARKED), searched(&lidarr), setting(&lidarr).as_str()), (1, vec![401], "none"));
}

/// Someone chose another setting in Lidarr while ours was off: theirs stays.
#[test]
fn s19f_a_setting_changed_in_lidarr_meanwhile_is_left_as_it_is() {
    for cut in [None, Some(Cut::Restart)] {
        let (lidarr, mut server, [member, _]) = one_known(&format!("s19f-changed-{cut:?}"), "all", 8);
        let single = by_hand(&server, &member, "BatchSingle", 1);
        let single = begun(server.call(&member, begin(1, single)));
        lidarr.wait_for_call(TURNED_OFF);
        within(5, "it is off", || setting(&lidarr) == "none");
        if let Some(cut) = cut { cut.now(&lidarr, &mut server); }
        set(&lidarr, "new");
        assert_eq!(ended(&server, &member, single, 60), Ok(Completed::Requested { placed: true }));
        within(20, "nothing is left to put back", || no_way_back_left(&server));
        assert_eq!((setting(&lidarr).as_str(), sent(&lidarr, TURNED_OFF)), ("new", 1));
    }
}

/// The same for an import that needs the artist before the setting left is dealt with: what
/// is put back is what was chosen since.
#[test]
fn s19f_an_import_keeps_a_setting_changed_in_lidarr_meanwhile() {
    let (lidarr, server, [member, other]) = one_known("s19f-over", "all", 4);
    let single = by_hand(&server, &other, "BatchSingle", 1);
    let single = begun(server.call(&other, begin(1, single)));
    lidarr.wait_for_call(TURNED_OFF);
    away_for_two_calls(&lidarr);
    assert!(ended(&server, &other, single, 20).is_err());
    within(10, "Lidarr has read the artist in", || lidarr_now(&lidarr).0 == 0);
    {
        let mut state = lock(&lidarr.state);
        let artist = state.reading_in.as_mut().unwrap().artist(101);
        (artist.profile, artist.new_releases) = (1, "new".into());
        artist.albums.iter_mut().filter(|album| album.number > 400).for_each(|album| album.listed = false);
    }
    assert!(!no_way_back_left(&server));
    let import = begun(server.call(&member, begin(1, import_of_single("BatchFlip"))));
    put_back_after_reading(&lidarr, "new", &[501]);
    ends_with_all(&server, &member, import, 1, 60);
    assert_eq!(lidarr_now(&lidarr).1, [501]);
    within(20, "nothing is left to put back", || no_way_back_left(&server));
    assert_eq!(setting(&lidarr), "new");
}

/// The change that turns the setting off had no answer, and Lidarr only makes it when the
/// server has been there again for a while.
#[test]
fn s19f_a_setting_turned_off_late_is_put_back_too() {
    let lidarr = MockLidarr::start();
    let (mut server, [member, _]) = start_to_restart(&lidarr, "s19f-late", ReadingIn::new(1, &[1], SECOND));
    let single = by_hand(&server, &member, "BatchSingle", 1);
    begun(server.call(&member, begin(1, single)));
    lidarr.wait_for_call(TURNED_OFF);
    server.kill_child();
    within(5, "Lidarr has read the artist in", || lidarr_now(&lidarr).0 == 0);
    set(&lidarr, "all");
    server.launch(lidarr.address);
    thread::sleep(25 * SECOND);
    assert_eq!(setting(&lidarr), "all");
    set(&lidarr, "none");
    within(25, "the setting is put back", || setting(&lidarr) == "all");
    within(5, "nothing is left to put back", || no_way_back_left(&server));
}

/// Lidarr is itself stopped and started: what it was reading is dropped, as the real one does.
fn drop_the_reading(lidarr: &MockLidarr) {
    let mut state = lock(&lidarr.state);
    let state = state.reading_in.as_mut().unwrap();
    state.go_on();
    assert!(!state.line.is_empty(), "it was reading nothing");
    state.line.clear();
}

fn read_again(lidarr: &MockLidarr) -> usize {
    lock(&lidarr.state).reading_in.as_ref().unwrap().read_again.len()
}

/// Lidarr's own look at every artist, some time later: nobody's singles are to come of it.
fn nothing_comes_of_the_next_reading(lidarr: &MockLidarr, wanted: &[i64]) {
    lock(&lidarr.state).reading_in.as_mut().unwrap().line.push((101, Some((Instant::now(), SECOND))));
    within(5, "Lidarr has read the artist in", || lidarr_now(lidarr).0 == 0);
    assert_eq!(lidarr_now(lidarr).1, wanted);
}

/// Lidarr drops the reading the singles were to be listed by. It is asked for one more before
/// the setting goes back, whoever was cut short with it.
#[test]
fn s19f_a_reading_lidarr_drops_is_asked_for_once_more() {
    for server_too in [false, true] {
        let (lidarr, mut server, [member, _]) = one_known(&format!("s19f-drop-{server_too}"), "all", 6);
        hold_reading(&lidarr);
        let single = by_hand(&server, &member, "BatchSingle", 1);
        let single = begun(server.call(&member, begin(1, single)));
        lidarr.wait_for_call(TURNED_OFF);
        within(20, "Lidarr reads", || lidarr_now(&lidarr).0 == 1);
        if server_too {
            server.kill_child();
            drop_the_reading(&lidarr);
            release_reading(&lidarr, SECOND);
            server.launch(lidarr.address);
        } else {
            drop_the_reading(&lidarr);
            release_reading(&lidarr, SECOND);
            away_for_two_calls(&lidarr);
        }
        let placed = ended(&server, &member, single, 60);
        let wanted: &[i64] = if server_too { &[401] } else { &[] };
        assert_eq!(placed.is_ok(), server_too, "{placed:?}");
        within(40, "the setting is put back", || setting(&lidarr) == "all");
        within(5, "nothing is left to put back", || no_way_back_left(&server));
        nothing_comes_of_the_next_reading(&lidarr, wanted);
        assert_eq!(read_again(&lidarr), 1);
    }
}

/// With a Lidarr that answers throughout: the request looks for its single for a minute and a
/// half, gives up, and leaves the setting to whoever asks for the reading.
#[test]
fn s19f_a_request_that_gives_up_does_not_put_the_setting_back_before_the_artist_is_read_in_again() {
    let (lidarr, server, [member, _]) = one_known("s19f-gives-up", "all", 6);
    hold_reading(&lidarr);
    let single = by_hand(&server, &member, "BatchSingle", 1);
    let single = begun(server.call(&member, begin(1, single)));
    lidarr.wait_for_call(TURNED_OFF);
    within(20, "Lidarr reads", || lidarr_now(&lidarr).0 == 1);
    drop_the_reading(&lidarr);
    release_reading(&lidarr, SECOND);
    assert!(ended(&server, &member, single, 150).is_err());
    within(40, "the setting is put back", || setting(&lidarr) == "all");
    assert_eq!(read_again(&lidarr), 1);
    nothing_comes_of_the_next_reading(&lidarr, &[]);
}

#[test]
fn s19f_an_import_whose_reading_lidarr_drops_asks_for_it_once_more() {
    let (lidarr, server, [member, _]) = one_known("s19f-drop-import", "all", 6);
    hold_reading(&lidarr);
    let import = begun(server.call(&member, begin(1, import_of_single("BatchSingle"))));
    within(40, "it waits for Lidarr", || matches!(in_batch(&server, &member, import)[..], [BatchLineProgress::Asked { .. }]));
    within(20, "Lidarr reads", || lidarr_now(&lidarr).0 == 1);
    drop_the_reading(&lidarr);
    release_reading(&lidarr, SECOND);
    failing(&lidarr, "GET", "command", GAVE_WAY);
    ends_with_all(&server, &member, import, 1, 90);
    within(40, "the setting is put back", || setting(&lidarr) == "all");
    assert_eq!((read_again(&lidarr), lidarr_now(&lidarr).1), (1, vec![401]));
    nothing_comes_of_the_next_reading(&lidarr, &[401]);
}

/// Not if someone has turned the setting on meanwhile: a reading would take every single then.
#[test]
fn s19f_a_dropped_reading_is_not_asked_for_with_the_setting_on() {
    let (lidarr, server, [member, _]) = one_known("s19f-drop-on", "new", 6);
    hold_reading(&lidarr);
    let single = by_hand(&server, &member, "BatchSingle", 1);
    let single = begun(server.call(&member, begin(1, single)));
    lidarr.wait_for_call(TURNED_OFF);
    within(20, "Lidarr reads", || lidarr_now(&lidarr).0 == 1);
    drop_the_reading(&lidarr);
    release_reading(&lidarr, SECOND);
    set(&lidarr, "all");
    away_for_two_calls(&lidarr);
    assert!(ended(&server, &member, single, 20).is_err());
    within(40, "nothing is left to put back", || no_way_back_left(&server));
    assert_eq!((read_again(&lidarr), setting(&lidarr).as_str(), lidarr_now(&lidarr).1), (0, "all", vec![]));
}

/// One for a note, and no more: what Lidarr then makes of it is not waited for without end.
#[test]
fn s19f_lidarr_is_not_asked_twice_to_read_an_artist_again() {
    let (lidarr, server, [member, _]) = one_known("s19f-drop-twice", "all", 6);
    hold_reading(&lidarr);
    let single = by_hand(&server, &member, "BatchSingle", 1);
    let single = begun(server.call(&member, begin(1, single)));
    lidarr.wait_for_call(TURNED_OFF);
    within(20, "Lidarr reads", || lidarr_now(&lidarr).0 == 1);
    drop_the_reading(&lidarr);
    away_for_two_calls(&lidarr);
    assert!(ended(&server, &member, single, 40).is_err());
    within(40, "it is asked to", || read_again(&lidarr) == 1 && lidarr_now(&lidarr).0 == 1);
    drop_the_reading(&lidarr);
    release_reading(&lidarr, SECOND);
    within(40, "the setting is put back", || setting(&lidarr) == "all");
    within(5, "nothing is left to put back", || no_way_back_left(&server));
    assert_eq!(read_again(&lidarr), 1);
}

/// Lidarr is at something else for longer than anyone waits for it, such as its own daily
/// look at every artist: what the artist's singles come to is not to be taken then either.
fn listed_after_the_request_has_given_up(name: &str, seconds: u32, change: impl Fn(Change) -> Change) {
    let (lidarr, server, [member, _]) = one_known(name, "all", seconds);
    let job = begun(server.call(&member, begin(1, change(by_hand(&server, &member, "BatchSingle", 1)))));
    assert!(ended(&server, &member, job, 230).is_err());
    within(230, "Lidarr has read the artist in", || lidarr_now(&lidarr).0 == 0);
    put_back_after_reading(&lidarr, "all", &[]);
}

#[test]
#[ignore = "takes two minutes"]
fn s19e_slow_singles_listed_only_after_their_request_has_given_up_are_not_asked_for() {
    listed_after_the_request_has_given_up("s19e-slow-list", 110, |single| {
        let Change::Request { offer } = single else { unreachable!() };
        let artist = wire::ArtistTarget { id: LidarrNumber::new(101).unwrap(), artist: MusicBrainzId::new(&artist_id(101)).unwrap() };
        Change::ListSingles { artist, offer }
    });
}

#[test]
#[ignore = "takes four minutes"]
fn s19e_slow_a_single_listed_only_after_its_request_has_given_up_brings_no_other() {
    listed_after_the_request_has_given_up("s19e-slow-single", 200, |single| single);
}

/// A single of each of these artists.
fn import_of_singles(of: std::ops::RangeInclusive<u32>) -> Change {
    Change::Batch { singles: true, lines: of.map(|i| BatchLine {
        artist: format!("BatchArtist{i:02}"), album: format!("BatchSingle{i:02}"), song: format!("Track {i:02}"),
    }).collect() }
}

/// Every artist of an import whose setting is off and Lidarr has nothing to do for: that is
/// one look at its jobs, not one for each. And others go between two of them.
#[test]
fn s19f_an_import_of_many_looks_once_at_what_lidarr_dropped_and_lets_others_between() {
    const MANY: i64 = 8;
    let lidarr = MockLidarr::start();
    let known: Vec<i64> = (1..=MANY + 1).collect();
    let (mut server, [member, other]) = start_to_restart(&lidarr, "s19f-many", ReadingIn::new(MANY + 1, &known, 30 * SECOND));
    hold_reading(&lidarr);
    let import = begun(server.call(&member, begin(1, import_of_singles(1..=MANY as u32))));
    within(60, "it waits for Lidarr", || {
        in_batch(&server, &member, import).iter().filter(|line| matches!(line, BatchLineProgress::Asked { .. })).count() as i64 == MANY
    });
    server.kill_child();
    // What the stopped server had already sent is written down before the count begins: it
    // is the restarted server's looks that are counted.
    lidarr.settle();
    drop_the_reading(&lidarr);
    {
        let mut state = lock(&lidarr.state);
        state.calls.clear();
        state.read_delay_ms = 250;
        let reading = state.reading_in.as_mut().unwrap();
        reading.hold = false;
        reading.each = SECOND;
    }
    server.launch(lidarr.address);
    let album = by_hand(&server, &other, "BatchAlbum", MANY + 1);
    within(30, "the first is asked for again", || read_again(&lidarr) > 0);
    let album = begun(server.call(&other, begin(1, album)));
    within(30, "the other's album is marked", || lidarr_now(&lidarr).1.contains(&(201 + MANY)));
    assert!((read_again(&lidarr) as i64) < MANY, "it waited for all of them");
    assert_eq!(ended(&server, &other, album, 30), Ok(Completed::Requested { placed: true }));
    within(60, "all are asked for again", || read_again(&lidarr) as i64 == MANY);
    let looks = {
        let state = lock(&lidarr.state);
        let last = state.calls.iter().rposition(|call| call == "POST command").unwrap();
        let first = state.calls.iter().position(|call| call == "POST command").unwrap();
        (state.calls[..first].iter().filter(|call| *call == "GET command").count(),
            state.calls[first..last].iter().filter(|call| *call == "GET command").count())
    };
    // (The watcher may look as well before the import has them in hand, and the other's request does.)
    assert!(looks.0 <= 2 && looks.1 <= 3, "{looks:?} looks at Lidarr's jobs");
    ends_with_all(&server, &member, import, MANY, 120);
}

/// It is an extra: an import goes on without it if Lidarr answers that look with an error, or
/// not at all. That is not one of the times it may go back in line either.
#[test]
fn s19f_an_import_does_not_end_because_it_could_not_look_for_a_dropped_reading() {
    for (at, (path, status)) in [
        ("command", "500 Internal Server Error"), ("album?artistId=101", "500 Internal Server Error"), ("command", GAVE_WAY),
    ].into_iter().enumerate() {
        let lidarr = MockLidarr::start();
        let (mut server, [member, _]) = start_to_restart(&lidarr, &format!("s19f-no-look-{at}"), ReadingIn::new(3, &[1, 2, 3], 4 * SECOND));
        let import = begun(server.call(&member, begin(1, import_of_singles(1..=3))));
        within(30, "it waits for Lidarr", || {
            in_batch(&server, &member, import).iter().filter(|line| matches!(line, BatchLineProgress::Asked { .. })).count() == 3
        });
        server.kill_child();
        within(20, "Lidarr has read them in", || lidarr_now(&lidarr).0 == 0);
        lidarr.take_calls();
        lidarr.hold_response(Some(("GET", "/api/v1/artist")));
        server.launch(lidarr.address);
        lidarr.wait_for_call("GET artist");
        failing(&lidarr, "GET", path, status);
        lidarr.hold_response(None);
        within(10, "it was told so", || lock(&lidarr.state).failing.is_empty());
        thread::sleep(SECOND);
        assert_eq!(kept(&server, import).1, 0, "it went back in line");
        ends_with_all(&server, &member, import, 3, 90);
        assert_eq!(lidarr_now(&lidarr).1, [401, 402, 403]);
    }
}

/// Whether the reading was dropped can't be told at first: the setting waits for that.
#[test]
fn s19f_a_dropped_reading_is_asked_for_once_lidarr_says_what_it_lists() {
    let (lidarr, server, [member, _]) = one_known("s19f-unsure", "all", 6);
    hold_reading(&lidarr);
    let single = by_hand(&server, &member, "BatchSingle", 1);
    let single = begun(server.call(&member, begin(1, single)));
    lidarr.wait_for_call(TURNED_OFF);
    within(20, "Lidarr reads", || lidarr_now(&lidarr).0 == 1);
    drop_the_reading(&lidarr);
    release_reading(&lidarr, SECOND);
    away_for_two_calls(&lidarr);
    assert!(ended(&server, &member, single, 20).is_err());
    for path in ["album?artistId=101", "album?artistId=101", "artist/101"] { failing(&lidarr, "GET", path, GAVE_WAY); }
    within(60, "the setting is put back", || setting(&lidarr) == "all");
    within(5, "nothing is left to put back", || no_way_back_left(&server));
    nothing_comes_of_the_next_reading(&lidarr, &[]);
    assert_eq!(read_again(&lidarr), 1);
}

/// Nor is it waited for without end.
#[test]
fn s19f_the_setting_goes_back_if_it_never_can_be_told_what_lidarr_lists() {
    let (lidarr, server, [member, _]) = one_known("s19f-never", "all", 6);
    hold_reading(&lidarr);
    let single = by_hand(&server, &member, "BatchSingle", 1);
    let single = begun(server.call(&member, begin(1, single)));
    lidarr.wait_for_call(TURNED_OFF);
    within(20, "Lidarr reads", || lidarr_now(&lidarr).0 == 1);
    drop_the_reading(&lidarr);
    release_reading(&lidarr, SECOND);
    away_for_two_calls(&lidarr);
    assert!(ended(&server, &member, single, 20).is_err());
    for _ in 0..100 { failing(&lidarr, "GET", "album?artistId=101", "500 Internal Server Error"); }
    within(120, "the setting is put back", || setting(&lidarr) == "all");
    within(5, "nothing is left to put back", || no_way_back_left(&server));
    assert_eq!(read_again(&lidarr), 0);
}

/// It looks again every few seconds by itself, so a read that is refused isn't asked for again
/// in the turn it has.
#[test]
fn s19g_the_look_at_a_setting_is_not_repeated_within_its_turn() {
    let (lidarr, server, [member, _]) = one_known("s19g-watcher", "all", 3);
    let single = by_hand(&server, &member, "BatchSingle", 1);
    let single = begun(server.call(&member, begin(1, single)));
    lidarr.wait_for_call(TURNED_OFF);
    away_for_two_calls(&lidarr);
    assert!(ended(&server, &member, single, 20).is_err());
    lidarr.take_calls();
    for _ in 0..3 { failing(&lidarr, "GET", "artist/101", "500 Internal Server Error"); }
    within(60, "the setting was looked at three times", || lock(&lidarr.state).failing.is_empty());
    let calls = lock(&lidarr.state).calls.clone();
    let looks: Vec<_> = calls.iter().enumerate().filter(|(_, call)| *call == "GET artist/101").map(|(at, _)| at).take(3).collect();
    assert!(looks.windows(2).all(|two| calls[two[0]..two[1]].iter().any(|call| call == "GET command")), "{calls:?}");
    within(30, "the setting is put back", || setting(&lidarr) == "all");
    within(5, "nothing is left to put back", || no_way_back_left(&server));
}

/// No request is taken up while Lidarr is away, so that time is not held against one.
#[test]
fn s19f_the_time_lidarr_is_away_does_not_count_as_waiting() {
    let lidarr = MockLidarr::start();
    let (server, [member, other]) = start(&lidarr, "s19f-away", ReadingIn::new(1, &[1], 3600 * SECOND));
    let first = by_hand(&server, &other, "BatchSingle", 1);
    let first = begun(server.call(&other, begin(1, first)));
    lidarr.wait_for_call(TURNED_OFF);
    away_for_two_calls(&lidarr);
    assert!(ended(&server, &other, first, 20).is_err());
    let single = by_hand(&server, &member, "BatchFlip", 1);
    let single = begun(server.call(&member, begin(1, single)));
    let service = requests_of(&server);
    let waits = || lock(&service.left).waits(row_id(single).unwrap());
    within(20, "it waits for the setting", waits);
    let away = |away| { lock(&lidarr.state).status_down = away; probe_now(&server); };
    away(true);
    lock(&service.left).has_waited(row_id(single).unwrap(), 30 * 60 * SECOND - 15 * SECOND);
    thread::sleep(20 * SECOND);
    away(false);
    thread::sleep(3 * SECOND);
    assert_eq!(queue_state(&server, &member, single), Some(QueueState::Queued));
    assert!(waits());
    lock(&service.left).has_waited(row_id(single).unwrap(), 15 * SECOND);
    assert_eq!(ended(&server, &member, single, 15), Err(Refusal::Busy));
}
