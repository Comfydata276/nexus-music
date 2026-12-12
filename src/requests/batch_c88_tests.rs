// C88: four findings of the 12 Dec day read, each shown by a test that fails on 3ec91d2e. Uses the
// helpers of C83's and C83b's tests. Included into `batch::tests::c88`.

use serde_json::json;
use super::c83::{album, fill, line, row, words, write};
use super::c83b::fills_made;

fn quick(ops: StubOps) -> BatchWorker {
    BatchWorker::new(Arc::new(ops), Duration::from_millis(10), Duration::from_millis(20), Duration::from_millis(200))
}

/// What the server makes of a list's lines `ms` after it began waiting for them: for five minutes
/// each is waited for, then ended as not found; an answer in time puts it on the list.
fn rows_at(ms: u64, lines: u16, answered: &std::collections::HashSet<u16>) -> Vec<BatchLineView> {
    (0..lines).map(|i| row(i, if answered.contains(&i) { BatchLineProgress::Done { album: album(100 + u64::from(i)) } }
        else if ms < 300_000 { BatchLineProgress::NeedsResolution } else { BatchLineProgress::NotFound })).collect()
}

/// Item 1: MusicBrainz answers a long list's 600 songs with an error each, and a short list's three
/// normally, on a clock on which a look-up takes 1.1 s and a pass 3 s (here 60 songs of 11 s: each
/// look-up is saved twice, and the test should not wait on the disk). The server takes an account's
/// lists in turn: the short one waits behind the long one, and its own five minutes begin when the
/// long one's end. They must not pass while this app is still at the long list's songs: the short
/// list's are all found, within seconds of its turn.
#[test]
fn c88_a_long_list_of_failing_look_ups_does_not_make_the_next_list_miss_its_wait() {
    let dir = temp_dir("c88-two-lists");
    let c = ctx(1, 5);
    let file = path(&dir, c);
    let list = |request: u64, job: u64, songs: Vec<String>| json!({ "request": request, "submitting_session": 5, "job": job, "singles": false,
        "lines": songs.iter().map(|s| line(s)).collect::<Vec<_>>(), "resolution": {}, "fills": [], "exported_fills": [] });
    write(&file, json!([list(9501, 101, (0..60).map(|i| format!("L{i}")).collect()), list(9502, 102, (0..3).map(|i| format!("S{i}")).collect())]));
    let clock = Arc::new(AtomicU64::new(0));
    let answered = Arc::new(Mutex::new((std::collections::HashSet::<u16>::new(), 0u64))); // of the short list, and when the last was
    let looked = Arc::new(Mutex::new(Vec::<Vec<String>>::new())); // by pass
    let mut ops = StubOps::base();
    {
        let (clock, answered, looked) = (clock.clone(), answered.clone(), looked.clone());
        ops.on_queue = Box::new(move |_| {
            looked.lock().unwrap().push(Vec::new());
            let now = clock.fetch_add(3_000, Ordering::SeqCst);
            let parked = |j, n| qitem(job(j), QueueState::WaitingForYou { pending: n, total: n, can_resolve: true });
            Ok(if now < 300_000 { vec![parked(101, 60), qitem(job(102), QueueState::BatchQueued { total: 3 })] }
                else if now < 600_000 && answered.lock().unwrap().0.len() < 3 { vec![parked(102, 3)] } else { vec![] })
        });
    }
    {
        let (clock, answered) = (clock.clone(), answered.clone());
        ops.on_lines = Box::new(move |_, j| Ok(if j == job(101) { rows_at(clock.load(Ordering::SeqCst), 60, &Default::default()) } else { rows_at(clock.load(Ordering::SeqCst).saturating_sub(300_000), 3, &answered.lock().unwrap().0) }));
    }
    {
        let (clock, looked) = (clock.clone(), looked.clone());
        ops.on_lookup = Box::new(move |l, _| {
            clock.fetch_add(11_000, Ordering::SeqCst);
            looked.lock().unwrap().last_mut().unwrap().push(l.song.clone());
            if l.song.starts_with('L') { Err("MusicBrainz answered with an error (500).".into()) } else { Ok(Some(mbid(100))) }
        });
    }
    {
        let (clock, answered) = (clock.clone(), answered.clone());
        ops.on_resolve = Box::new(move |_, j, index, release| {
            assert_eq!((j, release.is_some()), (job(102), true), "nothing failed is answered");
            let now = clock.load(Ordering::SeqCst);
            if now >= 600_000 { return Err(RequestError::Refused(Refusal::NotAllowed)); } // as late
            let mut answered = answered.lock().unwrap();
            answered.0.insert(index);
            answered.1 = now;
            Ok(())
        });
    }
    let worker = quick(ops);
    worker.set_scope(Some(c), dir.clone());
    wait_until(|| !file.exists() && !worker.active() && worker.view(c).lines.len() == 63, "both lists ended");
    let words = words(&worker.view(c));
    let short: Vec<_> = words.iter().filter(|w| w.starts_with('S')).cloned().collect();
    assert_eq!(short, (0..3).map(|i| format!("S{i}: Wren Hollow · On the list")).collect::<Vec<_>>());
    let tried: Vec<_> = looked.lock().unwrap().iter().flatten().cloned().collect();
    for i in 0..60 {
        let label = if tried.contains(&format!("L{i}")) { "Look-up failed" } else { "Look-up didn't finish in time" };
        assert_eq!(words[i], format!("L{i}: Wren Hollow · {label}"));
    }
    assert!(answered.lock().unwrap().1 < 400_000, "the short list's songs found after {} ms", answered.lock().unwrap().1);
    // Three different songs a pass, the next three on the next, and at today's pace.
    let looked = looked.lock().unwrap().clone();
    assert_eq!(looked[..2], [["L0", "L1", "L2"], ["L3", "L4", "L5"]]);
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
/// playlist to import again: a long name in full, several by the first and how many more.
#[test]
fn c88_a_list_given_up_names_its_playlist() {
    let forty = "Slow Songs For The Long Drive Home, Pt 2"; // 40 characters
    let longer = "Slow Songs For The Long Drive Home, Part 2";
    for (playlists, exported, says) in [
        (vec![forty], json!([]), "Couldn't read the result of importing “Slow Songs For The Long Drive Home, Pt 2”, so its missing songs weren't added. Import that playlist again."),
        (vec![longer, longer], json!([]), "Couldn't read the result of importing “Slow Songs For The Long Drive Home, Part 2”, so its missing songs weren't added. Import that playlist again."),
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

const STILL: &str = "Still reading an import's result. Nexus Music keeps trying.";

/// Item 3 (a): while a finished list's last read keeps failing, and waits its own time, a list
/// beside it is looked at at its ordinary pace, and every time the block is drawn it says both.
#[test]
fn c88_a_held_list_does_not_slow_a_working_one() {
    let dir = temp_dir("c88-pace");
    let c = ctx(1, 5);
    let file = path(&dir, c);
    write(&file, json!([
        { "request": 9506, "submitting_session": 5, "job": 106, "singles": false, "lines": [line("S0")], "resolution": {}, "fills": [fill("S0", "Night Drive")], "exported_fills": [] },
        { "request": 9507, "submitting_session": 5, "job": 107, "singles": false, "lines": [line("T0"), line("T1")], "resolution": {}, "fills": [], "exported_fills": [] },
    ]));
    let (held, live, back) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)), Arc::new(AtomicBool::new(false)));
    let coord = Arc::new(std::sync::OnceLock::<Arc<(Mutex<Coord>, Condvar)>>::new());
    let drawn = Arc::new(Mutex::new(Vec::<String>::new())); // the block's words, each time it was drawn
    let mut ops = StubOps::base();
    {
        // Its first song is put on the list by and by, so the block is drawn again and again.
        let live = live.clone();
        ops.on_queue = Box::new(move |_| { let n = live.load(Ordering::SeqCst); Ok(vec![qitem(job(107), QueueState::WaitingForYou { pending: 1 + (n % 2) as u16, total: 2, can_resolve: true })]) });
    }
    {
        let (held, live, back) = (held.clone(), live.clone(), back.clone());
        ops.on_lines = Box::new(move |_, j| if j == job(107) {
            let n = live.fetch_add(1, Ordering::SeqCst);
            Ok(vec![row(0, if n % 2 == 0 { BatchLineProgress::Waiting } else { BatchLineProgress::Asked { album: album(60) } }), row(1, BatchLineProgress::Waiting)])
        } else {
            held.fetch_add(1, Ordering::SeqCst);
            if back.load(Ordering::SeqCst) { Ok(vec![row(0, BatchLineProgress::Done { album: album(51) })]) } else { Err(RequestError::Refused(Refusal::NotDealtWith)) }
        });
    }
    {
        let (coord, drawn) = (coord.clone(), drawn.clone());
        ops.on_view_cb = Box::new(move || if let Some(shared) = coord.get() { let notice = composed(&shared.0.lock().unwrap(), c).notice; drawn.lock().unwrap().push(notice); });
    }
    // The held list is read again after 2 s; a working list is looked at 10 ms after the last look.
    let worker = BatchWorker::new(Arc::new(ops), Duration::from_millis(10), Duration::from_secs(2), Duration::from_secs(2));
    assert!(coord.set(worker.shared.clone()).is_ok());
    worker.set_scope(Some(c), dir.clone());
    wait_until(|| held.load(Ordering::SeqCst) == 1 && worker.view(c).notice.contains(STILL), "held, and said so");
    let (seen, from) = (live.load(Ordering::SeqCst), drawn.lock().unwrap().len());
    wait_until(|| held.load(Ordering::SeqCst) == 2, "the held list read again");
    let looks = live.load(Ordering::SeqCst) - seen;
    assert!(looks >= 20, "the working list was looked at {looks} time(s) between two reads of the held one");
    let drawn = drawn.lock().unwrap()[from..].to_vec();
    assert!(drawn.len() >= 20 && drawn.iter().all(|n| *n == format!("{WORKING}\n{STILL}")), "{drawn:?}");
    back.store(true, Ordering::SeqCst);
    wait_until(|| worker.view(c).lines.len() == 3, "the held list's result");
    assert_eq!(worker.view(c).notice, format!("{WORKING}\nAnother import has finished."));
    assert_eq!(fills_made(&dir, c), ["Night Drive"], "filled once");
    drop(worker);
    let _ = std::fs::remove_dir_all(dir);
}

/// Item 3 (b): a list whose songs the block was showing has finished (its last read failing), or
/// is gone from the server (the next call failing too): what it showed before goes at once.
#[test]
fn c88_rows_of_a_list_that_finished_or_is_gone_do_not_stay() {
    for (gone, says) in [(false, STILL.to_owned()), (true, format!("{APP_UNAVAILABLE}\n{}", Refusal::JobNotFound.app_sentence()))] {
        let dir = temp_dir("c88-stale");
        let c = ctx(1, 5);
        let file = path(&dir, c);
        write(&file, json!([
            { "request": 9508, "submitting_session": 5, "job": 108, "singles": false, "lines": [line("S0")], "resolution": {}, "fills": [], "exported_fills": [] },
            { "request": 9509, "submitting_session": 5, "job": 109, "singles": false, "lines": [line("T0")], "resolution": {}, "fills": [], "exported_fills": [] },
        ]));
        let working = Arc::new(AtomicBool::new(true));
        let mut ops = StubOps::base();
        {
            let working = working.clone();
            ops.on_queue = Box::new(move |_| {
                let mut items = if working.load(Ordering::SeqCst) { vec![qitem(job(108), QueueState::BatchWorking { added: 0, total: 1 })] } else { vec![] };
                if !gone || working.load(Ordering::SeqCst) { items.push(qitem(job(109), QueueState::BatchQueued { total: 1 })); }
                Ok(items)
            });
        }
        ops.on_after = Box::new(move |_, j| if !gone { Ok(Progress::Done(Completed::Batch)) } else if j == job(108) { Err(RequestError::Refused(Refusal::JobNotFound)) } else { Err(RequestError::Transport(TransportError::Unreachable)) });
        {
            let working = working.clone();
            ops.on_lines = Box::new(move |_, _| if working.load(Ordering::SeqCst) { Ok(vec![row(0, BatchLineProgress::Waiting)]) } else { Err(RequestError::Wire(WireError::Status)) });
        }
        let worker = quick(ops);
        worker.set_scope(Some(c), dir.clone());
        wait_until(|| words(&worker.view(c)) == ["S0: Wren Hollow · Waiting"], "shown while worked through");
        working.store(false, Ordering::SeqCst);
        wait_until(|| worker.view(c).notice == says, &says);
        assert_eq!((words(&worker.view(c)), worker.view(c).job), (vec![], None), "gone: {gone}");
        drop(worker);
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// Item 4: a new import wakes the worker while a list is held, each as the last one ends. The held list is
/// read no sooner for it, so the thirty failed reads a give-up takes are thirty of its own waits.
#[test]
fn c88_waking_the_worker_does_not_hurry_a_held_lists_reads() {
    let dir = temp_dir("c88-wakes");
    let c = ctx(1, 5);
    let file = path(&dir, c);
    write(&file, json!([{ "request": 9510, "submitting_session": 5, "job": 110, "singles": false, "lines": [line("S0")], "resolution": {}, "fills": [], "exported_fills": [] }]));
    let (reads, others) = (Arc::new(Mutex::new(Vec::<Instant>::new())), Arc::new(AtomicU64::new(0)));
    let mut ops = StubOps::base();
    {
        let others = others.clone();
        ops.on_begin = Box::new(move |_, _, _| Ok(job(1000 + others.fetch_add(1, Ordering::SeqCst))));
    }
    {
        let reads = reads.clone();
        ops.on_lines = Box::new(move |_, j| if j == job(110) { reads.lock().unwrap().push(Instant::now()); Err(RequestError::Wire(WireError::Status)) } else { Ok(vec![row(0, BatchLineProgress::Done { album: album(52) })]) });
    }
    let worker = BatchWorker::new(Arc::new(ops), Duration::from_millis(10), Duration::from_millis(100), Duration::from_millis(400));
    worker.set_scope(Some(c), dir.clone());
    let enough = || reads.lock().unwrap().len() >= 5 && others.load(Ordering::SeqCst) >= 5;
    let deadline = Instant::now() + PATIENCE;
    while !enough() && Instant::now() < deadline {
        if !worker.active() { worker.submit(c, dir.clone(), vec![want("Wren Hollow", "Quick Album", "Quick", "")], false); }
        std::thread::sleep(Duration::from_millis(5));
    }
    let reads = reads.lock().unwrap().clone(); // (no guard held: a late read would keep the worker from ending)
    let gaps: Vec<_> = reads.windows(2).map(|w| w[1].duration_since(w[0])).collect();
    for (gap, wait) in gaps.iter().zip([100, 200].into_iter().chain(std::iter::repeat(400))) { assert!(*gap >= Duration::from_millis(wait - 2), "read again after {gap:?}, not {wait} ms: {gaps:?}"); }
    assert!(gaps.len() >= 4 && others.load(Ordering::SeqCst) >= 5, "imports sent meanwhile");
    drop(worker);
    let _ = std::fs::remove_dir_all(dir);
}

/// Item 3: a list saved by an old build (one object, not a list of them) ends without a result of
/// its own in the block. If it was held, the block is drawn again so "Still reading" goes.
#[test]
fn c88_still_reading_goes_when_an_old_builds_list_is_read() {
    let dir = temp_dir("c88-old-file");
    let c = ctx(1, 5);
    let file = path(&dir, c);
    write(&file, json!({ "request": 9511, "submitting_session": 5, "job": 111, "singles": false, "lines": [line("S0")], "resolution": {}, "fills": [], "exported_fills": [] }));
    let (reads, draws) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)));
    let mut ops = StubOps::base();
    {
        let reads = reads.clone();
        ops.on_lines = Box::new(move |_, _| if reads.fetch_add(1, Ordering::SeqCst) == 0 { Err(RequestError::Wire(WireError::Status)) } else { Ok(vec![row(0, BatchLineProgress::Done { album: album(53) })]) });
    }
    {
        let draws = draws.clone();
        ops.on_view_cb = Box::new(move || { draws.fetch_add(1, Ordering::SeqCst); });
    }
    let worker = BatchWorker::new(Arc::new(ops), Duration::from_millis(10), Duration::from_millis(300), Duration::from_millis(300));
    worker.set_scope(Some(c), dir.clone());
    wait_until(|| worker.view(c).notice == STILL && draws.load(Ordering::SeqCst) == 1, "held, said and drawn");
    wait_until(|| !file.exists() && worker.view(c) == View::default() && draws.load(Ordering::SeqCst) == 2, "read: nothing said, and drawn again");
    drop(worker);
    let _ = std::fs::remove_dir_all(dir);
}

/// C88 F1: three songs that always fail head a list, and the round that starts past them is cut short
/// (the sign-in's check lost for a moment, or Nexus not reached as an answer is sent). The next
/// round still starts past them, so the last song is looked up in it.
#[test]
fn c88_a_round_cut_short_keeps_its_place_in_the_list() {
    let mut all = Vec::new();
    for unreached in [false, true] {
        let dir = temp_dir("c88-cut-short");
        let c = ctx(1, 5);
        let file = path(&dir, c);
        write(&file, json!([{ "request": 9512, "submitting_session": 5, "job": 112, "singles": false,
            "lines": (0..5).map(|i| line(&format!("S{i}"))).collect::<Vec<_>>(), "resolution": {}, "fills": [], "exported_fills": [] }]));
        let (looked, sent) = (Arc::new(Mutex::new(Vec::<Vec<String>>::new())), Arc::new(Mutex::new(std::collections::HashSet::<u16>::new())));
        let (at_s3, entered) = mpsc::channel();
        let (release, go_on) = mpsc::channel::<()>();
        let go_on = Mutex::new(go_on);
        let mut ops = StubOps::base();
        {
            let looked = looked.clone();
            ops.on_queue = Box::new(move |_| { looked.lock().unwrap().push(Vec::new()); Ok(vec![qitem(job(112), QueueState::WaitingForYou { pending: 5, total: 5, can_resolve: true })]) });
        }
        {
            let sent = sent.clone();
            ops.on_lines = Box::new(move |_, _| Ok(rows_at(0, 5, &sent.lock().unwrap())));
        }
        {
            let looked = looked.clone();
            ops.on_lookup = Box::new(move |l, _| {
                looked.lock().unwrap().last_mut().unwrap().push(l.song.clone());
                if l.song == "S3" && !unreached { at_s3.send(()).unwrap(); let _ = go_on.lock().unwrap().recv_timeout(PATIENCE); }
                if ["S0", "S1", "S2"].contains(&l.song.as_str()) { Err("MusicBrainz's answer made no sense.".into()) } else { Ok(Some(mbid(105))) }
            });
        }
        let lost = AtomicBool::new(unreached);
        ops.on_resolve = Box::new(move |_, _, index, _| { if lost.swap(false, Ordering::SeqCst) { return Err(RequestError::Transport(TransportError::Unreachable)); } sent.lock().unwrap().insert(index); Ok(()) });
        let worker = quick(ops);
        worker.set_scope(Some(c), dir.clone());
        if !unreached {
            entered.recv_timeout(PATIENCE).expect("S3 looked up in the second round");
            worker.set_scope(None, dir.clone());
            release.send(()).unwrap();
            wait_until(|| !worker.shared.0.lock().unwrap().wake, "the round given up");
            worker.set_scope(Some(c), dir.clone());
        }
        wait_until(|| looked.lock().unwrap().iter().filter(|round| !round.is_empty()).count() >= 3, "a third round");
        wait_until(|| looked.lock().unwrap().iter().filter(|round| !round.is_empty()).nth(2).unwrap().len() >= 3, "looked up in it");
        let rounds: Vec<_> = looked.lock().unwrap().iter().filter(|round| !round.is_empty()).cloned().collect();
        all.push((unreached, rounds[0].join(" "), rounds[1].join(" "), rounds[2][0].clone()));
        drop(worker);
        let _ = std::fs::remove_dir_all(dir);
    }
    assert_eq!(all, [false, true].map(|unreached| (unreached, "S0 S1 S2".to_owned(), "S3".to_owned(), "S4".to_owned())));
}

/// C88 F2: what was kept of a list's failed last reads, and where its look-ups stopped, is its own
/// sign-in's. It stays while that sign-in's check is lost for a moment; a list of another server
/// with the same job number starts afresh.
#[test]
fn c88_another_sign_in_inherits_nothing_of_a_list_with_the_same_number() {
    let dir = temp_dir("c88-sign-ins");
    let a = ctx(1, 5);
    let b = Context { backend: BackendId::from_bytes([3; 16]), generation: 2, ..a };
    let list = |request: u64, job: u64, songs: u16| json!({ "request": request, "submitting_session": 5, "job": job, "singles": false,
        "lines": (0..songs).map(|i| line(&format!("S{i}"))).collect::<Vec<_>>(), "resolution": {}, "fills": [], "exported_fills": [] });
    for c in [a, b] { write(&path(&dir, c), json!([list(9513, 113, 1), list(9514, 114, 4)])); }
    let (queues, looked) = (Arc::new(AtomicU64::new(0)), Arc::new(Mutex::new(Vec::<String>::new())));
    let mut ops = StubOps::base();
    {
        let queues = queues.clone();
        // On A the second list is not at its turn yet; on B it is waiting for look-ups.
        ops.on_queue = Box::new(move |c| { queues.fetch_add(1, Ordering::SeqCst); Ok(vec![qitem(job(114), if c.same_session(a) { QueueState::BatchQueued { total: 4 } } else { QueueState::WaitingForYou { pending: 4, total: 4, can_resolve: true } })]) });
    }
    ops.on_lines = Box::new(|_, j| if j == job(114) { Ok(rows_at(0, 4, &Default::default())) } else { Err(RequestError::Wire(WireError::Status)) });
    {
        let looked = looked.clone();
        ops.on_lookup = Box::new(move |l, _| { looked.lock().unwrap().push(l.song.clone()); Err("MusicBrainz's answer made no sense.".into()) });
    }
    let worker = BatchWorker::new(Arc::new(ops), Duration::from_millis(10), Duration::from_secs(3600), Duration::from_secs(3600));
    let since = Instant::now().checked_sub(Duration::from_secs(3600)).unwrap();
    {
        let mut st = worker.shared.0.lock().unwrap();
        st.held.insert(job(113), Held { ctx: a, since, reads: 29, next: Instant::now() + Duration::from_secs(3600) });
        let mut saved = read_list(&path(&dir, a)).unwrap();
        saved[1].stopped_at = Some(2);
        record_list(&path(&dir, a), &saved).unwrap();
    }
    worker.set_scope(Some(a), dir.clone());
    wait_until(|| queues.load(Ordering::SeqCst) >= 1, "A's lists looked at");
    worker.set_scope(None, dir.clone());
    std::thread::sleep(Duration::from_millis(50));
    let before = queues.load(Ordering::SeqCst);
    worker.set_scope(Some(a), dir.clone());
    wait_until(|| queues.load(Ordering::SeqCst) >= before + 2, "and again");
    let kept = { let st = worker.shared.0.lock().unwrap(); (st.held.get(&job(113)).map(|h| (h.since, h.reads)), read_list(&path(&dir, a)).unwrap()[1].stopped_at) };
    assert_eq!(kept, (Some((since, 29)), Some(2)), "kept for the same sign-in");
    worker.set_scope(Some(b), dir.clone());
    wait_until(|| looked.lock().unwrap().len() >= 3, "B's songs looked up");
    assert_eq!(looked.lock().unwrap()[..3], ["S0", "S1", "S2"], "B's list from its first song");
    wait_until(|| worker.shared.0.lock().unwrap().held.get(&job(113)).is_some_and(|h| h.ctx.same_session(b) && h.reads == 1), "B's finished list read at once: its first failed read, so not given up");
    drop(worker);
    let _ = std::fs::remove_dir_all(dir);
}

/// C88 F4: once a list is known to have finished, what the block showed of it while it was worked
/// through is past, before its last read is asked for: that read can wait long for its turn.
#[test]
fn c88_a_finished_lists_rows_are_past_before_its_last_read() {
    let dir = temp_dir("c88-last-read");
    let c = ctx(1, 5);
    write(&path(&dir, c), json!([{ "request": 9515, "submitting_session": 5, "job": 115, "singles": false, "lines": [line("S0")], "resolution": {}, "fills": [], "exported_fills": [] }]));
    let working = Arc::new(AtomicBool::new(true));
    let coord = Arc::new(std::sync::OnceLock::<Arc<(Mutex<Coord>, Condvar)>>::new());
    let during = Arc::new(Mutex::new(Vec::<Vec<String>>::new())); // the block's rows as each last read is asked for
    let mut ops = StubOps::base();
    {
        let working = working.clone();
        ops.on_queue = Box::new(move |_| Ok(if working.load(Ordering::SeqCst) { vec![qitem(job(115), QueueState::BatchWorking { added: 0, total: 1 })] } else { vec![] }));
    }
    {
        let (working, coord, during) = (working.clone(), coord.clone(), during.clone());
        ops.on_lines = Box::new(move |_, _| {
            if working.load(Ordering::SeqCst) { return Ok(vec![row(0, BatchLineProgress::Waiting)]); }
            during.lock().unwrap().push(words(&composed(&coord.get().unwrap().0.lock().unwrap(), c)));
            Ok(vec![row(0, BatchLineProgress::Done { album: album(54) })])
        });
    }
    let ops = Arc::new(ops);
    let worker = BatchWorker::new(ops.clone(), Duration::from_millis(10), Duration::from_millis(20), Duration::from_millis(200));
    assert!(coord.set(worker.shared.clone()).is_ok());
    worker.set_scope(Some(c), dir.clone());
    wait_until(|| words(&worker.view(c)) == ["S0: Wren Hollow · Waiting"], "shown while worked through");
    working.store(false, Ordering::SeqCst);
    wait_until(|| words(&worker.view(c)) == ["S0: Wren Hollow · On the list"], "its result");
    // (A look at the queue from just before it finished can read its rows once more; not again.)
    let during = during.lock().unwrap().clone();
    assert_eq!(during.last(), Some(&vec![]), "{during:?}");
    assert_eq!(ops.soon.load(Ordering::SeqCst), 1, "drawn so a little later: not a flicker at every list's end");
    drop(worker);
    let _ = std::fs::remove_dir_all(dir);
}
