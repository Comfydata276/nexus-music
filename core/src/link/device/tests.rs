use super::*;
use crate::requests::Snapshot;

#[test]
fn an_entry_is_found_where_it_was_seen_or_at_its_nearest_copy() {
    let ahead: Vec<String> = ["a", "b", "c", "b", "d"].iter().map(|id| id.to_string()).collect();
    assert_eq!(entry(&ahead, 1, "b"), Some(1));
    // The queue has moved on by one: the song seen at 2 is now at 1 or 3; the nearer.
    assert_eq!((entry(&ahead, 2, "b"), entry(&ahead, 4, "b"), entry(&ahead, 0, "d")), (Some(1), Some(3), Some(4)));
    assert_eq!((entry(&ahead, 0, "z"), entry(&[], 0, "a"), entry(&ahead, 99, "a")), (None, None, Some(0)));
    // The songs of a queue a library has, with the ones queued by hand still so.
    let library = Snapshot { ids: vec!["a".into(), "c".into(), "d".into()], ..Default::default() };
    let ids: Vec<String> = ["a", "b", "c", "d"].iter().map(|id| id.to_string()).collect();
    assert_eq!(known(&library, &ids, 0, 2), (vec![("a".to_string(), false), ("c".to_string(), true), ("d".to_string(), false)], 0));
    assert_eq!(known(&library, &ids, 1, 1), (vec![("a".to_string(), false), ("c".to_string(), true), ("d".to_string(), false)], 1));
    assert_eq!(known(&Snapshot::default(), &ids, 0, 0), (vec![], 0));
}
