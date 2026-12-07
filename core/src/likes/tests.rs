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

#[test]
fn an_unknown_result_is_settled_against_the_server_before_anything_else() {
    let mut likes = Likes::new();
    let (first, _) = send(&likes.press("alder", true, false));
    likes.press("alder", false, false);
    assert_eq!(likes.result("alder", first, Outcome::Unknown), vec![Act::Check { id: "alder".into() }]);
    // A press meanwhile sends nothing: the check is first.
    assert_eq!(likes.press("alder", true, false), vec![Act::Check { id: "alder".into() }]);
    // The check could not be made: still pending, nothing claimed.
    assert!(likes.checked("alder", None).is_empty());
    assert!(likes.pending("alder"));
    // The server has the like (the unknown write did reach it): nothing more to send.
    assert_eq!(likes.checked("alder", Some(true)), vec![Act::Settled { id: "alder".into(), liked: true }]);

    let (write, _) = send(&likes.press("birch", true, false));
    likes.result("birch", write, Outcome::Unknown);
    // The server does not have it: sent again.
    let (again, liked) = send(&likes.checked("birch", Some(false)));
    assert!(liked && again > write);
}

#[test]
fn offline_the_newest_press_is_held_and_sent_when_the_server_is_back() {
    let mut likes = Likes::new();
    assert_eq!(likes.press("alder", true, true), vec![Act::Hold { id: "alder".into(), liked: true }]);
    assert_eq!(likes.press("alder", false, true), vec![Act::Hold { id: "alder".into(), liked: false }]);
    assert_eq!(likes.owed(), vec![("alder".into(), false)]);
    // Only the newest press is sent (what the server has is not assumed from the heart).
    let (write, liked) = send(&likes.reconnected());
    assert!(!liked);
    assert_eq!(likes.result("alder", write, Outcome::Done), vec![Act::Settled { id: "alder".into(), liked: false }]);

    likes.press("birch", true, true);
    let (write, liked) = send(&likes.reconnected());
    assert!(liked);
    assert_eq!(likes.result("birch", write, Outcome::Refused), vec![Act::Back { id: "birch".into(), liked: false }]);
}

#[test]
fn a_press_written_down_before_a_restart_is_checked_against_the_server_first() {
    let mut likes = Likes::new();
    likes.restore("alder", true);
    assert!(likes.pending("alder"));
    assert_eq!(likes.reconnected(), vec![Act::Check { id: "alder".into() }]);
    let (_, liked) = send(&likes.checked("alder", Some(false)));
    assert!(liked);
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
