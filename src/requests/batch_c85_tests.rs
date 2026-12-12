// C85: three follow-ups from the read of C83b (12 Dec), each shown by a test that fails on
// a6437a4a. Uses the helpers of C83's and C83b's tests. Included into `batch::tests::c85`.

use serde_json::json;
use super::c83::{album, line, row, words, write};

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
