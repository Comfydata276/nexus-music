use super::*;

fn local(hour: u64, minute: u64) -> u64 {
    DAY * 100 - BRISBANE + hour * 3600 + minute * 60
}

#[test]
fn maintenance_and_backfill_windows_use_brisbane_seconds() {
    assert_eq!(pause(local(1, 59)), 0);
    assert_eq!(pause(local(2, 0)), 135 * 60);
    assert_eq!(pause(local(4, 14)), 60);
    assert_eq!(pause(local(4, 15)), 0);
    let recent = local(1, 0);
    let old = recent - 10 * DAY;
    assert_eq!(missing_due(local(4, 16), recent), local(5, 15));
    assert_eq!(missing_due(local(5, 15), recent), local(9, 15));
    assert_eq!(missing_due(local(5, 15), old), local(5, 15) + DAY);
    assert_eq!(missing_due(local(23, 59), recent), local(5, 15) + DAY);
    assert_eq!(missing_due(local(9, 15), recent), local(5, 15) + DAY);
}

#[test]
fn rescan_only_when_due_and_never_faster_after_an_outage() {
    assert!(refresh_needed("same", 42, 1, "same", 42, 2));
    assert!(!refresh_needed("same", 42, 1, "new", 42, 1));
    assert!(refresh_needed("same", 42, 1, "new", 3642, 1));
    assert!(refresh_needed("same", 42, 1, "same", 42 + DAY, 1));
    assert_eq!(delay(0, 0), 30);
    assert_eq!(delay(2, 0), 120);
    assert_eq!(delay(50, 0), 900);
    assert_eq!(delay(1, 2000), 2000);
}

#[test]
fn rebuild_is_a_single_pending_request() {
    let shared = Shared::new("current");
    assert!(shared.queue());
    assert!(!shared.queue());
    assert!(shared.requested.load(Ordering::Acquire));
    let disabled = Shared::new("off");
    assert!(!disabled.queue());
}

#[test]
fn an_idle_worker_wakes_on_the_boundary_without_polling_more_often() {
    for (hour, minute) in [(2, 0), (5, 15), (9, 15)] {
        let at = local(hour, minute);
        assert_eq!(idle_seconds(at - 23, at + 60), 23);
        assert_eq!(idle_seconds(at - 23, at - 10), 13);
        assert_eq!(idle_seconds(at, at + POLL), POLL);
    }
    let now = local(13, 0);
    assert_eq!(idle_seconds(now, now - 1), 0);
    assert_eq!(idle_seconds(now, now + POLL), POLL);
}
