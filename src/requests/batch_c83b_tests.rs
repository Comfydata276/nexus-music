// C83b: the "should know" items a reader found in C83 (12 Dec), each shown by a test that fails
// on 29b10766. Uses the helpers of C83's tests. Included into `batch::tests::c83b`.

use serde_json::json;
use super::c83::{album, fill, line, row, words, write};

fn fills_made(dir: &Path, c: Context) -> Vec<String> {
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
    wait_until(|| read_list(&file).is_ok_and(|l| l.len() == 1) && worker.view(c).notice.starts_with(APP_UNAVAILABLE), "list 60 ended as 61's last read failed");
    assert_eq!(words(&worker.view(c)), ["S0: Wren Hollow · On the list"], "shown once, by its result");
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
    wait_until(|| !file.exists() && !worker.active(), "list ended");
    assert_eq!(words(&worker.view(c)), ["S0: Wren Hollow · On the list"]);
    assert_eq!(fills_made(&dir, c), ["Night Drive"]);
    assert_eq!(reads.load(Ordering::SeqCst), 2, "read once more, no more");
    drop(worker);
    let _ = std::fs::remove_dir_all(dir);
}

/// Item 2: a last read that has failed for half an hour is given up, as before: the list ends
/// with its notice and nothing more; one failing for less is kept (above).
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
    worker.shared.0.lock().unwrap().held.insert(job(65), half_an_hour_ago);
    worker.set_scope(Some(c), dir.clone());
    wait_until(|| !file.exists() && !worker.active(), "given up");
    let view = worker.view(c);
    assert_eq!((view.notice.as_str(), view.lines.len()), ("The request batch has finished.", 0));
    assert!(worker.shared.0.lock().unwrap().held.is_empty(), "nothing kept of it");
    drop(worker);
    let _ = std::fs::remove_dir_all(dir);
}
