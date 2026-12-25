use nexus_core::library::Stamp;
use super::{index::{Index, Songs}, search};
use std::{path::PathBuf, time::{Duration, Instant}};

struct Rig(PathBuf);
impl Rig {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("lyrics-{:x}", u128::from_ne_bytes(*crate::accounts::setup::random().unwrap())));
        std::fs::create_dir(&dir).unwrap();
        Self(dir)
    }

    fn index(&self) -> Index { Index::open(&self.0, "fixture").unwrap() }

    fn find(&self, query: &str) -> Vec<String> {
        search::find(&self.0, "fixture", query, Instant::now() + Duration::from_secs(2))
            .unwrap().hits.into_iter().map(|hit| hit.id).collect()
    }
}

impl Drop for Rig {
    fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); }
}

fn ids(names: &[&str]) -> Songs {
    names.iter().map(|name| (name.to_string(), vec![])).collect()
}

fn shelf(changed_ms: u64) -> Stamp { Stamp { count: 0, changed_ms } }

#[test]
fn remembered_lines_rank_by_proximity_and_leave_each_song_in_once() {
    let rig = Rig::new();
    let mut index = rig.index();
    let songs = [
        ("a", "Copper kites skim the broken lilac viaduct"),
        ("b", "Copper kites skim the lilac viaduct\nCopper kites skim the lilac viaduct"),
        ("c", "A lantern’s hinge won’t hush the orchard\nCafé façades cradle naïve éclairs"),
        ("d", "Copper kites drift apart under seven arches while we skim the lilac viaduct"),
        ("e", "白い歯車が雲を縫う"),
    ];
    index.reconcile(&ids(&["a", "b", "c", "d", "e"]), shelf(4), 100).unwrap();
    for (id, body) in songs { index.put(id, Some(body), 110, 200).unwrap(); }
    for q in ["copper kites skim the lilac viaduct", "copper kites skim the lilac v",
              "copper kites skim the lilac via", "copper kties skim the lilac viaduct",
              "copper kites the lilac viaduct", "lilac kites skim the copper viaduct"] {
        let hits = rig.find(q);
        assert_eq!(hits.first().map(String::as_str), Some("b"), "{q}");
        assert_eq!(hits.iter().filter(|id| *id == "b").count(), 1);
        assert!(!hits.contains(&"d".to_string()));
    }
    assert_eq!(rig.find("lanterns hinge wont"), ["c"]);
    assert_eq!(rig.find("cafe facades cradle naive eclairs"), ["c"]);
    assert_eq!(rig.find("歯車が雲を"), ["e"]);
    assert!(rig.find("copper").is_empty());
    assert!(rig.find("copper copper copper").is_empty());
    assert!(rig.find("copper OR * NOT (viaduct)").is_empty());
    assert!(search::find(&rig.0, "different", "copper kites", Instant::now() + Duration::from_secs(2)).is_err());
}

#[test]
fn changes_are_atomic_and_restarts_resume_the_queue() {
    let rig = Rig::new();
    let mut index = rig.index();
    index.reconcile(&ids(&["a", "b"]), shelf(1), 10).unwrap();
    index.put("a", Some("mossy road"), 11, 1000).unwrap();
    drop(index);
    let mut index = rig.index();
    assert_eq!(index.next(20).unwrap().unwrap().id, "b");
    index.put("b", None, 20, 25).unwrap();
    assert!(index.next(24).unwrap().is_none());
    assert_eq!(index.next(25).unwrap().unwrap().id, "b");
    index.put("b", Some("braided lighthouse"), 26, 999).unwrap();
    assert_eq!(rig.find("braied lighthouse"), ["b"]);
    index.put("b", Some("woven bridge"), 27, 999).unwrap();
    assert!(rig.find("braided lighthouse").is_empty());
    assert_eq!(rig.find("woven bridge"), ["b"]);
    index.reconcile(&ids(&["b"]), shelf(2), 30).unwrap();
    assert!(rig.find("mossy road").is_empty());
    index.rebuild().unwrap();
    assert!(index.next(30).unwrap().is_some());
    assert_eq!(rig.find("woven bridge"), ["b"]);
    drop(index);
    let another = Index::open(&rig.0, "different").unwrap();
    assert_eq!(another.counts().unwrap().total, 0);
    assert!(!rig.0.join("nexus.db").exists());
}

#[test]
fn an_album_more_brings_back_a_song_without_words_and_no_other() {
    let rig = Rig::new();
    let mut index = rig.index();
    let songs = |more: &[&str]| -> Songs { ["a", "b", "c"].map(|id| (id.to_string(), more.iter().map(|m| format!("{m}:{id}")).collect())).into() };
    index.reconcile(&songs(&[]), shelf(1), 10).unwrap();
    index.put("a", Some("mossy road"), 11, 1000).unwrap();
    index.put("b", None, 11, 1000).unwrap();
    index.skip("c", 1000).unwrap();
    index.reconcile(&songs(&[]), shelf(2), 20).unwrap();
    assert!(index.next(20).unwrap().is_none(), "the same albums ask for nothing");
    index.reconcile(&songs(&["2", "3"]), shelf(3), 30).unwrap();
    let due = index.next(30).unwrap().unwrap();
    assert_eq!((due.id.as_str(), due.more), ("b", vec!["2:b".to_string(), "3:b".to_string()]));
    index.put("b", Some("woven bridge"), 31, 1000).unwrap();
    assert!(index.next(31).unwrap().is_none());
    drop(index);
    assert_eq!(rig.index().next(1000).unwrap().unwrap().more, ["2:a", "3:a"]);
    assert_eq!(rig.find("mossy road"), ["a"]);
}

#[test]
fn foreign_files_are_never_replaced() {
    let rig = Rig::new();
    let file = rig.0.join("lyric-search.db");
    std::fs::write(&file, b"something else").unwrap();
    assert!(Index::open(&rig.0, "fixture").is_err());
    assert_eq!(std::fs::read(file).unwrap(), b"something else");
}

pub(crate) fn prepared() -> (super::Lyrics, impl Drop) {
    let rig = Rig::new();
    let mut index = rig.index();
    index.reconcile(&ids(&["fixture"]), shelf(1), 10).unwrap();
    index.put("fixture", Some("Copper kites skim the lilac viaduct"), 11, 1000).unwrap();
    let mut service = super::Lyrics::inactive("current");
    service.location = Some(std::sync::Arc::new((rig.0.clone(), "fixture".into())));
    service.shared.ready.store(true, std::sync::atomic::Ordering::Release);
    (service, rig)
}

/// Two of somebody's older letters may still be searched for when the newest comes.
#[test]
fn a_third_search_waits_for_a_place_and_is_not_told_that_nothing_was_found() {
    let (service, _rig) = prepared();
    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
        let places = service.readers.clone().acquire_many_owned(2).await.unwrap();
        let (found, ()) = tokio::join!(service.search("copper kites".into()), async {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            drop(places);
        });
        assert_eq!(found.hits.len(), 1);
    });
}

#[test]
fn an_unreadable_song_keeps_good_text_and_does_not_block_the_next_one() {
    let rig = Rig::new();
    let mut index = rig.index();
    index.reconcile(&ids(&["a", "b"]), shelf(1), 10).unwrap();
    index.put("a", Some("copper kites"), 11, 1000).unwrap();
    index.rebuild().unwrap();
    assert_eq!(index.next(12).unwrap().unwrap().id, "a");
    index.skip("a", 42).unwrap();
    assert_eq!(index.next(42).unwrap().unwrap().id, "b");
    assert_eq!(rig.find("copper kites"), ["a"]);
    assert_eq!(index.counts().unwrap().skipped, 1);
    index.put("b", None, 42, 200).unwrap();
    assert_eq!(index.next(42).unwrap().unwrap().id, "a");
}

#[test]
fn results_are_limited_and_expired_work_is_discarded() {
    let rig = Rig::new();
    let mut index = rig.index();
    let songs = (0..80).map(|i| (format!("trial{i:02}"), vec![])).collect::<Songs>();
    index.reconcile(&songs, shelf(1), 10).unwrap();
    for id in songs.keys() { index.put(id, Some("two spinning lanterns"), 11, 1000).unwrap(); }
    let hits = rig.find("spinning lanterns");
    assert_eq!(hits.len(), 20);
    assert_eq!(hits[0], "trial00");
    assert!(search::find(&rig.0, "fixture", "spinning lanterns", Instant::now()).is_err());
}

#[test]
fn cache_timestamps_must_fit_sqlite_without_wrapping_or_losing_text() {
    let rig = Rig::new();
    let mut index = rig.index();
    let songs = ids(&["a"]);
    assert!(index.reconcile(&songs, shelf(5), u64::MAX).is_err());
    assert_eq!(index.counts().unwrap().total, 0);
    index.reconcile(&songs, shelf(1), 10).unwrap();
    index.put("a", Some("copper kites"), 11, i64::MAX as u64).unwrap();
    assert!(index.put("a", Some("new lyric"), 12, u64::MAX).is_err());
    assert!(index.skip("a", u64::MAX).is_err());
    assert!(index.next(13).unwrap().is_none());
    assert_eq!(index.next(i64::MAX as u64).unwrap().unwrap().added, 10);
    assert_eq!(rig.find("copper kites"), ["a"]);
}

#[tokio::test(start_paused = true)]
async fn worker_resumes_after_maintenance_and_backs_off_on_outage_and_partial_lists() {
    use super::{source::Reader, worker::{Shared, Worker}};
    use std::sync::Arc;
    use tokio::time::{Instant, sleep};
    use serde_json::json;

    let rig = Rig::new();
    let shared = Arc::new(Shared::new("starting"));
    let start = Instant::now();
    // At 01:59:58.1 Brisbane there is room for eight requests before the pause.
    let pause_ms = (100 * 86400 - 8 * 3600) * 1000u64;
    let clock: crate::accounts::session::Clock =
        Arc::new(move || pause_ms - 1900 + start.elapsed().as_millis() as u64);
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut reads = 0;
    let mut last = None;
    let now = clock.clone();
    let reader = Reader::fake(clock.clone(), Box::new(move |path, extra| {
        let at = now();
        if let Some(previous) = last { assert!(at >= previous + 250); }
        last = Some(at);
        assert!(at < pause_ms || at >= pause_ms + 8100000);
        tx.send((path.to_owned(), at)).unwrap();
        let mut reply = match path {
            "/rest/getUser" => json!({"user":{"username":"reader","adminRole":false}}),
            "/rest/getScanStatus" => json!({"scanStatus":{"count":if reads < 3 { 2 } else { 3 }, "scanning":false}}),
            "/rest/getIndexes" => json!({"indexes":{"ignoredArticles":"The","lastModified":1_800_000_000_000u64}}),
            "/rest/search3" => json!({"searchResult3":{"song":
                if extra.ends_with("songOffset=0") { json!([{"id":"a"},{"id":"b"}]) } else { json!([]) }}}),
            "/rest/getLyricsBySongId" => {
                reads += 1;
                assert_eq!(extra, if reads == 1 { "&id=a" } else { "&id=b" });
                if reads == 2 { return None; }
                json!({"lyricsList":{"structuredLyrics":[{"synced":false,"line":[{"value":"kite strings"}]}]}})
            }
            _ => unreachable!(),
        };
        reply["status"] = json!("ok");
        Some((200, Some(json!({"subsonic-response":reply}).to_string().into_bytes()), None))
    }));
    let worker = Worker { dir: rig.0.clone(), reader, clock: clock.clone(), shared: shared.clone() };
    let task = tokio::spawn(worker.run());
    macro_rules! call {
        ($path:literal) => {{
            let (path, at) = rx.recv().await.unwrap();
            assert_eq!(path, concat!("/rest/", $path));
            at
        }};
    }
    macro_rules! shelf {
        () => {{ call!("getScanStatus"); call!("getIndexes") }};
    }
    call!("getUser");
    shelf!();
    call!("search3");
    call!("search3");
    shelf!();
    call!("getLyricsBySongId");
    sleep(Duration::from_secs(1)).await;
    assert_eq!(shared.status().state, "paused");
    assert_eq!(rig.find("kite strings"), ["a"]);
    assert!((pause_ms + 8100000..pause_ms + 8101000).contains(&call!("getUser")));
    shelf!();
    let failed = call!("getLyricsBySongId");
    assert_eq!(shared.status().state, "waiting");
    assert!(call!("getUser") >= failed + 30000);
    shelf!();
    call!("getLyricsBySongId");
    assert_eq!(shared.status().state, "current");
    assert_eq!(rig.find("kite strings"), ["a", "b"]);
    // One is counted that is not listed: told as a mismatch once, and taken for so the second time.
    shelf!();
    call!("search3");
    call!("search3");
    let checked = shelf!();
    let status = shared.status();
    assert_eq!(status.state, "mismatch");
    assert_eq!(status.retry_at, checked / 1000 + 30);
    assert_eq!(rig.index().stamp().unwrap().1, status.last_list);
    assert!(call!("getUser") >= checked + 30000);
    shelf!();
    call!("search3");
    call!("search3");
    shelf!();
    // Nothing has changed since: five minutes on it is only looked at.
    shelf!();
    shelf!();
    assert_eq!(shared.status().state, "current");
    assert_eq!(rig.index().stamp().unwrap().0, Stamp { count: 3, changed_ms: 1_800_000_000_000 });
    assert_eq!(rig.find("kite strings"), ["a", "b"]);
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
}

#[test]
fn the_word_index_is_rewritten_even_for_unchanged_text() {
    let rig = Rig::new();
    let mut index = rig.index();
    index.reconcile(&ids(&["a"]), shelf(1), 10).unwrap();
    index.put("a", Some("kite strings"), 11, 1000).unwrap();
    let db = rusqlite::Connection::open(rig.0.join("lyric-search.db")).unwrap();
    db.execute("DELETE FROM matches", []).unwrap();
    assert!(rig.find("kite strings").is_empty());
    index.rebuild().unwrap();
    index.put("a", Some("kite strings"), 12, 2000).unwrap();
    assert_eq!(rig.find("kite strings"), ["a"]);
}

#[test]
fn incompatible_index_versions_require_a_fresh_list_and_paced_refill() {
    let rig = Rig::new();
    for mask in [1, 1 << 16] {
        let mut index = rig.index();
        index.reconcile(&ids(&["a"]), shelf(1), 10).unwrap();
        index.put("a", Some("kite strings"), 11, 1000).unwrap();
        drop(index);
        let db = rusqlite::Connection::open(rig.0.join("lyric-search.db")).unwrap();
        let version: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert!(version > 0);
        db.pragma_update(None, "user_version", version ^ mask).unwrap();
        drop(db);
        assert!(super::index::reader(&rig.0, "fixture").is_err());
        let mut index = rig.index();
        assert_eq!(index.stamp().unwrap(), (Stamp::default(), 0));
        assert!(rig.find("kite strings").is_empty());
        index.reconcile(&ids(&["a"]), shelf(3), 12).unwrap();
        assert_eq!(index.next(12).unwrap().unwrap().id, "a");
    }
}

#[tokio::test]
async fn a_failed_search_cannot_leave_the_admin_status_current() {
    let (service, _rig) = prepared();
    let path = service.location.as_ref().unwrap().0.join("lyric-search.db");
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute("DROP TABLE matches", []).unwrap();
    drop(db);
    assert!(service.search("copper kites".into()).await.hits.is_empty());
    assert_eq!(service.status().state, "search_error");
    std::fs::write(&path, b"damaged index").unwrap();
    assert!(service.search("copper kites".into()).await.hits.is_empty());
    assert_eq!(service.status().state, "damaged");
    assert!(!service.rebuild());
    assert_eq!(std::fs::read(&path).unwrap(), b"damaged index");
}

#[tokio::test]
async fn damage_stops_the_worker_without_replacing_the_file_or_contacting_the_reader() {
    use super::{source::Reader, worker::{Shared, Worker}};
    use std::sync::Arc;
    let rig = Rig::new();
    let file = rig.0.join("lyric-search.db");
    std::fs::write(&file, b"not a database").unwrap();
    let shared = Arc::new(Shared::new("starting"));
    let clock: crate::accounts::session::Clock = Arc::new(|| 0);
    let reader = Reader::fake(clock.clone(), Box::new(|_, _| panic!("unexpected request")));
    let worker = Worker { dir: rig.0.clone(), reader, clock, shared: shared.clone() };
    tokio::time::timeout(Duration::from_secs(2), worker.run()).await.unwrap();
    assert_eq!(shared.status().state, "damaged");
    assert_eq!(shared.status().retry_at, 0);
    assert_eq!(std::fs::read(&file).unwrap(), b"not a database");
}
