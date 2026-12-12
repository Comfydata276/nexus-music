// C85: three follow-ups from the read of C83b (12 Dec), each shown by a test that fails on
// a6437a4a. Uses the helpers of C83's and C83b's tests. Included into `batch::tests::c85`.

use serde_json::json;
use super::c83::{album, fill, line, row, words, write};
use super::c83b::fills_made;

fn quick(ops: StubOps) -> BatchWorker {
    BatchWorker::new(Arc::new(ops), Duration::from_millis(10), Duration::from_millis(20), Duration::from_millis(200))
}

/// Item 1: MusicBrainz answers one song's look-up with an error every time and the others
/// normally: the others are found in the first pass, and only that song ends "Look-up failed".
/// The failing song is tried once a pass, as before.
#[test]
fn c85_one_songs_look_up_error_does_not_stop_the_rest_of_its_list() {
    let dir = temp_dir("c85-one-line");
    let c = ctx(1, 5);
    let file = path(&dir, c);
    write(&file, json!([{ "request": 9401, "submitting_session": 5, "job": 90, "singles": false,
        "lines": (0..6).map(|i| line(&format!("S{i}"))).collect::<Vec<_>>(), "resolution": {}, "fills": [], "exported_fills": [] }]));
    let looked = Arc::new(Mutex::new(Vec::<String>::new()));
    let sent = Arc::new(Mutex::new(Vec::<u16>::new()));
    let mut ops = StubOps::base();
    // The server stops waiting once the third song has been looked up four times.
    let waiting = |looked: &Mutex<Vec<String>>| looked.lock().unwrap().iter().filter(|s| *s == "S2").count() < 4;
    {
        let looked = looked.clone();
        ops.on_queue = Box::new(move |_| Ok(if waiting(&looked) { vec![qitem(job(90), QueueState::WaitingForYou { pending: 6, total: 6, can_resolve: true })] } else { vec![] }));
    }
    {
        let (looked, sent) = (looked.clone(), sent.clone());
        ops.on_lines = Box::new(move |_, _| {
            let (waits, sent) = (waiting(&looked), sent.lock().unwrap());
            Ok((0..6).map(|i| row(i, if sent.contains(&i) { BatchLineProgress::Done { album: album(30 + u64::from(i)) } } else if waits { BatchLineProgress::NeedsResolution } else { BatchLineProgress::NotFound })).collect())
        });
    }
    {
        let looked = looked.clone();
        ops.on_lookup = Box::new(move |l, _| {
            looked.lock().unwrap().push(l.song.clone());
            if l.song == "S2" { Err("MusicBrainz answered with an error (500).".into()) } else { Ok(Some(mbid(30))) }
        });
    }
    {
        let sent = sent.clone();
        ops.on_resolve = Box::new(move |_, _, index, release| { assert!(release.is_some(), "{index} answered as no release"); sent.lock().unwrap().push(index); Ok(()) });
    }
    let worker = quick(ops);
    worker.set_scope(Some(c), dir.clone());
    wait_until(|| !file.exists() && !worker.active() && !worker.view(c).lines.is_empty(), "list ended");
    let reads = |i: u16| if i == 2 { "S2: Wren Hollow · Look-up failed".to_owned() } else { format!("S{i}: Wren Hollow · On the list") };
    assert_eq!(words(&worker.view(c)), (0..6).map(reads).collect::<Vec<_>>());
    assert_eq!(*looked.lock().unwrap(), ["S0", "S1", "S2", "S3", "S4", "S5", "S2", "S2", "S2"], "each found song once, in the first pass; the failing one once a pass");
    drop(worker);
    let _ = std::fs::remove_dir_all(dir);
}

/// Item 2: a finished list's last read failed once, then the laptop slept an hour (the clock the
/// give-up goes by counts sleep); the first read after it fails too, the Wi-Fi not yet back, and
/// the next succeeds. The list is not given up for the hour asleep: its songs and fill are kept.
#[test]
fn c85_an_hour_asleep_does_not_spend_the_half_hour_a_last_read_may_fail() {
    let dir = temp_dir("c85-slept");
    let c = ctx(1, 5);
    let file = path(&dir, c);
    write(&file, json!([{ "request": 9402, "submitting_session": 5, "job": 91, "singles": false,
        "lines": [line("S0")], "resolution": {}, "fills": [fill("S0", "Night Drive")], "exported_fills": [] }]));
    let reads = Arc::new(AtomicU64::new(0));
    let mut ops = StubOps::base();
    {
        let reads = reads.clone();
        ops.on_lines = Box::new(move |_, _| if reads.fetch_add(1, Ordering::SeqCst) == 0 { Err(RequestError::Transport(TransportError::Unreachable)) } else { Ok(vec![row(0, BatchLineProgress::Done { album: album(40) })]) });
    }
    let worker = quick(ops);
    worker.shared.0.lock().unwrap().held.insert(job(91), Held { ctx: c, since: Instant::now().checked_sub(Duration::from_secs(3600)).unwrap(), reads: 1, next: Instant::now() });
    worker.set_scope(Some(c), dir.clone());
    wait_until(|| !file.exists() && !worker.active() && !worker.view(c).lines.is_empty(), "list ended with its songs"); // the file goes just before the block shows
    assert_eq!(words(&worker.view(c)), ["S0: Wren Hollow · On the list"]);
    assert_eq!(fills_made(&dir, c), ["Night Drive"]);
    assert_eq!(reads.load(Ordering::SeqCst), 2);
    drop(worker);
    let _ = std::fs::remove_dir_all(dir);
}

/// Item 3 (a): a list that ends without its songs read says so, and what that means for its
/// playlist: none of its missing songs were handed on, or (some read while it was worked
/// through) some may be missing.
#[test]
fn c85_a_list_given_up_says_its_playlist_was_not_filled() {
    for (exported, says) in [
        (json!([]), "Couldn't read the result of importing “Night Drive”, so its missing songs weren't added. Import that playlist again."),
        (json!([0]), "Couldn't read the result of importing “Night Drive”, so some of its songs may still be missing. Import that playlist again."),
    ] {
        let dir = temp_dir("c85-unread");
        let c = ctx(1, 5);
        let file = path(&dir, c);
        write(&file, json!([{ "request": 9403, "submitting_session": 5, "job": 92, "singles": false,
            "lines": [line("S0"), line("S1")], "resolution": {}, "fills": [fill("S0", "Night Drive"), fill("S1", "Night Drive")], "exported_fills": exported }]));
        let mut ops = StubOps::base();
        // A refusal that is never retried: the list ends at once, as one given up does.
        ops.on_lines = Box::new(|_, _| Err(RequestError::Refused(Refusal::Malformed)));
        let worker = quick(ops);
        worker.set_scope(Some(c), dir.clone());
        wait_until(|| !file.exists() && !worker.active() && !worker.view(c).notice.is_empty(), "list ended");
        let view = worker.view(c);
        assert_eq!((view.notice, view.lines.len()), (format!("The request batch has finished.\n{says}"), 0));
        assert!(fills_made(&dir, c).is_empty());
        drop(worker);
        let _ = std::fs::remove_dir_all(dir);
    }
}

const STILL: &str = "Still reading an import's result. Nexus Music keeps trying.";

/// Item 3 (b): a finished list whose last read fails, beside one the server is visibly working
/// through: the block says both, not that Requests can't be reached. Once it is read, its
/// result is shown. Either way a working list is met: named so by the queue, or by its own answer.
#[test]
fn c85_a_held_list_beside_a_working_one_does_not_say_requests_cant_be_reached() {
    for in_queue in [true, false] {
        let dir = temp_dir("c85-held-beside");
        let c = ctx(1, 5);
        let file = path(&dir, c);
        write(&file, json!([
            { "request": 9404, "submitting_session": 5, "job": 93, "singles": false, "lines": [line("S0")], "resolution": {}, "fills": [fill("S0", "Night Drive")], "exported_fills": [] },
            { "request": 9405, "submitting_session": 5, "job": 94, "singles": false, "lines": [line("T0")], "resolution": {}, "fills": [], "exported_fills": [] },
        ]));
        let (reads, back) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicBool::new(false)));
        let mut ops = StubOps::base();
        ops.on_queue = Box::new(move |_| Ok(if in_queue { vec![qitem(job(94), QueueState::BatchWorking { added: 0, total: 1 })] } else { vec![] }));
        ops.on_after = Box::new(|_, j| Ok(if j == job(94) { Progress::Working } else { Progress::Done(Completed::Batch) }));
        {
            let (reads, back) = (reads.clone(), back.clone());
            ops.on_lines = Box::new(move |_, j| if j == job(94) { Ok(vec![row(0, BatchLineProgress::Waiting)]) } else {
                reads.fetch_add(1, Ordering::SeqCst);
                if back.load(Ordering::SeqCst) { Ok(vec![row(0, BatchLineProgress::Done { album: album(41) })]) } else { Err(RequestError::Refused(Refusal::NotDealtWith)) }
            });
        }
        let worker = quick(ops);
        worker.set_scope(Some(c), dir.clone());
        wait_until(|| reads.load(Ordering::SeqCst) >= 3, "the held list read three times");
        wait_until(|| worker.view(c).notice != WORKING, "the pass's words shown");
        let view = worker.view(c);
        assert_eq!((view.notice.as_str(), words(&view), view.job), (format!("{WORKING}\n{STILL}").as_str(), vec!["T0: Wren Hollow · Waiting".to_owned()], Some(job(94))), "in the queue: {in_queue}");
        back.store(true, Ordering::SeqCst);
        wait_until(|| worker.view(c).lines.len() == 2 && !worker.view(c).notice.contains(STILL), "the held list's result");
        let view = worker.view(c);
        assert_eq!((view.notice.as_str(), words(&view)), (format!("{WORKING}\nAnother import has finished.").as_str(), vec!["T0: Wren Hollow · Waiting".to_owned(), "S0: Wren Hollow · On the list".to_owned()]));
        assert_eq!(fills_made(&dir, c), ["Night Drive"], "filled once");
        drop(worker);
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// Item 3 (b): a held list by itself also reads so while the server answers the rest; "can't be
/// reached" is shown when it truly can't, and goes again when only the last read is failing.
#[test]
fn c85_requests_cant_be_reached_is_shown_only_when_no_read_succeeds() {
    let dir = temp_dir("c85-held-alone");
    let c = ctx(1, 5);
    let file = path(&dir, c);
    write(&file, json!([{ "request": 9406, "submitting_session": 5, "job": 95, "singles": false, "lines": [line("S0")], "resolution": {}, "fills": [], "exported_fills": [] }]));
    let down = Arc::new(AtomicBool::new(false));
    let mut ops = StubOps::base();
    {
        let down = down.clone();
        ops.on_queue = Box::new(move |_| if down.load(Ordering::SeqCst) { Err(RequestError::Transport(TransportError::Unreachable)) } else { Ok(vec![]) });
    }
    ops.on_lines = Box::new(|_, _| Err(RequestError::Wire(WireError::Status)));
    let worker = quick(ops);
    worker.set_scope(Some(c), dir.clone());
    for (is_down, reads) in [(false, STILL), (true, APP_UNAVAILABLE), (false, STILL)] {
        down.store(is_down, Ordering::SeqCst);
        wait_until(|| worker.view(c).notice == reads, reads);
    }
    drop(worker);
    let _ = std::fs::remove_dir_all(dir);
}
