use super::*;
use crate::nexus::asks::Went;
use crate::nexus::asks::{Album, Held, HeldId, Mbid, Song, Text, Why};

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
        row: id(n), what: song(n), picture: None, asked_ms: n * DAY, arrived_ms: (state == State::Here).then_some(n * DAY), state, why: None, here: 0, of: 1, percent: None,
        held: Vec::new(), may_decide: false, may_take_back: state.open(), may_try_again: state.missing(),
    }
}

fn known(rows: Vec<Row>) -> Known {
    let mut known = Known::default();
    known.select(ON);
    let look = known.look(0).unwrap();
    assert_eq!(known.took(look, rows, false, 0), None);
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
    assert_eq!(numbers(parts.coming), [24, 30, 26, 3, 2], "what needs a check first, and however long ago it was asked for");
    // An album of which one song needs it, while the rest is on its way.
    let held = Held { held: HeldId::new("1").unwrap(), found_ms: 1, title: text("Song"), doubts: Vec::new() };
    let one_held = self::known(vec![row(3, Coming), Row { held: vec![held], ..row(2, Coming) }, row(1, Asked)]);
    assert_eq!(numbers(one_held.parts(DAY).coming), [2, 3, 1]);
    assert_eq!(numbers(parts.missing), [28, 25]);
    assert_eq!(known.on_their_way(), 5);
}

#[test]
fn what_arrives_is_shown_by_the_day_it_came_however_long_it_took() {
    let mut known = known(vec![row(1, State::Failed)]);
    let look = known.look(0).unwrap();
    let came = |n, day| Row { arrived_ms: Some(day * DAY), ..row(n, State::Here) };
    known.took(look, vec![came(3, 90), came(2, 80), came(1, 99)], false, 0);
    assert_eq!(numbers(known.parts(100 * DAY).arrived), [1, 3], "by the day it came, the newest first");
}

#[test]
fn nothing_is_said_of_an_empty_list_before_its_end_was_read() {
    let mut known = Known::default();
    known.select(ON);
    assert!(!known.ready());
    let look = known.look(0).unwrap();
    known.failed(look, Trouble::NoAnswer, 0);
    assert!(!known.ready(), "no answer is not an empty list");
    let look = known.look(0).unwrap();
    let next = known.took(look, vec![row(9, State::Asked)], true, 0).unwrap();
    assert_eq!(next.before, Some(id(9)));
    assert!(!known.ready());
    assert_eq!(known.took(next, vec![row(8, State::Asked)], false, 0), None);
    assert!(known.ready());
    assert_eq!(numbers(known.rows()), [9, 8]);
}

#[test]
fn a_later_look_goes_only_as_far_as_something_is_waited_for() {
    let mut known = known(vec![row(9, State::Here), row(8, State::Waiting), row(7, State::Here), row(6, State::Here)]);
    let look = known.look(0).unwrap();
    let next = known.took(look, vec![row(9, State::Here)], true, 0).expect("8 is still waited for");
    assert_eq!(known.took(next, vec![row(8, State::Here), row(7, State::Here)], true, 0), None);
    assert_eq!(numbers(known.rows()), [9, 8, 7, 6], "what was not looked at stays");
    assert!(known.ready());
}

/// A server that answers with the same page for ever is not asked for ever.
#[test]
fn a_list_that_does_not_go_on_ends_the_look() {
    let mut known = Known::default();
    known.select(ON);
    let look = known.look(0).unwrap();
    let next = known.took(look, vec![row(9, State::Asked)], true, 0).unwrap();
    assert_eq!(known.took(next, vec![row(9, State::Asked)], true, 0), None);
    assert!(known.look(0).is_some());
}

#[test]
fn a_row_the_server_no_longer_lists_goes_only_where_the_look_reached() {
    let mut known = known(vec![row(9, State::Waiting), row(8, State::Here), row(7, State::Waiting), row(2, State::Here)]);
    let look = known.look(0).unwrap();
    let next = known.took(look, vec![row(9, State::Waiting), row(8, State::Here)], true, 0).unwrap();
    assert_eq!(numbers(known.rows()), [9, 8, 7, 2]);
    assert_eq!(known.took(next, Vec::new(), false, 0), None);
    assert_eq!(numbers(known.rows()), [9, 8]);
}

/// The list was read, a song asked for, and only then the list's answer came: the new row stays.
#[test]
fn a_look_begun_before_a_press_does_not_take_its_row_away() {
    let mut known = known(vec![row(1, State::Waiting)]);
    let look = known.look(0).unwrap();
    assert_eq!(known.press(song(5), request(50)), Some(Go::Ask(request(50), song(5))));
    assert!(!known.pressed(ON, request(50), row(5, State::Asked), 0));
    assert!(known.change(id(1)));
    known.changed(ON, id(1), Some(row(1, State::TakenBack)), 0);
    known.took(look, vec![row(1, State::Waiting)], false, 0);
    assert_eq!(known.mark(&song(5)), Mark::Requested(id(5)));
    assert_eq!(known.row(id(1)).unwrap().state, State::TakenBack, "nor puts back what was taken off");
}

#[test]
fn one_look_at_a_time_and_none_for_another_account() {
    let mut known = known(Vec::new());
    let look = known.look(0).unwrap();
    assert_eq!(known.look(0), None);
    known.select(ON);
    assert_eq!(known.look(0), None, "the same account");
    known.select(ON + 1);
    assert!(!known.ready());
    known.took(look, vec![row(1, State::Waiting)], false, 0);
    assert_eq!(known.rows().count(), 0, "the other account's list");
    assert_eq!(known.press(song(1), request(1)), Some(Go::Ask(request(1), song(1))));
    known.pressed(ON, request(1), row(1, State::Asked), 0);
    assert_eq!(known.rows().count(), 0);
    assert_eq!(known.mark(&song(1)), Mark::Asking);
}

#[test]
fn a_press_with_no_answer_goes_again_as_it_was() {
    let mut known = known(Vec::new());
    assert_eq!(known.press(song(1), request(10)), Some(Go::Ask(request(10), song(1))));
    assert_eq!(known.mark(&song(1)), Mark::Asking);
    assert_eq!(known.press(song(1), request(11)), None, "pressed twice");
    known.not_pressed(ON, request(10), Trouble::NoAnswer, 0);
    assert_eq!(known.mark(&song(1)), Mark::Free, "the plus comes back");
    assert_eq!(known.press(song(1), request(12)), Some(Go::Ask(request(10), song(1))), "the same request");
    known.not_pressed(ON, request(10), Trouble::Refused { reason: Refusal::TooManyOpen }, 0);
    assert_eq!(known.press(song(1), request(13)), Some(Go::Ask(request(13), song(1))), "turned down: a new one");
    assert!(!known.pressed(ON, request(13), row(4, State::Asked), 0));
    assert_eq!(known.press(song(1), request(14)), Some(Go::Ask(request(14), song(1))), "row 4 is for another song");
}

#[test]
fn a_song_that_is_here_already_makes_no_row() {
    let mut known = known(Vec::new());
    known.press(song(1), request(1));
    assert!(known.pressed(ON, request(1), row(1, State::Here), 0));
    assert_eq!(known.rows().count(), 0);
    assert_eq!(known.mark(&song(1)), Mark::Here, "said to be here, not offered once more");
    assert_eq!(known.press(song(1), request(2)), None);
}

#[test]
fn a_mark_says_how_the_newest_request_for_it_stands() {
    let mut known = known(vec![row(2, State::TakenBack), row(1, State::Here)]);
    let again = Row { what: song(2), ..row(3, State::Waiting) };
    assert_eq!(known.mark(&song(2)), Mark::Free);
    assert_eq!(known.mark(&song(1)), Mark::Free, "here once, and no longer: it can be asked for");
    let look = known.look(0).unwrap();
    known.took(look, vec![again.clone(), row(2, State::TakenBack)], false, 0);
    assert_eq!(known.mark(&song(2)), Mark::Requested(id(3)));
    let look = known.look(0).unwrap();
    known.took(look, vec![Row { state: State::Here, ..again }], false, 0);
    assert_eq!(known.mark(&song(2)), Mark::Here, "the search on screen was made before it came");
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
    known.changed(ON, id(6), None, 0);
    assert_eq!(known.mark(&song(6)), Mark::TryAgain(id(6)), "no answer: as it was");
    assert!(known.change(id(6)));
    known.changed(ON, id(6), Some(row(6, State::Waiting)), 0);
    assert_eq!(known.mark(&song(6)), Mark::Requested(id(6)));
    assert!(!known.change(id(77)), "no such row");
}

/// 250 were asked for on another device since the last look, and nothing older is waited for.
#[test]
fn a_look_reads_down_to_what_the_last_one_saw() {
    let mut known = known(vec![row(9, State::Here)]);
    // One of this device's own, newer than all of those: it was not seen by a look.
    known.press(song(300), request(1));
    known.pressed(ON, request(1), row(300, State::Asked), 0);
    let look = known.look(0).unwrap();
    let page = |from: u64, to: u64| (to..=from).rev().map(|n| row(n, State::Waiting)).collect::<Vec<_>>();
    let next = known.took(look, page(300, 201), true, 0).expect("there may be more that are new");
    let next = known.took(next, page(200, 101), true, 0).expect("and more");
    assert_eq!(known.took(next, [page(100, 10), vec![row(9, State::Here)]].concat(), true, 0), None);
    assert_eq!(known.on_their_way(), 291);
}

#[test]
fn a_look_that_broke_off_has_not_seen_what_it_read() {
    let mut known = known(vec![row(1, State::Here)]);
    let look = known.look(0).unwrap();
    let next = known.took(look, vec![row(9, State::Here), row(8, State::Here)], true, 0).unwrap();
    known.failed(next, Trouble::NoAnswer, 0);
    let look = known.look(0).unwrap();
    let next = known.took(look, vec![row(9, State::Here), row(8, State::Here)], true, 0).expect("7 to 2 were never read");
    known.took(next, vec![row(7, State::Waiting), row(1, State::Here)], false, 0);
    assert_eq!(known.on_their_way(), 1);
}

#[test]
fn it_looks_often_in_front_seldom_elsewhere_and_not_at_all_for_nothing() {
    let mut known = Known::default();
    assert_eq!((known.look_in(5, true, true), known.look(5)), (None, None), "nobody is signed in");
    known.select(ON);
    assert_eq!(known.look_in(5, false, false), Some(0), "once after a start");
    let look = known.look(1_000).unwrap();
    assert_eq!(known.look_in(2_000, true, true), None, "one is out");
    known.took(look, vec![row(1, State::Here)], false, 3_000);
    assert_eq!(known.look_in(3_000, true, false), Some(LOOK_MS));
    assert_eq!(known.look_in(60_000, true, false), Some(0));
    assert_eq!(known.look_in(60_000, false, false), None, "nothing is waited for");
    assert_eq!(known.look_in(3_000, false, true), Some(LOOK_ELSEWHERE_MS));
    let look = known.look(4_000).unwrap();
    known.took(look, vec![row(2, State::Asked), row(1, State::Here)], false, 5_000);
    assert_eq!(known.look_in(5_000, false, false), Some(LOOK_ELSEWHERE_MS));
}

/// Hundreds that couldn't be had are looked at to the last of them each time.
#[test]
fn a_long_list_is_read_less_often() {
    let mut known = Known::default();
    known.select(ON);
    let look = known.look(0).unwrap();
    let next = known.took(look, vec![row(9, State::Failed)], true, 0).unwrap();
    let next = known.took(next, vec![row(8, State::Failed)], true, 0).unwrap();
    known.took(next, vec![row(7, State::Failed)], false, 1_000);
    assert_eq!(known.look_in(1_000, true, true), Some(3 * LOOK_MS));
}

#[test]
fn without_an_answer_it_asks_less_and_less_until_there_is_one() {
    let mut known = Known::default();
    known.select(ON);
    let mut at = 0;
    let mut waits = Vec::new();
    for _ in 0..8 {
        let look = known.look(at).unwrap();
        known.failed(look, Trouble::NoAnswer, at);
        assert_eq!(known.look_in(at, false, false), known.look_in(at, true, true), "also for the number beside Requests");
        let wait = known.look_in(at, true, false).unwrap();
        waits.push(wait / 1_000);
        at += wait;
    }
    assert_eq!(waits, [10, 20, 40, 80, 160, 300, 300, 300]);
    // Somebody opens the page, or presses "Try again".
    let look = known.look(at - 1).unwrap();
    known.took(look, Vec::new(), false, at);
    assert_eq!((known.trouble(), known.look_in(at, true, false)), (None, Some(LOOK_MS)));
}

#[test]
fn nothing_is_asked_before_the_server_said() {
    let mut known = known(Vec::new());
    let look = known.look(1_000).unwrap();
    known.failed(look, Trouble::Busy { wait_ms: 60_000 }, 2_000);
    assert_eq!(known.look_in(2_000, true, true), Some(60_000));
    assert_eq!(known.look(61_999), None, "also not when the page is opened again");
    assert!(known.look(62_000).is_some());
}

#[test]
fn being_signed_out_is_no_trouble_to_tell() {
    let mut known = known(Vec::new());
    for (trouble, told, away) in [
        (Trouble::Stopped, None, false),
        (Trouble::NoAnswer, Some(Trouble::NoAnswer), false),
        (Trouble::Refused { reason: Refusal::SwitchedOff }, Some(Trouble::Refused { reason: Refusal::SwitchedOff }), true),
    ] {
        let look = known.look(0).unwrap();
        known.failed(look, trouble, 0);
        assert_eq!((known.trouble(), known.turned_away()), (told, away));
    }
}

#[test]
fn what_is_in_the_library_is_here_whatever_was_asked_for() {
    let mut known = known(vec![row(1, State::Failed)]);
    let What::Song(one) = song(1) else { panic!() };
    let found = |have| FoundSong { song: one.clone(), have, year: None, picture: None };
    assert_eq!((known.mark_song(&found(true)), known.mark_song(&found(false))), (Mark::Here, Mark::TryAgain(id(1))));
    let album = |n: u64, single, have| FoundAlbum {
        album: Album { album_id: mbid(n), artist_id: mbid(1), title: text("Tides"), artist: text("Saffron Pylon") },
        single, have, here: None, of: None, year: None, picture: None,
    };
    let albums = [album(1, false, false), album(2, true, false), album(3, false, true), album(4, false, false)];
    assert_eq!(known.mark_album(&albums[2]), Mark::Here);
    known.press(What::Album(albums[3].album.clone()), request(1));
    assert_eq!(known.to_ask(&albums), [What::Album(albums[0].album.clone())], "no single, nothing that is here or asked for");
}

/// Song 1, on this album.
fn on_album(n: u64) -> Song {
    let What::Song(one) = song(1) else { panic!() };
    Song { album: Some(text("Tides")), album_id: Some(mbid(n)), artist_id: Some(mbid(2)), ..one }
}

fn album(n: u64) -> What {
    What::Album(Album { album_id: mbid(n), artist_id: mbid(2), title: text("Tides"), artist: text("Saffron Pylon") })
}

#[test]
fn a_song_of_an_album_that_is_asked_for_is_asked_for_with_it() {
    use State::*;
    let of_album = |state| Row { what: album(50), ..row(9, state) };
    let song = What::Song(on_album(50));
    for (state, mark) in [
        (Asked, Mark::Requested(id(9))), (Waiting, Mark::Requested(id(9))), (Coming, Mark::Requested(id(9))), (Check, Mark::Requested(id(9))),
        // Then the song by itself may be had, or the album was asked for no longer.
        (Failed, Mark::Free), (Part, Mark::Free), (TakenBack, Mark::Free), (NotOut, Mark::Free),
    ] {
        let mut known = known(vec![of_album(state)]);
        assert_eq!(known.mark(&song), mark, "{state:?}");
        assert_eq!(known.press(song.clone(), request(1)).is_some(), mark == Mark::Free, "{state:?}");
    }
    assert_eq!(known(vec![of_album(Coming)]).mark(&What::Song(on_album(51))), Mark::Free, "on another album");
    // The song has a request of its own: that one says how it stands, unless it couldn't be had.
    assert_eq!(known(vec![of_album(Coming), row(1, Waiting)]).mark(&song), Mark::Requested(id(1)));
    assert_eq!(known(vec![of_album(Coming), row(1, Failed)]).mark(&song), Mark::Requested(id(9)));
    assert_eq!(known(vec![of_album(Part), row(1, Failed)]).mark(&song), Mark::TryAgain(id(1)));
    // Pressed, and it came while the app was open.
    let mut known = known(Vec::new());
    known.press(album(50), request(1));
    assert_eq!(known.mark(&song), Mark::Asking);
    known.pressed(ON, request(1), of_album(Asked), 0);
    let look = known.look(0).unwrap();
    known.took(look, vec![of_album(Here)], false, 0);
    assert_eq!(known.mark(&song), Mark::Here);
}

#[test]
fn the_whole_album_of_a_song_can_be_asked_for_until_it_is() {
    let song = on_album(50);
    assert_eq!(song.whole_album().map(What::Album), Some(album(50)));
    for less in [Song { album: None, ..song.clone() }, Song { album_id: None, ..song.clone() }, Song { artist_id: None, ..song.clone() }] {
        assert_eq!(less.whole_album(), None);
        assert_eq!(known(Vec::new()).album_to_ask(&less), None);
    }
    let mut none = known(Vec::new());
    assert_eq!(none.album_to_ask(&song), Some(album(50)));
    none.press(album(50), request(1));
    assert_eq!(none.album_to_ask(&song), None);
    for (state, may) in [(State::Coming, false), (State::Failed, true), (State::Part, true), (State::TakenBack, true)] {
        assert_eq!(known(vec![Row { what: album(50), ..row(9, state) }]).album_to_ask(&song).is_some(), may, "{state:?}");
    }
}

#[test]
fn several_are_marked_until_their_rows_are_read() {
    let mut known = known(Vec::new());
    let mut ids = 1..;
    let mut new_id = || ids.next().and_then(RequestId::new);
    assert!(!known.press_many(Vec::new(), &mut new_id));
    assert!(known.press_many(vec![song(1), song(2)], &mut new_id));
    assert!(!known.press_many(vec![song(3)], &mut new_id), "one after the other");
    let (sent, wants) = known.many_call().unwrap();
    assert_eq!(wants, [song(1), song(2)]);
    assert_eq!((known.mark(&song(2)), known.press(song(2), request(90))), (Mark::Asking, None));
    // A look that was out when they were taken says nothing of them.
    let before = known.look(0).unwrap();
    assert_eq!(known.many_answered(ON + 1, sent, Ok(2), 0), None);
    assert_eq!(known.many_answered(ON, request(77), Ok(2), 0), None);
    assert_eq!(known.many_answered(ON, sent, Ok(2), 0), Some(Went { songs: true, taken: 2, total: 2, trouble: None }));
    assert_eq!(known.many_call(), None);
    known.took(before, Vec::new(), false, 0);
    assert_eq!(known.mark(&song(2)), Mark::Asking);
    // The next need not wait for the look.
    assert!(known.press_many(vec![song(3)], &mut new_id));
    let (third, wants) = known.many_call().unwrap();
    assert_eq!((wants, known.mark(&song(2)), known.mark(&song(3))), (vec![song(3)], Mark::Asking, Mark::Asking));
    assert_eq!(known.look_in(0, false, false), Some(0), "looked at at once");
    let look = known.look(0).unwrap();
    known.took(look, vec![Row { what: song(2), ..row(8, State::Asked) }, Row { what: song(1), ..row(7, State::Asked) }], false, 0);
    assert_eq!((known.mark(&song(1)), known.mark(&song(2))), (Mark::Requested(id(7)), Mark::Requested(id(8))));
    assert_eq!((known.mark(&song(3)), known.look_in(0, false, false)), (Mark::Asking, Some(LOOK_AFTER_MS)), "still being sent: no look at once for it");
    assert_eq!(known.many_answered(ON, third, Ok(1), 0), Some(Went { songs: true, taken: 1, total: 1, trouble: None }));
    assert_eq!((known.mark(&song(3)), known.look_in(0, false, false)), (Mark::Asking, Some(0)));
    let look = known.look(0).unwrap();
    known.took(look, Vec::new(), false, 0);
    assert_eq!(known.mark(&song(3)), Mark::Free);
}

/// A copy of the library with these recordings, and with one song that is known by its names.
struct Copy(Vec<u64>, &'static str);

impl Own for Copy {
    fn song(&self, id: &str) -> Option<String> {
        self.0.iter().any(|n| id == format!("song:recording:{}", mbid(*n).as_str())).then(|| id.to_owned())
    }

    fn named(&self, title: &str, _: &str) -> Vec<String> {
        if title == self.1 { vec!["song:named".into()] } else { Vec::new() }
    }

    fn album(&self, _: &str) -> bool {
        false
    }
}

const NOTHING: Copy = Copy(Vec::new(), "");

/// 500 songs, while 37 others are open: 463 are taken. When 40 have come, the 37 left go out.
#[test]
fn a_list_longer_than_may_be_open_is_finished_by_pressing_it_again() {
    let mut ids = 1..;
    let mut new_id = || ids.next().and_then(RequestId::new);
    let others: Vec<Row> = (1..=37).rev().map(|n| Row { what: song(1_000 + n), ..row(n, State::Waiting) }).collect();
    let mut known = known(others.clone());
    let list: Vec<What> = (1..=500).map(song).collect();
    assert_eq!(known.left_of(&list, &NOTHING), Left::Songs(list.clone()));
    assert!(known.press_many(list.clone(), &mut new_id));
    assert_eq!(known.left_of(&list, &NOTHING), Left::StillAsking);
    let (sent, wants) = known.many_call().unwrap();
    assert_eq!(wants.len(), 500);
    assert_eq!(known.many_answered(ON, sent, Ok(463), 0).unwrap().taken, 463);
    assert_eq!(known.left_of(&list, &NOTHING), Left::LookFirst, "which were taken is in the rows");
    // The songs taken are not the first 463: some of the last were open already.
    let taken: Vec<u64> = (1..=500).filter(|n| !(101..=137).contains(n)).collect();
    let state = |n: u64| if n <= 40 { State::Here } else { State::Waiting };
    let mut rows: Vec<Row> = taken.iter().map(|n| Row { what: song(*n), ..row(100 + n, state(*n)) }).rev().collect();
    rows.extend(others);
    let look = known.look(0).unwrap();
    known.took(look, rows.clone(), false, 0);
    let left: Vec<What> = (101..=137).map(song).collect();
    assert_eq!(known.left_of(&list, &NOTHING), Left::Songs(left.clone()));
    // The app was closed in between: what had come before it opened is not asked for again.
    let known = self::known(rows);
    assert_eq!(known.mark(&song(1)), Mark::Free, "a search that does not find it knows better");
    assert_eq!(known.left_of(&list, &NOTHING), Left::Songs(left));
}

#[test]
fn what_a_list_leaves_out() {
    use State::*;
    let named = |title: &str| What::Song(Song::named(text(title), text("Saffron Pylon")));
    assert_eq!(Known::default().left_of(&[song(1)], &NOTHING), Left::LookFirst, "the list was never read");
    let rows = |rows| known(rows);
    let left = |known: &Known, what: &What| known.left_of(std::slice::from_ref(what), &NOTHING) != Left::Songs(Vec::new());
    for (state, stays) in [(Asked, false), (Waiting, false), (Coming, false), (Check, false), (NotOut, false), (Here, false), (Failed, true), (Part, true), (TakenBack, true)] {
        let known = rows(vec![row(1, state)]);
        assert_eq!(left(&known, &song(1)), stays, "{state:?}");
        assert_eq!(left(&known, &named("SONG 1")), stays, "by its names: {state:?}");
        assert!(left(&known, &song(2)));
    }
    // The newest request for it says how it stands.
    assert!(left(&rows(vec![Row { what: song(1), ..row(9, Failed) }, row(1, Here)]), &song(1)));
    assert!(!left(&rows(vec![Row { what: song(1), ..row(9, Coming) }, row(1, Failed)]), &song(1)));
    assert!(!left(&rows(vec![Row { what: named("Song 1"), ..row(9, Coming) }, row(1, Failed)]), &song(1)));
    // Pressed by itself, or found to be here by a press.
    let mut known = rows(Vec::new());
    known.press(song(1), request(1));
    assert!(!left(&known, &song(1)));
    assert!(known.pressed(ON, request(1), row(1, Here), 0));
    assert!(!left(&known, &song(1)));
    // In the app's own copy.
    let wants = [song(3), song(4), named("Isobar")];
    assert_eq!(known.left_of(&wants, &Copy(vec![4], "Isobar")), Left::Songs(vec![song(3)]));
}

#[test]
fn several_with_no_answer_go_once_more_as_they_were() {
    let mut known = known(Vec::new());
    let mut ids = 1..;
    let mut new_id = || ids.next().and_then(RequestId::new);
    // More than one call holds.
    let wants: Vec<What> = (1..=1_200).map(song).collect();
    assert!(known.press_many(wants, &mut new_id));
    let sizes = |known: &Known| known.many_call().map(|(id, call)| (id.get(), call.len()));
    let first = sizes(&known).unwrap();
    assert_eq!(known.many_answered(ON, request(1), Err(Trouble::NoAnswer), 0), None);
    assert_eq!(sizes(&known), Some(first), "the same request");
    assert_eq!(known.many_answered(ON, request(1), Ok(first.1 as u32), 0), None);
    let second = sizes(&known).unwrap();
    assert_eq!(second.0, 2);
    // Fewer than were sent: the most that may be open are open.
    assert_eq!(known.many_answered(ON, request(2), Ok(3), 0), Some(Went { songs: true, taken: first.1 as u32 + 3, total: 1_200, trouble: None }));
    assert_eq!(known.many_call(), None);
}

#[test]
fn several_that_were_not_taken_can_be_asked_for_again_at_once() {
    let mut known = known(Vec::new());
    let mut ids = 1..;
    let mut new_id = || ids.next().and_then(RequestId::new);
    known.press_many(vec![song(1)], &mut new_id);
    assert_eq!(known.many_answered(ON, request(1), Err(Trouble::NoAnswer), 0), None);
    assert_eq!(known.many_answered(ON, request(1), Err(Trouble::NoAnswer), 0), Some(Went { songs: true, taken: 0, total: 1, trouble: Some(Trouble::NoAnswer) }));
    assert_eq!(known.mark(&song(1)), Mark::Free);
    assert!(known.press_many(vec![song(1)], &mut new_id));
}

/// Its answer was lost, a look showed its row, and that was taken off: what is asked for now is
/// new, and not the request the server has as taken back.
#[test]
fn a_press_whose_row_was_seen_does_not_go_again() {
    let mut known = known(Vec::new());
    known.press(song(1), request(10));
    known.not_pressed(ON, request(10), Trouble::NoAnswer, 0);
    let look = known.look(0).unwrap();
    known.took(look, vec![row(5, State::Asked), Row { what: song(1), ..row(4, State::Asked) }], false, 0);
    assert_eq!(known.mark(&song(1)), Mark::Requested(id(4)));
    assert!(known.change(id(4)));
    known.changed(ON, id(4), Some(Row { what: song(1), ..row(4, State::TakenBack) }), 0);
    assert_eq!(known.press(song(1), request(11)), Some(Go::Ask(request(11), song(1))));
    // One that is out is not touched by a look.
    let look = known.look(0).unwrap();
    known.took(look, vec![Row { what: song(1), ..row(4, State::TakenBack) }], false, 0);
    assert_eq!((known.mark(&song(1)), known.press(song(1), request(12))), (Mark::Asking, None));
}

#[test]
fn it_looks_once_soon_after_a_press_answered_or_not() {
    let mut known = known(Vec::new());
    assert_eq!(known.look_in(1_000, false, false), None);
    known.press(song(1), request(1));
    known.not_pressed(ON, request(1), Trouble::NoAnswer, 1_000);
    assert_eq!(known.look_in(1_000, false, false), Some(LOOK_AFTER_MS), "it may have been taken");
    // One that began too soon to know does not count, whenever it ends.
    let look = known.look(10_999).unwrap();
    known.took(look, Vec::new(), false, 14_000);
    assert_eq!(known.look_in(14_000, false, false), Some(0));
    // Nor does one with no answer; and then it waits as it always does.
    let look = known.look(14_000).unwrap();
    known.failed(look, Trouble::NoAnswer, 15_000);
    assert_eq!(known.look_in(15_000, false, false), Some(LOOK_MS));
    let look = known.look(25_000).unwrap();
    known.took(look, vec![row(1, State::Here)], false, 26_000);
    assert_eq!(known.look_in(26_000, false, false), None, "once");

    known.press(song(2), request(2));
    known.pressed(ON, request(2), row(2, State::Asked), 30_000);
    assert_eq!(known.look_in(30_000, false, true), Some(LOOK_AFTER_MS), "not in five minutes");
    let look = known.look(40_000).unwrap();
    known.took(look, vec![row(2, State::Asked)], false, 40_000);
    assert_eq!(known.look_in(40_000, false, true), Some(LOOK_ELSEWHERE_MS));
    known.change(id(2));
    known.changed(ON, id(2), None, 41_000);
    assert_eq!(known.look_in(41_000, false, true), Some(LOOK_AFTER_MS));
}

#[test]
fn a_very_long_list_does_not_stand_still() {
    let mut known = Known::default();
    known.select(ON);
    let mut look = known.look(0).unwrap();
    for n in (2..=30).rev() {
        look = known.took(look, vec![row(n, State::Here)], true, 0).unwrap();
    }
    known.took(look, vec![row(1, State::Here)], false, 0);
    assert_eq!(known.look_in(0, true, false), Some(LOOK_LONGEST_MS));
}

#[test]
fn failed_not_allowed_and_unclear_rows_are_not_retried_or_counted() {
    let found_album = |n: u64, title: &str| FoundAlbum {
        album: Album { album_id: mbid(n), artist_id: mbid(2), title: text(title), artist: text("Saffron Pylon") },
        single: false, have: false, here: None, of: None, year: Some(1998), picture: None,
    };
    for why in [Why::NotAllowed, Why::Unclear] {
        let blocked_album = Row { what: album(50), why: Some(why), ..row(10, State::Failed) }.with_buttons();
        let retryable_album = Row { what: album(51), why: Some(Why::NotFound), ..row(11, State::Failed) }.with_buttons();
        let blocked_song = Row { what: song(6), why: Some(why), ..row(12, State::Failed) }.with_buttons();
        let retryable_song = Row { what: song(7), why: Some(Why::NotFound), ..row(13, State::Failed) }.with_buttons();
        let mut known = known(vec![retryable_song, blocked_song, retryable_album, blocked_album]);

        let blocked = found_album(50, "Lanterns");
        let retryable = found_album(51, "Marsh Bell");
        let fresh = found_album(52, "Tides");

        let mark = known.mark_album(&blocked);
        assert_eq!(mark, Mark::CannotAsk(id(10)), "{why:?}: {mark:?}");
        assert_eq!(blocked.button(mark), None, "{why:?}: no Try again on the album page");
        assert_eq!(known.press(album(50), request(1)), None, "{why:?}: must not send Again");
        assert_eq!(known.album_to_ask(&on_album(50)), None, "{why:?}: not offered from song menu");
        let list = [blocked, retryable.clone(), fresh.clone()];
        assert_eq!(known.to_ask(&list), [What::Album(retryable.album), What::Album(fresh.album)], "{why:?}: excluded from artist count and batch");
        assert_eq!(known.skipped_albums(&list), ["Lanterns"], "{why:?}: skipped title is named");
        assert_eq!(known.mark(&What::Song(on_album(50))), Mark::Free, "{why:?}: songs of an unclear album can still be asked for one by one");

        let song_mark = known.mark(&song(6));
        assert_eq!(song_mark, Mark::CannotAsk(id(12)), "{why:?}: {song_mark:?}");
        assert_eq!(known.press(song(6), request(2)), None, "{why:?}: song must not send Again");
        assert_eq!(known.left_of(&[song(6), song(7)], &NOTHING), Left::Songs(vec![song(7)]), "{why:?}: excluded from song batch");
        assert_eq!(known.skipped_of(&[song(6), song(7)], &NOTHING), ["Song 6"], "{why:?}: skipped song title is named");

        let mut ids = 20..;
        let mut new_id = || ids.next().and_then(RequestId::new);
        assert!(!known.press_many(vec![album(50)], &mut new_id), "{why:?}: batch of only non-retryable is empty");
        assert!(known.press_many(vec![album(50), album(52)], &mut new_id));
        assert_eq!(known.many_call().unwrap().1, [album(52)], "{why:?}: press_many filters out non-retryable");
    }
}

#[test]
fn stale_marks_are_refreshed_on_return_and_reused_open_rows_are_recognized() {
    let mut fresh = Known::default();
    fresh.select(ON);
    assert_eq!(fresh.look_if_stale(STALE_MARKS_MS * 2), None, "initial read is handled by look_in");
    let first = fresh.look(1_000).unwrap();
    fresh.took(first, vec![row(10, State::Here)], false, 1_000);
    assert_eq!(fresh.look_if_stale(1_000 + STALE_MARKS_MS - 1), None, "still fresh");
    let refresh = fresh.look_if_stale(1_000 + STALE_MARKS_MS).expect("stale after STALE_MARKS_MS");
    assert_eq!(fresh.look_if_stale(1_000 + STALE_MARKS_MS), None, "one look at a time");
    fresh.failed(refresh, Trouble::Busy { wait_ms: 30_000 }, 20_000);
    assert_eq!(fresh.look_if_stale(20_000 + STALE_MARKS_MS), None, "respects server Busy hold");
    assert!(fresh.look_if_stale(50_000).is_some());

    // Reused open row detection on fresh vs retried presses.
    let mut known = known(vec![row(10, State::Here)]);
    // Fresh press answered with a brand-new Asked row (higher id, no why) -> Asked.
    assert!(known.press(song(20), request(1)).is_some());
    assert_eq!(known.pressed_row(ON, request(1), row(20, State::Asked), 100), Pressed::Asked);
    // Fresh press answered with an open row already past Asked -> Reused.
    assert!(known.press(song(21), request(2)).is_some());
    assert_eq!(known.pressed_row(ON, request(2), row(21, State::Waiting), 200), Pressed::Reused);
    // Fresh press answered with Asked + Why::Unreachable -> Reused.
    assert!(known.press(song(22), request(3)).is_some());
    assert_eq!(known.pressed_row(ON, request(3), Row { why: Some(Why::Unreachable), ..row(22, State::Asked) }, 300), Pressed::Reused);
    // Fresh press answered with an open row whose id was already at or below highest seen -> Reused.
    assert!(known.press(song(15), request(4)).is_some());
    assert_eq!(known.pressed_row(ON, request(4), row(15, State::Asked), 400), Pressed::Reused);
    // Retried press (after NoAnswer on our own press) answered with Waiting -> Asked (not somebody else's).
    assert!(known.press(song(23), request(5)).is_some());
    known.not_pressed(ON, request(5), Trouble::NoAnswer, 500);
    assert!(known.press(song(23), request(6)).is_some());
    assert_eq!(known.pressed_row(ON, request(5), row(23, State::Waiting), 600), Pressed::Asked);
    // Already in library -> Here.
    assert!(known.press(song(24), request(7)).is_some());
    assert_eq!(known.pressed_row(ON, request(7), row(24, State::Here), 700), Pressed::Here);
}

#[test]
fn reversed_press_replies_and_overtaking_mine_keep_fresh_presses_as_asked() {
    let mut known = known(vec![row(10, State::Here)]);
    // Press two fresh songs concurrently; reply 22 arrives before reply 21.
    assert!(known.press(song(21), request(1)).is_some());
    assert!(known.press(song(22), request(2)).is_some());
    assert_eq!(known.pressed_row(ON, request(2), row(22, State::Asked), 100), Pressed::Asked);
    assert_eq!(
        known.pressed_row(ON, request(1), row(21, State::Asked), 110),
        Pressed::Asked,
        "reversed reply for our own press must not be mistaken for a reused row"
    );

    // Press a third fresh song; a Mine look with row 24 overtakes its reply.
    assert!(known.press(song(23), request(3)).is_some());
    let look = known.look(200).unwrap();
    known.took(
        look,
        vec![row(24, State::Waiting), row(23, State::Asked), row(22, State::Asked), row(21, State::Asked), row(10, State::Here)],
        false,
        210,
    );
    assert_eq!(
        known.pressed_row(ON, request(3), row(23, State::Asked), 220),
        Pressed::Asked,
        "an overtaking Mine look must not turn our own press into Reused"
    );

    // A fresh press made AFTER row 24 was already known that gets an older row 15 is still Reused.
    assert!(known.press(song(15), request(4)).is_some());
    assert_eq!(known.pressed_row(ON, request(4), row(15, State::Asked), 300), Pressed::Reused);
}

#[test]
fn look_if_stale_respects_failure_backoff() {
    let mut known = known(vec![row(10, State::Here)]);
    let first = known.look_if_stale(STALE_MARKS_MS).expect("stale after initial look");
    known.failed(first, Trouble::NoAnswer, STALE_MARKS_MS);
    assert_eq!(known.look_if_stale(2 * STALE_MARKS_MS - 1), None);
    let second = known.look_if_stale(2 * STALE_MARKS_MS).expect("1st failure waits 10 s");
    known.failed(second, Trouble::NoAnswer, 2 * STALE_MARKS_MS);
    // After 2 consecutive failures, backoff is 20 s (2 * LOOK_MS), not 10 s.
    assert_eq!(known.look_if_stale(3 * STALE_MARKS_MS), None, "must respect 20 s backoff after 2 failures");
    assert_eq!(known.look_if_stale(4 * STALE_MARKS_MS - 1), None);
    assert!(known.look_if_stale(4 * STALE_MARKS_MS).is_some(), "allowed again once backoff expires");
}

#[test]
fn pressed_here_album_records_expected_total_for_short_check() {
    struct AlbumCopy(u32);
    impl Own for AlbumCopy {
        fn song(&self, _: &str) -> Option<String> { None }
        fn named(&self, _: &str, _: &str) -> Vec<String> { Vec::new() }
        fn album(&self, _: &str) -> bool { self.0 > 0 }
        fn album_songs(&self, _: &str) -> Option<u32> { Some(self.0) }
    }

    let album_what = |n: u64, title: &str| What::Album(Album {
        album_id: mbid(n),
        artist_id: mbid(1),
        title: text(title),
        artist: text("Saffron Pylon"),
    });
    let mut known = known(Vec::new());
    let tides = album_what(100, "Tides");
    let unknown_total = album_what(101, "Mist");

    // Lost reply, then repeated press returns Here with of=12 before Mine has seen the row.
    assert!(known.press(tides.clone(), request(1)).is_some());
    known.not_pressed(ON, request(1), Trouble::NoAnswer, 100);
    assert_eq!(known.press(tides.clone(), request(2)), Some(Go::Ask(request(1), tides.clone())));
    let here_12 = Row { what: tides.clone(), here: 12, of: 12, ..row(10, State::Here) };
    assert_eq!(known.pressed_row(ON, request(1), here_12, 200), Pressed::Here);

    // Local copy still has only 4 of 12 songs: must report short so Play is not offered.
    assert_eq!(known.album_short_line(&tides, &AlbumCopy(4)).as_deref(), Some("4 of 12 songs on this PC"));
    // Once all 12 songs are in the local copy, no shortage remains.
    assert_eq!(known.album_short_line(&tides, &AlbumCopy(12)), None);

    // Control: unknown total (of=0) has no known shortage to enforce.
    assert!(known.press(unknown_total.clone(), request(3)).is_some());
    let here_0 = Row { what: unknown_total.clone(), here: 0, of: 0, ..row(11, State::Here) };
    assert_eq!(known.pressed_row(ON, request(3), here_0, 300), Pressed::Here);
    assert_eq!(known.album_short_line(&unknown_total, &AlbumCopy(4)), None);
}

#[test]
fn already_here_short_album_line_names_this_phone_or_this_pc() {
    use crate::link::words::Here;

    struct AlbumCopy(u32);
    impl Own for AlbumCopy {
        fn song(&self, _: &str) -> Option<String> { None }
        fn named(&self, _: &str, _: &str) -> Vec<String> { Vec::new() }
        fn album(&self, _: &str) -> bool { self.0 > 0 }
        fn album_songs(&self, _: &str) -> Option<u32> { Some(self.0) }
    }

    let tides = What::Album(Album {
        album_id: mbid(100),
        artist_id: mbid(1),
        title: text("Tides"),
        artist: text("Saffron Pylon"),
    });
    let mut known = known(Vec::new());
    assert!(known.press(tides.clone(), request(1)).is_some());
    let here_12 = Row { what: tides.clone(), here: 12, of: 12, ..row(10, State::Here) };
    assert_eq!(known.pressed_row(ON, request(1), here_12, 200), Pressed::Here);

    assert_eq!(known.album_short_line(&tides, &AlbumCopy(4), Here::Phone).as_deref(), Some("4 of 12 songs on this phone"));
    assert_eq!(known.album_short_line(&tides, &AlbumCopy(11), Here::Phone).as_deref(), Some("11 of 12 songs on this phone"));
    assert_eq!(known.album_short_line(&tides, &AlbumCopy(4), Here::Pc).as_deref(), Some("4 of 12 songs on this PC"));
    assert_eq!(known.album_short_line(&tides, &AlbumCopy(11), Here::Pc).as_deref(), Some("11 of 12 songs on this PC"));
    assert_eq!(known.album_short_line(&tides, &AlbumCopy(12), Here::Phone), None);
}
