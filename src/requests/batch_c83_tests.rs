// C83: the faults two readers found in the Requests import lists (11 Dec), each shown by a test
// written against the code before the fix. Saved lists are written here as JSON, the way the
// file holds them, so the tests read the same before and after the fix. Included into
// `batch::tests::c83`.

use serde_json::json;

fn line(song: &str) -> serde_json::Value { json!({ "artist": "Wren Hollow", "album": format!("{song} Album"), "song": song }) }
fn album(n: u64) -> BatchAlbum { BatchAlbum { offer: OfferName(mbid(n)), title: format!("Album {n}"), artist: "Wren Hollow".into() } }
fn row(index: u16, progress: BatchLineProgress) -> BatchLineView { BatchLineView { index, placed: false, progress } }
fn write(file: &Path, lists: serde_json::Value) { std::fs::write(file, serde_json::to_vec(&lists).unwrap()).unwrap(); }
fn words(view: &View) -> Vec<String> { view.lines.iter().map(|l| format!("{}: {}", l.title, l.detail)).collect() }

/// Part 1: the PC was closed while a line's look-up ran; it is opened again while the server
/// still wants that line. The look-up is done again and its release sent, not an empty answer.
#[test]
fn c83_a_look_up_cut_off_once_is_done_again_and_its_release_sent() {
    let dir = temp_dir("c83-again");
    let c = ctx(1, 5);
    let file = path(&dir, c);
    write(&file, json!([{ "request": 9300, "submitting_session": 5, "job": 31, "singles": false,
        "lines": [line("S0")], "resolution": { "0": "Started" }, "fills": [], "exported_fills": [] }]));
    let (lookups, sent) = (Arc::new(AtomicU64::new(0)), Arc::new(Mutex::new(Vec::new())));
    let mut ops = StubOps::base();
    {
        let sent = sent.clone();
        ops.on_queue = Box::new(move |_| Ok(if sent.lock().unwrap().is_empty() {
            vec![qitem(job(31), QueueState::WaitingForYou { pending: 1, total: 1, can_resolve: true })]
        } else { vec![] }));
    }
    {
        let sent = sent.clone();
        ops.on_lines = Box::new(move |_, _| Ok(vec![row(0, if sent.lock().unwrap().is_empty() { BatchLineProgress::NeedsResolution } else { BatchLineProgress::Done { album: album(7) } })]));
    }
    {
        let lookups = lookups.clone();
        ops.on_lookup = Box::new(move |_, _| { lookups.fetch_add(1, Ordering::SeqCst); Some(mbid(7)) });
    }
    {
        let sent = sent.clone();
        ops.on_resolve = Box::new(move |_, _, index, release| { sent.lock().unwrap().push((index, release)); Ok(()) });
    }
    let worker = BatchWorker::new(Arc::new(ops), Duration::from_millis(10), Duration::from_millis(20), Duration::from_millis(200));
    worker.set_scope(Some(c), dir.clone());
    wait_until(|| !file.exists() && !worker.view(c).lines.is_empty(), "finished list shown");
    assert_eq!(lookups.load(Ordering::SeqCst), 1, "the cut-off look-up is done again, once");
    assert_eq!(*sent.lock().unwrap(), vec![(0, Some(mbid(7)))], "its release is sent, not an empty answer");
    assert_eq!(words(&worker.view(c)), ["S0: Wren Hollow · On the list"]);
    drop(worker);
    let _ = std::fs::remove_dir_all(dir);
}

/// Part 1: a look-up cut off twice (as a look-up that ends the app would be) is not tried a
/// third time: an empty answer goes, and the line reads as missed with the hint, never as a
/// plain "not found". The file as it stood when each look-up was cut off is put back, as a
/// closed app leaves it.
#[test]
fn c83_a_line_cut_off_twice_is_given_up_and_reads_missed() {
    let dir = temp_dir("c83-twice");
    let file = dir.join("batch.json");
    write(&file, json!([{ "request": 9301, "submitting_session": 5, "job": 32, "singles": false,
        "lines": [line("S0")], "resolution": {}, "fills": [], "exported_fills": [] }]));
    let lookups = std::cell::Cell::new(0);
    let mut sent = Vec::new();
    for _cut_off in 0..2 {
        let mut list = read_list(&file).unwrap();
        let mut left = None;
        settle(&file, &mut list, 0, 0, |_, _| { lookups.set(lookups.get() + 1); left = Some(std::fs::read(&file).unwrap()); Some(mbid(8)) }, |release| {
            sent.push(release);
            Err(RequestError::Transport(TransportError::Unreachable))
        }).unwrap();
        if let Some(left) = left { std::fs::write(&file, left).unwrap(); } // the app ended inside the look-up
        sent.retain(|_| false); // what the ended app would have sent never went
    }
    assert_eq!(lookups.get(), 2, "one fresh look-up after the first cut-off, none after the second");
    let mut list = read_list(&file).unwrap();
    settle(&file, &mut list, 0, 0, |_, _| panic!("a third look-up"), |release| { sent.push(release); Ok(()) }).unwrap();
    assert_eq!(sent, vec![None], "given up: an empty answer, once");
    let list = read_list(&file).unwrap();
    let lines = render_lines(&list[0], &[row(0, BatchLineProgress::NotFound)]);
    assert_eq!(lines[0].detail, "Wren Hollow · Missed while this PC was away");
    let _ = std::fs::remove_dir_all(dir);
}
