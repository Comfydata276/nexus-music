use super::*;
use nexus_core::nexus::asks::{Album, Mbid, Song, Text};

const ON: u64 = 7;
const DAY: u64 = 24 * 60 * 60 * 1000;

fn text(text: &str) -> Text {
    Text::new(text).unwrap()
}

fn mbid(n: u64) -> Mbid {
    Mbid::new(&format!("a5000000-0000-4000-a000-{n:012}")).unwrap()
}

fn id(n: u64) -> RowId {
    RowId(n.try_into().unwrap())
}

fn request(n: u64) -> RequestId {
    RequestId::new(n).unwrap()
}

fn song(n: u64) -> What {
    What::Song(Song { recording_id: Some(mbid(n)), ..Song::named(text(&format!("Song {n}")), text("Saffron Pylon")) })
}

fn row(n: u64, state: State) -> Row {
    Row {
        row: id(n), what: song(n), picture: None, asked_ms: n * DAY, state, why: None, here: 0, of: 1, percent: None,
        may_take_back: state.open(), may_try_again: missing(state),
    }
}

fn known(rows: Vec<Row>) -> Known {
    let mut known = Known::default();
    known.select(ON);
    let look = known.look().unwrap();
    assert_eq!(known.took(look, rows, false), None);
    known
}

fn numbers<'a>(rows: impl IntoIterator<Item = &'a Row>) -> Vec<u64> {
    rows.into_iter().map(|row| row.row.0.get()).collect()
}

#[test]
fn the_page_has_three_parts_with_the_newest_first() {
    use State::*;
    let known = known(vec![
        row(30, NotOut), row(29, Here), row(28, Failed), row(27, TakenBack), row(26, Coming), row(25, Part), row(24, Check), row(16, Here),
        row(15, Here), row(3, Asked), row(2, Waiting),
    ]);
    let parts = known.parts(30 * DAY);
    assert_eq!(numbers(parts.arrived), [29, 16], "of the last 14 days");
    assert_eq!(numbers(parts.coming), [30, 26, 24, 3, 2], "however long ago it was asked for");
    assert_eq!(numbers(parts.missing), [28, 25]);
    assert_eq!(known.on_their_way(), 5);
}

#[test]
fn what_arrives_while_the_app_is_open_is_shown_however_long_it_took() {
    let mut known = known(vec![row(1, State::Failed)]);
    let look = known.look().unwrap();
    known.took(look, vec![row(1, State::Here)], false);
    assert_eq!(numbers(known.parts(100 * DAY).arrived), [1]);
}

#[test]
fn nothing_is_said_of_an_empty_list_before_its_end_was_read() {
    let mut known = Known::default();
    known.select(ON);
    assert!(!known.ready());
    let look = known.look().unwrap();
    known.failed(look);
    assert!(!known.ready(), "no answer is not an empty list");
    let look = known.look().unwrap();
    let next = known.took(look, vec![row(9, State::Asked)], true).unwrap();
    assert_eq!(next.before, Some(id(9)));
    assert!(!known.ready());
    assert_eq!(known.took(next, vec![row(8, State::Asked)], false), None);
    assert!(known.ready());
    assert_eq!(numbers(known.rows()), [9, 8]);
}

#[test]
fn a_later_look_goes_only_as_far_as_something_is_waited_for() {
    let mut known = known(vec![row(9, State::Here), row(8, State::Waiting), row(7, State::Here), row(6, State::Here)]);
    let look = known.look().unwrap();
    let next = known.took(look, vec![row(9, State::Here)], true).expect("8 is still waited for");
    assert_eq!(known.took(next, vec![row(8, State::Here), row(7, State::Here)], true), None);
    assert_eq!(numbers(known.rows()), [9, 8, 7, 6], "what was not looked at stays");
    assert!(known.ready());
}

/// A server that answers with the same page for ever is not asked for ever.
#[test]
fn a_list_that_does_not_go_on_ends_the_look() {
    let mut known = Known::default();
    known.select(ON);
    let look = known.look().unwrap();
    let next = known.took(look, vec![row(9, State::Asked)], true).unwrap();
    assert_eq!(known.took(next, vec![row(9, State::Asked)], true), None);
    assert!(known.look().is_some());
}

#[test]
fn a_row_the_server_no_longer_lists_goes_only_where_the_look_reached() {
    let mut known = known(vec![row(9, State::Waiting), row(8, State::Here), row(7, State::Waiting), row(2, State::Here)]);
    let look = known.look().unwrap();
    let next = known.took(look, vec![row(9, State::Waiting), row(8, State::Here)], true).unwrap();
    assert_eq!(numbers(known.rows()), [9, 8, 7, 2]);
    assert_eq!(known.took(next, Vec::new(), false), None);
    assert_eq!(numbers(known.rows()), [9, 8]);
}

/// The list was read, a song asked for, and only then the list's answer came: the new row stays.
#[test]
fn a_look_begun_before_a_press_does_not_take_its_row_away() {
    let mut known = known(vec![row(1, State::Waiting)]);
    let look = known.look().unwrap();
    assert_eq!(known.press(song(5), request(50)), Some(Go::Ask(request(50), song(5))));
    assert!(!known.pressed(ON, request(50), row(5, State::Asked)));
    assert!(known.change(id(1)));
    known.changed(ON, id(1), Some(row(1, State::TakenBack)));
    known.took(look, vec![row(1, State::Waiting)], false);
    assert_eq!(known.mark(&song(5)), Mark::Requested(id(5)));
    assert_eq!(known.row(id(1)).unwrap().state, State::TakenBack, "nor puts back what was taken off");
}

#[test]
fn one_look_at_a_time_and_none_for_another_account() {
    let mut known = known(Vec::new());
    let look = known.look().unwrap();
    assert_eq!(known.look(), None);
    known.select(ON);
    assert_eq!(known.look(), None, "the same account");
    known.select(ON + 1);
    assert!(!known.ready());
    known.took(look, vec![row(1, State::Waiting)], false);
    assert_eq!(known.rows().count(), 0, "the other account's list");
    assert_eq!(known.press(song(1), request(1)), Some(Go::Ask(request(1), song(1))));
    known.pressed(ON, request(1), row(1, State::Asked));
    assert_eq!(known.rows().count(), 0);
    assert_eq!(known.mark(&song(1)), Mark::Asking);
}

#[test]
fn a_press_with_no_answer_goes_again_as_it_was() {
    let mut known = known(Vec::new());
    assert_eq!(known.press(song(1), request(10)), Some(Go::Ask(request(10), song(1))));
    assert_eq!(known.mark(&song(1)), Mark::Asking);
    assert_eq!(known.press(song(1), request(11)), None, "pressed twice");
    known.not_pressed(ON, request(10), false);
    assert_eq!(known.mark(&song(1)), Mark::Free, "the plus comes back");
    assert_eq!(known.press(song(1), request(12)), Some(Go::Ask(request(10), song(1))), "the same request");
    known.not_pressed(ON, request(10), true);
    assert_eq!(known.press(song(1), request(13)), Some(Go::Ask(request(13), song(1))), "turned down: a new one");
    assert!(!known.pressed(ON, request(13), row(4, State::Asked)));
    assert_eq!(known.press(song(1), request(14)), Some(Go::Ask(request(14), song(1))), "row 4 is for another song");
}

#[test]
fn a_song_that_is_here_already_makes_no_row() {
    let mut known = known(Vec::new());
    known.press(song(1), request(1));
    assert!(known.pressed(ON, request(1), row(1, State::Here)));
    assert_eq!(known.rows().count(), 0);
    assert_eq!(known.mark(&song(1)), Mark::Free);
}

#[test]
fn a_mark_says_how_the_newest_request_for_it_stands() {
    let mut known = known(vec![row(2, State::TakenBack), row(1, State::Here)]);
    let again = Row { what: song(2), ..row(3, State::Waiting) };
    assert_eq!(known.mark(&song(2)), Mark::Free);
    assert_eq!(known.mark(&song(1)), Mark::Free, "here once, and no longer: it can be asked for");
    let look = known.look().unwrap();
    known.took(look, vec![again.clone(), row(2, State::TakenBack)], false);
    assert_eq!(known.mark(&song(2)), Mark::Requested(id(3)));
    let look = known.look().unwrap();
    known.took(look, vec![Row { state: State::Here, ..again }], false);
    assert_eq!(known.mark(&song(2)), Mark::Here(id(3)), "the search on screen was made before it came");
    // An album is no song, whatever they are called.
    let album = What::Album(Album { album_id: mbid(2), artist_id: mbid(1), title: text("Song 2"), artist: text("Saffron Pylon") });
    assert_eq!(known.mark(&album), Mark::Free);
}

#[test]
fn pressing_what_could_not_be_had_tries_the_same_request_again() {
    let mut known = known(vec![row(6, State::Failed)]);
    assert_eq!(known.mark(&song(6)), Mark::TryAgain(id(6)));
    assert_eq!(known.press(song(6), request(1)), Some(Go::Again(id(6))));
    assert_eq!((known.mark(&song(6)), known.changing(id(6))), (Mark::Asking, true));
    assert_eq!(known.press(song(6), request(2)), None);
    assert!(!known.change(id(6)), "and it cannot be taken off meanwhile");
    known.changed(ON, id(6), None);
    assert_eq!(known.mark(&song(6)), Mark::TryAgain(id(6)), "no answer: as it was");
    assert!(known.change(id(6)));
    known.changed(ON, id(6), Some(row(6, State::Waiting)));
    assert_eq!(known.mark(&song(6)), Mark::Requested(id(6)));
    assert!(!known.change(id(77)), "no such row");
}
