use super::{index::Index, search};
use std::{collections::BTreeSet, path::PathBuf, time::{Duration, Instant}};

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

fn ids(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|name| name.to_string()).collect()
}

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
    index.reconcile(&ids(&["a", "b", "c", "d", "e"]), "scan", 100).unwrap();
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
    index.reconcile(&ids(&["a", "b"]), "first", 10).unwrap();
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
    index.reconcile(&ids(&["b"]), "second", 30).unwrap();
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
fn foreign_files_are_never_replaced() {
    let rig = Rig::new();
    let file = rig.0.join("lyrics-index.db");
    std::fs::write(&file, b"something else").unwrap();
    assert!(Index::open(&rig.0, "fixture").is_err());
    assert_eq!(std::fs::read(file).unwrap(), b"something else");
}

pub(crate) fn prepared() -> (super::Lyrics, impl Drop) {
    let rig = Rig::new();
    let mut index = rig.index();
    index.reconcile(&ids(&["fixture"]), "first", 10).unwrap();
    index.put("fixture", Some("Copper kites skim the lilac viaduct"), 11, 1000).unwrap();
    let mut service = super::Lyrics::inactive("current");
    service.location = Some(std::sync::Arc::new((rig.0.clone(), "fixture".into())));
    service.shared.ready.store(true, std::sync::atomic::Ordering::Release);
    (service, rig)
}

#[test]
fn an_unreadable_song_keeps_good_text_and_does_not_block_the_next_one() {
    let rig = Rig::new();
    let mut index = rig.index();
    index.reconcile(&ids(&["a", "b"]), "first", 10).unwrap();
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
    let songs = (0..80).map(|i| format!("trial{i:02}")).collect();
    index.reconcile(&songs, "first", 10).unwrap();
    for id in &songs { index.put(id, Some("two spinning lanterns"), 11, 1000).unwrap(); }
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
    assert!(index.reconcile(&songs, "bad", u64::MAX).is_err());
    assert_eq!(index.counts().unwrap().total, 0);
    index.reconcile(&songs, "first", 10).unwrap();
    index.put("a", Some("copper kites"), 11, i64::MAX as u64).unwrap();
    assert!(index.put("a", Some("new lyric"), 12, u64::MAX).is_err());
    assert!(index.skip("a", u64::MAX).is_err());
    assert!(index.next(13).unwrap().is_none());
    assert_eq!(index.next(i64::MAX as u64).unwrap().unwrap().added, 10);
    assert_eq!(rig.find("copper kites"), ["a"]);
}
