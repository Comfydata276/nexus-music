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

#[test]
fn suggestions_are_asked_for_once_a_day() {
    let mut kept = Suggested::default();
    let start = 1_798_000_000;
    assert!(kept.due(start), "never asked");
    kept.took(Vec::new(), start);
    assert_eq!((kept.due(start + HOUR - 1), kept.due(start + HOUR)), (false, true), "none worked out yet");
    kept.took(vec![suggestion(1, &[])], start);
    kept = serde_json::from_slice(&serde_json::to_vec(&kept).unwrap()).unwrap();
    assert_eq!((kept.due(start + 24 * HOUR - 1), kept.due(start + 24 * HOUR)), (false, true));
    assert!(kept.due(start - 1), "the clock was put back");
    kept.failed(start + 24 * HOUR);
    assert_eq!((kept.due(start + 25 * HOUR - 1), kept.due(start + 25 * HOUR)), (false, true));
    assert_eq!(kept.shown(|_| false).len(), 1, "yesterday's stay");
}

#[test]
fn an_artist_who_is_here_by_now_is_not_suggested() {
    let mut kept = Suggested::default();
    kept.took((1..=30).map(|n| suggestion(n, &[])).collect(), 0);
    let shown = kept.shown(|id| id == "artist:mbid:a5000000-0000-4000-a000-000000000002");
    assert_eq!(shown.len(), SUGGESTED_SHOWN);
    assert_eq!(shown[..2], [&suggestion(1, &[]), &suggestion(3, &[])]);
    assert!(kept.shown(|_| true).is_empty());
}

#[test]
fn a_story_is_plain_text_of_a_certain_length() {
    assert_eq!(Story::new("  \n "), None);
    assert_eq!(Story::new("Made <b>up</b>.").unwrap().as_str(), "Made <b>up</b>.", "shown as it is, never as a page");
    let long = Story::new(&"春 ".repeat(STORY_CHARS)).unwrap();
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
