// C88: four findings of the 12 Dec day read, each shown by a test that fails on 3ec91d2e. Uses the
// helpers of C83's and C83b's tests. Included into `batch::tests::c88`.

use serde_json::json;
use super::c83::{album, fill, line, row, words, write};

fn quick(ops: StubOps) -> BatchWorker {
    BatchWorker::new(Arc::new(ops), Duration::from_millis(10), Duration::from_millis(20), Duration::from_millis(200))
}

/// What the server makes of a list's lines by its own clock (milliseconds): five minutes from the
/// start each line is waited for, then ended as not found; an answer in time puts it on the list.
fn rows_at(ms: u64, lines: u16, answered: &std::collections::HashSet<u16>) -> Vec<BatchLineView> {
    (0..lines).map(|i| row(i, if answered.contains(&i) { BatchLineProgress::Done { album: album(100 + u64::from(i)) } }
        else if ms < 300_000 { BatchLineProgress::NeedsResolution } else { BatchLineProgress::NotFound })).collect()
}

/// Item 1: MusicBrainz answers a long list's 300 songs with an error each, and a short list's three
/// normally, on a clock on which a look-up takes 1.1 s and a pass 3 s. The long list doesn't spend
/// the server's five minutes on its songs before the short one is looked at: the short list's songs
/// are all found, within seconds.
#[test]
fn c88_a_long_list_of_failing_look_ups_does_not_make_the_next_list_miss_its_wait() {
    let dir = temp_dir("c88-two-lists");
    let c = ctx(1, 5);
    let file = path(&dir, c);
    let list = |request: u64, job: u64, songs: Vec<String>| json!({ "request": request, "submitting_session": 5, "job": job, "singles": false,
        "lines": songs.iter().map(|s| line(s)).collect::<Vec<_>>(), "resolution": {}, "fills": [], "exported_fills": [] });
    write(&file, json!([list(9501, 101, (0..300).map(|i| format!("L{i}")).collect()), list(9502, 102, (0..3).map(|i| format!("S{i}")).collect())]));
    let clock = Arc::new(AtomicU64::new(0));
    let answered = Arc::new(Mutex::new((std::collections::HashSet::<u16>::new(), 0u64))); // of the short list, and when the last was
    let looked = Arc::new(Mutex::new(Vec::<Vec<String>>::new())); // by pass
    let mut ops = StubOps::base();
    {
        let (clock, answered, looked) = (clock.clone(), answered.clone(), looked.clone());
        ops.on_queue = Box::new(move |_| {
            looked.lock().unwrap().push(Vec::new());
            let short = answered.lock().unwrap().0.len();
            let now = clock.fetch_add(if short < 3 { 3_000 } else { 30_000 }, Ordering::SeqCst); // (a shorter test: nothing is left to race)
            if now >= 300_000 { return Ok(vec![]); }
            let parked = |j, n| qitem(job(j), QueueState::WaitingForYou { pending: n, total: n, can_resolve: true });
            Ok(if short < 3 { vec![parked(101, 300), parked(102, 3)] } else { vec![parked(101, 300)] })
        });
    }
    {
        let (clock, answered) = (clock.clone(), answered.clone());
        ops.on_lines = Box::new(move |_, j| Ok(if j == job(101) { rows_at(clock.load(Ordering::SeqCst), 300, &Default::default()) } else { rows_at(clock.load(Ordering::SeqCst), 3, &answered.lock().unwrap().0) }));
    }
    {
        let (clock, looked) = (clock.clone(), looked.clone());
        ops.on_lookup = Box::new(move |l, _| {
            clock.fetch_add(1_100, Ordering::SeqCst);
            looked.lock().unwrap().last_mut().unwrap().push(l.song.clone());
            if l.song.starts_with('L') { Err("MusicBrainz answered with an error (500).".into()) } else { Ok(Some(mbid(100))) }
        });
    }
    {
        let (clock, answered) = (clock.clone(), answered.clone());
        ops.on_resolve = Box::new(move |_, j, index, release| {
            assert_eq!((j, release.is_some()), (job(102), true), "nothing failed is answered");
            let now = clock.load(Ordering::SeqCst);
            if now >= 300_000 { return Err(RequestError::Refused(Refusal::NotAllowed)); } // as late
            let mut answered = answered.lock().unwrap();
            answered.0.insert(index);
            answered.1 = now;
            Ok(())
        });
    }
    let worker = quick(ops);
    worker.set_scope(Some(c), dir.clone());
    wait_until(|| !file.exists() && !worker.active() && worker.view(c).lines.len() == 303, "both lists ended");
    let words = words(&worker.view(c));
    let short: Vec<_> = words.iter().filter(|w| w.starts_with('S')).cloned().collect();
    assert_eq!(short, (0..3).map(|i| format!("S{i}: Wren Hollow · On the list")).collect::<Vec<_>>());
    assert!(words.iter().filter(|w| w.starts_with('L')).all(|w| w.ends_with("Look-up failed")));
    assert!(answered.lock().unwrap().1 < 15_000, "the short list's songs found after {} ms", answered.lock().unwrap().1);
    // Three different songs a pass, the next three on the next, and at today's pace.
    let looked = looked.lock().unwrap();
    assert_eq!(looked[0], ["L0", "L1", "L2", "S0", "S1", "S2"]);
    assert_eq!(looked[1], ["L3", "L4", "L5"]);
    assert!(looked.iter().all(|pass| pass.iter().filter(|s| s.starts_with('L')).count() <= 3));
    drop(worker);
    let _ = std::fs::remove_dir_all(dir);
}

/// Item 1: three songs in a row that always fail, at the head of a list whose others are fine: the
/// pass stops at them, and the next goes on past them, so the others are found; an answer saved
/// before the stop still goes out in the pass that stops.
#[test]
fn c88_songs_that_fail_in_a_row_do_not_keep_the_rest_of_their_list_waiting() {
    let dir = temp_dir("c88-three-bad");
    let c = ctx(1, 5);
    let file = path(&dir, c);
    write(&file, json!([{ "request": 9503, "submitting_session": 5, "job": 103, "singles": false,
        "lines": (0..7).map(|i| line(&format!("S{i}"))).collect::<Vec<_>>(), "resolution": { "6": { "Ready": { "release": mbid(106), "sends": 1 } } }, "fills": [], "exported_fills": [] }]));
    let (looked, sent) = (Arc::new(Mutex::new(Vec::<Vec<String>>::new())), Arc::new(Mutex::new(Vec::<(usize, u16)>::new())));
    let mut ops = StubOps::base();
    {
        let looked = looked.clone();
        ops.on_queue = Box::new(move |_| { let mut looked = looked.lock().unwrap(); looked.push(Vec::new()); Ok(if looked.len() < 5 { vec![qitem(job(103), QueueState::WaitingForYou { pending: 7, total: 7, can_resolve: true })] } else { vec![] }) });
    }
    {
        let (looked, sent) = (looked.clone(), sent.clone());
        ops.on_lines = Box::new(move |_, _| { let sent = sent.lock().unwrap(); Ok(rows_at(if looked.lock().unwrap().len() < 5 { 0 } else { 300_000 }, 7, &sent.iter().map(|(_, i)| *i).collect())) });
    }
    {
        let looked = looked.clone();
        ops.on_lookup = Box::new(move |l, _| {
            looked.lock().unwrap().last_mut().unwrap().push(l.song.clone());
            if ["S0", "S1", "S2"].contains(&l.song.as_str()) { Err("MusicBrainz's answer made no sense.".into()) } else { Ok(Some(mbid(105))) }
        });
    }
    {
        let (looked, sent) = (looked.clone(), sent.clone());
        ops.on_resolve = Box::new(move |_, _, index, _| { sent.lock().unwrap().push((looked.lock().unwrap().len(), index)); Ok(()) });
    }
    let worker = quick(ops);
    worker.set_scope(Some(c), dir.clone());
    wait_until(|| !file.exists() && !worker.active() && !worker.view(c).lines.is_empty(), "list ended");
    assert_eq!(looked.lock().unwrap()[..2], [vec!["S0", "S1", "S2"], vec!["S3", "S4", "S5", "S0", "S1", "S2"]]);
    assert_eq!(*sent.lock().unwrap(), [(1, 6), (2, 3), (2, 4), (2, 5)], "(pass, line)");
    let reads = |i| format!("S{i}: Wren Hollow · {}", if i < 3 { "Look-up failed" } else { "On the list" });
    assert_eq!(words(&worker.view(c)), (0..7).map(reads).collect::<Vec<_>>());
    drop(worker);
    let _ = std::fs::remove_dir_all(dir);
}

/// Item 2: of two imports, one given up on its last read and one fine, the notice names the
/// playlist to import again: a long name cut short, several by the first and how many more.
#[test]
fn c88_a_list_given_up_names_its_playlist() {
    let forty = "Slow Songs For The Long Drive Home, Pt 2"; // 40 characters
    let longer = "Slow Songs For The Long Drive Home, Part 2";
    for (playlists, exported, says) in [
        (vec![forty], json!([]), "Couldn't read the result of importing “Slow Songs For The Long Drive Home, Pt 2”, so its missing songs weren't added. Import that playlist again."),
        (vec![longer, longer], json!([]), "Couldn't read the result of importing “Slow Songs For The Long Drive Home, Par…”, so its missing songs weren't added. Import that playlist again."),
        (vec!["Night Drive"], json!([0]), "Couldn't read the result of importing “Night Drive”, so some of its songs may still be missing. Import that playlist again."),
        (vec!["Night Drive", "Porch", "Night Drive", "Attic"], json!([]), "Couldn't read the result of importing “Night Drive” and 2 more, so their missing songs weren't added. Import those playlists again."),
        (vec!["Night Drive", "Porch"], json!([0]), "Couldn't read the result of importing “Night Drive” and 1 more, so some of their songs may still be missing. Import those playlists again."),
        (vec![], json!([]), "Couldn't read an import's result, so its missing songs weren't added to the playlist. Import that playlist again."),
    ] {
        let dir = temp_dir("c88-named");
        let c = ctx(1, 5);
        let file = path(&dir, c);
        let songs = playlists.len().max(1);
        write(&file, json!([
            { "request": 9504, "submitting_session": 5, "job": 104, "singles": false, "lines": (0..songs).map(|i| line(&format!("U{i}"))).collect::<Vec<_>>(),
              "resolution": {}, "fills": playlists.iter().enumerate().map(|(i, name)| fill(&format!("U{i}"), name)).collect::<Vec<_>>(), "exported_fills": exported },
            { "request": 9505, "submitting_session": 5, "job": 105, "singles": false, "lines": [line("S0")], "resolution": {}, "fills": [fill("S0", "Kitchen")], "exported_fills": [] },
        ]));
        let mut ops = StubOps::base();
        // A refusal that is never retried: the list ends at once, as one given up does.
        ops.on_lines = Box::new(|_, j| if j == job(104) { Err(RequestError::Refused(Refusal::Malformed)) } else { Ok(vec![row(0, BatchLineProgress::Done { album: album(50) })]) });
        let worker = quick(ops);
        worker.set_scope(Some(c), dir.clone());
        wait_until(|| !file.exists() && !worker.active() && !worker.view(c).lines.is_empty(), "both ended");
        let view = worker.view(c);
        assert_eq!((view.notice.as_str(), words(&view)), (format!("The request batch has finished.\n{says}").as_str(), vec!["S0: Wren Hollow · On the list".to_owned()]));
        drop(worker);
        let _ = std::fs::remove_dir_all(dir);
    }
}
