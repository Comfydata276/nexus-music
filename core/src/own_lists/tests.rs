use super::*;

const IN_VIEW: Seen = Seen { on_screen: true, window_shown: true, offline: false };

fn read_at(ms: u64) -> ListReads {
    let mut reads = ListReads::default();
    reads.kept_from(ms);
    reads
}

#[test]
fn opening_asks_unless_the_reading_is_under_five_seconds_old() {
    let never = ListReads::default();
    assert!(never.due(Moment::Opened, 1_000, IN_VIEW), "nothing kept: ask");
    let reads = read_at(10_000);
    assert!(!reads.due(Moment::Opened, 10_000 + FRESH_MS - 1, IN_VIEW));
    assert!(reads.due(Moment::Opened, 10_000 + FRESH_MS, IN_VIEW));
    // Going out and straight back in, twenty seconds on: asked (the old figure was 30 s).
    assert!(reads.due(Moment::Opened, 30_000, IN_VIEW));
}

#[test]
fn coming_to_the_front_asks_for_the_list_on_screen_only() {
    let reads = read_at(0);
    assert!(reads.due(Moment::Front, 6_000, IN_VIEW));
    assert!(!reads.due(Moment::Front, 4_000, IN_VIEW), "read under 5 s ago");
    assert!(!reads.due(Moment::Front, 6_000, Seen { on_screen: false, ..IN_VIEW }));
    assert!(!reads.due(Moment::Front, 6_000, Seen { offline: true, ..IN_VIEW }));
    assert!(!reads.due(Moment::Front, 6_000, Seen { window_shown: false, ..IN_VIEW }));
}

#[test]
fn on_screen_it_is_asked_for_at_most_every_thirty_seconds() {
    let reads = read_at(0);
    for now in (0..LOOK_EVERY_MS).step_by(CHECK_EVERY_MS as usize) {
        assert!(!reads.due(Moment::Tick, now, IN_VIEW), "at {now} ms");
    }
    assert!(reads.due(Moment::Tick, LOOK_EVERY_MS, IN_VIEW));
}

#[test]
fn nothing_is_asked_hidden_off_screen_or_offline() {
    let reads = read_at(0);
    let late = 10 * LOOK_EVERY_MS;
    assert!(!reads.due(Moment::Tick, late, Seen { window_shown: false, ..IN_VIEW }));
    assert!(!reads.due(Moment::Tick, late, Seen { on_screen: false, ..IN_VIEW }));
    assert!(!reads.due(Moment::Tick, late, Seen { offline: true, ..IN_VIEW }));
    assert!(!reads.due(Moment::Opened, late, Seen { offline: true, ..IN_VIEW }));
}

#[test]
fn an_ask_out_is_not_repeated_until_answered_or_lost() {
    let mut reads = ListReads::default();
    let ticket = reads.asking(0);
    assert!(!reads.due(Moment::Opened, 1_000, IN_VIEW));
    assert!(!reads.due(Moment::Tick, ASK_LOST_MS - 1, IN_VIEW));
    assert!(reads.due(Moment::Tick, ASK_LOST_MS, IN_VIEW), "taken to be lost");
    reads.failed(ticket);
    assert!(reads.due(Moment::Tick, 1_000, IN_VIEW), "failed, and nothing kept: ask");
}

#[test]
fn an_answer_is_taken_and_dates_the_kept_reading_from_its_asking() {
    let mut reads = ListReads::default();
    let ticket = reads.asking(1_000);
    assert!(reads.answered(ticket));
    assert_eq!(reads.age_ms(3_000), Some(2_000));
    assert!(!reads.due(Moment::Tick, 1_000 + LOOK_EVERY_MS - 1, IN_VIEW));
    assert!(reads.due(Moment::Tick, 1_000 + LOOK_EVERY_MS, IN_VIEW));
}

#[test]
fn an_older_answer_after_a_newer_one_is_not_taken() {
    let mut reads = ListReads::default();
    let first = reads.asking(0);
    let second = reads.asking(70_000);
    assert!(reads.answered(second));
    assert!(reads.took(second));
    assert!(!reads.answered(first));
    assert!(!reads.took(first));
}

#[test]
fn an_answer_asked_while_an_own_change_was_on_its_way_is_passed_over_and_asked_again() {
    let mut reads = read_at(0);
    let before = reads.asking(1_000);
    // A like here, while that ask is out; the server takes it.
    reads.changing();
    // The answer may be from before the like reached the server.
    assert!(!reads.answered(before));
    reads.changed();
    // Asked again at the next check, though the reading is not thirty seconds old.
    assert!(reads.due(Moment::Tick, 6_000, IN_VIEW));
    let after = reads.asking(6_000);
    assert!(reads.answered(after));
    assert!(!reads.due(Moment::Tick, 11_000, IN_VIEW));
}

#[test]
fn an_answer_asked_before_an_own_change_was_answered_is_not_taken() {
    let mut reads = read_at(0);
    reads.changing();
    let during = reads.asking(1_000);
    reads.changed();
    // In after the change was answered, but asked before: it may not have it.
    assert!(!reads.answered(during));
    let after = reads.asking(2_000);
    assert!(reads.answered(after));
}

#[test]
fn a_change_held_offline_holds_every_answer_until_it_is_sent() {
    let mut reads = read_at(0);
    reads.changing();
    for at in [10_000, 50_000] {
        let ticket = reads.asking(at);
        assert!(!reads.answered(ticket));
    }
    assert_eq!(reads.in_flight(), 1);
    reads.changed();
    let ticket = reads.asking(60_000);
    assert!(reads.answered(ticket));
}

#[test]
fn an_own_change_the_copy_cannot_draw_makes_every_earlier_reading_stale() {
    let mut reads = read_at(10_000);
    assert!(!reads.due(Moment::Opened, 11_000, IN_VIEW));
    // Songs added here, taken by the server at 12 s.
    reads.outdated(12_000);
    assert!(reads.due(Moment::Opened, 12_100, IN_VIEW), "opened: asked at once");
    assert!(reads.due(Moment::Front, 12_100, IN_VIEW), "to the front: asked at once");
    assert!(reads.due(Moment::Tick, 12_100, IN_VIEW), "on screen: asked at the next check");
    // A copy kept from before (the page's own, drawn on opening) does not make it fresh.
    reads.kept_from(11_500);
    assert!(reads.due(Moment::Opened, 12_200, IN_VIEW));
    // A reading asked after it does.
    let ticket = reads.asking(12_300);
    assert!(reads.answered(ticket));
    assert!(!reads.due(Moment::Opened, 13_000, IN_VIEW));
    assert!(!reads.due(Moment::Tick, 13_000, IN_VIEW));
    // Still nothing asked offline or off screen.
    reads.outdated(14_000);
    assert!(!reads.due(Moment::Tick, 14_100, Seen { offline: true, ..IN_VIEW }));
    assert!(!reads.due(Moment::Opened, 14_100, Seen { on_screen: false, ..IN_VIEW }));
}

#[test]
fn a_second_part_of_an_answer_is_not_taken_after_an_own_change() {
    let mut reads = ListReads::default();
    let ticket = reads.asking(1_000);
    assert!(reads.answered(ticket), "the first part");
    assert!(reads.took(ticket), "nothing changed here: the second part too");
    // A like made between the two parts: the second part may not have it.
    reads.changing();
    assert!(!reads.took(ticket), "a change on its way");
    reads.changed();
    assert!(!reads.took(ticket), "a change answered after the ask");
    assert!(reads.due(Moment::Tick, 2_000, IN_VIEW), "asked for again at the next check");
    // Another ask's ticket was never taken.
    let other = reads.asking(3_000);
    assert!(!reads.took(other));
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
