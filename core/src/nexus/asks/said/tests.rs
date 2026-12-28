use super::*;
use crate::nexus::asks::{Album, Mbid, Refusal, Song, Text, Why};

fn text(text: &str) -> Text {
    Text::new(text).unwrap()
}

fn song(title: &str) -> What {
    What::Song(Song::named(text(title), text("Saffron Pylon")))
}

fn album() -> What {
    let id = |n: u64| Mbid::new(&format!("a5000000-0000-4000-a000-{n:012}")).unwrap();
    What::Album(Album { album_id: id(1), artist_id: id(2), title: text("Tides"), artist: text("Saffron Pylon") })
}

fn row(what: What, state: State, here: u32) -> Row {
    Row {
        row: RowId(5.try_into().unwrap()), what, picture: None, asked_ms: 1, arrived_ms: None, state, why: None, here, of: 12, percent: None,
        held: Vec::new(), may_decide: false, may_take_back: false, may_try_again: false,
    }
}

/// The words, and what stands on the button.
fn said(note: Option<Note>) -> (String, &'static str) {
    note.map(|note| (note.words, note.button.as_ref().map_or("", Button::label))).unwrap_or_default()
}

#[test]
fn a_press_is_answered_in_words() {
    let id = RowId(5.try_into().unwrap());
    let asked = Note::asked(&row(song("Isobar"), State::Asked, 0));
    assert_eq!(asked.button, Some(Button::TakeBack(id)));
    assert_eq!(said(Some(asked)), ("Asked for “Isobar”.".into(), "Take back"));
    let old = Note::asked(&row(song("Isobar"), State::TakenBack, 0));
    assert_eq!(said(Some(old)), ("Couldn't ask for “Isobar”. Try again.".into(), ""), "nothing was asked for");
    for open in [State::Waiting, State::Coming, State::Check, State::NotOut] {
        let reused = Note::asked(&row(song("Isobar"), open, 0));
        assert_eq!(reused.button, Some(Button::Requests), "{open:?}");
        assert_eq!(said(Some(reused)), ("Already requested on this account.".into(), "Requests"), "{open:?}");
    }
    let waiting_retry = Note::asked(&Row { why: Some(Why::Unreachable), ..row(song("Isobar"), State::Asked, 0) });
    assert_eq!(said(Some(waiting_retry)), ("Already requested on this account.".into(), "Requests"));
    assert_eq!(said(Some(Note::asked_for(&row(song("Isobar"), State::Asked, 0), true))), ("Already requested on this account.".into(), "Requests"));
    assert_eq!(said(Some(Note::asked_for(&row(song("Isobar"), State::Waiting, 0), false))), ("Asked for “Isobar”.".into(), "Take back"));
    let not = |trouble| said(Note::not_asked(&song("Isobar"), trouble, false)).0;
    assert_eq!(not(Trouble::NoAnswer), "Couldn't ask for “Isobar”. Try again.");
    assert_eq!(not(Trouble::Busy { wait_ms: 5 }), "Couldn't ask for “Isobar”. Try again.");
    assert_eq!(not(Trouble::Refused { reason: Refusal::TooManyOpen }), Refusal::TooManyOpen.sentence());
    assert_eq!(not(Trouble::Stopped), "");
    let here = |what: &What, on, playable| said(Some(Note::already_here(what, on, playable)));
    let tram = song("Halfway Tram");
    assert_eq!(here(&tram, Some("Lanterns for the Low Tide"), true), ("“Halfway Tram” is already in your library, on “Lanterns for the Low Tide”.".into(), "Play"));
    assert_eq!(here(&tram, Some(""), false), ("“Halfway Tram” is already in your library.".into(), ""));
    assert_eq!(here(&album(), None, true), ("“Tides” is already in your library.".into(), "Play"));
}

#[test]
fn a_change_is_answered_in_words() {
    assert_eq!(said(Note::changed(&row(song("Isobar"), State::TakenBack, 0))), ("Took “Isobar” off the list.".into(), "Undo"));
    assert_eq!(said(Note::changed(&row(album(), State::TakenBack, 3))), ("Took “Tides” off the list. What's already here stays.".into(), "Undo"));
    assert_eq!(said(Note::changed(&row(song("Isobar"), State::Asked, 0))), ("Looking for “Isobar” again.".into(), ""));
    assert_eq!(Note::changed(&row(song("Isobar"), State::Here, 1)), None);
    assert_eq!(said(Note::not_changed(Trouble::Refused { reason: Refusal::NotNow }, false)).0, Refusal::NotNow.sentence());
}

#[test]
fn what_offline_mode_stopped_is_said_to_be_so() {
    let went = Went { songs: true, taken: 0, total: 9, trouble: Some(Trouble::Stopped) };
    let notes = |offline| [Note::not_asked(&song("Isobar"), Trouble::Stopped, offline), Note::not_changed(Trouble::Stopped, offline), went.note(offline)];
    for note in notes(true) {
        assert_eq!(said(note), (OFFLINE.into(), ""));
    }
    assert_eq!(notes(false), [None, None, None], "signed out: nobody waits to hear it");
    assert_eq!(said(Note::not_changed(Trouble::NoAnswer, true)).0, Trouble::NoAnswer.sentence(), "it was sent before that");
}

#[test]
fn a_decision_is_answered_in_words() {
    assert_eq!(Note::decided("Isobar", true).words, "Kept “Isobar”.");
    assert_eq!(Note::decided("Isobar", false).words, "Looking for another “Isobar”.");
}

#[test]
fn several_are_answered_in_words() {
    let went = |songs, taken, total, trouble| said(Went { songs, taken, total, trouble }.note(false));
    assert_eq!(went(false, 9, 9, None), ("Asked for 9 albums.".into(), "Requests"));
    assert_eq!(went(true, 1, 1, None), ("Asked for 1 song.".into(), "Requests"));
    assert_eq!(went(true, 463, 500, None), ("463 were asked for. Ask for the rest when some have arrived.".into(), "Requests"));
    assert_eq!(went(true, 1, 500, Some(Trouble::NoAnswer)), ("1 was asked for. Couldn't ask for the rest. Try again.".into(), "Requests"));
    // More than one call's worth: the first filled the 500 that may be open, the next is refused.
    let full = Some(Trouble::Refused { reason: Refusal::TooManyOpen });
    assert_eq!(went(true, 500, 520, full), ("500 were asked for. Ask for the rest when some have arrived.".into(), "Requests"));
    assert_eq!(went(true, 1, 520, full), ("1 was asked for. Ask for the rest when some have arrived.".into(), "Requests"));
    assert_eq!(went(true, 500, 520, Some(Trouble::Refused { reason: Refusal::Busy })), ("500 were asked for. Couldn't ask for the rest. Try again.".into(), "Requests"));
    assert_eq!(went(false, 0, 9, Some(Trouble::NoAnswer)), ("Couldn't ask for 9 albums. Try again.".into(), ""));
    assert_eq!(went(false, 0, 9, Some(Trouble::Refused { reason: Refusal::TooManyOpen })), (Refusal::TooManyOpen.sentence().into(), ""));
    assert_eq!(went(false, 0, 9, Some(Trouble::Stopped)), (String::new(), ""));
}

#[test]
fn what_has_come_is_told_in_one_sentence() {
    let isobar = || row(song("Isobar"), State::Here, 1);
    let whole = || row(album(), State::Here, 12);
    let told = |rows: &[Row], filled: &[&str], playable| said(Note::arrived(rows, &filled.iter().map(|name| name.to_string()).collect::<Vec<_>>(), playable));
    assert_eq!(told(&[isobar()], &[], true), ("“Isobar” is in your library.".into(), "Play"));
    assert_eq!(told(&[isobar()], &["Road Trip"], false), ("“Isobar” is in your library and in “Road Trip”.".into(), ""));
    assert_eq!(told(&[isobar(), isobar(), isobar()], &[], true), ("3 songs you asked for are in your library.".into(), "Requests"));
    assert_eq!(told(&[isobar(), whole(), whole()], &["a", "b"], true), ("1 song and 2 albums you asked for are in your library and in 2 playlists.".into(), "Requests"));
    assert_eq!(told(&[], &["Road Trip"], true), (String::new(), ""));
}

#[test]
fn many_are_asked_about_first() {
    let question = Question::all_albums(9, "Saffron Pylon");
    assert_eq!((question.title.as_str(), question.detail.as_str()), ("Request 9 albums by Saffron Pylon?", "Singles and EPs aren't included."));
    let fill = |list: &str| Fill { what: song("Isobar"), playlist: list.into(), name: format!("List {list}"), added: 0, asked: 0 };
    let detail = |fills: &[Fill]| Question::songs(37, fills).detail;
    assert_eq!(Question::songs(37, &[]).title, "Request 37 songs?");
    assert_eq!(detail(&[]), "");
    assert_eq!(detail(&[fill("a"), fill("a")]), "They go into “List a” as they arrive.");
    assert_eq!(detail(&[fill("a"), fill("b")]), "They go into their playlists as they arrive.");
    // Not made yet, so neither has an id.
    let unmade = |list: &str| Fill { playlist: String::new(), ..fill(list) };
    assert_eq!(detail(&[unmade("a"), unmade("a")]), "They go into “List a” as they arrive.");
    assert_eq!(detail(&[unmade("a"), unmade("b")]), "They go into their playlists as they arrive.");

    let names = |list: &[&str]| list.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    assert_eq!(Question::all_albums(2, "Saffron Pylon").skipping(&[]).detail, "Singles and EPs aren't included.");
    assert_eq!(
        Question::all_albums(2, "Saffron Pylon").skipping(&names(&["Lanterns"])).detail,
        "Singles and EPs aren't included. Skipped (can't be tried again): “Lanterns”."
    );
    assert_eq!(
        Question::all_albums(2, "Saffron Pylon").skipping(&names(&["Lanterns", "Marsh Bell"])).detail,
        "Singles and EPs aren't included. Skipped (can't be tried again): “Lanterns” and “Marsh Bell”."
    );
    assert_eq!(
        Question::all_albums(2, "Saffron Pylon").skipping(&names(&["A", "B", "C"])).detail,
        "Singles and EPs aren't included. Skipped (can't be tried again): “A”, “B” and “C”."
    );
    assert_eq!(
        Question::all_albums(2, "Saffron Pylon").skipping(&names(&["A", "B", "C", "D", "E", "F"])).detail,
        "Singles and EPs aren't included. Skipped (can't be tried again): “A”, “B”, “C”, “D”, “E” and 1 more."
    );
    assert_eq!(Question::songs(2, &[]).skipping(&names(&["Isobar"])).detail, "Skipped (can't be tried again): “Isobar”.");
    assert_eq!(nothing_left(&[]), NOTHING_LEFT);
    assert_eq!(nothing_left(&names(&["Isobar"])), "Nothing left to ask for. Skipped (can't be tried again): “Isobar”.");
}
