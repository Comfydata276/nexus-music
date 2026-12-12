// C90: a call that never left the PC (no place came free in core's 15 s) is "not asked yet": no failed
// read, no "can't be reached", no send spent. Included into `batch::tests::c90`.

use serde_json::json;
use super::c83::{album, fill, line, row, words, write};
use super::c83b::fills_made;

const STILL: &str = "Still reading an import's result. Nexus Music keeps trying.";
const BATCH: Progress = Progress::Done(Completed::Batch);

/// What the Windows transport gives for such a call: "not reached", and the caller's thread marked.
fn never_sent<T>() -> Result<T, RequestError> {
    crate::app_nexus_calls::UNSENT.set(true);
    Err(RequestError::Transport(TransportError::Unreachable))
}
fn one_list(request: u64, job: u64, songs: &[&str], playlist: &str) -> serde_json::Value {
    json!({ "request": request, "submitting_session": 5, "job": job, "singles": false, "lines": songs.iter().map(|s| line(s)).collect::<Vec<_>>(),
        "resolution": {}, "fills": songs.iter().map(|s| fill(s, playlist)).collect::<Vec<_>>(), "exported_fills": [] })
}
fn done_rows(songs: u16) -> Vec<BatchLineView> { (0..songs).map(|i| row(i, BatchLineProgress::Done { album: album(200 + u64::from(i)) })).collect() }

/// The worker, and the block's notice each time it was drawn.
type Drawn = Arc<Mutex<Vec<String>>>;
fn start(mut ops: StubOps, c: Context, active: u64, error: u64) -> (BatchWorker, Drawn) {
    let coord = Arc::new(std::sync::OnceLock::<Arc<(Mutex<Coord>, Condvar)>>::new());
    let drawn = Drawn::default();
    {
        let (coord, drawn) = (coord.clone(), drawn.clone());
        ops.on_view_cb = Box::new(move || if let Some(shared) = coord.get() { let notice = composed(&shared.0.lock().unwrap(), c).notice; drawn.lock().unwrap().push(notice); });
    }
    let worker = BatchWorker::new(Arc::new(ops), Duration::from_millis(active), Duration::from_millis(error), Duration::from_millis(error));
    assert!(coord.set(worker.shared.clone()).is_ok());
    (worker, drawn)
}
fn never_said_unreached(drawn: &Drawn) {
    let drawn = drawn.lock().unwrap().clone();
    assert!(drawn.iter().all(|notice| !notice.contains(APP_UNAVAILABLE)), "{drawn:?}");
}

/// A finished list's last read fails once (the server answered with an error), and then gets no place
/// forty times over: still one failed read, not given up, asked again at the ordinary pace (neither
/// after the held list's wait nor at once), and its result is shown and filled once when it comes. The
/// same with no failed read (the first that does fail then counts as one, and its time starts there),
/// and with thirty over an hour: it is no thirty-first that gives the list up.
#[test]
fn c90_a_last_read_that_never_had_room_is_not_a_failed_one() {
    for failed in [1, 0, 30] {
        let failed_first = failed == 1;
        let dir = temp_dir("c90-last-read");
        let c = ctx(1, 5);
        let file = path(&dir, c);
        write(&file, json!([one_list(9601, 201, &["S0"], "Night Drive")]));
        let reads = Arc::new(Mutex::new(Vec::<Instant>::new()));
        let mut ops = StubOps::base();
        {
            let reads = reads.clone();
            ops.on_lines = Box::new(move |_, _| {
                let n = { let mut reads = reads.lock().unwrap(); reads.push(Instant::now()); reads.len() };
                if n == if failed_first { 1 } else if failed == 0 { 42 } else { 0 } { Err(RequestError::Wire(WireError::Status)) } else if n <= 41 { never_sent() } else { Ok(done_rows(1)) }
            });
        }
        let (worker, drawn) = start(ops, c, 20, 300);
        let since = Instant::now().checked_sub(Duration::from_secs(3600)).unwrap();
        if failed == 30 { worker.shared.0.lock().unwrap().held.insert(job(201), Held { ctx: c, since, reads: 30, next: Instant::now() }); }
        worker.set_scope(Some(c), dir.clone());
        wait_until(|| reads.lock().unwrap().len() >= 10 || !file.exists(), "asked again and again");
        let held = worker.shared.0.lock().unwrap().held.get(&job(201)).map(|h| h.reads);
        assert_eq!(held, Some(failed), "failed reads counted");
        assert_eq!(worker.view(c).notice, STILL);
        if failed == 0 {
            let count = || worker.shared.0.lock().unwrap().held.get(&job(201)).map(|h| (h.reads, h.since));
            wait_until(|| count().is_some_and(|(n, _)| n > 0), "a read that did fail");
            assert!(count().is_some_and(|(n, since)| n == 1 && since >= reads.lock().unwrap()[41]), "the first, counted from now");
        }
        wait_until(|| !file.exists() && words(&worker.view(c)) == ["S0: Wren Hollow · On the list"], "its result");
        assert_eq!(fills_made(&dir, c), ["Night Drive"], "filled once");
        never_said_unreached(&drawn);
        let reads = reads.lock().unwrap().clone();
        let gaps: Vec<_> = reads.windows(2).map(|w| w[1].duration_since(w[0])).skip(usize::from(failed_first)).collect();
        assert_eq!(reads.len(), 42 + usize::from(failed == 0));
        assert!(gaps.iter().all(|gap| *gap >= Duration::from_millis(19)), "no faster than a pass: {gaps:?}");
        assert!(gaps.iter().filter(|gap| **gap < Duration::from_millis(290)).count() >= 35, "and no slower for being held: {gaps:?}");
        drop(worker);
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// An answer that gets no place four times over: its sends stay unspent, the list beside it is served
/// in the same pass, and once there is a place it goes out, once, with no new look-up.
#[test]
fn c90_an_answer_that_never_had_room_spends_no_send() {
    let dir = temp_dir("c90-answer");
    let c = ctx(1, 5);
    let file = path(&dir, c);
    write(&file, json!([one_list(9602, 202, &["S0"], "Night Drive"), one_list(9603, 203, &["T0"], "Porch")]));
    let trace = Arc::new(Mutex::new(Vec::<String>::new()));
    let (answered, saved) = (Arc::new(AtomicBool::new(false)), Arc::new(Mutex::new(Vec::<Option<u64>>::new()))); // the sends on disk as each pass begins
    let mut ops = StubOps::base();
    {
        let (trace, answered, saved, file) = (trace.clone(), answered.clone(), saved.clone(), file.clone());
        ops.on_queue = Box::new(move |_| {
            trace.lock().unwrap().push("pass".into());
            let disk: serde_json::Value = std::fs::read(&file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
            saved.lock().unwrap().push(disk.pointer("/0/resolution/0/Ready/sends").and_then(|n| n.as_u64()));
            Ok(if answered.load(Ordering::SeqCst) { vec![] } else { vec![qitem(job(202), QueueState::WaitingForYou { pending: 1, total: 1, can_resolve: true })] })
        });
    }
    {
        let answered = answered.clone();
        ops.on_lines = Box::new(move |_, j| Ok(if j == job(202) && !answered.load(Ordering::SeqCst) { vec![row(0, BatchLineProgress::NeedsResolution)] } else { done_rows(1) }));
    }
    { let trace = trace.clone(); ops.on_lookup = Box::new(move |_, _| { trace.lock().unwrap().push("look-up".into()); Ok(Some(mbid(7))) }); }
    { let trace = trace.clone(); ops.on_after = Box::new(move |_, j| { if j == job(203) { trace.lock().unwrap().push("the other list".into()); } Ok(BATCH) }); }
    {
        let (trace, tries) = (trace.clone(), AtomicU64::new(0));
        ops.on_resolve = Box::new(move |_, _, _, release| {
            assert_eq!(release, Some(mbid(7)));
            trace.lock().unwrap().push("answer".into());
            if tries.fetch_add(1, Ordering::SeqCst) < 4 { never_sent() } else { answered.store(true, Ordering::SeqCst); Ok(()) }
        });
    }
    let (worker, drawn) = start(ops, c, 20, 40);
    worker.set_scope(Some(c), dir.clone());
    wait_until(|| trace.lock().unwrap().iter().filter(|t| *t == "pass").count() >= 8 || !file.exists(), "the passes");
    let trace = trace.lock().unwrap().clone();
    assert_eq!(trace[..10], ["pass", "look-up", "answer", "the other list", "pass", "answer", "pass", "answer", "pass", "answer"].map(String::from));
    assert_eq!(trace.iter().filter(|t| *t == "answer").count(), 5, "and no more once it went: {trace:?}");
    assert_eq!(saved.lock().unwrap()[1..5], [Some(0); 4], "no send spent");
    wait_until(|| !file.exists() && worker.view(c).lines.len() == 2, "both lists ended");
    assert_eq!(words(&worker.view(c)), ["T0: Wren Hollow · On the list", "S0: Wren Hollow · On the list"]);
    never_said_unreached(&drawn);
    drop(worker);
    let _ = std::fs::remove_dir_all(dir);
}

/// The call that asks for a list's progress or for its live rows gets no place for a while: the block
/// never says "can't be reached", what it showed of the list stays, and the list after it is served in
/// the same pass.
#[test]
fn c90_a_call_that_never_had_room_is_not_said_as_unreached_and_the_next_list_is_served() {
    for full in ["progress", "rows"] {
        let dir = temp_dir("c90-calls");
        let c = ctx(1, 5);
        let file = path(&dir, c);
        write(&file, json!([one_list(9604, 204, &["S0"], "Night Drive")]));
        // 0: S's list is worked through. 1: no room for it, and T's list, imported since, is over. 2: both are over.
        let (stage, passes) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)));
        let mut ops = StubOps::base();
        ops.on_begin = Box::new(|_, _, _| Ok(job(205)));
        {
            let (stage, passes) = (stage.clone(), passes.clone());
            ops.on_queue = Box::new(move |_| {
                passes.fetch_add(1, Ordering::SeqCst);
                let working = || vec![qitem(job(204), QueueState::BatchWorking { added: 0, total: 1 })];
                match (stage.load(Ordering::SeqCst), full) { (1, "progress") | (2, _) => Ok(vec![]), _ => Ok(working()) }
            });
        }
        {
            let stage = stage.clone();
            ops.on_after = Box::new(move |_, j| match (stage.load(Ordering::SeqCst), j == job(204)) { (1, true) if full == "progress" => never_sent(), (1, true) => Ok(Progress::Working), _ => Ok(BATCH) });
        }
        {
            let stage = stage.clone();
            ops.on_lines = Box::new(move |_, j| match (stage.load(Ordering::SeqCst), j == job(204)) { (1, true) if full == "rows" => never_sent(), (0 | 1, true) => Ok(vec![row(0, BatchLineProgress::Waiting)]), _ => Ok(done_rows(1)) });
        }
        let (worker, drawn) = start(ops, c, 20, 40);
        worker.set_scope(Some(c), dir.clone());
        wait_until(|| words(&worker.view(c)) == ["S0: Wren Hollow · Waiting"], "shown while worked through");
        stage.store(1, Ordering::SeqCst);
        worker.submit(c, dir.clone(), vec![want("Wren Hollow", "T0 Album", "T0", "")], false);
        wait_until(|| worker.view(c).lines.len() == 2, &format!("{full}: T's list served"));
        let from = passes.load(Ordering::SeqCst);
        wait_until(|| passes.load(Ordering::SeqCst) >= from + 5, "and on");
        let view = worker.view(c);
        assert_eq!((view.notice.as_str(), words(&view)), (format!("{WORKING}\nAnother import has finished.").as_str(), vec!["S0: Wren Hollow · Waiting".to_owned(), "T0: Wren Hollow · On the list".to_owned()]), "{full}");
        stage.store(2, Ordering::SeqCst);
        wait_until(|| !file.exists() && words(&worker.view(c)).iter().all(|w| w.ends_with("On the list")), "both lists ended");
        assert_eq!(fills_made(&dir, c), ["Night Drive"], "filled once");
        never_said_unreached(&drawn);
        drop(worker);
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// A new import that gets no place: nothing says "can't be reached", it is asked for again no more
/// than once a pass though other lists are served, and begun once.
#[test]
fn c90_an_import_that_never_had_room_is_begun_later_without_a_word() {
    let dir = temp_dir("c90-begin");
    let c = ctx(1, 5);
    let file = path(&dir, c);
    let begins = Arc::new(Mutex::new(Vec::<Instant>::new()));
    let mut ops = StubOps::base();
    {
        let begins = begins.clone();
        ops.on_begin = Box::new(move |_, _, _| { let n = { let mut begins = begins.lock().unwrap(); begins.push(Instant::now()); begins.len() }; if n <= 4 { never_sent() } else { Ok(job(206)) } });
    }
    ops.on_lines = Box::new(|_, _| Ok(done_rows(1)));
    let (worker, drawn) = start(ops, c, 20, 40);
    worker.set_scope(Some(c), dir.clone());
    worker.submit(c, dir.clone(), vec![want("Wren Hollow", "S0 Album", "S0", "")], false);
    wait_until(|| !file.exists() && words(&worker.view(c)) == ["S0: Wren Hollow · On the list"], "begun, and over");
    never_said_unreached(&drawn);
    let begins = begins.lock().unwrap().clone();
    assert_eq!(begins.len(), 5);
    assert!(begins.windows(2).all(|w| w[1].duration_since(w[0]) >= Duration::from_millis(19)), "once a pass");
    drop(worker);
    let _ = std::fs::remove_dir_all(dir);
}

/// The queue's own call gets no place: nothing is asked of any list, for only its answer gives their
/// order, and what the block shows stays, the words of a real failure before it too. It is asked again
/// the next pass, and once answered the list that waits for this PC's answers goes first.
#[test]
fn c90_a_queue_look_that_never_had_room_ends_the_pass_quietly() {
    for outage in [false, true] {
        let dir = temp_dir("c90-queue");
        let c = ctx(1, 5);
        let file = path(&dir, c);
        write(&file, json!([one_list(9605, 207, &["S0"], "Night Drive"), one_list(9606, 208, &["T0"], "Porch")]));
        let (trace, looks) = (Arc::new(Mutex::new(Vec::<String>::new())), Arc::new(Mutex::new(Vec::<Instant>::new())));
        let mut ops = StubOps::base();
        {
            let (trace, looks) = (trace.clone(), looks.clone());
            ops.on_queue = Box::new(move |_| {
                trace.lock().unwrap().push("queue".into());
                looks.lock().unwrap().push(Instant::now());
                match looks.lock().unwrap().len() {
                    1 => Ok(vec![qitem(job(207), QueueState::BatchWorking { added: 0, total: 1 }), qitem(job(208), QueueState::BatchQueued { total: 1 })]),
                    2 if outage => Err(RequestError::Transport(TransportError::Unreachable)),
                    2..=9 => never_sent(),
                    _ => Ok(vec![qitem(job(208), QueueState::WaitingForYou { pending: 1, total: 1, can_resolve: true })]),
                }
            });
        }
        { let trace = trace.clone(); ops.on_after = Box::new(move |_, j| { trace.lock().unwrap().push(format!("progress {}", j.0)); Ok(BATCH) }); }
        {
            let (trace, looks) = (trace.clone(), looks.clone());
            ops.on_lines = Box::new(move |_, j| {
                trace.lock().unwrap().push(format!("rows {}", j.0));
                Ok(if looks.lock().unwrap().len() == 1 { vec![row(0, BatchLineProgress::Waiting)] } else { done_rows(1) })
            });
        }
        let (worker, drawn) = start(ops, c, 20, 40);
        worker.set_scope(Some(c), dir.clone());
        wait_until(|| looks.lock().unwrap().len() >= 8, "asked again and again");
        let view = worker.view(c);
        assert_eq!((view.notice.as_str(), words(&view)), (if outage { APP_UNAVAILABLE } else { WORKING }, vec!["S0: Wren Hollow · Waiting".to_owned()]), "outage {outage}");
        wait_until(|| looks.lock().unwrap().len() >= 12 || !file.exists(), "a place");
        let trace = trace.lock().unwrap().clone();
        let mut wanted = vec!["queue", "rows 207"];
        wanted.extend(["queue"; 9]);
        wanted.extend(["rows 208", "progress 207", "rows 207"]);
        assert_eq!(trace[..14], wanted[..], "nothing but the queue without its answer, then the list that waits for this PC");
        let looks = looks.lock().unwrap().clone();
        assert!(looks.windows(2).all(|w| w[1].duration_since(w[0]) >= Duration::from_millis(19)), "once a pass");
        assert_eq!(worker.view(c).notice.contains(APP_UNAVAILABLE), false, "the words go with the first answer");
        if !outage { never_said_unreached(&drawn); }
        drop(worker);
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// Two imports to begin, one really not answered and one that got no place, in either order: the block
/// says "can't be reached", and they are asked for again after the failure's wait.
#[test]
fn c90_a_begin_with_no_room_hides_no_real_failure_beside_it() {
    for real in [0, 1] {
        let dir = temp_dir("c90-begins");
        let c = ctx(1, 5);
        let mut lists = json!([one_list(9607, 0, &["S0"], "Night Drive"), one_list(9608, 0, &["T0"], "Porch")]);
        for list in lists.as_array_mut().unwrap() { list["job"] = serde_json::Value::Null; }
        write(&path(&dir, c), lists);
        let begins = Arc::new(Mutex::new(Vec::<Instant>::new()));
        let mut ops = StubOps::base();
        {
            let begins = begins.clone();
            ops.on_begin = Box::new(move |_, _, _| {
                let n = { let mut begins = begins.lock().unwrap(); begins.push(Instant::now()); begins.len() - 1 };
                if n % 2 == real { Err(RequestError::Transport(TransportError::Unreachable)) } else { never_sent() }
            });
        }
        let (worker, _) = start(ops, c, 20, 200);
        worker.set_scope(Some(c), dir.clone());
        wait_until(|| begins.lock().unwrap().len() >= 4, "both asked for again");
        assert_eq!(worker.view(c).notice, APP_UNAVAILABLE, "the failure is number {real}");
        let begins = begins.lock().unwrap().clone();
        assert!(begins[2].duration_since(begins[1]) >= Duration::from_millis(190), "after the failure's wait");
        drop(worker);
        let _ = std::fs::remove_dir_all(dir);
    }
}
