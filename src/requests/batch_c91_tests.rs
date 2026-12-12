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
    // A second damaged file still has the work to recover it from.
    std::fs::write(result_file(&folder, job(4)), "bad").unwrap();
    write(&file, json!([{"request":4,"submitting_session":5,"job":4,"singles":false,"lines":[line("Sun")],"resolution":{}}]));
    let worker = start(StubOps::base());
    worker.set_scope(Some(c), dir.clone());
    wait_until(|| !worker.view(c).notice.is_empty(), "a notice");
    assert!(worker.view(c).notice.contains("Couldn't read"));
    assert!(!file.exists() || worker.active() || worker.shared.0.lock().unwrap().view.is_none(), "import stopped by unrelated result");
    wait_until(|| worker.view(c).notice.contains("finished"), "other import");
    assert_eq!(std::fs::read_to_string(&broken).unwrap(), "{", "keep until seen");
    assert_eq!(worker.shown(c).1, [job(4)]);
    assert!(std::fs::read_dir(&folder).unwrap().any(|f| std::fs::read_to_string(f.unwrap().path()).unwrap() == "bad"));
    worker.seen(c, &worker.view(c));
    drop(worker);
    assert!(unseen(&folder).unwrap().is_empty(), "no warning on restart");
    assert!(!broken.exists());
    let aside = std::fs::read_dir(&folder).unwrap().map(|f| f.unwrap().path())
        .find(|f| f.file_name().unwrap().to_string_lossy().starts_with("7.damaged-")).unwrap();
    assert_eq!(std::fs::read_to_string(aside).unwrap(), "{");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn c91_a_song_not_reached_before_the_server_closed_it_is_neither_away_nor_failed() {
    let dir = temp_dir("missed-here");
    let c = ctx(1, 5);
    let file = path(&dir, c);
    write(&file, json!([{"request":3,"submitting_session":5,"job":3,"singles":false,"lines":[line("North"),line("West"),line("South")],"resolution":{"2":"Started"},"stopped_at":2}]));
    let mut ops = StubOps::base();
    let tried = Arc::new(AtomicU64::new(0));
    let count = tried.clone();
    ops.on_after = Box::new(move |_, _| Ok(if count.load(Ordering::SeqCst) == 0 { Progress::Working } else { Progress::Done(Completed::Batch) }));
    let count = tried.clone();
    ops.on_lines = Box::new(move |_, _| Ok((0..3).map(|i| row(i, if count.load(Ordering::SeqCst) == 0 { BatchLineProgress::NeedsResolution } else { BatchLineProgress::NotFound })).collect()));
    let count = tried.clone();
    ops.on_lookup = Box::new(move |_, _| { count.fetch_add(1, Ordering::SeqCst); Err("MusicBrainz answered with an error (503).".into()) });
    let worker = BatchWorker::new(Arc::new(ops), Duration::from_millis(10), Duration::from_secs(1), Duration::from_secs(1));
    worker.set_scope(Some(c), dir.clone());
    wait_until(|| worker.view(c).notice.contains("finished"), "ended");
    assert_eq!(tried.load(Ordering::SeqCst), 1);
    assert_eq!(super::c83::words(&worker.view(c)), ["North: Wren Hollow · Look-up failed", "West: Wren Hollow · Look-up didn't finish in time",
        "South: Wren Hollow · Look-up didn't finish in time"]);
    assert!(worker.view(c).notice.contains("still missing"));
    drop(worker);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn c91_cursor_rotates_lookups_without_putting_ready_sends_behind_them() {
    let dir = temp_dir("ready-before-rotation");
    let c = ctx(1,5);
    let file = path(&dir,c);
    write(&file, json!([{"request":8,"submitting_session":5,"job":8,"singles":false,
        "lines":[line("A"),line("B")],"stopped_at":0,
        "resolution":{"0":{"Ready":{"release":null,"sends":0}}}}]));
    let mut ops = StubOps::base();
    ops.on_after = Box::new(|_,_| Ok(Progress::Working));
    ops.on_lines = Box::new(|_,_| Ok((0..2).map(|i| row(i, BatchLineProgress::NeedsResolution)).collect()));
    let (tx,rx) = mpsc::channel();
    let looked = tx.clone();
    ops.on_lookup = Box::new(move |_,_| { looked.send("lookup").unwrap(); Ok(None) });
    ops.on_resolve = Box::new(move |_,_,i,_| { if i == 0 { tx.send("answer").unwrap(); } Ok(()) });
    let worker = start(ops);
    worker.set_scope(Some(c),dir.clone());
    assert_eq!(rx.recv_timeout(PATIENCE).unwrap(),"answer");
    drop(worker);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn c91_restart_in_a_failing_list_gives_the_next_song_a_turn() {
    for interrupt in [false, true] {
        let dir = temp_dir("cursor");
        let c = ctx(1, 5);
        let file = path(&dir, c);
        write(&file, json!([{"request":6,"submitting_session":5,"job":6,"singles":false,
            "lines":[line("A"),line("B"),line("C"),line("D")],"resolution":{}}]));
        let looked = Arc::new(Mutex::new(Vec::new()));
        let snap = dir.join("during-first-lookup");
        let launch = || {
            let mut ops = StubOps::base();
            ops.on_after = Box::new(|_, _| Ok(Progress::Working));
            ops.on_lines = Box::new(|_, _| Ok((0..4).map(|i| row(i, BatchLineProgress::NeedsResolution)).collect()));
            let looked = looked.clone();
            let (file, snap) = (file.clone(), snap.clone());
            ops.on_lookup = Box::new(move |l, _| {
                looked.lock().unwrap().push(l.song.clone());
                if interrupt && !snap.exists() { std::fs::copy(&file, &snap).unwrap(); }
                Err("MusicBrainz's answer made no sense.".into())
            });
            let worker = start(ops);
            worker.set_scope(Some(c), dir.clone());
            worker
        };
        let worker = launch();
        let count = 3;
        wait_until(|| looked.lock().unwrap().len() >= count, "first lookup round");
        drop(worker);
        if interrupt { std::fs::copy(&snap, &file).unwrap(); }
        let before = looked.lock().unwrap().len();
        let worker = launch();
        wait_until(|| looked.lock().unwrap().len() > before, "restarted");
        drop(worker);
        assert_eq!(looked.lock().unwrap()[before], if interrupt { "B" } else { "D" });
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn c91_unread_warnings_keep_the_whole_name_and_every_list() {
    let dir = temp_dir("long-names");
    let c = ctx(1,5);
    let prefix = format!("{}👩‍🎤", "a".repeat(38));
    let names = [format!("{prefix} Part 1"), format!("{prefix} Part 2"), format!("{prefix} Part 1")];
    write(&path(&dir,c), json!(names.iter().enumerate().map(|(i,n)| json!({
        "request": i+1, "job": i+1, "submitting_session": 5, "singles": false,
        "lines": [line("Dusk")], "resolution": {}, "fills": [fill("Dusk", &n.replace(" Part", "\n  Part"))]
    })).collect::<Vec<_>>()));
    let mut ops = StubOps::base();
    ops.on_lines = Box::new(|_,_| Err(RequestError::Refused(Refusal::Malformed)));
    let worker = start(ops);
    worker.set_scope(Some(c),dir.clone());
    wait_until(|| worker.shown(c).1.len()==3, "three imports");
    let notice = worker.view(c).notice;
    assert_eq!(notice.matches(&names[0]).count(),2,"{notice}");
    assert_eq!(notice.matches(&names[1]).count(),1,"{notice}");
    assert_eq!(notice.lines().count(),4,"one completion line, three warnings");
    drop(worker);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn c94_seen_result_retires_while_another_import_is_still_looking() {
    let dir = temp_dir("retire-now");
    let c = ctx(1, 5);
    let file = path(&dir, c);
    let results = results(&file, c);
    std::fs::create_dir_all(&results).unwrap();
    let result = result_file(&results, job(1));
    write(&result, json!({"job":1,"notice":"First finished","lines":[]}));
    write(&file, json!([{"request":2,"submitting_session":5,"job":2,"singles":false,"lines":[line("West")],"resolution":{}}]));
    let (entered, parked) = mpsc::channel();
    let (resume, wait) = mpsc::channel();
    let wait = Mutex::new(wait);
    let mut ops = StubOps::base();
    ops.on_after = Box::new(|_, _| Ok(Progress::Working));
    ops.on_lines = Box::new(|_, _| Ok(vec![row(0, BatchLineProgress::NeedsResolution)]));
    ops.on_lookup = Box::new(move |_, _| {
        entered.send(()).unwrap();
        wait.lock().unwrap().recv_timeout(PATIENCE).unwrap();
        Ok(None)
    });
    let worker = start(ops);
    worker.set_scope(Some(c), dir.clone());
    parked.recv_timeout(PATIENCE).unwrap();
    assert!(worker.view(c).notice.contains("First finished"));
    worker.seen(c, &worker.view(c));
    let retired = !result.exists();
    resume.send(()).unwrap();
    drop(worker);
    std::fs::remove_dir_all(dir).unwrap();
    assert!(retired, "the result would return at restart during the second lookup");
}

#[test]
fn c94_an_import_closed_by_the_server_during_sleep_reads_away() {
    let dir = temp_dir("slept");
    let c = ctx(1, 5);
    write(&path(&dir, c), json!([{"request":3,"submitting_session":5,"job":3,"singles":false,"lines":[line("West")],"resolution":{}}]));
    let mut ops = StubOps::base();
    ops.on_lines = Box::new(|_, _| Ok(vec![row(0, BatchLineProgress::NotFound)]));
    let worker = start(ops);
    {
        let mut st = worker.shared.0.lock().unwrap();
        let before = SystemTime::now() - Duration::from_secs(360);
        st.watch.insert((job(3), 0), before);
        st.looked = Some(before);
        st.here.insert((job(3), 0), false);
        st.last_attempt = Some(before);
    }
    worker.set_scope(Some(c), dir.clone());
    wait_until(|| worker.view(c).notice.contains("finished"), "ended during sleep");
    assert_eq!(super::c83::words(&worker.view(c)), ["West: Wren Hollow · Missed while this PC was away"]);
    drop(worker);
    std::fs::remove_dir_all(dir).unwrap();
}

fn read_while_open(outage: bool, clock_back: bool) {
    let dir = temp_dir("c94-still-here");
    let c = ctx(1, 5);
    write(&path(&dir, c), json!([{"request":3,"submitting_session":5,"job":3,"singles":false,"lines":[line("North"),line("West")],"resolution":{}}]));
    let phase = Arc::new(AtomicU64::new(0));
    let mut ops = StubOps::base();
    let state = phase.clone();
    ops.on_queue = Box::new(move |_| match state.load(Ordering::SeqCst) {
        1 if outage => Err(RequestError::Transport(TransportError::Unreachable)),
        0..=1 => Ok(vec![qitem(job(3), QueueState::BatchWorking { added: 0, total: 2 })]),
        _ => Ok(vec![]),
    });
    let state = phase.clone();
    ops.on_lines = Box::new(move |_, _| Ok(if state.load(Ordering::SeqCst) == 0 {
        vec![row(0, BatchLineProgress::NeedsResolution), row(1, BatchLineProgress::NeedsResolution)]
    } else {
        vec![row(0, BatchLineProgress::Done { album: album(4) }), row(1, BatchLineProgress::NotFound)]
    }));
    let state = phase.clone();
    ops.on_lookup = Box::new(move |_, _| {
        state.store(1, Ordering::SeqCst);
        Err("MusicBrainz answered with an error (503).".into())
    });
    let short = Duration::from_millis(10);
    let worker = BatchWorker::new(Arc::new(ops), short, short, short);
    worker.set_scope(Some(c), dir.clone());
    wait_until(|| {
        let v = worker.view(c);
        if outage { v.notice == APP_UNAVAILABLE }
        else { v.lines.get(1).is_some_and(|line| line.detail.ends_with("didn't finish in time")) }
    }, "still working or trying to reach the server");
    {
        let mut st = worker.shared.0.lock().unwrap();
        let gap = Duration::from_secs(360);
        if clock_back { st.last_attempt = Some(SystemTime::now() + gap); }
        st.looked = Some(if clock_back { SystemTime::now() + gap } else { SystemTime::now() - gap });
    }
    phase.store(2, Ordering::SeqCst);
    wait_until(|| worker.view(c).notice.contains("finished"), "last read");
    let words = super::c83::words(&worker.view(c));
    assert_eq!(words, ["North: Wren Hollow · On the list", "West: Wren Hollow · Look-up didn't finish in time"]);
    drop(worker);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn c94_closed_rows_stay_here_while_the_server_adds_the_albums() { read_while_open(false, false); }
#[test]
fn c94_attempts_through_an_outage_count_as_here() { read_while_open(true, false); }
#[test]
fn c94_a_clock_set_back_is_not_a_sleep() { read_while_open(false, true); }

#[test]
fn c94_attempts_during_a_long_outage_preserve_open_rows_and_later_absence_preserves_closed_ones() {
    let mut st = Coord::default();
    let now = SystemTime::now();
    st.here.insert((job(1), 0), false);
    st.here.insert((job(1), 1), true);
    for i in 0..=7 { st.attending(now + Duration::from_secs(60 * i)); }
    assert_eq!(st.here.len(), 2);
    st.attending(now + Duration::from_secs(721));
    assert_eq!(st.here, HashMap::from([((job(1), 1), true)]));
}
