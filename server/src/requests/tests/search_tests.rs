//! A request is done once its search has been started, also when Lidarr's answers are lost or
//! the server stops between the marking and the search; and it never has two.

use super::*;

const MARK: (&str, &str) = ("PUT", "/api/v1/album/monitor");
const MARKED: &str = "PUT album/monitor";
const SEARCH: &str = "POST command";
const PLACED: Result<Completed, Refusal> = Ok(Completed::Requested { placed: true });

/// A server with Lidarr set up, and a member who has found album 101.
fn started(lidarr: &MockLidarr, name: &str) -> (TestServer, Person, Change) {
    seed_extra(lidarr, 1);
    let (server, [admin, member, _]) = TestServer::start(name, Some(endpoint(lidarr.address)));
    ready(lidarr, server, admin, member)
}

/// The same, as one that can be stopped and started again.
fn started_child(lidarr: &MockLidarr, name: &str) -> (TestServer, Person, Change) {
    seed_extra(lidarr, 1);
    let (server, [admin, member, _]) = TestServer::start_child(name, lidarr.address);
    ready(lidarr, server, admin, member)
}

fn ready(lidarr: &MockLidarr, server: TestServer, admin: OneTimeCode, member: OneTimeCode) -> (TestServer, Person, Change) {
    server.configure(&server.redeem(admin, 1, TEST_PAGE));
    let member = server.redeem(member, 2, "");
    let offer = offers_extra(&server, &member).remove(0);
    lidarr.take_calls();
    (server, member, Change::Request { offer })
}

fn failing(lidarr: &MockLidarr, calls: &[(&'static str, &str)]) {
    lock(&lidarr.state).failing.extend(calls.iter().map(|(method, path)| (*method, (*path).to_owned(), "504 Gateway Timeout")));
}

/// Begins `change`, and has these calls fail, each once, from when Lidarr has marked the album.
fn fail_after_marking(lidarr: &MockLidarr, server: &TestServer, who: &Person, change: Change, calls: &[(&'static str, &str)]) -> JobId {
    lidarr.hold_response(Some(MARK));
    let job = begun(server.call(who, begin(1, change)));
    lidarr.wait_for_call(MARKED);
    failing(lidarr, calls);
    lidarr.hold_response(None);
    job
}

fn writes(lidarr: &MockLidarr) -> Vec<String> {
    lock(&lidarr.state).calls.iter().filter(|call| !call.starts_with("GET")).cloned().collect()
}

/// What Lidarr was sent to search for, each time.
fn searched(lidarr: &MockLidarr) -> Vec<Value> {
    lock(&lidarr.state).searches.iter().map(|search| search["body"].clone()).collect()
}

fn album_search(album: i64) -> Value {
    json!({ "name": "AlbumSearch", "albumIds": [album] })
}

/// Stops the server while Lidarr's answer to `held` is out, and starts it again.
fn stopped_at(lidarr: &MockLidarr, server: &mut TestServer, who: &Person, change: Change, held: (&'static str, &'static str), meanwhile: impl FnOnce()) -> JobId {
    lidarr.hold_response(Some(held));
    let job = begun(server.call(who, begin(1, change)));
    lidarr.wait_for_call(&format!("{} {}", held.0, held.1.strip_prefix("/api/v1/").unwrap()));
    server.kill_child();
    lidarr.hold_response(None);
    meanwhile();
    server.launch(lidarr.address);
    job
}

fn everything(server: &TestServer, who: &Person) -> Change {
    assert!(matches!(server.call(who, Call::FindArtists { search: Search::new("Quillon Vane").unwrap(), after: None }), Answer::FoundArtists { .. }));
    Change::AddArtist { artist: MusicBrainzId::new(ARTIST).unwrap() }
}

/// Album 9 chosen from the artist's list.
fn chosen(server: &TestServer, who: &Person) -> Change {
    let id = LidarrNumber::new(5).unwrap();
    assert!(matches!(everything(server, who), Change::AddArtist { .. }));
    let Answer::Listed { releases, .. } = server.call(who, Call::Listed { artist: id, after: None }) else { panic!("no list") };
    let albums = releases.iter().map(|row| wire::AlbumTarget { id: row.id, release: row.album.clone() }).filter(|row| row.id.get() == 9).collect();
    Change::Want { artist: wire::ArtistTarget { id, artist: MusicBrainzId::new(ARTIST).unwrap() }, albums }
}

#[test]
fn s19c_a_look_that_fails_after_the_marking_does_not_end_without_a_search() {
    for (name, look) in [("album", "album/101"), ("artist", "artist/5")] {
        let lidarr = MockLidarr::start();
        let (server, member, change) = started(&lidarr, &format!("s19c-look-{name}"));
        let job = fail_after_marking(&lidarr, &server, &member, change, &[("GET", look)]);
        assert_eq!(server.outcome(&member, job), PLACED, "{look}");
        assert!(lock(&lidarr.state).failing.is_empty());
        assert_eq!(writes(&lidarr), [MARKED, SEARCH], "{look}");
        assert_eq!(searched(&lidarr), [album_search(101)], "{look}");
    }
}

#[test]
fn s19c_a_search_whose_answer_is_lost_is_started_again_only_if_lidarr_has_none() {
    // It got there.
    let lidarr = MockLidarr::start();
    let (server, member, change) = started(&lidarr, "s19c-lost-there");
    lock(&lidarr.state).unanswered = Some(("POST", "command"));
    let job = begun(server.call(&member, begin(1, change)));
    assert_eq!(server.outcome(&member, job), PLACED);
    assert!(lock(&lidarr.state).unanswered.is_none());
    assert_eq!(writes(&lidarr), [MARKED, SEARCH]);
    assert_eq!(searched(&lidarr), [album_search(101)]);

    // It didn't. What others had searched for is not this one's.
    let lidarr = MockLidarr::start();
    let (server, member, change) = started(&lidarr, "s19c-lost-away");
    lock(&lidarr.state).searches = vec![json!({"name":"AlbumSearch","status":"started","body":{"albumIds":[9, 102]}}),
        json!({"name":"ArtistSearch","status":"completed","body":{"artistId":5}}), json!({"name":"RssSync"})];
    failing(&lidarr, &[("POST", "command")]);
    let job = begun(server.call(&member, begin(1, change)));
    assert_eq!(server.outcome(&member, job), PLACED);
    assert!(lock(&lidarr.state).failing.is_empty());
    assert_eq!(writes(&lidarr), [MARKED, SEARCH, SEARCH]);
    assert_eq!(searched(&lidarr)[3..], [album_search(101)]);
}

#[test]
fn s19c_a_server_stopped_between_the_marking_and_the_search_starts_it_afterwards_and_once() {
    for (name, held) in [("mark", MARK), ("search", ("POST", "/api/v1/command"))] {
        let lidarr = MockLidarr::start();
        let (mut server, member, change) = started_child(&lidarr, &format!("s19c-stopped-{name}"));
        let job = stopped_at(&lidarr, &mut server, &member, change, held, || assert_eq!(searched(&lidarr).len(), usize::from(name == "search")));
        assert_eq!(server.outcome(&member, job), PLACED, "{name}");
        assert_eq!(writes(&lidarr), [MARKED, SEARCH], "{name}");
        assert_eq!(searched(&lidarr), [album_search(101)], "{name}");
    }
}

#[test]
fn s19c_an_album_taken_off_the_list_meanwhile_is_not_searched_for() {
    let take_off = |lidarr: &MockLidarr| lock(&lidarr.state).extra_albums[0].3 = false;
    let lidarr = MockLidarr::start();
    let (mut server, member, change) = started_child(&lidarr, "s19c-off-stopped");
    let job = stopped_at(&lidarr, &mut server, &member, change, MARK, || take_off(&lidarr));
    assert_eq!(server.outcome(&member, job), Err(Refusal::NotDealtWith));
    assert_eq!(writes(&lidarr), [MARKED]);

    // While the request waits for Lidarr to say which searches it has.
    let lidarr = MockLidarr::start();
    let (server, member, change) = started(&lidarr, "s19c-off-waiting");
    let job = fail_after_marking(&lidarr, &server, &member, change, &[("GET", "album/101"), ("GET", "command")]);
    waiting_for("it waits", || returns(&server, job) == 1);
    take_off(&lidarr);
    probe_now(&server);
    assert_eq!(server.outcome(&member, job), Err(Refusal::NotDealtWith));
    assert_eq!(writes(&lidarr), [MARKED]);
}

/// How often it went back in line, with what it had changed kept in mind.
fn returns(server: &TestServer, job: JobId) -> u8 {
    let db = Connection::open(server.root.join("data/nexus.db")).unwrap();
    let (stage, work): (i64, Vec<u8>) = db.query_row("SELECT stage, work FROM requests_jobs WHERE id = ?1",
        [row_id(job).unwrap()], |row| Ok((row.get(0)?, row.get(1)?))).unwrap();
    assert!([STARTED, MAY_HAVE_CHANGED].contains(&stage));
    decode::<Plan>(&work).unwrap().returns
}

#[test]
fn s19c_a_list_of_searches_that_cannot_be_read_is_asked_for_again_with_nothing_sent() {
    let lidarr = MockLidarr::start();
    let (server, member, change) = started(&lidarr, "s19c-jobs-once");
    let job = fail_after_marking(&lidarr, &server, &member, change, &[("GET", "album/101"), ("GET", "command")]);
    waiting_for("it waits", || returns(&server, job) == 1);
    assert!(matches!(server.call(&member, Call::After { job }), Answer::Working));
    assert_eq!(writes(&lidarr), [MARKED]);
    probe_now(&server);
    assert_eq!(server.outcome(&member, job), PLACED);
    assert_eq!(writes(&lidarr), [MARKED, SEARCH]);
    assert_eq!(searched(&lidarr), [album_search(101)]);
    // It is theirs, as if nothing had gone wrong.
    assert!(matches!(server.call(&member, Call::AskedHistory { after: None }), Answer::AskedHistory { rows, .. } if rows.len() == 1));

    // Not for ever; and then it is not called done.
    let lidarr = MockLidarr::start();
    let (server, member, change) = started(&lidarr, "s19c-jobs-never");
    let lists = [("GET", "command"); 1 + LIDARR_OUTAGE_RETURNS_MAX as usize];
    let job = fail_after_marking(&lidarr, &server, &member, change, &[&[("GET", "album/101")], &lists[..]].concat());
    for time in 1..=LIDARR_OUTAGE_RETURNS_MAX {
        waiting_for("it waits", || returns(&server, job) == time);
        probe_now(&server);
    }
    assert_eq!(server.outcome(&member, job), Err(Refusal::LidarrUnavailable));
    assert!(lock(&lidarr.state).failing.is_empty());
    assert_eq!(writes(&lidarr), [MARKED]);
}

#[test]
fn s19c_a_second_search_whose_answer_is_lost_is_looked_for_before_another_is_sent() {
    let lidarr = MockLidarr::start();
    let (server, member, change) = started(&lidarr, "s19c-lost-twice");
    lock(&lidarr.state).unanswered = Some(("POST", "command"));
    let job = fail_after_marking(&lidarr, &server, &member, change, &[("GET", "album/101")]);
    waiting_for("it waits", || returns(&server, job) == 1);
    probe_now(&server);
    assert_eq!(server.outcome(&member, job), PLACED);
    assert_eq!(writes(&lidarr), [MARKED, SEARCH]);
    assert_eq!(searched(&lidarr), [album_search(101)]);
}

#[test]
fn s19c_everything_from_an_artist_and_chosen_releases_have_their_search_too() {
    type Asks = fn(&TestServer, &Person) -> Change;
    let artist_search = json!({ "name": "ArtistSearch", "artistId": 5 });
    for (name, asks, done, search) in [
        ("all", everything as Asks, Completed::ArtistAdded { count: 1 }, artist_search),
        ("some", chosen as Asks, Completed::Wanted, album_search(9)),
    ] {
        // The search never got there; or the server stopped before it was sent.
        for stopped in [false, true] {
            let lidarr = MockLidarr::start();
            let (mut server, member, _) = started_child(&lidarr, &format!("s19c-{name}-{stopped}"));
            lock(&lidarr.state).extra_albums.clear();
            let change = asks(&server, &member);
            lidarr.take_calls();
            let job = if stopped {
                stopped_at(&lidarr, &mut server, &member, change, MARK, || {})
            } else {
                failing(&lidarr, &[("POST", "command")]);
                begun(server.call(&member, begin(1, change)))
            };
            assert_eq!(server.outcome(&member, job), Ok(done.clone()), "{name} {stopped}");
            assert_eq!(searched(&lidarr), [search.clone()], "{name} {stopped}");
            assert_eq!(writes(&lidarr).iter().filter(|call| *call == MARKED).count(), 1);
        }
        // It got there, and only its answer was lost.
        let lidarr = MockLidarr::start();
        let (server, member, _) = started(&lidarr, &format!("s19c-{name}-lost"));
        lock(&lidarr.state).extra_albums.clear();
        let change = asks(&server, &member);
        lock(&lidarr.state).unanswered = Some(("POST", "command"));
        let job = begun(server.call(&member, begin(1, change)));
        assert_eq!(server.outcome(&member, job), Ok(done), "{name}");
        assert_eq!(searched(&lidarr), [search], "{name}");
        assert_eq!(writes(&lidarr).iter().filter(|call| *call == SEARCH).count(), 1);
    }
}

#[test]
fn s19c_what_is_there_and_what_was_there_before_say_whether_a_search_is_due() {
    use super::super::searches::due;
    let now = |wanted, have| lidarr::Listed { id: 101, album: extra_mbid(1), wanted, have };
    let before = |wanted, have| AlbumPlacement::from_listed(ARTIST, 5, &now(wanted, have));
    for (is, was, says) in [
        (now(true, false), Some(before(false, false)), Ok(true)),
        (now(true, false), Some(before(true, false)), Ok(true)),
        // It arrived meanwhile; and then it may have been taken off.
        (now(true, true), Some(before(false, false)), Ok(false)),
        (now(false, true), Some(before(false, false)), Ok(false)),
        // Some of it was there already: that doesn't say that it was marked, or searched for.
        (now(true, true), Some(before(false, true)), Ok(true)),
        (now(false, true), Some(before(false, true)), Err(Refusal::NotDealtWith)),
        // The request never got to the marking.
        (now(true, false), None, Ok(true)),
        (now(false, true), None, Err(Refusal::NotDealtWith)),
        // Put on the list, to be searched for, in one call.
        (now(true, false), Some(AlbumPlacement { album_number: None, ..before(false, false) }), Ok(false)),
    ] {
        assert_eq!(due(&is, was.as_ref()), says, "{is:?} {was:?}");
    }
}

/// What was wanted or there already when they were chosen is neither marked nor searched for
/// by this request, and says nothing about it.
#[test]
fn s19d_chosen_releases_that_were_there_or_wanted_already_do_not_hinder_the_rest() {
    for name in ["held", "wanted"] {
        let lidarr = MockLidarr::start();
        let (mut server, member, _) = started_child(&lidarr, &format!("s19d-chosen-{name}"));
        {
            let mut state = lock(&lidarr.state);
            if name == "held" { state.held = vec![101] } else { state.extra_albums[0].3 = true }
        }
        let Change::Want { artist, .. } = chosen(&server, &member) else { unreachable!() };
        let Answer::Listed { releases, .. } = server.call(&member, Call::Listed { artist: artist.id, after: None }) else { panic!("no list") };
        let albums: Vec<_> = releases.iter().map(|row| wire::AlbumTarget { id: row.id, release: row.album.clone() }).collect();
        assert_eq!(albums.len(), 2);
        let job = stopped_at(&lidarr, &mut server, &member, Change::Want { artist, albums }, MARK, || {});
        assert_eq!(server.outcome(&member, job), Ok(Completed::Wanted), "{name}");
        assert_eq!(searched(&lidarr), [album_search(9)], "{name}");
        assert_eq!(writes(&lidarr).iter().filter(|call| *call == MARKED).count(), 1);
    }
}
