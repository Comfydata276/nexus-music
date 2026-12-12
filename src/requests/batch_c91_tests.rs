use super::c83::{album, fill, line, row, write};
use serde_json::json;

fn start(ops: StubOps) -> BatchWorker {
    BatchWorker::new(Arc::new(ops), Duration::from_secs(60), Duration::from_secs(60), Duration::from_secs(60))
}

#[test]
fn c91_unseen_imports_survive_offline_restart_and_a_stale_ack() {
    let dir = temp_dir("results");
    let c = ctx(1, 5);
    let file = path(&dir, c);
    let work = json!([
        {"request":1,"submitting_session":5,"job":1,"singles":false,"lines":[line("Dawn")],"resolution":{},"fills":[fill("Dawn","Clouds")]},
        {"request":2,"submitting_session":5,"job":2,"singles":false,"lines":[line("Dusk")],"resolution":{},"fills":[fill("Dusk","Rain")]}
    ]);
    write(&file, work.clone());
    let mut ops = StubOps::base();
    ops.on_lines = Box::new(|_, j| if j == job(1) { Ok(vec![row(0, BatchLineProgress::Done { album: album(4) })]) }
        else { Err(RequestError::Refused(Refusal::JobNotFound)) });
    let worker = start(ops);
    worker.set_scope(Some(c), dir.clone());
    wait_until(|| worker.shown(c).1.len() == 2, "both results");
    let both = worker.view(c);
    assert!(both.notice.contains("Rain") && both.lines[0].title == "Dawn");
    worker.seen(c, &View::default());
    worker.set_scope(None, dir.clone());
    wait_until(|| worker.view(c) == View::default(), "hidden offline");
    worker.set_scope(Some(c), dir.clone());
    wait_until(|| worker.view(c) == both, "back from offline");
    drop(worker);

    // A kill after the result is safe but before retirement must not replay the work.
    write(&file, work);
    let mut ops = StubOps::base();
    ops.on_queue = Box::new(|_| panic!("read completed work again"));
    let worker = start(ops);
    worker.set_scope(Some(c), dir.clone());
    wait_until(|| worker.view(c) == both && !file.exists(), "restart");
    assert_eq!(worker.view(ctx(1, 6)), View::default());
    assert_eq!(worker.view(ctx(2, 5)), View::default());
    worker.seen(c, &both);
    drop(worker);
    let worker = start(StubOps::base());
    worker.set_scope(Some(c), dir.clone());
    worker.submit(c, dir.clone(), vec![want("Finch", "Light", "Morning", "")], false);
    wait_until(|| worker.view(c).notice.contains("finished") && !worker.active(), "new finish");
    assert!(!worker.view(c).notice.contains("Rain"));
    assert!(worker.view(c).lines.is_empty());
    drop(worker);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn c91_one_damaged_notice_does_not_stop_another_import() {
    let dir = temp_dir("one-bad-result");
    let c = ctx(1, 5);
    let file = path(&dir, c);
    let folder = results(&file, c);
    std::fs::create_dir(&folder).unwrap();
    let broken = result_file(&folder, job(7));
    std::fs::write(&broken, "{").unwrap();
    write(&file, json!([{"request":4,"submitting_session":5,"job":4,"singles":false,"lines":[line("Sun")],"resolution":{}}]));
    let worker = start(StubOps::base());
    worker.set_scope(Some(c), dir.clone());
    wait_until(|| !worker.view(c).notice.is_empty(), "a notice");
    assert!(worker.view(c).notice.contains("Couldn't read"));
    assert!(!file.exists() || worker.active() || worker.shared.0.lock().unwrap().view.is_none(), "import stopped by unrelated result");
    wait_until(|| worker.view(c).notice.contains("finished"), "other import");
    worker.seen(c, &worker.view(c));
    drop(worker);
    assert_eq!(std::fs::read_to_string(broken).unwrap(), "{");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn c91_a_song_not_reached_before_the_server_closed_it_is_neither_away_nor_failed() {
    let dir = temp_dir("missed-here");
    let c = ctx(1, 5);
    let file = path(&dir, c);
    write(&file, json!([{"request":3,"submitting_session":5,"job":3,"singles":false,"lines":[line("North"),line("West")],"resolution":{}}]));
    let mut ops = StubOps::base();
    let tried = Arc::new(AtomicU64::new(0));
    let count = tried.clone();
    ops.on_after = Box::new(move |_, _| Ok(if count.load(Ordering::SeqCst) == 0 { Progress::Working } else { Progress::Done(Completed::Batch) }));
    let count = tried.clone();
    ops.on_lines = Box::new(move |_, _| Ok((0..2).map(|i| row(i, if count.load(Ordering::SeqCst) == 0 { BatchLineProgress::NeedsResolution } else { BatchLineProgress::NotFound })).collect()));
    let count = tried.clone();
    ops.on_lookup = Box::new(move |_, _| { count.fetch_add(1, Ordering::SeqCst); Err("MusicBrainz answered with an error (503).".into()) });
    let worker = BatchWorker::new(Arc::new(ops), Duration::from_millis(10), Duration::from_secs(1), Duration::from_secs(1));
    worker.set_scope(Some(c), dir.clone());
    wait_until(|| worker.view(c).notice.contains("finished"), "ended");
    assert_eq!(tried.load(Ordering::SeqCst), 1);
    assert_eq!(super::c83::words(&worker.view(c)), ["North: Wren Hollow · Look-up failed", "West: Wren Hollow · Look-up didn't finish in time"]);
    assert!(worker.view(c).notice.contains("still missing"));
    drop(worker);
    std::fs::remove_dir_all(dir).unwrap();
}
