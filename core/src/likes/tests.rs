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
