// C83b: the "should know" items a reader found in C83 (12 Dec), each shown by a test that fails
// on 29b10766. Uses the helpers of C83's tests. Included into `batch::tests::c83b`.

use serde_json::json;
use super::c83::{album, fill, line, row, words, write};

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
