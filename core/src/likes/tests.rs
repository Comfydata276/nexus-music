use super::*;

fn send(acts: &[Act]) -> (u64, bool) {
    match acts {
        [Act::Send { write, liked, .. }] => (*write, *liked),
        other => panic!("expected one send, got {other:?}"),
    }
}

#[test]
fn one_write_at_a_time_and_the_last_press_is_what_the_server_ends_with() {
    let mut likes = Likes::new();
    let (first, liked) = send(&likes.press("alder", true, false));
    assert!(liked);
    // Unlike, like, unlike while the like is out: nothing more is sent yet.
    assert!(likes.press("alder", false, false).is_empty());
    assert!(likes.press("alder", true, false).is_empty());
    assert!(likes.press("alder", false, false).is_empty());
    assert_eq!(likes.shown("alder"), Some(false));
    // The like is done: the newest press (unlike) goes, and only it.
    let (second, liked) = send(&likes.result("alder", first, Outcome::Done));
    assert!(!liked);
    assert_eq!(likes.result("alder", second, Outcome::Done), vec![Act::Settled { id: "alder".into(), liked: false }]);
    assert!(!likes.pending("alder"));
}

#[test]
fn presses_that_cancel_out_while_a_write_is_out_send_nothing_more() {
    let mut likes = Likes::new();
    let (first, _) = send(&likes.press("alder", true, false));
    likes.press("alder", false, false);
    likes.press("alder", true, false);
    assert_eq!(likes.result("alder", first, Outcome::Done), vec![Act::Settled { id: "alder".into(), liked: true }]);
}

#[test]
fn a_refusal_of_an_older_press_never_undoes_a_newer_one() {
    let mut likes = Likes::new();
    // Unliked; like (out), then unlike, then like again.
    let (first, _) = send(&likes.press("alder", true, false));
    likes.press("alder", false, false);
    likes.press("alder", true, false);
    // The first like is refused; the newest press is a like too, but a newer one: it is sent in
    // its own right, and the heart stays.
    let acts = likes.result("alder", first, Outcome::Refused);
    let (again, liked) = send(&acts);
    assert!(liked && again != first);
    assert_eq!(likes.shown("alder"), Some(true));
    // Only its own refusal puts the heart back, and the person is told.
    assert_eq!(likes.result("alder", again, Outcome::Refused), vec![Act::Back { id: "alder".into(), liked: false }]);

    // Liked to start with; unlike (out), then like.
    let (unlike, _) = send(&likes.press("birch", false, false));
    likes.press("birch", true, false);
    // The unlike refused: the server still has the like, which the newest press wants.
    assert_eq!(likes.result("birch", unlike, Outcome::Refused), vec![Act::Settled { id: "birch".into(), liked: true }]);
}

#[test]
fn a_stale_result_changes_nothing() {
    let mut likes = Likes::new();
    let (first, _) = send(&likes.press("alder", true, false));
    assert!(likes.result("alder", first + 7, Outcome::Refused).is_empty());
    assert!(likes.pending("alder"));
    assert_eq!(likes.shown("alder"), Some(true));
}

fn check(acts: &[Act]) -> u64 {
    match acts {
        [.., Act::Check { check, .. }] => *check,
        other => panic!("expected a read-back, got {other:?}"),
    }
}

#[test]
fn an_unknown_result_is_settled_against_the_server_before_anything_else() {
    let mut likes = Likes::new();
    let (first, _) = send(&likes.press("alder", true, false));
    likes.press("alder", false, false);
    // Not known: written down, and read back.
    let acts = likes.result("alder", first, Outcome::Unknown);
    assert_eq!(acts[0], Act::Save);
    let one = check(&acts);
    assert!(likes.is_written("alder"));
    // A press meanwhile waits for the read-back out: no second one, and it is written down.
    assert_eq!(likes.press("alder", true, false), vec![Act::Save]);
    // The server has the like (the unknown write did reach it): nothing more to send, and
    // nothing left written down.
    assert_eq!(likes.checked("alder", one, Some(true)), vec![Act::Settled { id: "alder".into(), liked: true }, Act::Save]);
    assert!(likes.written().is_empty());

    let (write, _) = send(&likes.press("birch", true, false));
    let one = check(&likes.result("birch", write, Outcome::Unknown));
    // The server does not have it: sent again.
    let (again, liked) = send(&likes.checked("birch", one, Some(false)));
    assert!(liked && again > write);
}

#[test]
fn only_the_newest_read_back_settles_and_a_failed_one_is_asked_again_after_a_back_off() {
    let mut likes = Likes::new();
    let (write, _) = send(&likes.press("alder", true, false));
    let one = check(&likes.result("alder", write, Outcome::Unknown));
    // The read-back fails: asked again after the lists' back-off, not left dimmed for good.
    assert_eq!(likes.checked("alder", one, None), vec![Act::CheckLater { id: "alder".into(), after_ms: 30_000 }]);
    // A press while it waits sends nothing and asks nothing.
    assert_eq!(likes.press("alder", false, false), vec![Act::Save]);
    let two = check(&likes.retry_check("alder"));
    assert!(two > one);
    // The first read-back's late reply settles nothing.
    assert!(likes.checked("alder", one, Some(false)).is_empty());
    assert!(likes.pending("alder"));
    // Failed again: the back-off doubles.
    assert_eq!(likes.checked("alder", two, None), vec![Act::CheckLater { id: "alder".into(), after_ms: 60_000 }]);
    // The server there again asks at once, without waiting.
    let three = check(&likes.reconnected());
    assert!(likes.retry_check("alder").is_empty(), "the back-off's own retry finds it asked");
    let (_, liked) = send(&likes.checked("alder", three, Some(true)));
    assert!(!liked, "the newest press, an unlike, goes");
}

#[test]
fn offline_the_newest_press_is_held_and_sent_when_the_server_is_back() {
    let mut likes = Likes::new();
    assert_eq!(likes.press("alder", true, true), vec![Act::Save]);
    assert_eq!(likes.press("alder", false, true), vec![Act::Save]);
    assert_eq!(likes.written(), vec![("alder".into(), false)]);
    // Only the newest press is sent (what the server has is not assumed from the heart).
    let (write, liked) = send(&likes.reconnected());
    assert!(!liked);
    assert_eq!(likes.result("alder", write, Outcome::Done), vec![Act::Settled { id: "alder".into(), liked: false }, Act::Save]);
    assert!(likes.written().is_empty());

    likes.press("birch", true, true);
    let (write, liked) = send(&likes.reconnected());
    assert!(liked);
    assert_eq!(likes.result("birch", write, Outcome::Refused), vec![Act::Back { id: "birch".into(), liked: false }, Act::Save]);
}

#[test]
fn a_press_written_down_before_a_restart_is_checked_against_the_server_first() {
    let mut likes = Likes::new();
    likes.restore("alder", true);
    assert!(likes.pending("alder"));
    let one = check(&likes.reconnected());
    let (_, liked) = send(&likes.checked("alder", one, Some(false)));
    assert!(liked);
}

#[test]
fn quitting_with_an_unlike_waiting_behind_a_like_writes_the_unlike_down() {
    // Like, unlike before the like answers, Quit: the unlike is what a restart settles.
    let mut likes = Likes::new();
    send(&likes.press("alder", true, false));
    assert!(likes.press("alder", false, false).is_empty());
    assert!(likes.written().is_empty());
    assert!(likes.exit());
    assert_eq!(likes.written(), vec![("alder".into(), false)]);
    // The restart: read back first (the like committed meanwhile), then the unlike goes.
    let mut after = Likes::new();
    after.restore("alder", false);
    let one = check(&after.reconnected());
    let (_, liked) = send(&after.checked("alder", one, Some(true)));
    assert!(!liked);
}

#[test]
fn a_press_that_replaces_one_written_down_is_written_and_settling_clears_it() {
    // Like offline, reconnect, unlike while the replayed like is out, both settle: nothing is
    // left written down to send the old like again after a restart.
    let mut likes = Likes::new();
    assert_eq!(likes.press("alder", true, true), vec![Act::Save]);
    let (like, _) = send(&likes.reconnected());
    assert_eq!(likes.press("alder", false, false), vec![Act::Save], "the unlike replaces the like written down");
    assert_eq!(likes.written(), vec![("alder".into(), false)]);
    let (unlike, liked) = send(&likes.result("alder", like, Outcome::Done));
    assert!(!liked);
    assert_eq!(likes.result("alder", unlike, Outcome::Done), vec![Act::Settled { id: "alder".into(), liked: false }, Act::Save]);
    assert!(likes.written().is_empty());
    assert!(!likes.exit());
}

#[test]
fn the_server_back_while_a_write_is_out_sends_the_newest_press_when_it_is_in_either_order() {
    // Like (out, slow), Offline on, unlike, Offline off, then the like's answer.
    let mut likes = Likes::new();
    let (like, _) = send(&likes.press("alder", true, false));
    assert_eq!(likes.press("alder", false, true), vec![Act::Save]);
    assert!(likes.reconnected().is_empty(), "the like is still out");
    let (_, liked) = send(&likes.result("alder", like, Outcome::Done));
    assert!(!liked, "the unlike goes as soon as the like is in");

    // The same with the answer before Offline off.
    let mut likes = Likes::new();
    let (like, _) = send(&likes.press("birch", true, false));
    likes.press("birch", false, true);
    assert!(likes.result("birch", like, Outcome::Done).is_empty(), "offline: held");
    let (_, liked) = send(&likes.reconnected());
    assert!(!liked);
}

#[test]
fn songs_are_kept_apart() {
    let mut likes = Likes::new();
    let (alder, _) = send(&likes.press("alder", true, false));
    let (birch, _) = send(&likes.press("birch", true, false));
    assert_ne!(alder, birch);
    likes.result("birch", birch, Outcome::Done);
    assert!(likes.pending("alder") && !likes.pending("birch"));
}

#[test]
fn the_heart_is_the_own_press_then_what_the_server_said_then_its_liked_songs_then_the_songs_word() {
    let mut likes = Likes::new();
    // Before Liked songs is known: the song's own word (a followed song has none: not known).
    assert!(likes.liked("alder", true));
    assert!(!likes.liked("alder", false));
    assert_eq!(likes.liked_known("alder"), None);
    // Liked songs taken: it decides, whatever an older page of the song said.
    assert!(likes.took_list(["birch"]));
    assert!(!likes.liked("alder", true), "a song page kept from before the reading does not decide");
    assert!(likes.liked("birch", false), "nor does a followed song that carries no like");
    // An own press not yet on the server goes over it.
    let (write, _) = send(&likes.press("alder", true, false));
    assert!(likes.liked("alder", false));
    // Taken by the server: the heart stays, with nothing pending.
    assert_eq!(likes.result("alder", write, Outcome::Done), vec![Act::Settled { id: "alder".into(), liked: true }]);
    assert!(!likes.pending("alder") && likes.liked("alder", false));
    // Unliked elsewhere: the next reading says so, and the heart follows (nothing of this PC's
    // holds it on).
    assert!(likes.took_list(["birch"]), "the reading differs from what was heard");
    assert!(!likes.liked("alder", true));
    // The same reading again changes no heart.
    assert!(!likes.took_list(["birch"]));
}

#[test]
fn a_refused_or_read_back_write_leaves_the_heart_as_the_server_has_it() {
    let mut likes = Likes::new();
    likes.took_list(["alder"]);
    let (write, _) = send(&likes.press("alder", false, false));
    likes.result("alder", write, Outcome::Refused);
    assert!(likes.liked("alder", false), "a refused unlike: still liked on the server");
    // A write whose result was not known, read back: the server's word is taken.
    let (write, _) = send(&likes.press("cedar", true, false));
    let check = match likes.result("cedar", write, Outcome::Unknown).as_slice() {
        [.., Act::Check { check, .. }] => *check,
        other => panic!("expected a read-back, got {other:?}"),
    };
    likes.checked("cedar", check, Some(true));
    assert!(!likes.pending("cedar") && likes.liked("cedar", false));
    // With no reading of Liked songs known, what was heard still decides.
    let mut fresh = Likes::new();
    let (write, _) = send(&fresh.press("alder", true, false));
    fresh.result("alder", write, Outcome::Done);
    assert_eq!(fresh.liked_known("alder"), Some(true));
}

#[test]
fn a_kept_copy_stands_for_liked_songs_only_until_a_reading_is_taken() {
    let mut likes = Likes::new();
    assert!(likes.took_kept(["alder"]));
    assert_eq!(likes.liked_known("alder"), Some(true));
    likes.took_list(["birch"]);
    assert!(!likes.took_kept(["alder"]), "an older kept copy never goes over a reading");
    assert_eq!(likes.liked_known("alder"), Some(false));
}

#[test]
fn another_accounts_turn_knows_no_liked_songs() {
    let mut likes = Likes::new();
    likes.took_list(["alder"]);
    likes.forget();
    assert!(!likes.list_known());
    assert_eq!(likes.liked_known("alder"), None);
}

#[test]
fn a_reading_is_taken_by_what_it_changes_and_says_whether_any_heart_did() {
    let mut likes = Likes::new();
    let long: Vec<String> = (0..500).map(|n| format!("song{n}")).collect();
    assert!(likes.took_list(&long), "the first reading");
    assert!(!likes.took_list(&long), "the same again");
    // One liked elsewhere: at the top.
    let mut one_more = long.clone();
    one_more.insert(0, "wren".into());
    assert!(likes.took_list(&one_more));
    assert_eq!(likes.liked_known("wren"), Some(true));
    // One unliked from the middle.
    let mut fewer = one_more.clone();
    fewer.remove(250);
    assert!(likes.took_list(&fewer));
    assert_eq!(likes.liked_known("song249"), Some(false));
    assert_eq!(likes.liked_known("song248"), Some(true));
    // Two swapped: the same songs, no heart changed.
    let mut swapped = fewer.clone();
    swapped.swap(10, 11);
    assert!(!likes.took_list(&swapped));
    // A song in the list twice, one copy taken out: still liked.
    let mut twice = swapped.clone();
    twice.push("song5".into());
    assert!(!likes.took_list(&twice), "a second copy changes no heart");
    let mut once = twice.clone();
    once.remove(once.iter().position(|id| id == "song5").unwrap());
    assert!(!likes.took_list(&once));
    assert_eq!(likes.liked_known("song5"), Some(true));
    // Much changed at once: made again, and right.
    let other: Vec<String> = (0..300).map(|n| format!("other{n}")).collect();
    assert!(likes.took_list(&other));
    assert_eq!(likes.liked_known("song5"), Some(false));
    assert_eq!(likes.liked_known("other7"), Some(true));
    // Back to the first, after a kept copy on another account's turn.
    likes.forget();
    assert!(likes.took_kept(&long));
    assert!(!likes.took_list(&long), "the kept copy was the list");
    assert!(likes.took_list(&one_more));
    assert_eq!(likes.liked_known("wren"), Some(true));
}

// ---- C65: the bar's heart kept up with the server, one song read at the lists' pace ----------

const PACE: u64 = BAR_HEART_EVERY_MS;

fn ask(bar: &mut BarHeart, now: u64, song: &str) -> SongAsk {
    bar.look(now, Some(song), true, false).unwrap_or_else(|| panic!("expected a reading of {song} at {now}"))
}

#[test]
fn c65_a_song_coming_to_the_bar_is_read_at_once_then_at_the_pace_whatever_else() {
    let mut bar = BarHeart::new();
    assert_eq!(bar.next_ms(0, true, false), None, "nothing on the bar: nothing to ask");
    let first = ask(&mut bar, 1_000, "alder");
    assert_eq!(bar.answered(1_200, first.number, Some(true)), Some(("alder".into(), true)));
    assert_eq!(bar.next_ms(1_200, true, false), Some(1_000 + PACE));
    for now in (1_200..1_000 + PACE).step_by(500) {
        assert_eq!(bar.look(now, Some("alder"), true, false), None, "inside the pace at {now}");
    }
    let second = ask(&mut bar, 1_000 + PACE, "alder");
    assert!(second.number > first.number);
}

#[test]
fn c65_the_same_song_on_the_bar_for_an_hour_is_read_every_pace_never_closer() {
    let mut bar = BarHeart::new();
    let mut asked = Vec::new();
    // The app looks every second (more often than it needs); each reading answers in 300 ms.
    let mut out: Option<(u64, u64)> = None;
    for now in (0..3_600_000u64).step_by(100) {
        if let Some((number, at)) = out
            && now >= at + 300
        {
            bar.answered(now, number, Some(false));
            out = None;
        }
        if now % 1_000 == 0
            && let Some(reading) = bar.look(now, Some("alder"), true, false)
        {
            asked.push(now);
            out = Some((reading.number, now));
        }
    }
    assert_eq!(asked.len(), (3_600_000 / PACE) as usize, "one reading per pace: {} in the hour", asked.len());
    assert!(asked.windows(2).all(|pair| pair[1] - pair[0] >= PACE), "never closer than the pace");
}

#[test]
fn c65_nothing_is_asked_hidden_or_offline_and_none_for_the_hour_when_never_shown() {
    let mut bar = BarHeart::new();
    for now in (0..3_600_000u64).step_by(1_000) {
        assert_eq!(bar.look(now, Some("alder"), false, false), None);
        assert_eq!(bar.next_ms(now, false, false), None);
    }
    for now in (0..60_000u64).step_by(1_000) {
        assert_eq!(bar.look(now, Some("alder"), true, true), None);
        assert_eq!(bar.next_ms(now, true, true), None);
    }
}

#[test]
fn c65_the_window_hidden_mid_reading_and_shown_inside_the_pace_asks_once_not_twice() {
    let mut bar = BarHeart::new();
    let reading = ask(&mut bar, 0, "alder");
    assert_eq!(bar.look(500, Some("alder"), false, false), None, "hidden");
    // The answer comes while hidden: still the song's word.
    assert_eq!(bar.answered(800, reading.number, Some(true)), Some(("alder".into(), true)));
    assert_eq!(bar.look(5_000, Some("alder"), true, false), None, "shown again inside the pace");
    assert_eq!(bar.next_ms(5_000, true, false), Some(PACE));
    assert!(bar.look(PACE, Some("alder"), true, false).is_some());
}

#[test]
fn c65_the_song_changing_while_its_reading_is_out_changes_nothing_on_the_new_song() {
    let mut bar = BarHeart::new();
    let mut likes = Likes::new();
    likes.took_list(["birch"]);
    let old = ask(&mut bar, 0, "alder");
    let mark = likes.mark();
    // The song changes: no second reading while one is out.
    assert_eq!(bar.look(400, Some("birch"), true, false), None);
    // The answer is for the old song: taken for nothing.
    assert_eq!(bar.answered(600, old.number, Some(false)), None);
    assert_eq!(likes.liked_known("birch"), Some(true), "the new song's heart is untouched");
    // The new song is read at once.
    let new = ask(&mut bar, 600, "birch");
    assert_eq!(new.id, "birch");
    assert_eq!(bar.answered(700, new.number, Some(false)), Some(("birch".into(), false)));
    assert!(likes.read_song("birch", false, mark));
    assert_eq!(likes.liked_known("birch"), Some(false));
}

#[test]
fn c65_a_press_made_while_a_reading_is_out_stands_and_an_older_reading_never_turns_it_back() {
    let mut likes = Likes::new();
    likes.took_list(Vec::<String>::new());
    let mark = likes.mark();
    // The reading is out; the person likes the song.
    let (write, _) = send(&likes.press("alder", true, false));
    // The reading (asked before the press) says not liked: the press stands.
    assert!(!likes.read_song("alder", false, mark));
    assert_eq!(likes.liked_known("alder"), Some(true));
    // The like is done; the old reading's word still never turns the heart back.
    likes.result("alder", write, Outcome::Done);
    assert!(!likes.read_song("alder", false, mark));
    assert_eq!(likes.liked_known("alder"), Some(true));
    // A reading asked after it is the server's newer word, and is taken.
    let later = likes.mark();
    assert!(likes.read_song("alder", false, later));
    assert_eq!(likes.liked_known("alder"), Some(false));
}

#[test]
fn c65_a_reading_asked_before_liked_songs_was_taken_is_not_taken_and_one_after_is() {
    let mut likes = Likes::new();
    likes.took_list(["alder"]);
    let before = likes.mark();
    likes.took_list(["alder", "birch"]);
    assert!(!likes.read_song("alder", false, before), "older than the list taken");
    assert_eq!(likes.liked_known("alder"), Some(true));
    let after = likes.mark();
    assert!(likes.read_song("alder", false, after));
    // The same word again changes nothing.
    assert!(!likes.read_song("alder", false, likes.mark()));
    // The next list taken stands over it (it is newer), and says which heart differs.
    assert_eq!(likes.take_list(["birch"]), Hearts::These(vec!["alder".into()]));
    assert_eq!(likes.liked_known("alder"), Some(false));
}

#[test]
fn c65_offline_switched_on_mid_reading_takes_no_answer_and_back_online_reads_at_once() {
    let mut bar = BarHeart::new();
    let reading = ask(&mut bar, 0, "alder");
    assert_eq!(bar.look(300, Some("alder"), true, true), None);
    assert_eq!(bar.answered(500, reading.number, Some(true)), None, "asked before Offline mode was switched on");
    assert_eq!(bar.look(5_000, Some("alder"), true, true), None);
    // Back online inside the pace: read at once (the heart may be behind).
    assert!(bar.look(6_000, Some("alder"), true, false).is_some());
}

#[test]
fn c65_a_failed_reading_backs_off_then_the_next_success_is_taken_and_the_pace_resumes() {
    let mut bar = BarHeart::new();
    let first = ask(&mut bar, 0, "alder");
    assert_eq!(bar.answered(100, first.number, None), None);
    assert_eq!(bar.next_ms(100, true, false), Some(100 + crate::own_lists::backoff_ms(1)));
    assert_eq!(bar.look(PACE, Some("alder"), true, false), None, "backing off");
    let second = ask(&mut bar, 100 + crate::own_lists::backoff_ms(1), "alder");
    let at = 200 + crate::own_lists::backoff_ms(1);
    assert_eq!(bar.answered(at, second.number, None), None);
    // Doubled.
    assert_eq!(bar.next_ms(at, true, false), Some(at + crate::own_lists::backoff_ms(2)));
    let third = ask(&mut bar, at + crate::own_lists::backoff_ms(2), "alder");
    let done = at + crate::own_lists::backoff_ms(2) + 50;
    assert_eq!(bar.answered(done, third.number, Some(true)), Some(("alder".into(), true)));
    assert_eq!(bar.next_ms(done, true, false), Some(done - 50 + PACE), "the pace again, no back-off");
}

#[test]
fn c65_a_reading_with_no_answer_is_taken_as_lost_after_a_minute_and_asked_again() {
    let mut bar = BarHeart::new();
    let first = ask(&mut bar, 0, "alder");
    assert_eq!(bar.look(crate::own_lists::ASK_LOST_MS - 1, Some("alder"), true, false), None);
    let second = ask(&mut bar, crate::own_lists::ASK_LOST_MS, "alder");
    assert_eq!(bar.answered(crate::own_lists::ASK_LOST_MS + 10, first.number, Some(true)), None, "the lost one");
    assert!(bar.answered(crate::own_lists::ASK_LOST_MS + 20, second.number, Some(true)).is_some());
}

#[test]
fn c65_sign_out_mid_reading_changes_nothing_for_the_next_account() {
    let mut bar = BarHeart::new();
    let mut likes = Likes::new();
    let reading = ask(&mut bar, 0, "alder");
    bar.forget();
    likes.forget();
    assert_eq!(bar.answered(200, reading.number, Some(true)), None);
    assert_eq!(likes.liked_known("alder"), None);
    // The next account's song is read afresh, under a new number.
    let next = ask(&mut bar, 300, "alder");
    assert_ne!(next.number, reading.number);
}

#[test]
fn c65_the_phone_changing_song_every_few_seconds_piles_up_no_readings() {
    let mut bar = BarHeart::new();
    let songs = ["alder", "birch", "cedar", "damson", "elder"];
    let mut asked = 0;
    let mut out: Option<(u64, u64, String)> = None;
    let mut most_out = 0;
    // A new song every 3 s for ten minutes; a reading takes 4 s to answer (slower than the
    // changes); the app looks every 500 ms.
    for now in (0..600_000u64).step_by(500) {
        let song = songs[(now / 3_000) as usize % songs.len()];
        if let Some((number, at, ref id)) = out
            && now >= at + 4_000
        {
            let taken = bar.answered(now, number, Some(true));
            if let Some((taken, _)) = taken {
                // The song on the bar, or one that left it (C66): only the song read.
                assert_eq!(&taken, id, "only the song read is taken");
            }
            out = None;
        }
        if let Some(reading) = bar.look(now, Some(song), true, false) {
            assert!(out.is_none(), "a second reading while one is out");
            asked += 1;
            out = Some((reading.number, now, reading.id));
        }
        most_out = most_out.max(out.iter().count());
    }
    assert_eq!(most_out, 1);
    // At most one reading per answer's time: never more than the changes, never piling up.
    assert!(asked <= 600_000 / 4_000 + 1, "{asked} readings");
    assert!(asked >= 600_000 / 4_500, "{asked} readings: the bar still followed");
}

/// C66 (X19, fault 5): the phone liked the song just after Next, after the PC's first reading of
/// it; the song left the bar 26 s later, inside the pace. It is read once more as it leaves,
/// after the new song's own reading, and its like is taken for it, though it is no longer on
/// the bar.
#[test]
fn c66_a_like_made_after_the_songs_first_reading_is_read_as_it_leaves_the_bar() {
    let mut bar = BarHeart::new();
    let mut likes = Likes::new();
    likes.took_list(Vec::<String>::new());
    let first = ask(&mut bar, 0, "alder");
    assert_eq!(bar.answered(150, first.number, Some(false)), Some(("alder".into(), false)));
    // (The phone's like reaches the server at 200 ms.) Next, 26 s on: the new song first.
    let mark = likes.mark();
    let new = ask(&mut bar, 26_000, "birch");
    assert_eq!(new.id, "birch");
    assert_eq!(bar.look(26_050, Some("birch"), true, false), None, "one reading out at a time");
    assert_eq!(bar.next_ms(26_050, true, false), Some(26_000 + crate::own_lists::ASK_LOST_MS));
    assert_eq!(bar.answered(26_100, new.number, Some(false)), Some(("birch".into(), false)));
    assert_eq!(bar.next_ms(26_100, true, false), Some(26_100), "the song that left is owed");
    let left = ask(&mut bar, 26_100, "birch");
    assert_eq!(left.id, "alder");
    assert_eq!(bar.answered(26_200, left.number, Some(true)), Some(("alder".into(), true)));
    assert!(likes.read_song("alder", true, mark), "the ledger learns it");
    assert_eq!(likes.liked_known("alder"), Some(true));
    // Once only: then the bar's song at its pace.
    assert_eq!(bar.look(26_300, Some("birch"), true, false), None);
    assert_eq!(bar.next_ms(26_300, true, false), Some(26_000 + PACE));
}

/// C66 (walk, trial 12 of 16): the reading of a song that left the bar fails (no answer by the
/// client's limit): it is asked again once the back-off allows, not lost; and not when the song
/// is back on the bar or another has left since.
#[test]
fn c66_a_failed_reading_of_a_song_that_left_is_asked_again_after_the_back_off() {
    let mut bar = BarHeart::new();
    let first = ask(&mut bar, 0, "alder");
    bar.answered(100, first.number, Some(false));
    let new = ask(&mut bar, 15_000, "birch");
    bar.answered(15_100, new.number, Some(false));
    let left = ask(&mut bar, 15_100, "birch");
    assert_eq!(left.id, "alder");
    // No answer: the client gives up 45 s on.
    assert_eq!(bar.answered(60_100, left.number, None), None);
    let again = 60_100 + crate::own_lists::backoff_ms(1);
    assert_eq!(bar.look(again - 1, Some("birch"), true, false), None, "inside the back-off");
    assert_eq!(bar.look(again, Some("birch"), true, false).map(|r| r.id), Some("birch".into()), "the bar's own first");
    let birch = bar.out.as_ref().map(|out| out.0).unwrap();
    bar.answered(again + 50, birch, Some(false));
    let alder = bar.look(again + 60, Some("birch"), true, false).expect("alder owed still");
    assert_eq!(alder.id, "alder");
    assert_eq!(bar.answered(again + 100, alder.number, Some(true)), Some(("alder".into(), true)));
    // Failing with alder back on the bar meanwhile: read as the bar's song, not owed as one that
    // left (birch, which left since, is).
    let mut bar = BarHeart::new();
    let a = ask(&mut bar, 0, "alder");
    bar.answered(100, a.number, Some(false));
    let b = ask(&mut bar, 15_000, "birch");
    bar.answered(15_100, b.number, Some(false));
    let left = ask(&mut bar, 15_100, "birch");
    assert_eq!(bar.look(20_000, Some("alder"), true, false), None, "one out at a time");
    bar.answered(60_100, left.number, None);
    assert_eq!(bar.left.as_deref(), Some("birch"), "alder is on the bar again, and birch left since: birch is owed, not alder");
}

/// C66: songs skipped through (on the bar under 2 s after their reading) are not read again as
/// they leave; a song that comes back to the bar before its leaving reading is read as the bar's.
#[test]
fn c66_songs_skipped_through_are_not_read_again_and_one_back_on_the_bar_is_read_once() {
    let mut bar = BarHeart::new();
    let a = ask(&mut bar, 0, "alder");
    bar.answered(100, a.number, Some(false));
    let b = ask(&mut bar, LEFT_AFTER_MS - 1, "birch");
    bar.answered(LEFT_AFTER_MS + 100, b.number, Some(false));
    assert_eq!(bar.look(LEFT_AFTER_MS + 200, Some("birch"), true, false), None, "alder was skipped through");
    // Birch stays 10 s, then alder again, then birch back before anything is asked: birch is
    // the bar's song, read as such, and not a second time as one that left.
    assert_eq!(bar.look(12_000, Some("alder"), true, false).map(|r| r.id), Some("alder".into()));
    let mut asked = vec![];
    for (now, song) in [(12_100, "birch"), (12_200, "birch"), (13_000, "birch")] {
        if let Some(reading) = bar.look(now, Some(song), true, false) {
            asked.push(reading.id);
        }
    }
    assert!(asked.is_empty(), "the alder reading is still out: {asked:?}");
    let out = bar.out.as_ref().map(|(number, ..)| *number).unwrap();
    assert_eq!(bar.answered(13_100, out, Some(false)), None, "alder is no longer on the bar");
    assert_eq!(bar.look(13_200, Some("birch"), true, false).map(|r| r.id), Some("birch".into()));
    let out = bar.out.as_ref().map(|(number, ..)| *number).unwrap();
    bar.answered(13_300, out, Some(false));
    assert_eq!(bar.look(13_400, Some("birch"), true, false), None, "not a second time as one that left");
}

/// C66: a like learned of a song that left the bar while a press for it is pending here: the
/// press wins.
#[test]
fn c66_a_leaving_songs_reading_never_turns_back_a_press_pending_here() {
    let mut bar = BarHeart::new();
    let mut likes = Likes::new();
    likes.took_list(Vec::<String>::new());
    let a = ask(&mut bar, 0, "alder");
    bar.answered(100, a.number, Some(false));
    let b = ask(&mut bar, 10_000, "birch");
    bar.answered(10_100, b.number, Some(false));
    let mark = likes.mark();
    let left = ask(&mut bar, 10_100, "birch");
    assert_eq!(left.id, "alder");
    // Pressed here while the reading is out (its write not yet answered).
    let _ = likes.press("alder", true, false);
    assert_eq!(bar.answered(10_300, left.number, Some(false)), Some(("alder".into(), false)));
    assert!(!likes.read_song("alder", false, mark), "the press stands");
    assert_eq!(likes.liked_known("alder"), Some(true));
}

/// C66: the song leaving while the window is hidden or offline is read when it is shown or
/// back online, once; sign-out forgets it.
#[test]
fn c66_a_song_that_left_while_hidden_is_read_when_shown_and_forgotten_at_sign_out() {
    let mut bar = BarHeart::new();
    let a = ask(&mut bar, 0, "alder");
    bar.answered(100, a.number, Some(false));
    assert_eq!(bar.look(5_000, Some("birch"), false, false), None, "hidden");
    assert_eq!(bar.look(6_000, None, false, true), None, "offline, and the bar empty");
    assert_eq!(bar.look(7_000, None, true, false).map(|r| r.id), Some("alder".into()), "shown and back");
    assert_eq!(bar.next_ms(7_000, true, false), None, "the bar empty and nothing more owed");
    let mut bar = BarHeart::new();
    let a = ask(&mut bar, 0, "alder");
    bar.answered(100, a.number, Some(false));
    assert!(bar.look(5_000, None, false, false).is_none());
    bar.forget();
    assert_eq!(bar.look(6_000, None, true, false), None, "nothing owed under the next account");
}

#[test]
fn c70_outbox_coalesces_collapses_above_four_paces_and_expires_when_line_is_down() {
    use crate::link::message::LikeHint;
    let mut box_ = LikeOutbox::default();
    box_.note("s1", 100);
    box_.note("s1", 120);
    box_.note("s2", 180);
    assert_eq!(box_.take(249, 1), None, "inside 150 ms coalesce window");
    assert_eq!(box_.next_ms(200), Some(250));
    assert_eq!(box_.take(250, 1), Some(LikeHint::Songs(vec!["s1".into(), "s2".into()])));
    // Second frame paced by 500 ms; third frame held until 1_000 ms after first (<= 2/s).
    box_.note("s3", 300);
    assert_eq!(box_.take(749, 1), None);
    assert_eq!(box_.take(750, 1), Some(LikeHint::Songs(vec!["s3".into()])));
    box_.note("s4", 800);
    assert_eq!(box_.take(1_249, 1), None, "at most 2 frames per rolling second");
    assert_eq!(box_.take(1_250, 1), Some(LikeHint::Songs(vec!["s4".into()])));

    // Bulk > 4 songs collapses to All.
    for n in 0..200 {
        box_.note(&format!("b{n}"), 3_000);
    }
    assert_eq!(box_.take(3_150, 1), Some(LikeHint::All));

    // Line down (0 peers) or expired (> 3 s): dropped, never queued for hours.
    box_.note("s5", 5_000);
    assert_eq!(box_.take(5_200, 0), None);
    assert_eq!(box_.take(5_200, 1), None, "dropped when peer_count was 0");
    box_.note("s6", 6_000);
    assert_eq!(box_.take(6_000 + LIKE_EXPIRE_MS + 1, 1), None, "expired after 3 s");
    box_.note("s7", 10_000);
    box_.clear();
    assert_eq!(box_.take(10_200, 1), None, "cleared on offline/sign-out/close");
}

#[test]
fn c70_outbox_invalid_id_in_batch_sends_one_all_frame() {
    use crate::link::message::LikeHint;
    // Hostile ordering (g): batch of three ids where one breaks id_ok -> one `all` frame.
    let mut box_ = LikeOutbox::default();
    box_.note("good-1", 100);
    box_.note("bad id with spaces", 120);
    box_.note("good-2", 140);
    let hint = box_.take(250, 1);
    assert_eq!(hint, Some(LikeHint::All));
    assert_eq!(LikeHint::read(&hint.unwrap().payload().unwrap()), Some(LikeHint::All));
}

#[test]
fn c70_inbox_caps_at_two_reads_queues_five_and_collapses_sixth() {
    use crate::link::message::LikeHint;
    // Hostile ordering (c): five single-song hints -> 2 out, 3 waiting; each return starts 1; no duplicates; 6th collapses.
    let mut inbox = LikeInbox::default();
    let none = |_: &str| false;
    let drain = |inbox: &mut LikeInbox, now| inbox.drain(now, true, false, false, true, false, None, &none);

    for id in ["s1", "s2", "s3", "s4", "s5"] {
        inbox.receive(LikeHint::Songs(vec![id.into()]), true, false, &none);
    }
    // Duplicate of queued song does not add a duplicate read or push over 5.
    inbox.receive(LikeHint::Songs(vec!["s4".into()]), true, false, &none);

    assert_eq!(drain(&mut inbox, 100), vec![HintWork::ReadSong("s1".into()), HintWork::ReadSong("s2".into())]);
    assert!(drain(&mut inbox, 100).is_empty(), "at most two hint reads out at once");
    assert!(inbox.has_owed());

    // Returning one starts exactly one, in order, with no song read twice.
    inbox.song_done("s1", true);
    assert_eq!(drain(&mut inbox, 110), vec![HintWork::ReadSong("s3".into())]);
    inbox.song_done("s2", true);
    assert_eq!(drain(&mut inbox, 120), vec![HintWork::ReadSong("s4".into())]);
    inbox.song_done("s3", true);
    assert_eq!(drain(&mut inbox, 130), vec![HintWork::ReadSong("s5".into())]);
    inbox.song_done("s4", true);
    assert!(drain(&mut inbox, 140).is_empty());
    inbox.song_done("s5", true);
    assert!(drain(&mut inbox, 150).is_empty());
    assert!(!inbox.has_owed());

    // Now test a 6th arriving while 2 are out and 3 are waiting -> collapses to bulk (ReadList + ReadBar under the same 2-read cap).
    let drain_bar = |inbox: &mut LikeInbox, now| inbox.drain(now, true, false, false, true, false, Some("bar1"), &none);
    for id in ["a1", "a2", "a3", "a4", "a5"] {
        inbox.receive(LikeHint::Songs(vec![id.into()]), true, false, &none);
    }
    assert_eq!(drain_bar(&mut inbox, 200), vec![HintWork::ReadSong("a1".into()), HintWork::ReadSong("a2".into())]);
    inbox.receive(LikeHint::Songs(vec!["a6".into()]), true, false, &none);
    assert!(drain_bar(&mut inbox, 210).is_empty(), "2 reads still out so bulk waits for a free slot");
    inbox.song_done("a1", true);
    assert_eq!(drain_bar(&mut inbox, 220), vec![HintWork::ReadList], "bulk list starts once slot frees (a2 + ReadList = 2 out)");
    inbox.song_done("a2", true);
    assert_eq!(drain_bar(&mut inbox, 230), vec![HintWork::ReadBar], "bar read starts when 2nd slot frees");
    inbox.list_done();
    inbox.bar_done();
    assert!(drain_bar(&mut inbox, 240).is_empty());
}

#[test]
fn c70_inbox_trailing_bulk_refresh_runs_once_after_gate_and_clears_on_signout_offline_or_line_loss() {
    use crate::link::message::LikeHint;
    let none = |_: &str| false;

    // Hostile ordering (d): bulk hint starts Liked read; 3 more inside 5 s gate; first returns partial -> exactly 1 more after gate opens.
    let mut inbox = LikeInbox::default();
    inbox.receive(LikeHint::All, true, false, &none);
    assert_eq!(inbox.drain(1_000, true, false, false, true, false, None, &none), vec![HintWork::ReadList]);
    for at in [1_500, 2_000, 2_500] {
        inbox.receive(LikeHint::All, true, false, &none);
        assert!(inbox.drain(at, true, false, true, true, false, None, &none).is_empty());
    }
    // First read returns partial inside the 5 s gate.
    inbox.list_done();
    assert!(inbox.drain(3_000, true, false, false, true, false, None, &none).is_empty(), "still inside 5 s gate");
    assert!(inbox.has_owed());
    assert!(inbox.drain(5_999, true, false, false, true, false, None, &none).is_empty());
    // Gate opens at 1_000 + 5_000 = 6_000 -> exactly one trailing ReadList runs, none after.
    assert_eq!(inbox.drain(6_000, true, false, false, true, false, None, &none), vec![HintWork::ReadList]);
    inbox.list_done();
    assert!(!inbox.has_owed());
    assert!(inbox.drain(12_000, true, false, false, true, false, None, &none).is_empty(), "none after trailing read");

    // Hostile ordering (e): sign-out / Offline / line loss before gate opens -> no read runs, next account starts clean.
    for mode in ["line_loss", "offline", "sign_out"] {
        let mut inbox = LikeInbox::default();
        inbox.receive(LikeHint::All, true, false, &none);
        assert_eq!(inbox.drain(1_000, true, false, false, true, false, None, &none), vec![HintWork::ReadList]);
        inbox.receive(LikeHint::All, true, false, &none);
        inbox.list_done();
        assert!(inbox.has_owed(), "{mode}: trailing refresh owed before disruption");
        match mode {
            "line_loss" => inbox.clear_pending(),
            "offline" => inbox.forget(),
            "sign_out" => inbox.forget(),
            _ => unreachable!(),
        }
        assert!(!inbox.has_owed(), "{mode}: mark cleared");
        assert!(inbox.drain(6_000, true, false, false, true, false, None, &none).is_empty(), "{mode}: no read after gate opens");
    }
    // Next account after sign-out starts with no mark and no stale gate from prior account.
    let mut inbox = LikeInbox::default();
    inbox.receive(LikeHint::All, true, false, &none);
    assert_eq!(inbox.drain(1_000, true, false, false, true, false, None, &none), vec![HintWork::ReadList]);
    inbox.receive(LikeHint::All, true, false, &none);
    inbox.forget();
    assert!(inbox.drain(2_000, true, false, false, true, false, None, &none).is_empty(), "next account has no leftover mark");
    inbox.receive(LikeHint::All, true, false, &none);
    assert_eq!(inbox.drain(2_000, true, false, false, true, false, None, &none), vec![HintWork::ReadList], "next account has fresh gate");
}

#[test]
fn c70_inbox_suppresses_followup_and_bulk_bar_wake_when_own_press_becomes_pending() {
    use crate::link::message::LikeHint;
    let none = |_: &str| false;

    // Hostile ordering (f): second hint sets follow-up, user presses heart, first read returns -> no follow-up starts; own press untouched.
    let mut likes = Likes::new();
    likes.took_list(Vec::<String>::new());
    let mut inbox = LikeInbox::default();
    inbox.receive(LikeHint::Songs(vec!["a".into()]), true, false, &|id| likes.pending(id));
    assert_eq!(inbox.drain(100, true, false, false, true, false, None, &|id| likes.pending(id)), vec![HintWork::ReadSong("a".into())]);
    // Second hint arrives while first read is out -> marks follow-up.
    inbox.receive(LikeHint::Songs(vec!["a".into()]), true, false, &|id| likes.pending(id));
    // User presses "a"'s heart before first read returns.
    let acts = likes.press("a", true, false);
    assert!(matches!(acts.as_slice(), [Act::Send { id, liked: true, .. }] if id == "a"));
    assert!(likes.pending("a"));
    // First read returns -> pending("a") is true, so song_done gets can_follow=false -> no follow-up!
    let can_follow = !likes.pending("a");
    inbox.song_done("a", can_follow);
    assert!(inbox.drain(200, true, false, false, true, false, None, &|id| likes.pending(id)).is_empty(), "no follow-up while press pending");
    assert_eq!(likes.liked_known("a"), Some(true), "own press untouched");

    // F4 second check: bulk bar wake also skips ReadBar if bar song has a pending press.
    inbox.receive(LikeHint::All, true, false, &none);
    assert_eq!(
        inbox.drain(300, true, false, false, false, false, Some("a"), &|id| likes.pending(id)),
        Vec::<HintWork>::new(),
        "bulk bar wake must not read bar song with pending press"
    );
    assert!(!inbox.has_owed());
}

#[test]
fn c70_inbox_respects_hidden_and_offline_and_follows_up_when_not_pending() {
    use crate::link::message::LikeHint;
    let mut inbox = LikeInbox::default();
    let none = |_: &str| false;
    inbox.receive(LikeHint::Songs(vec!["a".into()]), false, false, &none);
    inbox.receive(LikeHint::Songs(vec!["a".into()]), true, true, &none);
    assert!(inbox.drain(100, true, false, false, true, false, None, &none).is_empty());

    // Normal like-then-unlike follow-up when NOT pending:
    inbox.receive(LikeHint::Songs(vec!["a".into()]), true, false, &none);
    assert_eq!(inbox.drain(200, true, false, false, true, false, None, &none), vec![HintWork::ReadSong("a".into())]);
    inbox.receive(LikeHint::Songs(vec!["a".into()]), true, false, &none);
    inbox.song_done("a", true);
    assert_eq!(inbox.drain(250, true, false, false, true, false, None, &none), vec![HintWork::ReadSong("a".into())]);
    inbox.song_done("a", true);
    assert!(inbox.drain(300, true, false, false, true, false, None, &none).is_empty());
}

#[test]
fn c70_read_song_outcome_distinguishes_stale_from_pending_and_no_change() {
    let mut likes = Likes::new();
    likes.took_list(Vec::<String>::new());
    let mark = likes.mark();
    // Another reading of the same song completes while ours is out -> Stale (so hint retries once).
    assert_eq!(likes.read_song_outcome("a", false, mark), ReadSong::Same);
    assert_eq!(likes.read_song_outcome("a", true, mark), ReadSong::Stale);
    // Fresh retry with current mark succeeds.
    let retry_mark = likes.mark();
    assert_eq!(likes.read_song_outcome("a", true, retry_mark), ReadSong::Turned);
    // Pending own press returns Same (never Stale, so never retried).
    let before_press = likes.mark();
    let _ = likes.press("b", true, false);
    assert_eq!(likes.read_song_outcome("b", false, before_press), ReadSong::Same);
    assert_eq!(likes.liked_known("b"), Some(true));
}

#[test]
fn a_song_on_two_albums_has_one_heart() {
    use crate::ids::samples::{SONG, SONG_COPY};
    let mut likes = Likes::new();
    // Liked songs lists it once for each album; the heart is on wherever the song is drawn.
    likes.took_list([SONG_COPY, SONG, "b"]);
    assert_eq!([SONG, SONG_COPY, "b", "c"].map(|id| likes.liked(id, false)), [true, true, true, false]);
    // Unliked on one album's page, and heard of as the one song.
    let acts = likes.press(SONG_COPY, false, false);
    let [Act::Send { id, write, liked: false }] = &acts[..] else { panic!("{acts:?}") };
    assert_eq!(id, SONG);
    assert_eq!((likes.shown(SONG), likes.shown(SONG_COPY), likes.pending(SONG_COPY)), (Some(false), Some(false), true));
    // Pressed again from the other album: the same song's newest press, and no second write.
    assert_eq!(likes.press(SONG, false, false), []);
    assert_eq!(likes.result(SONG_COPY, *write, Outcome::Done), [Act::Settled { id: SONG.into(), liked: false }]);
    assert_eq!([SONG, SONG_COPY].map(|id| likes.liked(id, true)), [false, false]);
    // The next reading of the list says which heart changed, once.
    likes.took_list([SONG_COPY, SONG, "b"]);
    assert_eq!(likes.take_list(["b"]), Hearts::These(vec![SONG.into()]));
    let mark = likes.mark();
    assert!(likes.read_song(SONG_COPY, true, mark) && likes.liked(SONG, false));
    // Another device is told of the one song.
    let mut out = LikeOutbox::default();
    out.note(SONG_COPY, 0);
    out.note(SONG, 0);
    assert_eq!(out.take(LIKE_COALESCE_MS, 1), Some(crate::link::message::LikeHint::Songs(vec![SONG.into()])));
}
