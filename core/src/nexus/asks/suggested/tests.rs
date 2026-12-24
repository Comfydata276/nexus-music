use super::*;
use crate::nexus::asks::{Album, Mbid, Song};
use crate::nexus::wire::BODY_MAX_BYTES;

const HOUR: i64 = 60 * 60;

fn text(text: &str) -> Text {
    Text::new(text).unwrap()
}

fn mbid(n: usize) -> Mbid {
    Mbid::new(&format!("a5000000-0000-4000-a000-{n:012}")).unwrap()
}

fn artist(n: usize) -> FoundArtist {
    FoundArtist { artist_id: mbid(n), name: text(&format!("Artist {n}")), about: None, picture: None }
}

fn suggestion(n: usize, because: &[&str]) -> Suggestion {
    Suggestion { artist: artist(n), because: because.iter().map(|name| text(name)).collect() }
}

#[test]
fn a_suggestion_says_whom_it_is_like() {
    for (because, line) in [
        (&[][..], ""),
        (&["Juniper Static"], "Like Juniper Static"),
        (&["Juniper Static", "Vesna Karrow"], "Like Juniper Static and Vesna Karrow"),
        (&["Juniper Static", "Vesna Karrow", "Brindle Hollow"], "Like Juniper Static, Vesna Karrow and Brindle Hollow"),
    ] {
        assert_eq!(suggestion(1, because).line(), line);
    }
}

/// Whether they would be asked for at this time, without asking.
fn due(kept: &Suggested, now_s: i64) -> bool {
    kept.clone().begin(true, now_s)
}

const START: i64 = 1_798_000_000;

#[test]
fn suggestions_are_asked_for_once_a_day() {
    let mut kept = Suggested::default();
    assert!(due(&kept, START), "never asked");
    assert!(due(&kept, 5), "whatever the clock says");
    kept.took(Vec::new(), START);
    assert_eq!((due(&kept, START + HOUR - 1), due(&kept, START + HOUR)), (false, true), "none worked out yet");
    kept.took(vec![suggestion(1, &[])], START);
    kept = serde_json::from_slice(&serde_json::to_vec(&kept).unwrap()).unwrap();
    assert_eq!((due(&kept, START + 24 * HOUR - 1), due(&kept, START + 24 * HOUR)), (false, true));
    assert!(due(&kept, START - 1), "the clock was put back");
    kept.failed(Trouble::NoAnswer, START + 24 * HOUR);
    assert_eq!((due(&kept, START + 25 * HOUR - 1), due(&kept, START + 25 * HOUR)), (false, true));
    assert_eq!(kept.shown(true, |_| false).len(), 1, "yesterday's stay");
}

#[test]
fn home_drawn_again_does_not_ask_again() {
    let mut kept = Suggested::default();
    assert!(!kept.begin(false, START), "not offered");
    assert!(kept.begin(true, START));
    for later in [0, 1, 35, LOST_S - 1] {
        assert!(!kept.begin(true, START + later), "it is out: {later}");
    }
    assert!(kept.clone().begin(true, START + LOST_S), "no answer will come any more");
    // The app let go of it: not at once again, and not only in an hour.
    kept.failed(Trouble::Stopped, START + 1);
    assert_eq!((due(&kept, START + 1), due(&kept, START + LOST_S)), (false, true));
    kept.took(vec![suggestion(1, &[])], START + 3);
    assert!(!kept.begin(true, START + LOST_S + 3));
    let run: Suggested = serde_json::from_slice(&serde_json::to_vec(&{ let mut out = Suggested::default(); out.begin(true, START); out }).unwrap()).unwrap();
    assert!(due(&run, START + 1), "the app was closed while it was out");
}

#[test]
fn what_was_kept_is_not_shown_where_it_is_not_offered() {
    let mut kept = Suggested::default();
    let new = || vec![suggestion(1, &[])];
    kept.took(new(), START);
    assert!(kept.shown(false, |_| false).is_empty(), "another server, or switched off for this person");
    assert_eq!(kept.shown(true, |_| false).len(), 1);
    for (trouble, stay) in [
        (Trouble::NoAnswer, 1), (Trouble::Stopped, 1), (Trouble::Busy { wait_ms: 5 }, 1), (Trouble::Refused { reason: Refusal::Unreachable }, 1),
        (Trouble::Refused { reason: Refusal::SwitchedOff }, 0), (Trouble::Refused { reason: Refusal::NotSetUp }, 0), (Trouble::Refused { reason: Refusal::NotDealtWith }, 0),
    ] {
        kept.took(new(), START);
        kept.failed(trouble, START + 1);
        assert_eq!(kept.shown(true, |_| false).len(), stay, "{trouble:?}");
    }
}

#[test]
fn an_artist_who_is_here_by_now_is_not_suggested() {
    let mut kept = Suggested::default();
    kept.took((1..=30).map(|n| suggestion(n, &[])).collect(), 0);
    let shown = kept.shown(true, |id| id == "artist:mbid:a5000000-0000-4000-a000-000000000002");
    assert_eq!(shown.len(), SUGGESTED_SHOWN);
    assert_eq!(shown[..2], [&suggestion(1, &[]), &suggestion(3, &[])]);
    assert!(kept.shown(true, |_| true).is_empty());
}

#[test]
fn a_popular_song_is_listed_once() {
    let on = |title: &str, album: &str, id: Option<usize>| FoundSong {
        song: Song { album: Some(text(album)), recording_id: id.map(mbid), ..Song::named(text(title), text("Saffron Pylon")) }, have: false, year: None, picture: None,
    };
    let popular = vec![
        on("Halfway Tram", "Isobar", Some(1)), on("Low Tide", "Isobar", Some(2)), on("Halfway Tram", "Halfway Tram", Some(1)),
        on("Low Tide", "Live", Some(3)), on("Untagged", "Isobar", None), on("untagged", "Single", None),
    ];
    let Answer::Artist { beside, .. } = artist_answer(artist(1), Vec::new(), Beside { popular: popular.clone(), ..Beside::default() }) else { panic!() };
    assert_eq!(beside.popular, [&popular[0], &popular[1], &popular[3], &popular[4]].map(Clone::clone), "the first of each; another recording is another song");
}

#[test]
fn a_story_is_plain_text_of_a_certain_length() {
    assert_eq!(Story::new("  \n "), None);
    assert_eq!(Story::new("Made <b>up</b>.").unwrap().as_str(), "Made <b>up</b>.", "shown as it is, never as a page");
    assert_eq!(Story::new(" One\u{202e}  line.\r\n\r\n \nAnother.\n").unwrap().as_str(), "One line.\nAnother.", "its paragraphs stay");
    let long = Story::new(&"春 \n".repeat(STORY_CHARS)).unwrap();
    assert!(long.as_str().chars().count() <= STORY_CHARS);
    assert_eq!(serde_json::from_str::<Story>(&serde_json::to_string(&long).unwrap()).unwrap(), long);
    assert!(serde_json::from_str::<Story>(&format!("\"{}\"", "x".repeat(STORY_CHARS + 1))).is_err());
}

/// The widest a name can be written, and more of everything than an answer may have.
#[test]
fn an_artist_with_everything_fits_in_one_answer() {
    let wide = |n: usize| text(&format!("{n:04}{}", "𐂂".repeat(196)));
    let song = |n| FoundSong { song: Song { album: Some(wide(n)), ..Song::named(wide(n), wide(n)) }, have: false, year: None, picture: None };
    let albums: Vec<FoundAlbum> = (0..500).map(|n| FoundAlbum {
        album: Album { album_id: mbid(n), artist_id: mbid(1), title: wide(n), artist: wide(1) }, single: false, have: false, here: None, of: None, year: None, picture: None,
    }).collect();
    let beside = Beside {
        popular: (0..99).map(song).collect(), similar: (0..99).map(|n| FoundArtist { name: wide(n), ..artist(n) }).collect(), story: Story::new(&"𐂂".repeat(9_000)),
    };
    let answer = artist_answer(artist(1), albums.clone(), beside);
    assert!(serde_json::to_vec(&answer).unwrap().len() < BODY_MAX_BYTES - 4 * 1024);
    let Answer::Artist { albums: fitted, beside, .. } = &answer else { panic!() };
    assert_eq!((beside.popular.len(), beside.similar.len()), (FOUND_MAX, FOUND_MAX));
    assert!(!fitted.is_empty());
    assert_eq!(fitted[..], albums[..fitted.len()], "the first of them");
}
