// C83: the faults two readers found in the Requests import lists (11 Dec), each shown by a test
// written against the code before the fix. Saved lists are written here as JSON, the way the
// file holds them, so the tests read the same before and after the fix. Included into
// `batch::tests::c83`.

use serde_json::json;

pub(super) fn line(song: &str) -> serde_json::Value { json!({ "artist": "Wren Hollow", "album": format!("{song} Album"), "song": song }) }
pub(super) fn album(n: u64) -> BatchAlbum { BatchAlbum { offer: OfferName(mbid(n)), title: format!("Album {n}"), artist: "Wren Hollow".into() } }
pub(super) fn row(index: u16, progress: BatchLineProgress) -> BatchLineView { BatchLineView { index, placed: false, progress } }
pub(super) fn write(file: &Path, lists: serde_json::Value) { std::fs::write(file, serde_json::to_vec(&lists).unwrap()).unwrap(); }
pub(super) fn fill(song: &str, playlist: &str) -> serde_json::Value {
    json!([{ "playlist": playlist, "playlist_name": playlist, "title": song, "artists": ["Wren Hollow"], "seconds": 180, "added": 1 }])
}
pub(super) fn words(view: &View) -> Vec<String> { view.lines.iter().map(|l| format!("{}: {}", l.title, l.detail)).collect() }

/// The decoder of 0.41.26 (`git show 2cdd513b:src/requests/batch.rs`, and its
/// `AppBatchResolution` from `2cdd513b:core/src/nexus/requests.rs`), copied as it was. The leaf
/// types it names (`JobId`, `MusicBrainzId`, `BatchLine`, `Fill`) have not changed since.
mod v0_41_26 {
    use std::collections::{BTreeMap, BTreeSet};
    use nexus_core::nexus::requests::{BatchLine, JobId, MusicBrainzId};
    use serde::Deserialize;

    #[derive(Deserialize, Debug)]
    #[allow(dead_code)]
    pub enum Resolution {
        Started,
        Ready { release: Option<MusicBrainzId>, sends: u8 },
        Accepted,
    }
    #[derive(Deserialize)]
    #[allow(dead_code)]
    pub struct Saved {
        pub request: u64,
        pub submitting_session: u64,
        pub job: Option<JobId>,
        pub singles: bool,
        pub lines: Vec<BatchLine>,
        pub resolution: BTreeMap<u16, Resolution>,
        #[serde(default)] pub fills: Vec<Vec<crate::asked::Fill>>,
        #[serde(default)] pub exported_fills: BTreeSet<u16>,
        #[serde(default)] pub legacy: bool,
    }
    /// Its `read_list`: the list, or the one-list shape before it; anything else is unreadable.
    pub fn read_list(bytes: &[u8]) -> Result<Vec<Saved>, String> {
        serde_json::from_slice(bytes).or_else(|list: serde_json::Error| serde_json::from_slice::<Saved>(bytes).map(|o| vec![o])
            .map_err(|_| format!("0.41.26 can't read it: {list}")))
    }
}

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
        ops.on_lookup = Box::new(move |_, _| { lookups.fetch_add(1, Ordering::SeqCst); Ok(Some(mbid(7))) });
    }
    {
        let sent = sent.clone();
        ops.on_resolve = Box::new(move |_, _, index, release| { sent.lock().unwrap().push((index, release)); Ok(()) });
    }
    let worker = BatchWorker::new(Arc::new(ops), Duration::from_millis(10), Duration::from_millis(20), Duration::from_millis(200));
    worker.set_scope(Some(c), dir.clone());
    wait_until(|| !file.exists() && !worker.view(c).lines.is_empty() && worker.view(c).notice.contains("has finished"), "finished list shown");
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
        settle(&file, &mut list, 0, 0, 0, &mut LookUps::default(), |_, _| { lookups.set(lookups.get() + 1); left = Some(std::fs::read(&file).unwrap()); Ok(Some(mbid(8))) }, |release| {
            sent.push(release);
            Err(RequestError::Transport(TransportError::Unreachable))
        }).unwrap();
        if let Some(left) = left { std::fs::write(&file, left).unwrap(); } // the app ended inside the look-up
        sent.retain(|_| false); // what the ended app would have sent never went
    }
    assert_eq!(lookups.get(), 2, "one fresh look-up after the first cut-off, none after the second");
    let mut list = read_list(&file).unwrap();
    settle(&file, &mut list, 0, 0, 0, &mut LookUps::default(), |_, _| panic!("a third look-up"), |release| { sent.push(release); Ok(()) }).unwrap();
    assert_eq!(sent, vec![None], "given up: an empty answer, once");
    let list = read_list(&file).unwrap();
    let lines = render_lines(&list[0], &[row(0, BatchLineProgress::NotFound)], |_| false);
    assert_eq!(lines[0].detail, "Wren Hollow · Missed while this PC was away");
    let _ = std::fs::remove_dir_all(dir);
}

/// Part 2: an answer saved as ready but never confirmed (its send failed, or the app ended
/// before the reply) whose line the server then closed reads that its result couldn't be
/// confirmed, with the hint; a missed line and a truly not-found one keep their own words.
#[test]
fn c83_an_answer_never_confirmed_reads_so_with_the_hint() {
    let dir = temp_dir("c83-unconfirmed");
    let c = ctx(1, 5);
    let file = path(&dir, c);
    write(&file, json!([{ "request": 9302, "submitting_session": 5, "job": 33, "singles": false,
        "lines": [line("S0"), line("S1"), line("S2"), line("S3")],
        "resolution": { "0": { "Ready": { "release": mbid(3), "sends": 2 } }, "1": { "Ready": { "release": null, "sends": 1 } }, "3": "Accepted" },
        "fills": [], "exported_fills": [] }]));
    let mut ops = StubOps::base();
    ops.on_lines = Box::new(|_, _| Ok((0..4).map(|i| row(i, BatchLineProgress::NotFound)).collect()));
    let worker = BatchWorker::new(Arc::new(ops), Duration::from_millis(10), Duration::from_millis(20), Duration::from_millis(200));
    worker.set_scope(Some(c), dir.clone());
    wait_until(|| !file.exists() && !worker.view(c).lines.is_empty(), "finished list shown");
    let view = worker.view(c);
    assert_eq!(words(&view), [
        "S0: Wren Hollow · Look-up couldn't be confirmed",
        "S1: Wren Hollow · Look-up couldn't be confirmed",
        "S2: Wren Hollow · Missed while this PC was away",
        "S3: Wren Hollow · Couldn't find a release",
    ]);
    assert_eq!(view.notice, "The request batch has finished.\nImport the playlist again to finish the albums that were missed or couldn't be confirmed.");
    drop(worker);
    let _ = std::fs::remove_dir_all(dir);
}

/// Part 3: a file this build writes with a late line, a line cut off once, a line given up
/// and another live list (with its playlist fills) beside them is read whole by 0.41.26.
#[test]
fn c83_a_file_with_late_and_cut_off_lines_is_read_by_0_41_26() {
    let dir = temp_dir("c83-old-reader");
    let file = dir.join("batch.json");
    write(&file, json!([
        { "request": 9303, "submitting_session": 5, "job": 34, "singles": false,
          "lines": [line("S0"), line("S1"), line("S2")], "resolution": {}, "fills": [], "exported_fills": [] },
        { "request": 9304, "submitting_session": 5, "job": 35, "singles": true,
          "lines": [line("T0")], "resolution": { "0": { "Ready": { "release": mbid(5), "sends": 1 } } },
          "fills": [fill("T0", "Night Drive")], "exported_fills": [] },
    ]));
    // S0: the server refuses the answer as late.
    let mut list = read_list(&file).unwrap();
    settle(&file, &mut list, 0, 0, 0, &mut LookUps::default(), |_, _| Ok(None), |_| Err(RequestError::Refused(Refusal::NotAllowed))).unwrap();
    // S1: cut off, met again and cut off again (the file as each look-up left it); S2 the same,
    // then given up.
    for (index, cuts) in [(1u16, 2), (2, 2)] {
        for _ in 0..cuts {
            let mut list = read_list(&file).unwrap();
            let mut left = None;
            settle(&file, &mut list, 0, index, 0, &mut LookUps::default(), |_, _| { left = Some(std::fs::read(&file).unwrap()); Ok(None) }, |_| Ok(())).unwrap();
            if let Some(left) = left { std::fs::write(&file, left).unwrap(); }
        }
    }
    let mut list = read_list(&file).unwrap();
    settle(&file, &mut list, 0, 2, 0, &mut LookUps::default(), |_, _| Ok(None), |_| Ok(())).unwrap();
    let old = v0_41_26::read_list(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(old.len(), 2, "both lists read");
    assert_eq!(old[1].job, Some(job(35)));
    assert_eq!(old[1].fills[0][0].playlist, "Night Drive", "the other list's playlist fill is read");
    assert!(matches!(old[1].resolution.get(&0), Some(v0_41_26::Resolution::Ready { sends: 1, .. })));
    assert!(matches!(old[0].resolution.get(&0), Some(v0_41_26::Resolution::Accepted)), "late: {:?}", old[0].resolution);
    assert!(matches!(old[0].resolution.get(&1), Some(v0_41_26::Resolution::Started)), "cut off: {:?}", old[0].resolution);
    assert!(matches!(old[0].resolution.get(&2), Some(v0_41_26::Resolution::Accepted)), "given up: {:?}", old[0].resolution);
    let here = read_list(&file).unwrap();
    assert_eq!([0, 1, 2].map(|i| here[0].note(i)), [
        Note { cut_off: 0, missed: true, ..Note::default() }, Note { cut_off: 1, missed: false, ..Note::default() }, Note { cut_off: 1, missed: true, ..Note::default() },
    ], "what 0.41.26 passes over is kept here");
    let rows: Vec<_> = (0..3).map(|i| row(i, BatchLineProgress::NotFound)).collect();
    assert!(render_lines(&here[0], &rows, |_| false).iter().all(|l| l.detail == "Wren Hollow · Missed while this PC was away"));
    let _ = std::fs::remove_dir_all(dir);
}

/// Part 3: files written by 0.41.26 (three values) and by 4740096f (which may hold a bare
/// "Late") load here; once this build has written such a file again, 0.41.26 reads it, and a
/// late line still reads as missed here.
#[test]
fn c83_files_from_0_41_26_and_4740096f_load_and_are_written_back_readable() {
    let dir = temp_dir("c83-old-files");
    let file = dir.join("batch.json");
    let old_resolution = json!({ "0": "Started", "1": { "Ready": { "release": mbid(6), "sends": 1 } }, "2": "Accepted" });
    let written_by = [("0.41.26", old_resolution.clone()), ("4740096f", json!({ "0": "Late", "1": "Accepted" }))];
    for (by, resolution) in written_by {
        write(&file, json!([
            { "request": 9305, "submitting_session": 5, "job": 36, "singles": false,
              "lines": [line("S0"), line("S1"), line("S2")], "resolution": resolution, "fills": [], "exported_fills": [] },
            { "request": 9306, "submitting_session": 5, "job": 37, "singles": false,
              "lines": [line("T0")], "resolution": {}, "fills": [fill("T0", "Night Drive")], "exported_fills": [] },
        ]));
        let list = read_list(&file).unwrap_or_else(|e| panic!("written by {by}: {e}"));
        assert_eq!(list.len(), 2, "{by}");
        record_list(&file, &list).unwrap();
        let old = v0_41_26::read_list(&std::fs::read(&file).unwrap()).unwrap_or_else(|e| panic!("written by {by}, then here: {e}"));
        assert_eq!(old[1].fills[0][0].playlist, "Night Drive", "{by}");
        let again = read_list(&file).unwrap();
        let first = render_lines(&again[0], &[row(0, BatchLineProgress::NotFound)], |_| false);
        assert_eq!(first[0].detail, "Wren Hollow · Missed while this PC was away", "{by}: line 0 (Started or Late)");
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// Part 4 (a): two lists end while the PC is away, the first with a missed song. Both
/// results are shown, the first with its hint, in one pass.
#[test]
fn c83_two_lists_ending_while_away_both_keep_their_results() {
    let dir = temp_dir("c83-two-ended");
    let c = ctx(1, 5);
    let file = path(&dir, c);
    write(&file, json!([
        { "request": 9307, "submitting_session": 5, "job": 38, "singles": false, "lines": [line("S0")], "resolution": {}, "fills": [], "exported_fills": [] },
        { "request": 9308, "submitting_session": 5, "job": 39, "singles": false, "lines": [line("T0")], "resolution": {}, "fills": [], "exported_fills": [] },
    ]));
    let mut ops = StubOps::base();
    ops.on_lines = Box::new(|_, j| Ok(vec![row(0, if j == job(38) { BatchLineProgress::NotFound } else { BatchLineProgress::Done { album: album(9) } })]));
    let worker = BatchWorker::new(Arc::new(ops), Duration::from_millis(10), Duration::from_millis(20), Duration::from_millis(200));
    worker.set_scope(Some(c), dir.clone());
    wait_until(|| !file.exists() && !worker.active() && !worker.view(c).lines.is_empty(), "both lists ended");
    let view = worker.view(c);
    assert_eq!(words(&view), ["S0: Wren Hollow · Missed while this PC was away", "T0: Wren Hollow · On the list"]);
    assert_eq!(view.notice, "The request batch has finished.\nImport the playlist again to finish the albums that were missed.");
    drop(worker);
    let _ = std::fs::remove_dir_all(dir);
}

/// Part 4 (a): a list that ends while another is still being worked through keeps its result
/// beside the working one.
#[test]
fn c83_a_list_ending_beside_a_working_one_keeps_its_result() {
    let dir = temp_dir("c83-ended-beside");
    let c = ctx(1, 5);
    let file = path(&dir, c);
    write(&file, json!([
        { "request": 9309, "submitting_session": 5, "job": 40, "singles": false, "lines": [line("S0")], "resolution": {}, "fills": [], "exported_fills": [] },
        { "request": 9310, "submitting_session": 5, "job": 41, "singles": false, "lines": [line("T0")], "resolution": {}, "fills": [], "exported_fills": [] },
    ]));
    let mut ops = StubOps::base();
    ops.on_queue = Box::new(|_| Ok(vec![qitem(job(41), QueueState::BatchWorking { added: 0, total: 1 })]));
    ops.on_lines = Box::new(|_, j| Ok(vec![row(0, if j == job(40) { BatchLineProgress::NotFound } else { BatchLineProgress::Waiting })]));
    let worker = BatchWorker::new(Arc::new(ops), Duration::from_millis(10), Duration::from_millis(20), Duration::from_millis(200));
    worker.set_scope(Some(c), dir.clone());
    wait_until(|| read_list(&file).is_ok_and(|l| l.len() == 1) && worker.view(c).lines.len() == 2, "list 40 ended beside 41");
    let view = worker.view(c);
    assert_eq!(words(&view), ["T0: Wren Hollow · Waiting", "S0: Wren Hollow · Missed while this PC was away"]);
    // C83b item 5: beside a list still worked through, the ended one is "another" import.
    assert_eq!(view.notice, "Your Nexus server is working through this batch.\nAnother import has finished.\nImport the playlist again to finish the albums that were missed.");
    assert_eq!(view.job, Some(job(41)), "the working list is the one named for the page");
    drop(worker);
    let _ = std::fs::remove_dir_all(dir);
}

/// Part 4 (b): the last read of a finished list's lines fails once in a way that may pass
/// (unreachable; an answer that can't be read, as a 502 from a proxy is): the list is kept,
/// read again, and its playlist fill made.
#[test]
fn c83_a_failed_final_read_is_tried_again_and_the_playlist_filled() {
    for failure in [RequestError::Transport(TransportError::Unreachable), RequestError::Wire(nexus_core::nexus::requests::WireError::Status)] {
        let dir = temp_dir("c83-final-read");
        let c = ctx(1, 5);
        let file = path(&dir, c);
        write(&file, json!([{ "request": 9311, "submitting_session": 5, "job": 42, "singles": false,
            "lines": [line("S0")], "resolution": {}, "fills": [fill("S0", "Night Drive")], "exported_fills": [] }]));
        let reads = Arc::new(AtomicU64::new(0));
        let mut ops = StubOps::base();
        {
            let reads = reads.clone();
            ops.on_lines = Box::new(move |_, _| if reads.fetch_add(1, Ordering::SeqCst) == 0 { Err(failure) } else { Ok(vec![row(0, BatchLineProgress::Done { album: album(10) })]) });
        }
        let worker = BatchWorker::new(Arc::new(ops), Duration::from_millis(10), Duration::from_millis(20), Duration::from_millis(200));
        worker.set_scope(Some(c), dir.clone());
        wait_until(|| !file.exists() && !worker.active() && reads.load(Ordering::SeqCst) >= 1 && worker.view(c).notice.contains("has finished"), "list ended");
        let fills = std::fs::read(crate::requests::fill::file(&dir, c)).ok().and_then(|raw| serde_json::from_slice::<Vec<crate::asked::Asked>>(&raw).ok()).unwrap_or_default();
        assert_eq!(fills.iter().flat_map(|a| &a.fills).map(|f| f.playlist.as_str()).collect::<Vec<_>>(), ["Night Drive"], "{failure:?}: the playlist fill is made");
        assert_eq!(words(&worker.view(c)), ["S0: Wren Hollow · On the list"], "{failure:?}");
        assert_eq!(reads.load(Ordering::SeqCst), 2, "{failure:?}: read once more, no more");
        drop(worker);
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// Part 4 (a): a list's result stays in the block until the Requests page has shown it: a new
/// list and its end don't push out a result not yet seen; once seen, the next result replaces it.
#[test]
fn c83_an_ended_list_stays_until_seen_then_gives_way() {
    let dir = temp_dir("c83-seen");
    let c = ctx(1, 5);
    let file = path(&dir, c);
    write(&file, json!([{ "request": 9312, "submitting_session": 5, "job": 43, "singles": false, "lines": [line("S0")], "resolution": {}, "fills": [], "exported_fills": [] }]));
    let next = Arc::new(AtomicU64::new(44));
    let mut ops = StubOps::base();
    {
        let next = next.clone();
        ops.on_begin = Box::new(move |_, _, _| Ok(job(next.fetch_add(1, Ordering::SeqCst))));
    }
    ops.on_lines = Box::new(|_, j| Ok(vec![row(0, if j == job(43) { BatchLineProgress::NotFound } else { BatchLineProgress::Done { album: album(11) } })]));
    let worker = BatchWorker::new(Arc::new(ops), Duration::from_millis(10), Duration::from_millis(20), Duration::from_millis(200));
    worker.set_scope(Some(c), dir.clone());
    wait_until(|| words(&worker.view(c)) == ["S0: Wren Hollow · Missed while this PC was away"], "list 43 ended");
    worker.submit(c, dir.clone(), vec![want("Wren Hollow", "T0 Album", "T0", "")], false);
    wait_until(|| words(&worker.view(c)).len() == 2, "list 44 ended beside 43, not seen yet");
    assert_eq!(words(&worker.view(c)), ["S0: Wren Hollow · Missed while this PC was away", "T0: Wren Hollow · On the list"]);
    worker.seen(c, &View::default());
    assert_eq!(worker.view(c).lines.len(), 2, "something else shown is not this block");
    worker.seen(c, &worker.view(c));
    worker.submit(c, dir.clone(), vec![want("Wren Hollow", "U0 Album", "U0", "")], false);
    wait_until(|| next.load(Ordering::SeqCst) == 46 && !file.exists() && !worker.active(), "list 45 ended");
    assert_eq!(words(&worker.view(c)), ["U0: Wren Hollow · On the list"], "seen results give way");
    assert_eq!(worker.view(c).job, Some(job(45)));
    drop(worker);
    let _ = std::fs::remove_dir_all(dir);
}

/// Part 4 (a): a list waiting on this PC's look-ups is put in the block early in a pass; a list
/// that ends later in the same pass is shown after it, and does not take it out of the block.
#[test]
fn c83_a_list_ending_after_a_parked_one_is_shown_after_it() {
    let dir = temp_dir("c83-parked-then-ended");
    let c = ctx(1, 5);
    let file = path(&dir, c);
    write(&file, json!([
        { "request": 9313, "submitting_session": 5, "job": 46, "singles": false, "lines": [line("S0")], "resolution": { "0": "Accepted" }, "fills": [], "exported_fills": [] },
        { "request": 9314, "submitting_session": 5, "job": 47, "singles": false, "lines": [line("T0")], "resolution": {}, "fills": [], "exported_fills": [] },
    ]));
    let mut ops = StubOps::base();
    ops.on_queue = Box::new(|_| Ok(vec![qitem(job(46), QueueState::WaitingForYou { pending: 1, total: 1, can_resolve: true })]));
    ops.on_lines = Box::new(|_, j| Ok(vec![row(0, if j == job(46) { BatchLineProgress::NeedsResolution } else { BatchLineProgress::Done { album: album(12) } })]));
    // The next pass is a minute away: what the block holds is what this one pass left in it.
    let worker = BatchWorker::new(Arc::new(ops), Duration::from_secs(60), Duration::from_millis(20), Duration::from_millis(200));
    worker.set_scope(Some(c), dir.clone());
    wait_until(|| words(&worker.view(c)).iter().any(|w| w.starts_with("T0")), "list 47 ended in the first pass");
    assert_eq!(read_list(&file).unwrap().len(), 1);
    let view = worker.view(c);
    assert_eq!(words(&view), ["S0: Wren Hollow · Finding the song's release", "T0: Wren Hollow · On the list"]);
    assert_eq!(view.job, Some(job(46)));
    drop(worker);
    let _ = std::fs::remove_dir_all(dir);
}

