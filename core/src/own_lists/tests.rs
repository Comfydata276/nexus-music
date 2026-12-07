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
fn the_side_bar_is_asked_for_on_coming_to_the_front_at_most_every_thirty_seconds() {
    let mut lists = Lists::new();
    let hidden = Seen { window_shown: false, ..IN_VIEW };
    assert!(lists.ask(SIDEBAR, Moment::Front, 0, hidden).is_none(), "not while hidden");
    let ticket = lists.ask(SIDEBAR, Moment::Front, 0, IN_VIEW).expect("asked");
    assert!(lists.answered(SIDEBAR, ticket));
    assert!(lists.ask(SIDEBAR, Moment::Front, SIDEBAR_EVERY_MS - 1, IN_VIEW).is_none());
    assert!(lists.ask(SIDEBAR, Moment::Tick, 10 * SIDEBAR_EVERY_MS, IN_VIEW).is_none(), "never by the check");
    assert!(lists.ask(SIDEBAR, Moment::Opened, 10 * SIDEBAR_EVERY_MS, IN_VIEW).is_none());
    assert!(lists.ask(SIDEBAR, Moment::Front, SIDEBAR_EVERY_MS, IN_VIEW).is_some());
    assert_eq!(lists.next_check_ms(SIDEBAR, 0, IN_VIEW), None);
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

#[test]
fn copies_are_written_newest_only_and_never_after_the_list_is_retired() {
    let copies = Copies::default();
    let first = copies.hand(1, "playlist:p").unwrap();
    let second = copies.hand(1, "playlist:p").unwrap();
    assert!(!copies.newest(1, "playlist:p", first));
    assert!(copies.newest(1, "playlist:p", second));
    // Another account's copy of the same list is its own.
    let theirs = copies.hand(2, "playlist:p").unwrap();
    assert!(copies.newest(2, "playlist:p", theirs) && copies.newest(1, "playlist:p", second));
    // Dropped: what was queued is skipped; the removal queued with the fence is made while
    // nothing newer was handed over.
    let fence = copies.fence(1, "playlist:p");
    assert!(!copies.newest(1, "playlist:p", second));
    assert!(copies.newest(1, "playlist:p", fence));
    let after = copies.hand(1, "playlist:p").unwrap();
    assert!(!copies.newest(1, "playlist:p", fence), "a copy handed after the fence is not removed");
    assert!(copies.newest(1, "playlist:p", after));
    // Dropped by a prefix: each list of the turn with a copy, with its own fence.
    let other = copies.hand(1, "playlist:q").unwrap();
    let fenced = copies.fence_prefix(1, "playlist:");
    assert_eq!(fenced.iter().map(|(key, _)| key.as_str()).collect::<Vec<_>>(), ["playlist:p", "playlist:q"]);
    assert!(!copies.newest(1, "playlist:q", other) && !copies.newest(1, "playlist:p", after));
    assert!(fenced.iter().all(|(key, fence)| copies.newest(1, key, *fence)));
    assert!(copies.newest(2, "playlist:p", theirs), "another account's is left alone");
    // Deleted: nothing queued or handed after is written.
    let third = copies.hand(1, "playlist:p").unwrap();
    copies.retire(1, "playlist:p");
    assert!(!copies.newest(1, "playlist:p", third));
    assert_eq!(copies.hand(1, "playlist:p"), None);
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
