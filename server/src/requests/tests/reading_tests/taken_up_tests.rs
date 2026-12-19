//! An import that is taken up again, after a restart or a call to Lidarr that had no answer:
//! what Lidarr is still reading in is waited for, and nothing is "done" without its search.

use super::*;

const COMMAND: (&str, &str) = ("POST", "/api/v1/command");
pub(super) const GAVE_WAY: &str = "503 Service Unavailable";

pub(super) fn sent(lidarr: &MockLidarr, call: &str) -> usize {
    lock(&lidarr.state).calls.iter().filter(|known| *known == call).count()
}

pub(super) fn failing(lidarr: &MockLidarr, method: &'static str, path: &str, status: &'static str) {
    lock(&lidarr.state).failing.push((method, path.into(), status));
}

pub(super) fn searched(lidarr: &MockLidarr) -> Vec<i64> {
    lock(&lidarr.state).reading_in.as_ref().unwrap().searched.clone()
}

/// The import's lines until it ends: how many never failed, and that they were the import's.
pub(super) fn ends_with_all(server: &TestServer, who: &Person, import: JobId, lines: i64, seconds: u64) {
    let until = Instant::now() + Duration::from_secs(seconds);
    let mut working = true;
    while working {
        assert!(Instant::now() < until, "the import did not end");
        working = matches!(server.call(who, Call::After { job: import }), Answer::Working);
        let now = in_batch(server, who, import);
        let failed = now.iter().filter(|line| matches!(line, BatchLineProgress::Failed { .. })).count();
        assert_eq!(failed, 0, "{failed} of {lines} are said to have failed");
        thread::sleep(Duration::from_millis(200));
    }
    let Answer::BatchLines { lines: now, .. } = server.call(who, Call::BatchLines { job: import, after: None }) else { panic!("no lines") };
    assert_eq!(now.len() as i64, lines);
    assert!(now.iter().all(|line| line.placed && matches!(line.progress, BatchLineProgress::Done { .. })), "{now:?}");
    let Answer::AskedHistory { rows, .. } = server.call(who, Call::AskedHistory { after: None }) else { panic!("no history") };
    assert_eq!(rows.len() as i64, lines);
}

/// Each artist added once, and nothing else changed: Lidarr marks and searches for these itself.
fn nothing_twice(lidarr: &MockLidarr, artists: usize) {
    let calls: Vec<_> = lock(&lidarr.state).calls.iter().filter(|call| !call.starts_with("GET")).cloned().collect();
    assert_eq!(calls, vec!["POST artist"; artists]);
}

#[test]
fn s19d_an_import_stopped_while_it_settles_waits_for_what_lidarr_still_reads_in() {
    let lidarr = MockLidarr::start();
    let (mut server, [member, other]) = start_to_restart(&lidarr, "s19d-settling", ReadingIn::new(21, &[], SECOND));
    let by_itself = by_hand(&server, &member, "BatchAlbum", 21);
    lidarr.take_calls();
    let import = all_asked_for_held(&lidarr, &server, &other, 20);
    let before_artists = sent(&lidarr, "GET artist");
    let by_itself = begun(server.call(&member, begin(2, by_itself)));
    within(40, "by_itself waits in line", || {
        sent(&lidarr, "GET artist") > before_artists && kept(&server, by_itself) == (QUEUED, 0)
    });
    server.kill_child();
    assert!(lidarr_now(&lidarr).0 > 10);
    nothing_twice(&lidarr, 20);
    let before_commands = sent(&lidarr, "GET command");
    server.launch(lidarr.address);
    within(60, "restarted import settles", || sent(&lidarr, "GET command") >= before_commands + 2);
    assert!(had_left(&lidarr, 121).is_none(), "it stood in Lidarr's line behind them");
    assert_eq!(kept(&server, by_itself).1, 0);
    release_reading(&lidarr, Duration::ZERO);
    // It stays in line behind the import's artists, uncounted and with nothing sent.
    within(60, "Lidarr has read nearly all of them in", || {
        assert!(had_left(&lidarr, 121).is_none_or(|left| left <= 1), "it stood in Lidarr's line behind them");
        assert!(had_left(&lidarr, 121).is_some() || kept(&server, by_itself).1 == 0);
        lidarr_now(&lidarr).0 <= 1
    });
    ends_with_all(&server, &other, import, 20, 120);
    assert_eq!(ended(&server, &member, by_itself, 120), Ok(Completed::Requested { placed: true }));
    assert_eq!(kept(&server, by_itself).1, 0);
    assert_eq!(lidarr_now(&lidarr), (0, (201..=221).collect()));
    assert_eq!((sent(&lidarr, "POST artist"), searched(&lidarr)), (21, vec![221]));
}

#[test]
fn s19d_one_call_without_an_answer_while_an_import_settles_fails_nothing() {
    for (name, slow) in [("slow", true), ("503", false)] {
        let lidarr = MockLidarr::start();
        let (server, [member, _]) = start(&lidarr, &format!("s19d-call-{name}"), ReadingIn::new(20, &[], SECOND));
        lidarr.take_calls();
        let import = all_asked_for_held(&lidarr, &server, &member, 20);
        if slow {
            lidarr.hold_response(Some(("GET", "/api/v1/command")));
        } else {
            failing(&lidarr, "GET", "command", GAVE_WAY);
        }
        within(40, "the import is in line again", || kept(&server, import).1 == 1);
        lidarr.hold_response(None);
        assert!(lidarr_now(&lidarr).0 > 4, "Lidarr was done by then");
        release_reading(&lidarr, Duration::ZERO);
        ends_with_all(&server, &member, import, 20, 120);
        assert_eq!(lidarr_now(&lidarr), (0, (201..=220).collect()));
        nothing_twice(&lidarr, 20);
    }
}

/// Nothing of them has ended until all the others have been asked for.
#[test]
fn s19d_each_artist_whose_adding_has_no_answer_counts_as_getting_further() {
    const LINES: usize = BATCH_OUTAGE_RETURNS_MAX as usize + 4;
    let lidarr = MockLidarr::start();
    let (server, [member, _]) = start(&lidarr, "s19d-none-answered", ReadingIn::new(LINES as i64, &[], SECOND / 5));
    lidarr.take_calls();
    let lose = || lock(&lidarr.state).unanswered = Some(("POST", "artist"));
    lose();
    let import = begun(server.call(&member, begin(1, import_of(1..=LINES as i64))));
    let (mut most, mut lost) = (0, 0);
    within(90, "every artist is asked for", || {
        let (stage, returns) = kept(&server, import);
        most = most.max(returns);
        assert_ne!(stage, FINISHED, "ended after {lost} without an answer: {:?}", in_batch(&server, &member, import));
        if lock(&lidarr.state).unanswered.is_none() {
            lost += 1;
            if lost < LINES { lose(); }
        }
        // The looks at Lidarr that would find it well, without the wait for them.
        if returns > 0 && lock(&requests_of(&server).rooms).jobs.is_empty() { probe_now(&server); }
        lost == LINES
    });
    ends_with_all(&server, &member, import, LINES as i64, 60);
    assert_eq!(sent(&lidarr, "POST artist"), LINES);
    nothing_twice(&lidarr, LINES);
    assert!(most <= 1, "{most} times without getting any further");
}

/// What it lists of them isn't wanted yet, and the one look that found nothing to do for them
/// doesn't count: Lidarr has begun with them again by the time their albums were read.
#[test]
fn s19d_an_artist_lidarr_begins_with_again_is_waited_for_and_left_alone_meanwhile() {
    let lidarr = MockLidarr::start();
    let state = ReadingIn { lists_early: true, ..ReadingIn::new(1, &[], 3600 * SECOND) };
    let (mut server, [member, _]) = start_to_restart(&lidarr, "s19d-again", state);
    let import = begun(server.call(&member, begin(1, import_of(1..=1))));
    within(20, "it is with Lidarr", || matches!(in_batch(&server, &member, import)[..], [BatchLineProgress::Asked { .. }]));
    let listed = || lock(&lidarr.state).reading_in.as_mut().unwrap().album(201).listed;
    within(20, "Lidarr lists the album", listed);
    server.kill_child();
    lock(&lidarr.state).reading_in.as_mut().unwrap().line.clear();
    assert!(lidarr_now(&lidarr).1.is_empty());
    lidarr.take_calls();
    lidarr.hold_response(Some(("GET", "/api/v1/album?artistId=101")));
    server.launch(lidarr.address);
    within(40, "their albums are read", || sent(&lidarr, "GET album?artistId=101") == 1);
    lock(&lidarr.state).reading_in.as_mut().unwrap().line.push((101, Some((Instant::now(), 14 * SECOND))));
    lidarr.hold_response(None);
    ends_with_all(&server, &member, import, 1, 60);
    assert_eq!(sent(&lidarr, "GET album?artistId=101"), 2);
    nothing_twice(&lidarr, 0);
}

/// The answers to adding an artist and to what is read before anything is sent.
#[test]
fn s19d_one_call_without_an_answer_while_an_import_asks_fails_nothing() {
    let lidarr = MockLidarr::start();
    let (server, [member, _]) = start(&lidarr, "s19d-asking", ReadingIn::new(5, &[2, 4], 2 * SECOND));
    lidarr.take_calls();
    lock(&lidarr.state).unanswered = Some(("POST", "artist"));
    failing(&lidarr, "GET", "album?artistId=104", GAVE_WAY);
    let import = begun(server.call(&member, begin(1, import_of(1..=5))));
    ends_with_all(&server, &member, import, 5, 90);
    assert!(lock(&lidarr.state).failing.is_empty());
    assert_eq!(lidarr_now(&lidarr), (0, (201..=205).collect()));
    assert_eq!((sent(&lidarr, "POST artist"), sent(&lidarr, MARKED)), (3, 2));
    let mut searched = searched(&lidarr);
    searched.sort_unstable();
    assert_eq!(searched, [202, 204]);
}

/// What Lidarr has finished with and doesn't list, and an artist it never got.
#[test]
fn s19d_what_lidarr_will_never_list_fails_by_itself_and_not_before_lidarr_is_done() {
    let lidarr = MockLidarr::start();
    let (server, [member, _]) = start(&lidarr, "s19d-never", ReadingIn::new(8, &[], SECOND));
    let import = all_asked_for_held(&lidarr, &server, &member, 8);
    // Gone from what the artist has before Lidarr gets to them.
    let gone = Instant::now();
    lock(&lidarr.state).reading_in.as_mut().unwrap().artist(108).albums.retain(|album| album.number != 208);
    failing(&lidarr, "GET", "command", GAVE_WAY);
    within(40, "the import is in line again", || kept(&server, import).1 == 1);
    release_reading(&lidarr, Duration::ZERO);
    assert_eq!(ended(&server, &member, import, 120), Ok(Completed::Batch));
    assert!(gone.elapsed() > 10 * SECOND);
    let lines = in_batch(&server, &member, import);
    assert!(lines[..7].iter().all(|line| matches!(line, BatchLineProgress::Done { .. })), "{lines:?}");
    assert!(matches!(lines[7], BatchLineProgress::Failed { .. }), "{lines:?}");

    // Adding the artist never got to Lidarr: not sent again, and not waited for long.
    let lidarr = MockLidarr::start();
    let (server, [member, _]) = start(&lidarr, "s19d-never-added", ReadingIn::new(3, &[], SECOND));
    failing(&lidarr, "POST", "artist", GAVE_WAY);
    let import = begun(server.call(&member, begin(1, import_of(1..=3))));
    assert_eq!(ended(&server, &member, import, 120), Ok(Completed::Batch));
    let lines = in_batch(&server, &member, import);
    assert!(matches!(lines[..], [BatchLineProgress::Failed { .. }, BatchLineProgress::Done { .. }, BatchLineProgress::Done { .. }]), "{lines:?}");
    assert_eq!((sent(&lidarr, "POST artist"), lidarr_now(&lidarr)), (3, (0, vec![202, 203])));
}

#[test]
fn s19d_a_restart_in_the_middle_of_the_asking_loses_nothing() {
    let lidarr = MockLidarr::start();
    let (mut server, [member, _]) = start_to_restart(&lidarr, "s19d-midway", ReadingIn::new(10, &[3, 9], 2 * SECOND));
    lidarr.take_calls();
    let import = begun(server.call(&member, begin(1, import_of(1..=10))));
    // Stopped again while it goes on with the rest, what it had given already set aside.
    for added in [3, 5] {
        within(40, "some of them added", || sent(&lidarr, "POST artist") >= added);
        server.kill_child();
        assert!(sent(&lidarr, "POST artist") < 8);
        server.launch(lidarr.address);
    }
    ends_with_all(&server, &member, import, 10, 120);
    assert_eq!(lidarr_now(&lidarr), (0, (201..=210).collect()));
    assert_eq!((sent(&lidarr, "POST artist"), sent(&lidarr, MARKED), searched(&lidarr)), (8, 2, vec![203, 209]));
}

/// The single is marked by the import itself, once Lidarr lists it.
#[test]
fn s19d_a_single_lidarr_has_yet_to_list_is_marked_and_searched_for_after_a_restart() {
    let lidarr = MockLidarr::start();
    let (mut server, [member, _]) = start_to_restart(&lidarr, "s19d-single", ReadingIn::new(1, &[1], 12 * SECOND));
    let line = BatchLine { artist: "BatchArtist01".into(), album: "BatchSingle01".into(), song: "Track 01".into() };
    lidarr.take_calls();
    let import = begun(server.call(&member, begin(1, Change::Batch { singles: true, lines: vec![line] })));
    within(20, "it waits for Lidarr", || matches!(in_batch(&server, &member, import)[..], [BatchLineProgress::Asked { .. }]));
    server.kill_child();
    server.launch(lidarr.address);
    ends_with_all(&server, &member, import, 1, 90);
    assert!(lidarr_now(&lidarr).1.contains(&401));
    assert_eq!((sent(&lidarr, MARKED), searched(&lidarr)), (1, vec![401]));
}

/// An import of two albums of artists Lidarr has, whose first marking is answered late.
fn known_two(name: &str) -> (MockLidarr, TestServer, Person) {
    let lidarr = MockLidarr::start();
    let (server, [member, _]) = start_to_restart(&lidarr, name, ReadingIn::new(2, &[1, 2], SECOND));
    lidarr.take_calls();
    (lidarr, server, member)
}

#[test]
fn s19d_an_import_stopped_between_a_marking_and_its_search_starts_it_afterwards_and_once() {
    for (name, held) in [("mark", MARKING), ("search", COMMAND)] {
        let (lidarr, mut server, member) = known_two(&format!("s19d-stopped-{name}"));
        lidarr.hold_response(Some(held));
        let import = begun(server.call(&member, begin(1, import_of(1..=2))));
        lidarr.wait_for_call(if name == "mark" { MARKED } else { "POST command" });
        server.kill_child();
        lidarr.hold_response(None);
        server.launch(lidarr.address);
        ends_with_all(&server, &member, import, 2, 40);
        assert_eq!((searched(&lidarr), sent(&lidarr, MARKED)), (vec![201, 202], 2), "{name}");
    }
}

#[test]
fn s19d_an_imports_search_whose_answer_is_lost_is_started_again_only_if_lidarr_has_none() {
    // No answer at all, with the search there; not got there; and refused by a Lidarr that goes on answering.
    for (name, refused) in [("there", None), ("away", Some(GAVE_WAY)), ("refused", Some("500 Internal Server Error"))] {
        let (lidarr, server, member) = known_two(&format!("s19d-lost-{name}"));
        match refused {
            None => lock(&lidarr.state).unanswered = Some(("POST", "command")),
            Some(status) => failing(&lidarr, "POST", "command", status),
        }
        let import = begun(server.call(&member, begin(1, import_of(1..=2))));
        ends_with_all(&server, &member, import, 2, 60);
        assert_eq!((searched(&lidarr), sent(&lidarr, MARKED)), (vec![201, 202], 2), "{name}");
        assert_eq!(sent(&lidarr, "POST command"), if refused.is_some() { 3 } else { 2 }, "{name}");
    }
}

/// The same for what is marked as Lidarr has listed it.
#[test]
fn s19d_a_search_refused_while_an_import_settles_is_started_again() {
    let lidarr = MockLidarr::start();
    let (server, [member, _]) = start(&lidarr, "s19d-settled-search", ReadingIn::new(1, &[1], 2 * SECOND));
    let line = BatchLine { artist: "BatchArtist01".into(), album: "BatchSingle01".into(), song: "Track 01".into() };
    failing(&lidarr, "POST", "command", "500 Internal Server Error");
    let import = begun(server.call(&member, begin(1, Change::Batch { singles: true, lines: vec![line] })));
    ends_with_all(&server, &member, import, 1, 60);
    assert_eq!(searched(&lidarr), [401]);
}

#[test]
fn s19d_an_import_that_cannot_read_lidarrs_searches_sends_nothing_and_looks_again() {
    let (lidarr, mut server, member) = known_two("s19d-unread");
    lidarr.hold_response(Some(MARKING));
    let import = begun(server.call(&member, begin(1, import_of(1..=2))));
    lidarr.wait_for_call(MARKED);
    server.kill_child();
    lidarr.hold_response(None);
    // Each time it is read again as well.
    for _ in 0..3 { failing(&lidarr, "GET", "command", "500 Internal Server Error"); }
    server.launch(lidarr.address);
    within(20, "the import is in line again", || kept(&server, import).1 == 1);
    assert!(matches!(server.call(&member, Call::After { job: import }), Answer::Working));
    assert_eq!((searched(&lidarr), sent(&lidarr, MARKED)), (vec![], 1));
    ends_with_all(&server, &member, import, 2, 60);
    assert_eq!((searched(&lidarr), sent(&lidarr, MARKED)), (vec![201, 202], 2));
}

#[test]
fn s19d_an_album_taken_off_the_list_while_an_import_was_stopped_is_not_searched_for() {
    let (lidarr, mut server, member) = known_two("s19d-off");
    lidarr.hold_response(Some(MARKING));
    let import = begun(server.call(&member, begin(1, import_of(1..=2))));
    lidarr.wait_for_call(MARKED);
    server.kill_child();
    lidarr.hold_response(None);
    lock(&lidarr.state).reading_in.as_mut().unwrap().album(201).wanted = false;
    server.launch(lidarr.address);
    assert_eq!(ended(&server, &member, import, 40), Ok(Completed::Batch));
    let lines = in_batch(&server, &member, import);
    assert!(matches!(lines[..], [BatchLineProgress::Failed { .. }, BatchLineProgress::Done { .. }]), "{lines:?}");
    assert_eq!((searched(&lidarr), sent(&lidarr, MARKED)), (vec![202], 2));
    assert_eq!(lidarr_now(&lidarr).1, [202]);
}

/// One whose album had not been named goes on from there, so what Lidarr reads in for
/// an import holds it as it holds a new one: not in its turn for changes, and not until
/// core gives up on an artist Lidarr is far from done with.
fn cut_short_beside_an_import(name: &str, own: bool) {
    let lidarr = MockLidarr::start();
    let state = ReadingIn { lists_early: true, ..ReadingIn::new(5, &[], SECOND) };
    let (mut server, [member, other]) = start_to_restart(&lidarr, name, state);
    let other = if own { &member } else { &other };
    let wanted = by_hand(&server, other, "BatchOther", 2);
    let import = all_asked_for_held(&lidarr, &server, &member, 5);
    let wanted = begun(server.call(other, begin(2, wanted)));
    within(20, "the request is queued before restart", || kept(&server, wanted) == (QUEUED, 0));
    server.kill_child();
    // As a request is that had sent its first change, and had not come to the album yet.
    let db = Connection::open(server.root.join("data/nexus.db")).unwrap();
    db.execute("UPDATE requests_jobs SET stage = ?1 WHERE id = ?2", params![MAY_HAVE_CHANGED, row_id(wanted).unwrap()]).unwrap();
    drop(db);
    lidarr.take_calls();
    server.launch(lidarr.address);
    // Wait for settling polls while Lidarr holds artist 2, and confirm wanted stays in line
    // (not working or finished) once any initial waits_for_import check completes.
    within(60, "import settles while Lidarr holds its artists", || {
        sent(&lidarr, "GET command") >= 3 && queue_state(&server, other, wanted) == Some(QueueState::Queued)
    });
    assert_eq!(queue_state(&server, other, wanted), Some(QueueState::Queued),
        "it was not in line while Lidarr read them in");
    assert_eq!(sent(&lidarr, MARKED), 0);
    assert!(lidarr_now(&lidarr).0 > 1, "Lidarr was done by then");
    release_reading(&lidarr, Duration::ZERO);
    assert_eq!(ended(&server, other, wanted, 120), Ok(Completed::Requested { placed: true }));
    assert_eq!(ended(&server, &member, import, 120), Ok(Completed::Batch));
    assert!(in_batch(&server, &member, import).iter().all(|line| matches!(line, BatchLineProgress::Done { .. })));
    assert_eq!(lidarr_now(&lidarr), (0, (201..=205).chain([302]).collect()));
    assert_eq!((sent(&lidarr, MARKED), searched(&lidarr)), (1, vec![302]));
}

#[test]
fn s19g_a_request_cut_short_waits_in_line_for_an_artist_an_import_has_just_added() {
    cut_short_beside_an_import("s19g-cut-short", false);
}

#[test]
fn s19g_a_request_cut_short_waits_in_line_for_its_own_persons_import() {
    cut_short_beside_an_import("s19g-cut-short-own", true);
}
