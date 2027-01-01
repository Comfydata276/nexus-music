use super::*;

const IN_VIEW: Seen = Seen { on_screen: true, window_shown: true, offline: false };
const L: &str = "liked";

/// A registry with `L` read at `ms`.
fn read_at(ms: u64) -> Lists {
    let mut lists = Lists::new();
    lists.kept_from(L, ms);
    lists
}

/// Asks and answers at once: the reading is taken.
fn read(lists: &mut Lists, now: u64) {
    let ticket = lists.ask(L, Moment::Forced, now, IN_VIEW).expect("asked");
    assert!(lists.answered(L, ticket));
}

#[test]
fn opening_within_five_seconds_of_a_reading_asks_once_it_is_five_seconds_old() {
    let mut never = Lists::new();
    assert!(never.ask(L, Moment::Opened, 1_000, IN_VIEW).is_some(), "nothing kept: ask");
    let mut lists = read_at(10_000);
    assert!(lists.ask(L, Moment::Opened, 12_000, IN_VIEW).is_none());
    // Not missed: due at the check once the reading is five seconds old.
    assert_eq!(lists.next_check_ms(L, 12_000, IN_VIEW), Some(10_000 + FRESH_MS));
    assert!(lists.ask(L, Moment::Tick, 10_000 + FRESH_MS - 1, IN_VIEW).is_none());
    assert!(lists.ask(L, Moment::Tick, 10_000 + FRESH_MS, IN_VIEW).is_some());
}

#[test]
fn coming_to_the_front_asks_for_the_list_on_screen_only_in_a_shown_window() {
    let mut lists = read_at(0);
    assert!(lists.ask(L, Moment::Front, 6_000, Seen { on_screen: false, ..IN_VIEW }).is_none());
    assert!(lists.ask(L, Moment::Front, 6_000, Seen { offline: true, ..IN_VIEW }).is_none());
    assert!(lists.ask(L, Moment::Front, 6_000, Seen { window_shown: false, ..IN_VIEW }).is_none());
    assert!(lists.ask(L, Moment::Front, 6_000, IN_VIEW).is_some());
}

#[test]
fn the_side_bar_is_asked_for_on_coming_to_the_front_and_on_tick_at_most_every_thirty_seconds() {
    let mut lists = Lists::new();
    let hidden = Seen { window_shown: false, ..IN_VIEW };
    let offline = Seen { offline: true, ..IN_VIEW };
    assert!(lists.ask(SIDEBAR, Moment::Front, 0, hidden).is_none(), "not while hidden");
    assert!(lists.ask(SIDEBAR, Moment::Tick, 0, hidden).is_none(), "no tick while hidden");
    assert!(lists.ask(SIDEBAR, Moment::Tick, 0, offline).is_none(), "no tick while offline");
    assert_eq!(lists.next_check_ms(SIDEBAR, 0, hidden), None);
    assert_eq!(lists.next_check_ms(SIDEBAR, 0, offline), None);
    assert_eq!(lists.next_check_ms(SIDEBAR, 0, IN_VIEW), Some(0));

    let ticket = lists.ask(SIDEBAR, Moment::Front, 0, IN_VIEW).expect("asked");
    assert!(lists.answered(SIDEBAR, ticket));
    assert!(lists.ask(SIDEBAR, Moment::Front, SIDEBAR_EVERY_MS - 1, IN_VIEW).is_none());
    assert!(lists.ask(SIDEBAR, Moment::Tick, SIDEBAR_EVERY_MS - 1, IN_VIEW).is_none());
    assert!(lists.ask(SIDEBAR, Moment::Opened, 10 * SIDEBAR_EVERY_MS, IN_VIEW).is_none());
    assert_eq!(lists.next_check_ms(SIDEBAR, 1_000, IN_VIEW), Some(SIDEBAR_EVERY_MS));

    let tick = lists.ask(SIDEBAR, Moment::Tick, SIDEBAR_EVERY_MS, IN_VIEW).expect("due on tick");
    assert!(lists.answered(SIDEBAR, tick));
    assert_eq!(lists.next_check_ms(SIDEBAR, SIDEBAR_EVERY_MS + 1, IN_VIEW), Some(2 * SIDEBAR_EVERY_MS));

    // Account switch voids any in-flight sidebar reading.
    let stale = lists.ask(SIDEBAR, Moment::Tick, 2 * SIDEBAR_EVERY_MS, IN_VIEW).expect("asked");
    lists.new_turn(2);
    assert!(!lists.answered(SIDEBAR, stale), "stale turn sidebar reading rejected");
}

#[test]
fn pending_removals_ignore_same_song_hold_undo_for_latest_and_clear_on_delete() {
    let mut pending = PendingRemovals::default();
    let ids = ["a", "a", "b", "c"];
    // First remove claims first "a" (occ 0); a second remove of the same song id ("a", even occ 1)
    // is ignored until the first settles (S1), while a different song ("c") is still claimed.
    assert_eq!(pending.start(1, "p", vec![("a".into(), 0)]), vec![("a".into(), 0)]);
    assert!(pending.start(2, "p", vec![("a".into(), 0)]).is_empty());
    assert!(pending.start(3, "p", vec![("a".into(), 1)]).is_empty());
    assert_eq!(pending.start(4, "p", vec![("a".into(), 1), ("c".into(), 0)]), vec![("c".into(), 0)]);
    assert_eq!(pending.pending_places("p", &ids), [0, 3].into_iter().collect());

    // Ctrl+Z (want_undo) marks only the highest waiting edit across all playlists (4, not 1),
    // and returns false only when nothing is waiting (M1/F1).
    assert!(pending.want_undo());
    assert_eq!(pending.finish(1), Some(("p".into(), vec![("a".into(), 0)], false)));
    let after_first = ["a", "b", "c"];
    // Now "a" is settled, so another copy of "a" can be claimed again.
    assert_eq!(pending.start(5, "p", vec![("a".into(), 0)]), vec![("a".into(), 0)]);
    assert_eq!(pending.finish(4), Some(("p".into(), vec![("c".into(), 0)], true)));
    assert_eq!(pending.pending_places("p", &after_first), [0].into_iter().collect());

    // Delete clears all waiting edits on that playlist; then want_undo returns false.
    assert_eq!(pending.clear_playlist("p"), vec![5]);
    assert!(pending.pending_places("p", &after_first).is_empty());
    assert!(!pending.want_undo());
}

#[test]
fn an_own_change_to_the_playlists_is_read_in_a_shown_window_or_on_coming_back() {
    let mut lists = Lists::new();
    let ticket = lists.ask(SIDEBAR, Moment::Front, 0, IN_VIEW).unwrap();
    assert!(lists.answered(SIDEBAR, ticket));
    let hidden = Seen { window_shown: false, ..IN_VIEW };
    assert!(lists.ask(SIDEBAR, Moment::Changed, 1_000, hidden).is_none(), "not while hidden");
    // Owed: read on coming back, though the last reading is under 30 s old.
    let ticket = lists.ask(SIDEBAR, Moment::Front, 2_000, IN_VIEW).expect("owed");
    assert!(lists.answered(SIDEBAR, ticket));
    assert!(lists.ask(SIDEBAR, Moment::Front, 3_000, IN_VIEW).is_none());
    assert!(lists.ask(SIDEBAR, Moment::Changed, 3_000, IN_VIEW).is_some());
}

#[test]
fn the_list_the_queue_plays_from_is_read_off_screen_in_a_shown_window_only() {
    let off = Seen { on_screen: false, ..IN_VIEW };
    assert!(read_at(0).ask(L, Moment::Playing, 1_000, Seen { window_shown: false, ..off }).is_none());
    assert!(read_at(0).ask(L, Moment::Playing, 1_000, Seen { offline: true, ..off }).is_none());
    assert!(read_at(0).ask(L, Moment::Playing, 1_000, off).is_some());
}

#[test]
fn on_screen_it_is_asked_for_every_thirty_seconds_at_the_time_due() {
    let mut lists = read_at(0);
    assert_eq!(lists.next_check_ms(L, 1_000, IN_VIEW), Some(LOOK_EVERY_MS));
    assert!(lists.ask(L, Moment::Tick, LOOK_EVERY_MS - 1, IN_VIEW).is_none());
    assert!(lists.ask(L, Moment::Tick, LOOK_EVERY_MS, IN_VIEW).is_some());
}

#[test]
fn nothing_is_asked_hidden_off_screen_or_offline_whatever_the_moment() {
    let late = 10 * LOOK_EVERY_MS;
    for seen in [Seen { window_shown: false, ..IN_VIEW }, Seen { on_screen: false, ..IN_VIEW }, Seen { offline: true, ..IN_VIEW }] {
        for moment in [Moment::Tick, Moment::Opened, Moment::Front, Moment::Changed] {
            let mut lists = read_at(0);
            assert!(lists.ask(L, moment, late, seen).is_none(), "{moment:?} {seen:?}");
            assert_eq!(lists.next_check_ms(L, late, seen), None);
        }
    }
    // Ctrl+R offline asks nothing either.
    assert!(read_at(0).ask(L, Moment::Forced, late, Seen { offline: true, ..IN_VIEW }).is_none());
}

#[test]
fn one_ask_at_a_time_lost_only_a_minute_after_it_truly_started() {
    let mut lists = Lists::new();
    let ticket = lists.ask(L, Moment::Opened, 0, IN_VIEW).expect("asked");
    // Waiting for a thread: never taken to be lost, however long.
    assert!(lists.ask(L, Moment::Tick, 10 * ASK_LOST_MS, IN_VIEW).is_none());
    assert!(lists.ask(L, Moment::Forced, 10 * ASK_LOST_MS, IN_VIEW).is_none(), "Ctrl+R waits for it");
    lists.started(L, ticket, 10 * ASK_LOST_MS);
    assert!(lists.ask(L, Moment::Tick, 11 * ASK_LOST_MS - 1, IN_VIEW).is_none());
    assert!(lists.ask(L, Moment::Tick, 11 * ASK_LOST_MS, IN_VIEW).is_some(), "lost: asked again");
}

#[test]
fn ctrl_r_while_an_ask_is_out_asks_again_once_it_is_in() {
    let mut lists = read_at(0);
    let first = lists.ask(L, Moment::Tick, LOOK_EVERY_MS, IN_VIEW).expect("asked");
    assert!(lists.ask(L, Moment::Forced, LOOK_EVERY_MS + 100, IN_VIEW).is_none());
    assert!(lists.answered(L, first));
    assert_eq!(lists.next_check_ms(L, LOOK_EVERY_MS + 200, IN_VIEW), Some(LOOK_EVERY_MS + 200));
    assert!(lists.ask(L, Moment::Tick, LOOK_EVERY_MS + 200, IN_VIEW).is_some());
}

#[test]
fn a_failed_ask_backs_off_doubling() {
    let mut lists = read_at(0);
    let now = LOOK_EVERY_MS;
    let ticket = lists.ask(L, Moment::Tick, now, IN_VIEW).expect("asked");
    lists.failed(L, ticket, now);
    assert!(lists.ask(L, Moment::Tick, now + 5_000, IN_VIEW).is_none(), "not every 5 s");
    assert!(lists.ask(L, Moment::Opened, now + 5_000, IN_VIEW).is_none());
    assert_eq!(lists.next_check_ms(L, now + 5_000, IN_VIEW), Some(now + LOOK_EVERY_MS));
    let again = lists.ask(L, Moment::Tick, now + LOOK_EVERY_MS, IN_VIEW).expect("after the back-off");
    lists.failed(L, again, now + LOOK_EVERY_MS);
    assert!(lists.ask(L, Moment::Tick, now + 2 * LOOK_EVERY_MS, IN_VIEW).is_none());
    assert!(lists.ask(L, Moment::Tick, now + 3 * LOOK_EVERY_MS, IN_VIEW).is_some(), "60 s the second time");
    // The person's Ctrl+R is not held back.
    let mut lists = read_at(0);
    let ticket = lists.ask(L, Moment::Tick, now, IN_VIEW).unwrap();
    lists.failed(L, ticket, now);
    assert!(lists.ask(L, Moment::Forced, now + 1, IN_VIEW).is_some());
}

/// Nothing of the list is there yet: it is asked for again after 2, 5 and 15 s, and only then as
/// one that has been read. By itself, at the check, for the side bar and any list on screen.
#[test]
fn a_list_never_read_is_asked_for_again_soon_after_a_failure() {
    for key in [SIDEBAR, "playlists", L] {
        let mut lists = Lists::new();
        let mut now = 1_000;
        for wait in [2_000, 5_000, 15_000, LOOK_EVERY_MS, 2 * LOOK_EVERY_MS, 4 * LOOK_EVERY_MS, 8 * LOOK_EVERY_MS, BACKOFF_MAX_MS, BACKOFF_MAX_MS] {
            let ticket = lists.ask(key, Moment::Tick, now, IN_VIEW).expect("due");
            assert!(lists.failed(key, ticket, now));
            assert_eq!(lists.next_check_ms(key, now, IN_VIEW), Some(now + wait), "{key}");
            assert!(lists.ask(key, Moment::Tick, now + wait - 1, IN_VIEW).is_none());
            now += wait;
        }
    }
}

#[test]
fn once_a_list_has_been_read_or_a_copy_of_it_is_kept_a_failure_waits_as_long_as_ever() {
    let mut read_once = Lists::new();
    let first = read_once.ask(SIDEBAR, Moment::Forced, 0, IN_VIEW).unwrap();
    assert!(read_once.failed(SIDEBAR, first, 0));
    let second = read_once.ask(SIDEBAR, Moment::Tick, 2_000, IN_VIEW).expect("soon");
    assert!(read_once.answered(SIDEBAR, second));
    let mut kept = Lists::new();
    kept.kept_from(SIDEBAR, 2_000);
    // A song added here: the reading there is no longer counts as fresh, but it is on screen.
    let (mut added, mut added_to_kept) = (read_once.clone(), kept.clone());
    added.outdated(SIDEBAR, 40_000);
    added_to_kept.outdated(SIDEBAR, 40_000);
    for mut lists in [read_once, kept, added, added_to_kept] {
        let ticket = lists.ask(SIDEBAR, Moment::Tick, 40_000, IN_VIEW).expect("due");
        assert!(lists.failed(SIDEBAR, ticket, 40_000));
        assert_eq!(lists.next_check_ms(SIDEBAR, 40_000, IN_VIEW), Some(40_000 + LOOK_EVERY_MS));
        assert!(!lists.could_not_be_read(SIDEBAR), "there is something to show");
    }
}

#[test]
fn a_list_that_could_not_be_read_is_said_to_be_so_until_it_is() {
    let mut lists = Lists::new();
    lists.new_turn(1);
    assert!(!lists.could_not_be_read(SIDEBAR), "not asked yet");
    let ticket = lists.ask(SIDEBAR, Moment::Forced, 0, IN_VIEW).unwrap();
    assert!(!lists.could_not_be_read(SIDEBAR), "no answer yet");
    assert!(lists.failed(SIDEBAR, ticket, 0));
    assert!(lists.could_not_be_read(SIDEBAR));
    let again = lists.ask(SIDEBAR, Moment::Tick, 2_000, IN_VIEW).unwrap();
    assert!(lists.could_not_be_read(SIDEBAR), "being tried again");
    assert!(lists.answered(SIDEBAR, again));
    assert!(!lists.could_not_be_read(SIDEBAR));
    // Another person signs in: nothing is said of the one before.
    lists.new_turn(2);
    let ticket = lists.ask(SIDEBAR, Moment::Forced, 5_000, IN_VIEW).unwrap();
    lists.failed(SIDEBAR, ticket, 5_000);
    lists.new_turn(3);
    assert!(!lists.could_not_be_read(SIDEBAR));
}

#[test]
fn an_answer_is_taken_and_dates_the_reading_from_when_it_truly_started() {
    let mut lists = Lists::new();
    let ticket = lists.ask(L, Moment::Opened, 1_000, IN_VIEW).unwrap();
    lists.started(L, ticket, 4_000);
    assert!(lists.answered(L, ticket));
    assert_eq!(lists.age_ms(L, 6_000), Some(2_000));
}

#[test]
fn an_older_answer_after_a_newer_one_is_not_taken_nor_its_second_part() {
    let mut lists = Lists::new();
    let first = lists.ask(L, Moment::Opened, 0, IN_VIEW).unwrap();
    lists.started(L, first, 0);
    let second = lists.ask(L, Moment::Tick, ASK_LOST_MS, IN_VIEW).unwrap();
    assert!(lists.answered(L, second));
    assert!(lists.took(L, second));
    assert!(!lists.answered(L, first));
    assert!(!lists.took(L, first));
}

#[test]
fn an_answer_asked_while_an_own_change_was_on_its_way_is_passed_over_and_asked_again() {
    let mut lists = read_at(0);
    let ticket = lists.ask(L, Moment::Forced, 1_000, IN_VIEW).unwrap();
    lists.changing(L);
    assert!(!lists.answered(L, ticket));
    lists.changed(L);
    assert_eq!(lists.next_check_ms(L, 2_000, IN_VIEW), Some(2_000), "asked again at once");
    let after = lists.ask(L, Moment::Tick, 2_000, IN_VIEW).unwrap();
    assert!(lists.answered(L, after));
}

#[test]
fn an_answer_asked_before_an_own_change_was_answered_is_not_taken() {
    let mut lists = Lists::new();
    lists.changing(L);
    let ticket = lists.ask(L, Moment::Opened, 0, IN_VIEW).unwrap();
    lists.changed(L);
    assert!(!lists.answered(L, ticket));
    assert!(!lists.took(L, ticket));
}

#[test]
fn a_rename_fences_every_reading_asked_before_it() {
    let mut lists = read_at(0);
    let before = lists.ask(L, Moment::Forced, 1_000, IN_VIEW).unwrap();
    lists.outdated(L, 2_000);
    assert!(!lists.answered(L, before), "first part");
    let mut lists2 = read_at(0);
    let taken = lists2.ask(L, Moment::Forced, 1_000, IN_VIEW).unwrap();
    assert!(lists2.answered(L, taken));
    lists2.outdated(L, 2_000);
    assert!(!lists2.took(L, taken), "second part");
    // And a kept copy from the disk from before it is not fresh.
    lists2.kept_from(L, 1_500);
    assert_eq!(lists2.age_ms(L, 3_000), None);
}

#[test]
fn an_answer_on_its_way_when_offline_mode_is_switched_on_changes_nothing() {
    let mut lists = read_at(0);
    let ticket = lists.ask(L, Moment::Forced, 1_000, IN_VIEW).unwrap();
    lists.offline(true);
    assert!(!lists.answered(L, ticket));
    let mut lists = read_at(0);
    let ticket = lists.ask(L, Moment::Forced, 1_000, IN_VIEW).unwrap();
    assert!(lists.answered(L, ticket));
    lists.offline(true);
    assert!(!lists.took(L, ticket));
    lists.offline(false);
    let after = lists.ask(L, Moment::Forced, 2_000, IN_VIEW).unwrap();
    assert!(lists.answered(L, after), "asked after it is switched off: taken");
}

#[test]
fn an_answer_from_another_accounts_turn_is_never_taken() {
    let mut lists = Lists::new();
    lists.new_turn(1);
    let ticket = lists.ask(L, Moment::Forced, 0, IN_VIEW).unwrap();
    assert_eq!(ticket.turn(), 1);
    lists.new_turn(2);
    // The new turn's own ask has a newer number; the old one's answer is not taken, first or
    // second part, nor does its failure touch the new turn's back-off.
    let mine = lists.ask(L, Moment::Opened, 0, IN_VIEW).unwrap();
    assert!(!lists.answered(L, ticket));
    assert!(!lists.took(L, ticket));
    lists.failed(L, ticket, 0);
    assert!(!lists.current(ticket));
    assert!(lists.answered(L, mine));
}

#[test]
fn a_list_the_server_says_is_gone_is_asked_for_no_more() {
    let mut lists = read_at(0);
    let ticket = lists.ask(L, Moment::Forced, 1_000, IN_VIEW).unwrap();
    assert!(lists.gone(L, ticket));
    assert!(lists.is_gone(L));
    assert!(lists.ask(L, Moment::Forced, 2_000, IN_VIEW).is_none());
    assert_eq!(lists.next_check_ms(L, 2_000, IN_VIEW), None);
    // Deleted here: the same, and an answer out is not taken.
    let mut lists = read_at(0);
    let out = lists.ask(L, Moment::Forced, 1_000, IN_VIEW).unwrap();
    lists.deleted(L);
    assert!(!lists.answered(L, out));
    assert!(lists.ask(L, Moment::Forced, 2_000, IN_VIEW).is_none());
    // Not believed from an answer that would not have been taken.
    let mut lists = read_at(0);
    let old = lists.ask(L, Moment::Forced, 1_000, IN_VIEW).unwrap();
    lists.changing(L);
    assert!(!lists.gone(L, old));
}

#[test]
fn a_reading_ahead_of_a_click_is_made_only_for_a_list_with_nothing_kept() {
    let mut lists = Lists::new();
    let off = Seen { on_screen: false, ..IN_VIEW };
    let ticket = lists.ask(L, Moment::Hover, 0, off).expect("nothing kept: read ahead");
    assert!(lists.answered(L, ticket));
    assert!(lists.ask(L, Moment::Hover, 1_000, off).is_none(), "kept now");
    read(&mut lists, 2_000);
}

/// Two accounts' folders of kept pages.
const A: &str = "pages/wren";
const B: &str = "pages/alder";

#[test]
fn copies_are_written_newest_only_and_never_after_the_list_is_retired() {
    let copies = Copies::default();
    let first = copies.hand(A, "playlist:p").unwrap();
    let second = copies.hand(A, "playlist:p").unwrap();
    assert!(!copies.newest(A, "playlist:p", first));
    assert!(copies.newest(A, "playlist:p", second));
    // Another account's copy of the same list is its own.
    let theirs = copies.hand(B, "playlist:p").unwrap();
    assert!(copies.newest(B, "playlist:p", theirs) && copies.newest(A, "playlist:p", second));
    // Dropped: what was queued is skipped; the removal queued with the fence is made while
    // nothing newer was handed over.
    let fence = copies.fence(A, "playlist:p");
    assert!(!copies.newest(A, "playlist:p", second));
    assert!(copies.newest(A, "playlist:p", fence));
    let after = copies.hand(A, "playlist:p").unwrap();
    assert!(!copies.newest(A, "playlist:p", fence), "a copy handed after the fence is not removed");
    assert!(copies.newest(A, "playlist:p", after));
    // Dropped by a prefix: each list of the account with a copy, with its own fence.
    let other = copies.hand(A, "playlist:q").unwrap();
    let fenced = copies.fence_prefix(A, "playlist:");
    assert_eq!(fenced.iter().map(|(key, _)| key.as_str()).collect::<Vec<_>>(), ["playlist:p", "playlist:q"]);
    assert!(!copies.newest(A, "playlist:q", other) && !copies.newest(A, "playlist:p", after));
    assert!(fenced.iter().all(|(key, fence)| copies.newest(A, key, *fence)));
    assert!(copies.newest(B, "playlist:p", theirs), "another account's is left alone");
    // Deleted: nothing queued or handed after is written.
    let third = copies.hand(A, "playlist:p").unwrap();
    copies.retire(A, "playlist:p");
    assert!(!copies.newest(A, "playlist:p", third));
    assert_eq!(copies.hand(A, "playlist:p"), None);
}

#[test]
fn signing_out_and_back_in_shares_one_order_for_the_same_files() {
    // A write queued before the sign-out, and the same account's newer one after it: the older
    // is never made after the newer (the order is the account's and the list's, not the turn's).
    let copies = Copies::default();
    let before = copies.hand(A, "playlist:p").unwrap();
    // (signed out, and back in to the same account)
    let after = copies.hand(A, "playlist:p").unwrap();
    assert!(!copies.newest(A, "playlist:p", before));
    assert!(copies.newest(A, "playlist:p", after));
    // Deleted after signing back in: the queued write from before is not made either.
    copies.retire(A, "playlist:p");
    assert!(!copies.newest(A, "playlist:p", before) && !copies.newest(A, "playlist:p", after));
}

#[test]
fn a_copy_read_from_the_disk_is_taken_only_if_nothing_newer_is_known() {
    let copies = Copies::default();
    // Nothing ever handed over: the disk's copy is the newest there is.
    let seen = copies.reading(A, "liked");
    assert!(copies.read_fits(A, "liked", seen));
    // A copy handed over while the read was going on: the read is not taken.
    let seen = copies.reading(A, "liked");
    let number = copies.hand(A, "liked").unwrap();
    assert!(!copies.read_fits(A, "liked", seen));
    // Handed over before the read, and not yet on the disk: not taken either.
    let seen = copies.reading(A, "liked");
    assert!(!copies.read_fits(A, "liked", seen));
    copies.wrote(A, "liked", number);
    assert!(copies.read_fits(A, "liked", seen));
    // Retired: never.
    copies.retire(A, "liked");
    assert!(!copies.read_fits(A, "liked", copies.reading(A, "liked")));
}

#[test]
fn a_like_goes_first_and_only_once() {
    let ids = ["b", "c"];
    assert_eq!(like_edit(&ids, "a", true), Edit::Insert(0));
    assert_eq!(like_edit(&ids, "b", true), Edit::Nothing);
    let none: [&str; 0] = [];
    assert_eq!(like_edit(&none, "a", true), Edit::Insert(0));
}

#[test]
fn an_unlike_takes_out_every_copy_from_the_bottom_up() {
    let ids = ["a", "b", "a", "c"];
    assert_eq!(like_edit(&ids, "a", false), Edit::Remove(vec![2, 0]));
    assert_eq!(like_edit(&ids, "z", false), Edit::Nothing);
}

#[test]
fn the_song_at_the_top_of_the_view_stays_there_when_rows_come_in_above_it() {
    let old = ["a", "b", "c", "d", "e"];
    let new = ["x", "y", "a", "b", "c", "d", "e"];
    assert_eq!(kept_place(&old, &new, 3), Some(5));
    // Rows coming in below the view change nothing.
    let below = ["a", "b", "c", "d", "x", "e"];
    assert_eq!(kept_place(&old, &below, 2), Some(2));
}

#[test]
fn rows_going_above_the_view_move_it_up_with_them() {
    let old = ["a", "b", "c", "d", "e"];
    let new = ["a", "d", "e"];
    assert_eq!(kept_place(&old, &new, 3), Some(1));
}

#[test]
fn the_top_song_gone_leaves_the_one_that_came_up_into_its_place() {
    let old = ["a", "b", "c", "d"];
    let new = ["a", "c", "d"];
    assert_eq!(kept_place(&old, &new, 1), Some(1));
    // Everything from the top of the view down gone: just after the last one still there.
    let cut = ["a", "b"];
    assert_eq!(kept_place(&old, &cut, 2), Some(2));
    let none: [&str; 0] = [];
    assert_eq!(kept_place(&old, &none, 1), None);
    assert_eq!(kept_place(&old, &new, 9), None);
}

#[test]
fn a_song_in_the_list_twice_keeps_the_same_copy_in_view() {
    let old = ["a", "b", "a", "c"];
    let new = ["x", "a", "b", "a", "c"];
    assert_eq!(kept_place(&old, &new, 2), Some(3));
}

#[test]
fn a_selection_follows_its_songs() {
    let old = ["a", "b", "a", "c"];
    let chosen = chosen_at(&old, [2, 3]);
    assert_eq!(chosen, vec![("a".to_string(), 1), ("c".to_string(), 0)]);
    let new = ["x", "a", "b", "a", "c"];
    assert_eq!(places_of(&new, &chosen), vec![3, 4]);
    // A chosen song that went is let go.
    let gone = ["a", "b", "x"];
    assert_eq!(places_of(&gone, &chosen), Vec::<usize>::new());
}

#[test]
fn a_failure_that_would_have_been_passed_over_changes_nothing_but_frees_its_slot() {
    let mut lists = Lists::new();
    let ticket = lists.ask(L, Moment::Forced, 0, IN_VIEW).expect("asked");
    // Offline on and off: an answer to it would not be taken; nor is its failure counted.
    lists.offline(true);
    lists.offline(false);
    assert!(!lists.failed(L, ticket, 10));
    assert!(lists.ask(L, Moment::Forced, 20, IN_VIEW).is_some(), "no back-off, and its slot is free");
    // A failure that counts backs off.
    let mut lists = Lists::new();
    let ticket = lists.ask(L, Moment::Forced, 0, IN_VIEW).expect("asked");
    assert!(lists.failed(L, ticket, 10));
    assert!(lists.ask(L, Moment::Tick, 20, IN_VIEW).is_none());
    // One asked before an own change was answered: passed over as an answer would be.
    let mut lists = Lists::new();
    let ticket = lists.ask(L, Moment::Forced, 0, IN_VIEW).expect("asked");
    lists.changing(L);
    lists.changed(L);
    assert!(!lists.failed(L, ticket, 10));
    assert!(lists.owed_now(L), "and asked again");
}

#[test]
fn ctrl_r_during_a_reading_is_owed_and_made_whole_once_that_reading_ends() {
    let mut lists = Lists::new();
    let tick = lists.ask(L, Moment::Opened, 0, IN_VIEW).expect("asked");
    assert!(!tick.forced());
    assert!(lists.ask(L, Moment::Forced, 10, IN_VIEW).is_none(), "one out");
    assert!(!lists.owed_now(L));
    assert!(lists.answered(L, tick));
    assert!(lists.owed_now(L), "owed as soon as the reading is in");
    let again = lists.ask(L, Moment::Changed, 20, IN_VIEW).expect("asked");
    assert!(again.forced(), "it does all a Ctrl+R does");
    assert!(lists.answered(L, again));
    assert!(!lists.owed_now(L));
}

#[test]
fn an_own_change_to_the_playlists_voids_side_bar_readings_asked_before_it_and_one_is_made_after() {
    let mut lists = Lists::new();
    let old = lists.ask(SIDEBAR, Moment::Front, 0, IN_VIEW).expect("asked");
    lists.changing(SIDEBAR);
    // The change's own reading is owed while one is out.
    assert!(lists.ask(SIDEBAR, Moment::Changed, 5, IN_VIEW).is_none());
    lists.changed(SIDEBAR);
    assert!(!lists.answered(SIDEBAR, old), "the old name is not taken");
    assert!(lists.owed_now(SIDEBAR), "and the side bar is read again at once");
    assert!(lists.ask(SIDEBAR, Moment::Changed, 10, IN_VIEW).is_some());
}

#[test]
fn a_ctrl_r_owed_behind_a_failed_reading_is_asked_at_once_and_an_automatic_one_wakes_after_the_back_off() {
    // Ctrl+R while a reading is out, and that reading fails.
    let mut lists = Lists::new();
    let first = lists.ask(SIDEBAR, Moment::Front, 0, IN_VIEW).expect("asked");
    lists.started(SIDEBAR, first, 0);
    assert!(lists.ask(SIDEBAR, Moment::Forced, 10, IN_VIEW).is_none(), "one out at a time");
    assert!(lists.failed(SIDEBAR, first, 20));
    assert!(lists.owed_forced(SIDEBAR), "the person's Ctrl+R is owed");
    let again = lists.ask(SIDEBAR, Moment::Forced, 20, IN_VIEW).expect("a Ctrl+R is not held behind the back-off");
    assert!(again.forced());
    // An automatic reading owed (an own change answered while one was out), and that one fails.
    let mut lists = Lists::new();
    let first = lists.ask(SIDEBAR, Moment::Front, 0, IN_VIEW).expect("asked");
    lists.started(SIDEBAR, first, 0);
    assert!(lists.ask(SIDEBAR, Moment::Changed, 10, IN_VIEW).is_none());
    assert!(lists.failed(SIDEBAR, first, 20));
    assert!(!lists.owed_forced(SIDEBAR));
    assert!(lists.ask(SIDEBAR, Moment::Changed, 30, IN_VIEW).is_none(), "held back by the back-off");
    let wake = lists.owed_wake_ms(SIDEBAR, 30).expect("a wake for it");
    assert!(lists.ask(SIDEBAR, Moment::Changed, wake, IN_VIEW).is_some(), "asked by itself once the back-off allows");
    assert_eq!(lists.owed_wake_ms(SIDEBAR, wake), None);
}

#[test]
fn hearts_read_liked_songs_in_a_shown_window_once_then_every_thirty_seconds_at_most() {
    let mut lists = Lists::new();
    let off = Seen { on_screen: false, ..IN_VIEW };
    assert!(lists.ask(L, Moment::Hearts, 0, Seen { window_shown: false, ..off }).is_none());
    assert!(lists.ask(L, Moment::Hearts, 0, Seen { offline: true, ..off }).is_none());
    let ticket = lists.ask(L, Moment::Hearts, 0, off).expect("asked, never read");
    assert!(lists.ask(L, Moment::Hearts, 10, off).is_none(), "one at a time");
    lists.started(L, ticket, 10);
    assert!(lists.answered(L, ticket));
    assert!(lists.ask(L, Moment::Hearts, 20_000, off).is_none(), "read 20 s ago");
    assert!(lists.ask(L, Moment::Hearts, 31_000, off).is_some(), "30 s on, while such a heart is drawn");
}

#[test]
fn the_first_row_in_view_is_the_first_below_the_controls_once_they_stick() {
    // At 820x560 the cover is about 188 px with its margin: the rows start below it.
    let rows_top = 188.0 + HEADER_TAIL;
    assert_eq!(first_visible_row(0.0, rows_top), None);
    assert_eq!(first_visible_row(150.0, rows_top), None, "not stuck yet, still above the rows");
    // Stuck: the controls' 72 px hide what lies under them.
    assert_eq!(first_visible_row(rows_top - BAR_HEIGHT + 1.0, rows_top), Some(0));
    assert_eq!(first_visible_row(rows_top - BAR_HEIGHT + ROW_HEIGHT * 3.0 + 1.0, rows_top), Some(3));
    // The view's top alone would say row 4 here: the row behind the controls is not the one seen.
    assert_eq!(first_visible_row(rows_top + ROW_HEIGHT * 4.0 + 1.0, rows_top), Some(5));
}

#[test]
fn places_and_copies_follow_their_songs_in_one_pass() {
    let ids: Vec<String> = (0..1000).map(|n| format!("s{}", n % 600)).collect();
    let rows: Vec<usize> = (0..1000).step_by(2).collect();
    let chosen = chosen_at(&ids, rows.iter().copied());
    assert_eq!(chosen.len(), 500);
    assert_eq!(chosen[0], ("s0".to_string(), 0));
    assert_eq!(chosen[300], ("s0".to_string(), 1), "row 600 is the second copy of s0");
    assert_eq!(places_of(&ids, &chosen), rows);
    // A copy no longer there is left out.
    let fewer: Vec<String> = ids[..700].to_vec();
    assert_eq!(places_of(&fewer, &chosen).len(), 350);
    assert!(chosen_at(&ids, [5000]).is_empty(), "a row past the end is no song");
}

#[test]
fn a_playlist_no_longer_listed_is_retired_and_a_changed_one_is_followed() {
    assert_eq!(retired_playlists(&["a", "b", "c"], &["c", "a"]), vec!["b".to_string()]);
    assert!(retired_playlists::<&str>(&[], &["a"]).is_empty());
    assert!(listing_differs(Some(("Porch", 3)), ("Porch", 1)));
    assert!(listing_differs(Some(("Porch", 3)), ("Veranda", 3)));
    assert!(!listing_differs(Some(("Porch", 3)), ("Porch", 3)));
    assert!(!listing_differs(None, ("Porch", 3)), "not listed: nothing to follow");
}

/// C66 (X19, fault 4): a held remove (one request, then the client's 30 s) and a held add (a
/// look at the playlist, then the write: twice that) both end by the same limit, 20 s from the
/// press, however many requests the edit made on the way.
#[test]
fn c66_an_add_and_a_remove_both_end_at_the_limit_from_the_press() {
    let mut limits = EditLimits::default();
    let remove = limits.start(1_000);
    let add = limits.start(1_500);
    assert_eq!(limits.next_ms(), Some(1_000 + EDIT_LIMIT_MS));
    // The add's look at the playlist answered in time: it carries on, under the same limit.
    assert!(limits.waits(add));
    assert!(limits.due(1_000 + EDIT_LIMIT_MS - 1).is_empty());
    assert_eq!(limits.due(1_000 + EDIT_LIMIT_MS), vec![remove]);
    assert!(!limits.waits(remove));
    assert_eq!(limits.next_ms(), Some(1_500 + EDIT_LIMIT_MS), "the add's limit counts from its press");
    assert_eq!(limits.due(60_000), vec![add]);
    assert_eq!(limits.next_ms(), None);
    assert!(limits.due(120_000).is_empty(), "each is said once");
}

/// C66: an answer in time ends the edit (no limit for it after); one that comes just after the
/// limit spoke is late: not taken, and the limit is not said twice.
#[test]
fn c66_an_answer_just_after_the_limit_is_late_and_nothing_is_said_twice() {
    let mut limits = EditLimits::default();
    let in_time = limits.start(0);
    assert!(limits.answered(in_time));
    assert!(limits.due(EDIT_LIMIT_MS).is_empty(), "answered: no limit");
    let held = limits.start(0);
    assert_eq!(limits.due(EDIT_LIMIT_MS), vec![held]);
    assert!(!limits.answered(held), "the answer 1 ms after the limit is late");
    assert!(!limits.answered(held));
    assert!(limits.due(EDIT_LIMIT_MS + 1).is_empty());
}

/// WIN-ADD-HELD-ROWS: a song is on its way into its playlist from the press until the add ends, however it ends.
#[test]
fn a_song_is_being_added_until_its_add_is_answered_or_given_up() {
    let mut limits = EditLimits::default();
    let song = |id: &str| vec![id.to_string()];
    let (first, second, other, remove) = (limits.start(0), limits.start(1_000), limits.start(1_000), limits.start(1_000));
    limits.adds(first, "p", vec!["fern".into(), "gorse".into()]);
    limits.adds(second, "p", song("hazel"));
    limits.adds(other, "q", song("iris"));
    let on_way = |limits: &EditLimits, playlist: &str| {
        let mut songs = limits.being_added(playlist);
        songs.sort_unstable();
        songs
    };
    assert_eq!(on_way(&limits, "p"), ["fern", "gorse", "hazel"]);
    // The look at the playlist found one of them there.
    limits.adds(first, "p", song("gorse"));
    assert_eq!(on_way(&limits, "p"), ["gorse", "hazel"]);
    assert!(limits.answered(remove));
    assert!(limits.answered(second));
    assert_eq!(on_way(&limits, "p"), ["gorse"]);
    assert_eq!(limits.due(EDIT_LIMIT_MS), vec![first]);
    assert!(on_way(&limits, "p").is_empty(), "given up");
    limits.adds(first, "p", song("gorse"));
    assert!(on_way(&limits, "p").is_empty(), "an ended add has nothing on its way");
    assert_eq!(on_way(&limits, "q"), ["iris"]);
    limits.forget();
    assert!(on_way(&limits, "q").is_empty());
}

/// WIN-ADD-HELD-LATERS: a song said not to have been added is told once when a reading has it after all, and not at all
/// once a later add of it was answered.
#[test]
fn a_song_said_not_added_is_found_in_its_playlist_once() {
    let mut limits = EditLimits::default();
    let songs = |ids: &[&str]| ids.iter().map(|id| id.to_string()).collect::<Vec<_>>();
    assert!(!limits.found_added("p", ["fern"].into_iter()), "nothing was said of it");
    limits.said_not_added("p", &songs(&["fern", "gorse"]));
    limits.said_not_added("p", &songs(&["fern"]));
    assert!(!limits.found_added("p", ["alder"].into_iter()), "not there");
    assert!(!limits.found_added("q", ["fern"].into_iter()), "another playlist");
    assert!(limits.found_added("p", ["alder", "fern"].into_iter()));
    assert!(!limits.found_added("p", ["alder", "fern"].into_iter()), "once");
    assert!(limits.found_added("p", ["alder", "fern", "gorse"].into_iter()), "the other, done later");
    limits.said_not_added("p", &songs(&["hazel"]));
    limits.added("p", &songs(&["hazel"]));
    assert!(!limits.found_added("p", ["hazel"].into_iter()), "its later add has asked");
    limits.said_not_added("p", &songs(&["iris"]));
    limits.forget();
    assert!(!limits.found_added("p", ["iris"].into_iter()), "another account");
}

/// C66: sign-out: an edit of the last account is neither answered nor said to have failed.
#[test]
fn c66_sign_out_forgets_the_edits_waiting() {
    let mut limits = EditLimits::default();
    let edit = limits.start(0);
    limits.forget();
    assert!(limits.due(EDIT_LIMIT_MS).is_empty());
    assert!(!limits.answered(edit));
    assert!(limits.start(0) > edit, "numbers are never handed out twice");
}

#[test]
fn playlist_outbox_coalesces_paces_at_one_per_second_expires_at_three_seconds_and_clears() {
    use crate::link::message::PlaylistHint;
    let mut out = PlaylistOutbox::default();
    out.note(Some("p1"), 100);
    out.note(Some("p2"), 150);
    assert_eq!(out.next_ms(150), Some(250));
    assert_eq!(out.take(249, 1), None, "waits 150 ms coalesce window");
    assert_eq!(out.take(250, 1), Some(PlaylistHint::Ids(vec!["p1".into(), "p2".into()])));

    // Pacing: at most 1 take per second (1,000 ms spacing on bursts).
    out.note(Some("p3"), 300);
    assert_eq!(out.next_ms(300), Some(1_250));
    assert_eq!(out.take(1_249, 1), None);
    assert_eq!(out.take(1_250, 1), Some(PlaylistHint::Ids(vec!["p3".into()])));
    out.note(Some("p4"), 1_300);
    assert_eq!(out.take(2_249, 1), None);
    assert_eq!(out.take(2_250, 1), Some(PlaylistHint::Ids(vec!["p4".into()])));

    // Single edit after quiet gap still leaves after 150 ms coalesce.
    out.note(Some("p4b"), 5_000);
    assert_eq!(out.next_ms(5_000), Some(5_150));
    assert_eq!(out.take(5_150, 1), Some(PlaylistHint::Ids(vec!["p4b".into()])));

    // None (import) or bad id or >4 collapses to All.
    out.note(Some("bad id"), 7_000);
    assert_eq!(out.take(7_200, 1), Some(PlaylistHint::All));
    out.note(None, 9_000);
    assert_eq!(out.take(9_200, 1), Some(PlaylistHint::All));

    // Expiry past 3 s drops without sending; peer_count == 0 or clear() drops too.
    out.note(Some("p5"), 11_000);
    assert_eq!(out.take(14_001, 1), None, "expired past 3 s");
    out.note(Some("p6"), 15_000);
    assert_eq!(out.take(15_200, 0), None, "no peers drops");
    out.note(Some("p7"), 16_000);
    out.clear();
    assert_eq!(out.next_ms(16_000), None);
}

#[test]
fn playlist_hint_moment_keeps_one_trailing_read_while_busy_and_remembers_nothing_while_changing() {
    use crate::link::message::PlaylistHint;
    let h = PlaylistHint::Ids(vec!["p1".into()]);
    assert_eq!(playlist_hint_keys(&h, None, None), vec![SIDEBAR]);
    assert_eq!(playlist_hint_keys(&h, Some("playlist:p1"), None), vec![SIDEBAR, "playlist:p1"]);
    assert_eq!(playlist_hint_keys(&h, Some("playlist:p2"), Some("playlist:p1")), vec![SIDEBAR, "playlist:p1"]);
    assert_eq!(playlist_hint_keys(&h, Some("playlist:p1"), Some("playlist:p1")), vec![SIDEBAR, "playlist:p1"]);
    // F4: no two-key cap — both open and playing playlists are returned when named.
    assert_eq!(
        playlist_hint_keys(&PlaylistHint::Ids(vec!["p1".into(), "p2".into()]), Some("playlist:p2"), Some("playlist:p1")),
        vec![SIDEBAR, "playlist:p2", "playlist:p1"]
    );
    assert_eq!(
        playlist_hint_keys(&PlaylistHint::All, Some("playlist:p2"), Some("playlist:p1")),
        vec![SIDEBAR, "playlist:p2", "playlist:p1"]
    );

    let mut lists = Lists::new();
    // Idle shown online: asks sidebar and open/playing playlist immediately.
    let sb = lists.ask(SIDEBAR, Moment::Hint, 1_000, IN_VIEW).expect("sidebar asked");
    let pl = lists.ask("playlist:p1", Moment::Hint, 1_000, Seen { on_screen: false, ..IN_VIEW }).expect("playing playlist asked");
    // While in flight: keeps one trailing read (`again`).
    assert!(lists.ask("playlist:p1", Moment::Hint, 1_100, IN_VIEW).is_none());
    assert!(lists.answered("playlist:p1", pl));
    assert!(lists.owed_now("playlist:p1"), "trailing read owed after in-flight finishes");
    assert!(lists.answered(SIDEBAR, sb));

    // F3: while an own edit is waiting (`changing > 0`), asks nothing and remembers nothing.
    let t2 = lists.ask("playlist:p1", Moment::Changed, 1_200, IN_VIEW).unwrap();
    assert!(lists.answered("playlist:p1", t2));
    lists.changing("playlist:p1");
    assert!(lists.ask("playlist:p1", Moment::Hint, 1_300, IN_VIEW).is_none());
    assert!(!lists.owed_now("playlist:p1"), "not owed while own edit waits");
    lists.changed("playlist:p1");
    assert!(!lists.owed_now("playlist:p1"), "nothing remembered from hint under fence");
}

#[test]
fn playlist_hint_moment_ignores_hidden_offline_gone_and_backoff() {
    let mut lists = Lists::new();
    let hidden = Seen { window_shown: false, ..IN_VIEW };
    let offline = Seen { offline: true, ..IN_VIEW };
    assert!(lists.ask(SIDEBAR, Moment::Hint, 1_000, hidden).is_none());
    assert!(lists.ask("playlist:p1", Moment::Hint, 1_000, hidden).is_none());
    assert!(!lists.owed_now(SIDEBAR) && !lists.owed_now("playlist:p1"), "hidden must remember nothing");
    assert!(lists.ask(SIDEBAR, Moment::Hint, 1_000, offline).is_none());
    assert!(lists.ask("playlist:p1", Moment::Hint, 1_000, offline).is_none());

    // Gone playlist ignored.
    lists.deleted("playlist:gone");
    assert!(lists.ask("playlist:gone", Moment::Hint, 1_000, IN_VIEW).is_none());

    // Backing off ignored (and does not set again).
    let failed = lists.ask("playlist:p2", Moment::Opened, 1_000, IN_VIEW).unwrap();
    lists.failed("playlist:p2", failed, 1_100);
    assert!(lists.ask("playlist:p2", Moment::Hint, 2_000, IN_VIEW).is_none());
    assert!(!lists.owed_now("playlist:p2"));
}

#[test]
fn kept_sidebar_playlists_filters_deduplicates_and_normalizes() {
    use crate::model::{Playlist, Song};

    let secret = crate::link::text::base64(&[7u8; 32]);
    let link_record = format!(r#"{{"nexus_music_link":1,"secret":"{secret}"}}"#);
    let make = |id: &str, name: &str, comment: &str, songs: usize, age_ms: u64| KeptPlaylist {
        playlist: Playlist {
            id: id.into(),
            name: name.into(),
            comment: comment.into(),
            song_count: 99,
            cover_art: format!("pl-{id}"),
            songs: vec![Song::default()],
            ..Default::default()
        },
        songs,
        age_ms,
    };

    let rows = kept_sidebar_playlists(vec![
        make("", "No Id", "", 2, 100),
        make("empty-name", "", "", 2, 100),
        make("link-secret", "Hidden Link", &link_record, 1, 100),
        make("b", "Older B", "", 1, 5_000),
        make("b", "Newer B", "", 4, 1_000),
        make("a", "Trip", "for the flight", 3, 2_000),
    ]);

    assert_eq!(rows.len(), 2);
    assert_eq!((rows[0].id.as_str(), rows[0].name.as_str(), rows[0].song_count, rows[0].cover_art.as_str()), ("a", "Trip", 3, "pl-a"));
    assert_eq!((rows[1].id.as_str(), rows[1].name.as_str(), rows[1].song_count, rows[1].cover_art.as_str()), ("b", "Newer B", 4, "pl-b"));
    assert!(rows.iter().all(|p| p.songs.is_empty()), "sidebar entries hold metadata only");
}

#[test]
fn sidebar_read_and_reading_prefix_track_server_answers_and_copy_generations() {
    let mut lists = Lists::new();
    assert!(!lists.sidebar_read());
    let first = lists.ask(SIDEBAR, Moment::Forced, 1_000, IN_VIEW).unwrap();
    lists.failed(SIDEBAR, first, 1_100);
    assert!(!lists.sidebar_read(), "a failed read does not mark the side bar read");
    let second = lists.ask(SIDEBAR, Moment::Forced, 2_000, IN_VIEW).unwrap();
    assert!(lists.answered(SIDEBAR, second));
    assert!(lists.sidebar_read());
    lists.new_turn(2);
    assert!(!lists.sidebar_read(), "a new account turn clears sidebar_read");

    let copies = Copies::default();
    let n = copies.hand("acct", "playlist:p1").unwrap();
    copies.wrote("acct", "playlist:p1", n);
    let other = copies.hand("other", "playlist:p9").unwrap();
    copies.wrote("other", "playlist:p9", other);
    let snap = copies.reading_prefix("acct", "playlist:");
    assert_eq!(snap.get("playlist:p1").copied(), Some(n));
    assert!(!snap.contains_key("playlist:p9"));
    assert!(copies.read_fits("acct", "playlist:p1", snap["playlist:p1"]));
    let newer = copies.hand("acct", "playlist:p1").unwrap();
    copies.wrote("acct", "playlist:p1", newer);
    assert!(!copies.read_fits("acct", "playlist:p1", snap["playlist:p1"]), "snapshot rejects copy written after scan began");
    copies.retire("acct", "playlist:p1");
    assert!(!copies.read_fits("acct", "playlist:p1", newer), "retired playlist never fits");
}

#[test]
fn mark_and_may_keep_guard_outside_reads_against_own_edits_and_fences() {
    let mut lists = Lists::new();
    let clean = lists.mark();
    assert!(lists.may_keep(L, clean), "clean list allows keeping");
    assert!(!lists.sidebar_read(), "may_keep never marks sidebar read");
    assert!(lists.age_ms(L, 1_000).is_none(), "may_keep never records a reading age");

    // In-flight edit begun before the mark: refused both while changing and once settled.
    lists.changing(L);
    let during_edit = lists.mark();
    assert!(!lists.may_keep(L, during_edit), "in-flight change refuses keeping");
    lists.changed(L);
    assert_eq!(lists.in_flight(L), 0);
    assert!(!lists.may_keep(L, during_edit), "change settled after mark still refuses keeping");

    // A mark taken after the edit settled is accepted again.
    let after_edit = lists.mark();
    assert!(lists.may_keep(L, after_edit));

    // In-flight edit begun after the mark is also refused while in flight and once settled.
    lists.changing(L);
    assert!(!lists.may_keep(L, after_edit));
    lists.changed(L);
    assert!(!lists.may_keep(L, after_edit));

    // Outdated (fence) after the mark refuses keeping; a fresh mark afterwards succeeds.
    let before_outdated = lists.mark();
    lists.outdated(L, 5_000);
    assert!(!lists.may_keep(L, before_outdated));
    assert!(lists.may_keep(L, lists.mark()));

    // Offline mode switched on after the mark refuses keeping; a mark taken after back online succeeds.
    let before_offline = lists.mark();
    lists.offline(true);
    assert!(!lists.may_keep(L, before_offline));
    lists.offline(false);
    assert!(!lists.may_keep(L, before_offline));
    assert!(lists.may_keep(L, lists.mark()));

    // Deleted list refuses keeping even for a fresh mark.
    lists.deleted(L);
    assert!(!lists.may_keep(L, lists.mark()));

    // Account turn change refuses marks from the prior turn.
    let prev_turn = lists.mark();
    lists.new_turn(2);
    assert!(!lists.may_keep("playlist:other", prev_turn));
    assert!(lists.may_keep("playlist:other", lists.mark()));
}

#[test]
fn playlist_needs_keep_checks_missing_name_and_changed_without_comparing_counts() {
    use crate::model::Playlist;

    let pl = |id: &str, name: &str, changed: &str, song_count: u32| Playlist {
        id: id.into(),
        name: name.into(),
        changed: changed.into(),
        song_count,
        ..Default::default()
    };

    // Missing kept page: read even when `changed` is empty.
    let listed = pl("p", "Offline Test", "", 4);
    assert!(playlist_needs_keep(&listed, None, None));

    // Empty `changed` with kept page and same name: do NOT re-read, even when counts differ.
    let kept = pl("p", "Offline Test", "", 2);
    assert!(!playlist_needs_keep(&listed, Some(&kept), None));
    assert!(!playlist_needs_keep(&pl("p", "Offline Test", "", 99), Some(&pl("p", "Offline Test", "2026-12-30T10:00:00Z", 2)), None));

    // Non-empty `changed`: reads when it differs (including kept empty), skips when equal even if count differs.
    let listed_v2 = pl("p", "Offline Test", "2026-12-30T11:00:00Z", 7);
    assert!(playlist_needs_keep(&listed_v2, Some(&kept), None));
    assert!(playlist_needs_keep(&listed_v2, Some(&pl("p", "Offline Test", "2026-12-30T10:00:00Z", 7)), None));
    assert!(!playlist_needs_keep(&listed_v2, Some(&pl("p", "Offline Test", "2026-12-30T11:00:00Z", 2)), None));

    // Renamed on the server: reads even when `changed` is empty or unchanged.
    assert!(playlist_needs_keep(&pl("p", "Renamed", "", 2), Some(&kept), None));
    assert!(playlist_needs_keep(&pl("p", "Renamed", "t1", 2), Some(&pl("p", "Offline Test", "t1", 2)), None));

    // Per-run "tried at these figures" mark suppresses repeat reads at the same (name, changed),
    // and allows a fresh try when either name or changed moves.
    let mark_v2 = ListedMark::of(&listed_v2);
    assert!(!playlist_needs_keep(&listed_v2, None, Some(&mark_v2)));
    assert!(!playlist_needs_keep(&listed_v2, Some(&kept), Some(&mark_v2)));
    assert!(playlist_needs_keep(&pl("p", "Offline Test", "2026-12-30T12:00:00Z", 7), Some(&kept), Some(&mark_v2)));
    assert!(playlist_needs_keep(&pl("p", "Renamed", "2026-12-30T11:00:00Z", 7), Some(&kept), Some(&mark_v2)));

    // Empty id and linking records are never kept.
    assert!(!playlist_needs_keep(&pl("", "Blank", "t1", 1), None, None));
    let link = Playlist { comment: r#"{"nexus_music_link":2,"key":"later"}"#.into(), ..pl("link", "Link", "t1", 1) };
    assert!(!playlist_needs_keep(&link, None, None));
}

#[test]
fn no_check_or_tick_while_an_own_change_waits_and_checked_again_when_it_ends() {
    // Page on screen: an in-flight read passed over during an own change marks `again`, and the
    // page is past `LOOK_EVERY_MS` — while `changing > 0`, neither `next_check_ms`, `Tick`, nor
    // `Changed` asks again. Once the change settles, `next_check_ms` is due at once and one
    // read goes out and is taken.
    let mut lists = read_at(0);
    let stale = lists.ask(L, Moment::Forced, 1_000, IN_VIEW).unwrap();
    lists.changing(L);
    assert!(!lists.answered(L, stale));
    let due = LOOK_EVERY_MS + 5_000;
    assert_eq!(lists.next_check_ms(L, due, IN_VIEW), None, "no check while own change waits");
    assert!(lists.ask(L, Moment::Tick, due, IN_VIEW).is_none(), "no Tick while own change waits");
    assert!(lists.ask(L, Moment::Changed, due, IN_VIEW).is_none(), "no Changed while own change waits");

    // Two overlapping changes: still quiet after the first settles.
    lists.changing(L);
    lists.changed(L);
    assert_eq!(lists.in_flight(L), 1);
    assert_eq!(lists.next_check_ms(L, due + 500, IN_VIEW), None);
    assert!(lists.ask(L, Moment::Tick, due + 500, IN_VIEW).is_none());

    // Final change settles: due at once, one read goes out and is taken.
    lists.changed(L);
    assert_eq!(lists.in_flight(L), 0);
    assert_eq!(lists.next_check_ms(L, due + 1_000, IN_VIEW), Some(due + 1_000));
    let fresh = lists.ask(L, Moment::Tick, due + 1_000, IN_VIEW).expect("read once after settlement");
    assert!(lists.answered(L, fresh));

    // Side bar follows the same rule while a playlist edit is in flight.
    let mut bar = Lists::new();
    let first = bar.ask(SIDEBAR, Moment::Front, 0, IN_VIEW).unwrap();
    assert!(bar.answered(SIDEBAR, first));
    bar.changing(SIDEBAR);
    let bar_due = SIDEBAR_EVERY_MS + 5_000;
    assert_eq!(bar.next_check_ms(SIDEBAR, bar_due, IN_VIEW), None);
    assert!(bar.ask(SIDEBAR, Moment::Tick, bar_due, IN_VIEW).is_none());
    assert!(bar.ask(SIDEBAR, Moment::Changed, bar_due, IN_VIEW).is_none());
    bar.changed(SIDEBAR);
    assert_eq!(bar.next_check_ms(SIDEBAR, bar_due + 100, IN_VIEW), Some(bar_due + 100));
    let after = bar.ask(SIDEBAR, Moment::Tick, bar_due + 100, IN_VIEW).expect("sidebar read after settlement");
    assert!(bar.answered(SIDEBAR, after));
}
