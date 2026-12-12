// C83b: the "should know" items a reader found in C83 (12 Dec), each shown by a test that fails
// on 29b10766. Uses the helpers of C83's tests. Included into `batch::tests::c83b`.

use serde_json::json;
use super::c83::{album, fill, line, row, words, write};

pub(super) fn fills_made(dir: &Path, c: Context) -> Vec<String> {
    let raw = std::fs::read(crate::requests::fill::file(dir, c)).unwrap_or_default();
    serde_json::from_slice::<Vec<crate::asked::Asked>>(&raw).unwrap_or_default().iter().flat_map(|a| &a.fills).map(|f| f.playlist.clone()).collect()
}

/// Item 1: a list that ends in a pass where the server then stumbles is shown once, by its
/// result: the lines it showed while it was worked through are not kept beside it.
#[test]
fn c83b_a_list_ending_as_the_server_stumbles_is_shown_once() {
    let dir = temp_dir("c83b-once");
    let c = ctx(1, 5);
    let file = path(&dir, c);
    write(&file, json!([
        { "request": 9320, "submitting_session": 5, "job": 60, "singles": false, "lines": [line("S0")], "resolution": {}, "fills": [], "exported_fills": [] },
        { "request": 9321, "submitting_session": 5, "job": 61, "singles": false, "lines": [line("T0")], "resolution": {}, "fills": [], "exported_fills": [] },
    ]));
    let queued = Arc::new(AtomicU64::new(0));
    let mut ops = StubOps::base();
    {
        let queued = queued.clone();
        ops.on_queue = Box::new(move |_| Ok(if queued.fetch_add(1, Ordering::SeqCst) == 0 {
            vec![qitem(job(60), QueueState::BatchWorking { added: 0, total: 1 }), qitem(job(61), QueueState::BatchWorking { added: 0, total: 1 })]
        } else { vec![] }));
    }
    {
        let queued = queued.clone();
        ops.on_lines = Box::new(move |_, j| match (queued.load(Ordering::SeqCst) > 1, j == job(60)) {
            (false, _) => Ok(vec![row(0, BatchLineProgress::Waiting)]),
            (true, true) => Ok(vec![row(0, BatchLineProgress::Done { album: album(13) })]),
            (true, false) => Err(RequestError::Wire(WireError::Status)),
        });
    }
    let worker = BatchWorker::new(Arc::new(ops), Duration::from_millis(10), Duration::from_millis(20), Duration::from_millis(200));
    worker.set_scope(Some(c), dir.clone());
    wait_until(|| read_list(&file).is_ok_and(|l| l.len() == 1) && worker.view(c).notice.starts_with(APP_BATCH_STILL_READING), "list 60 ended as 61's last read failed");
    assert_eq!(words(&worker.view(c)), ["S0: Wren Hollow · On the list"], "shown once, by its result");
    assert_eq!(worker.view(c).notice, "Still reading an import's result. Nexus Music keeps trying.\nAnother import has finished.");
    drop(worker);
    let _ = std::fs::remove_dir_all(dir);
}

/// Item 2: a finished list whose last read keeps failing does not hold back another finished
/// list: that one ends in the same pass, with its playlist fill.
#[test]
fn c83b_a_last_read_that_keeps_failing_holds_only_its_own_list() {
    let dir = temp_dir("c83b-held");
    let c = ctx(1, 5);
    let file = path(&dir, c);
    write(&file, json!([
        { "request": 9322, "submitting_session": 5, "job": 62, "singles": false, "lines": [line("S0")], "resolution": {}, "fills": [fill("S0", "Night Drive")], "exported_fills": [] },
        { "request": 9323, "submitting_session": 5, "job": 63, "singles": false, "lines": [line("T0")], "resolution": {}, "fills": [fill("T0", "Low Tide")], "exported_fills": [] },
    ]));
    let mut ops = StubOps::base();
    ops.on_lines = Box::new(|_, j| if j == job(62) { Err(RequestError::Wire(WireError::Status)) } else { Ok(vec![row(0, BatchLineProgress::Done { album: album(14) })]) });
    let worker = BatchWorker::new(Arc::new(ops), Duration::from_millis(10), Duration::from_millis(20), Duration::from_millis(200));
    worker.set_scope(Some(c), dir.clone());
    wait_until(|| read_list(&file).is_ok_and(|l| l.len() == 1) && !worker.view(c).lines.is_empty(), "list 63 ended beside 62");
    assert_eq!(fills_made(&dir, c), ["Low Tide"], "63's playlist fill is made");
    assert_eq!(words(&worker.view(c)), ["T0: Wren Hollow · On the list"]);
    assert_eq!(read_list(&file).unwrap()[0].job, Some(job(62)), "62 is kept to be read again");
    drop(worker);
    let _ = std::fs::remove_dir_all(dir);
}

/// Item 2: a server database error on a finished list's last read is tried again, as the other
/// failures that may pass are, not taken as the end of the list.
#[test]
fn c83b_a_database_error_on_the_last_read_is_tried_again() {
    let dir = temp_dir("c83b-not-dealt");
    let c = ctx(1, 5);
    let file = path(&dir, c);
    write(&file, json!([{ "request": 9324, "submitting_session": 5, "job": 64, "singles": false,
        "lines": [line("S0")], "resolution": {}, "fills": [fill("S0", "Night Drive")], "exported_fills": [] }]));
    let reads = Arc::new(AtomicU64::new(0));
    let mut ops = StubOps::base();
    {
        let reads = reads.clone();
        ops.on_lines = Box::new(move |_, _| if reads.fetch_add(1, Ordering::SeqCst) == 0 { Err(RequestError::Refused(Refusal::NotDealtWith)) } else { Ok(vec![row(0, BatchLineProgress::Done { album: album(15) })]) });
    }
    let worker = BatchWorker::new(Arc::new(ops), Duration::from_millis(10), Duration::from_millis(20), Duration::from_millis(200));
    worker.set_scope(Some(c), dir.clone());
    wait_until(|| !file.exists() && !worker.active() && worker.view(c).notice.contains("has finished"), "list ended");
    assert_eq!(words(&worker.view(c)), ["S0: Wren Hollow · On the list"]);
    assert_eq!(fills_made(&dir, c), ["Night Drive"]);
    assert_eq!(reads.load(Ordering::SeqCst), 2, "read once more, no more");
    drop(worker);
    let _ = std::fs::remove_dir_all(dir);
}

/// Item 2: a last read that has failed for half an hour is given up, as before: the list ends
/// with its notice and (C85) what that means for its playlist; one failing for less is kept (above).
#[test]
fn c83b_a_last_read_failing_for_half_an_hour_is_given_up() {
    let dir = temp_dir("c83b-give-up");
    let c = ctx(1, 5);
    let file = path(&dir, c);
    write(&file, json!([{ "request": 9325, "submitting_session": 5, "job": 65, "singles": false,
        "lines": [line("S0")], "resolution": {}, "fills": [], "exported_fills": [] }]));
    let mut ops = StubOps::base();
    ops.on_lines = Box::new(|_, _| Err(RequestError::Wire(WireError::Status)));
    let worker = BatchWorker::new(Arc::new(ops), Duration::from_millis(10), Duration::from_millis(20), Duration::from_millis(200));
    let half_an_hour_ago = Instant::now().checked_sub(Duration::from_secs(30 * 60 + 5)).unwrap();
    worker.shared.0.lock().unwrap().held.insert(job(65), Held { ctx: c, since: half_an_hour_ago, reads: 29, next: Instant::now() }); // and this read is the thirtieth
    worker.set_scope(Some(c), dir.clone());
    wait_until(|| !file.exists() && !worker.active() && worker.view(c).notice.contains("has finished"), "given up");
    let view = worker.view(c);
    assert_eq!((view.notice.as_str(), view.lines.len()), ("The request batch has finished.\nCouldn't read an import's result, so its missing songs weren't added to the playlist. Import that playlist again.", 0));
    assert!(worker.shared.0.lock().unwrap().held.is_empty(), "nothing kept of it");
    drop(worker);
    let _ = std::fs::remove_dir_all(dir);
}

/// Item 4a: a look-up that fails (MusicBrainz unreachable or turning callers away) is no answer:
/// nothing is sent and the line is looked up again later. The failure neither counts as a
/// cut-off nor clears one: a line cut off once, whose look-up then fails, is still given up
/// at its next cut-off. While a look-up has failed in a pass (`down`), the others aren't tried.
#[test]
fn c83b_a_failed_look_up_is_not_answered_and_keeps_the_cut_off_cap() {
    let dir = temp_dir("c83b-failed-settle");
    let file = dir.join("batch.json");
    let unreachable = || Err::<Option<MusicBrainzId>, String>("Couldn't reach MusicBrainz.".into());
    for (cut_off_before, resolution) in [(0u8, json!({})), (1, json!({ "0": "Started" }))] {
        write(&file, json!([{ "request": 9330, "submitting_session": 5, "job": 73, "singles": false,
            "lines": [line("S0"), line("S1")], "resolution": resolution, "fills": [], "exported_fills": [] }]));
        let mut list = read_list(&file).unwrap();
        let mut ups = LookUps::default();
        settle(&file, &mut list, 0, 0, 0, &mut ups, |_, _| unreachable(), |_| panic!("a failed look-up is answered")).unwrap();
        assert!(ups.stopped(), "the pass's other look-ups wait");
        settle(&file, &mut list, 0, 1, 0, &mut ups, |_, _| panic!("looked up while MusicBrainz is failing"), |_| panic!("answered")).unwrap();
        let saved = read_list(&file).unwrap();
        assert!(saved[0].resolution.is_empty(), "nothing kept as in flight or ready: {:?}", saved[0].resolution.keys());
        assert_eq!([0, 1].map(|i| (saved[0].note(i).cut_off, saved[0].note(i).failed)), [(cut_off_before, true), (0, false)]);
        let lines = render_lines(&saved[0], &[row(0, BatchLineProgress::NotFound), row(1, BatchLineProgress::NotFound)], |_| true);
        assert_eq!(words(&View { lines, ..View::default() }), ["S0: Wren Hollow · Look-up failed", "S1: Wren Hollow · Look-up didn't finish in time"]);
        // The next pass: cut off this time (the app ended inside the look-up) ...
        let mut list = read_list(&file).unwrap();
        let mut left = None;
        settle(&file, &mut list, 0, 0, 0, &mut LookUps::default(), |_, _| { left = Some(std::fs::read(&file).unwrap()); Ok(Some(mbid(17))) }, |_| Err(RequestError::Transport(TransportError::Unreachable))).unwrap();
        std::fs::write(&file, left.unwrap()).unwrap();
        // ... and met again: a first cut-off is looked up again, a second given up.
        let mut list = read_list(&file).unwrap();
        let mut sent = Vec::new();
        let mut looked = false;
        settle(&file, &mut list, 0, 0, 0, &mut LookUps::default(), |_, _| { looked = true; Ok(Some(mbid(18))) }, |release| { sent.push(release); Ok(()) }).unwrap();
        assert_eq!((looked, sent), if cut_off_before == 0 { (true, vec![Some(mbid(18))]) } else { (false, vec![None]) }, "cut off {cut_off_before} time(s) before the failure");
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// Item 4a: MusicBrainz down for a while during a list, then up: nothing is answered while it
/// is down, at most one look-up is tried a pass, and every song is then found and sent.
#[test]
fn c83b_musicbrainz_down_then_up_every_song_is_still_found() {
    let dir = temp_dir("c83b-mb-back");
    let c = ctx(1, 5);
    let file = path(&dir, c);
    write(&file, json!([{ "request": 9331, "submitting_session": 5, "job": 74, "singles": false,
        "lines": [line("S0"), line("S1"), line("S2")], "resolution": {}, "fills": [], "exported_fills": [] }]));
    let (passes, lookups, mb_down) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)), Arc::new(AtomicBool::new(true)));
    let sent = Arc::new(Mutex::new(Vec::new()));
    let mut ops = StubOps::base();
    {
        let (passes, sent) = (passes.clone(), sent.clone());
        ops.on_queue = Box::new(move |_| { passes.fetch_add(1, Ordering::SeqCst); Ok(if sent.lock().unwrap().len() < 3 {
            vec![qitem(job(74), QueueState::WaitingForYou { pending: 3, total: 3, can_resolve: true })]
        } else { vec![] }) });
    }
    {
        let sent = sent.clone();
        ops.on_lines = Box::new(move |_, _| {
            let sent = sent.lock().unwrap();
            Ok((0..3).map(|i| row(i, if sent.iter().any(|(j, _)| *j == i) { BatchLineProgress::Done { album: album(20 + u64::from(i)) } } else { BatchLineProgress::NeedsResolution })).collect())
        });
    }
    {
        let (lookups, mb_down) = (lookups.clone(), mb_down.clone());
        ops.on_lookup = Box::new(move |l, _| {
            lookups.fetch_add(1, Ordering::SeqCst);
            if mb_down.load(Ordering::SeqCst) { Err("Couldn't reach MusicBrainz.".into()) } else { Ok(Some(mbid(if l.song == "S0" { 20 } else if l.song == "S1" { 21 } else { 22 }))) }
        });
    }
    {
        let sent = sent.clone();
        ops.on_resolve = Box::new(move |_, _, index, release| { sent.lock().unwrap().push((index, release)); Ok(()) });
    }
    let worker = BatchWorker::new(Arc::new(ops), Duration::from_millis(10), Duration::from_millis(20), Duration::from_millis(200));
    worker.set_scope(Some(c), dir.clone());
    wait_until(|| lookups.load(Ordering::SeqCst) >= 5, "five look-ups tried while MusicBrainz is down");
    mb_down.store(false, Ordering::SeqCst);
    let (tried_down, passes_down) = (lookups.load(Ordering::SeqCst), passes.load(Ordering::SeqCst));
    assert!(tried_down <= passes_down, "at most one look-up a pass while down: {tried_down} in {passes_down} passes");
    wait_until(|| !file.exists() && !worker.active(), "list ended");
    let mut sent = sent.lock().unwrap().clone();
    sent.sort_by_key(|(i, _)| *i);
    assert_eq!(sent, [(0, Some(mbid(20))), (1, Some(mbid(21))), (2, Some(mbid(22)))], "nothing answered while down; every song found after");
    assert!(words(&worker.view(c)).iter().all(|w| w.ends_with("On the list")));
    drop(worker);
    let _ = std::fs::remove_dir_all(dir);
}

/// Item 4a: MusicBrainz down for the whole of the server's wait: the songs read "Look-up
/// failed" (not "Couldn't find a release", as nothing was looked up), with the hint.
#[test]
fn c83b_musicbrainz_down_through_the_wait_reads_look_up_failed() {
    let dir = temp_dir("c83b-mb-down");
    let c = ctx(1, 5);
    let file = path(&dir, c);
    write(&file, json!([{ "request": 9332, "submitting_session": 5, "job": 75, "singles": false,
        "lines": [line("S0"), line("S1")], "resolution": {}, "fills": [], "exported_fills": [] }]));
    let lookups = Arc::new(AtomicU64::new(0));
    let mut ops = StubOps::base();
    {
        let lookups = lookups.clone();
        ops.on_queue = Box::new(move |_| Ok(if lookups.load(Ordering::SeqCst) < 4 {
            vec![qitem(job(75), QueueState::WaitingForYou { pending: 2, total: 2, can_resolve: true })]
        } else { vec![] }));
    }
    {
        let lookups = lookups.clone();
        ops.on_lines = Box::new(move |_, _| { let waiting = lookups.load(Ordering::SeqCst) < 4;
            Ok((0..2).map(|i| row(i, if waiting { BatchLineProgress::NeedsResolution } else { BatchLineProgress::NotFound })).collect()) });
    }
    {
        let lookups = lookups.clone();
        ops.on_lookup = Box::new(move |_, _| { lookups.fetch_add(1, Ordering::SeqCst); Err("MusicBrainz answered with an error (503).".into()) });
    }
    ops.on_resolve = Box::new(|_, _, index, release| panic!("answered {index} with {release:?} though nothing was looked up"));
    let worker = BatchWorker::new(Arc::new(ops), Duration::from_millis(10), Duration::from_millis(20), Duration::from_millis(200));
    worker.set_scope(Some(c), dir.clone());
    wait_until(|| !file.exists() && !worker.active(), "list ended");
    let view = worker.view(c);
    assert_eq!(words(&view), ["S0: Wren Hollow · Look-up failed", "S1: Wren Hollow · Look-up failed"]);
    assert_eq!(view.notice, "The request batch has finished.\nImport the playlist again to finish the albums whose look-up failed.");
    drop(worker);
    let _ = std::fs::remove_dir_all(dir);
}

/// Item 4b: an answer refused as late reads "Looked up too late" when this app was running
/// through the server's wait (it watched the line from early on, with no long break), and
/// "Missed while this PC was away" only when a long break (asleep, Offline, closed) came first.
#[test]
fn c83b_a_late_answer_reads_too_late_when_the_app_was_running_and_missed_when_away() {
    for (break_secs, reads, hint) in [
        (5, "Looked up too late", "Import the playlist again to finish the albums that were looked up too late."),
        (600, "Missed while this PC was away", "Import the playlist again to finish the albums that were missed."),
    ] {
        let dir = temp_dir("c83b-late");
        let c = ctx(1, 5);
        let file = path(&dir, c);
        write(&file, json!([{ "request": 9333, "submitting_session": 5, "job": 76, "singles": false,
            "lines": [line("S0")], "resolution": {}, "fills": [], "exported_fills": [] }]));
        let refused = Arc::new(AtomicBool::new(false));
        let mut ops = StubOps::base();
        {
            let refused = refused.clone();
            ops.on_queue = Box::new(move |_| Ok(if refused.load(Ordering::SeqCst) { vec![] } else {
                vec![qitem(job(76), QueueState::WaitingForYou { pending: 1, total: 1, can_resolve: true })]
            }));
        }
        {
            let refused = refused.clone();
            ops.on_lines = Box::new(move |_, _| Ok(vec![row(0, if refused.load(Ordering::SeqCst) { BatchLineProgress::NotFound } else { BatchLineProgress::NeedsResolution })]));
        }
        {
            let refused = refused.clone();
            ops.on_resolve = Box::new(move |_, _, _, _| { refused.store(true, Ordering::SeqCst); Err(RequestError::Refused(Refusal::NotAllowed)) });
        }
        let worker = BatchWorker::new(Arc::new(ops), Duration::from_millis(10), Duration::from_millis(20), Duration::from_millis(200));
        {
            // This app has watched the line for five minutes; it last looked `break_secs` ago.
            let now = SystemTime::now();
            let mut st = worker.shared.0.lock().unwrap();
            st.watch.insert((job(76), 0), now - Duration::from_secs(300));
            st.looked = Some(now - Duration::from_secs(break_secs));
        }
        worker.set_scope(Some(c), dir.clone());
        wait_until(|| !file.exists() && !worker.active() && !worker.view(c).lines.is_empty(), "list ended");
        let view = worker.view(c);
        assert_eq!(words(&view), [format!("S0: Wren Hollow · {reads}")], "a break of {break_secs} s");
        assert_eq!(view.notice, format!("The request batch has finished.\n{hint}"));
        assert!(worker.shared.0.lock().unwrap().watch.is_empty(), "nothing kept of an ended list");
        drop(worker);
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// Item 6: a list that failed and is shown in this PC's block, with its songs and why, is not
/// also a row under "Didn't go through"; a failed list the block doesn't show still is.
#[test]
fn c83b_a_failed_list_in_the_block_is_not_also_under_didnt_go_through() {
    let dir = temp_dir("c83b-one-place");
    let c = ctx(1, 5);
    let file = path(&dir, c);
    write(&file, json!([
        { "request": 9326, "submitting_session": 5, "job": 71, "singles": false, "lines": [line("S0")], "resolution": {}, "fills": [], "exported_fills": [] },
        { "request": 9327, "submitting_session": 5, "job": 72, "singles": false, "lines": [line("T0")], "resolution": {}, "fills": [], "exported_fills": [] },
    ]));
    let items = vec![
        qitem(job(71), QueueState::Failed { reason: Refusal::NotDealtWith }),
        qitem(job(72), QueueState::BatchWorking { added: 0, total: 1 }),
        qitem(job(99), QueueState::Failed { reason: Refusal::NotDealtWith }),
    ];
    let mut ops = StubOps::base();
    {
        let items = items.clone();
        ops.on_queue = Box::new(move |_| Ok(items.clone()));
    }
    ops.on_after = Box::new(|_, j| Ok(if j == job(71) { Progress::Failed(Refusal::NotDealtWith) } else { Progress::Working }));
    ops.on_lines = Box::new(|_, j| Ok(vec![row(0, if j == job(71) { BatchLineProgress::Done { album: album(16) } } else { BatchLineProgress::Waiting })]));
    let worker = BatchWorker::new(Arc::new(ops), Duration::from_millis(10), Duration::from_millis(20), Duration::from_millis(200));
    worker.set_scope(Some(c), dir.clone());
    wait_until(|| read_list(&file).is_ok_and(|l| l.len() == 1) && worker.view(c).lines.len() == 2, "list 71 failed beside 72");
    let view = worker.view(c);
    assert!(view.notice.contains(Refusal::NotDealtWith.app_sentence().as_ref()), "the block says why: {}", view.notice);
    let page = beside_block(&items, &worker.shown(c));
    assert_eq!(page.failed.iter().map(|r| r.job).collect::<Vec<_>>(), [job(99)], "71 is in the block, not a row too");
    assert!(page.in_progress.is_empty(), "72 is in the block");
    drop(worker);
    let _ = std::fs::remove_dir_all(dir);
}

/// R5 of the 12 Dec by-eye walk: two lists ended while the PC was closed, and in the passes after
/// it was opened the first ended one pass before the second. The first was shown on Requests (so
/// seen), then taken out when the second ended: only the second's result was left. A result
/// that was seen gives way to a new import, not to another list ending.
#[test]
fn c83b_a_seen_result_stays_when_another_list_ends() {
    let dir = temp_dir("c83b-seen-stays");
    let c = ctx(1, 5);
    let file = path(&dir, c);
    write(&file, json!([
        { "request": 9330, "submitting_session": 5, "job": 82, "singles": false, "lines": [line("S0")], "resolution": {}, "fills": [], "exported_fills": [] },
        { "request": 9331, "submitting_session": 5, "job": 83, "singles": false, "lines": [line("T0")], "resolution": {}, "fills": [], "exported_fills": [] },
    ]));
    let b_done = Arc::new(AtomicBool::new(false));
    let mut ops = StubOps::base();
    {
        let b_done = b_done.clone();
        ops.on_queue = Box::new(move |_| Ok(if b_done.load(Ordering::SeqCst) { vec![] } else { vec![qitem(job(83), QueueState::BatchWorking { added: 0, total: 1 })] }));
    }
    {
        let b_done = b_done.clone();
        ops.on_lines = Box::new(move |_, j| Ok(vec![row(0, if j == job(82) || b_done.load(Ordering::SeqCst) { BatchLineProgress::Done { album: album(17) } } else { BatchLineProgress::Waiting })]));
    }
    let worker = BatchWorker::new(Arc::new(ops), Duration::from_millis(10), Duration::from_millis(20), Duration::from_millis(200));
    worker.set_scope(Some(c), dir.clone());
    wait_until(|| read_list(&file).is_ok_and(|l| l.len() == 1) && worker.view(c).lines.len() == 2, "list 82 ended beside 83");
    worker.seen(c, &worker.view(c));
    b_done.store(true, Ordering::SeqCst);
    wait_until(|| !file.exists() && !worker.active() && worker.view(c).job == Some(job(83)), "list 83 ended");
    assert_eq!(words(&worker.view(c)), ["S0: Wren Hollow · On the list", "T0: Wren Hollow · On the list"], "both results shown");
    drop(worker);
    let _ = std::fs::remove_dir_all(dir);
}
