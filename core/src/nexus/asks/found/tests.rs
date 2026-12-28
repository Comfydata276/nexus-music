use super::*;
use crate::nexus::asks::{Mbid, RowId, Text};

/// The app's copy has "Isobar" (1), "Halfway Tram" (2), two songs called "Untitled", and the
/// album 101.
struct Copy;

impl Own for Copy {
    fn song(&self, id: &str) -> Option<String> {
        [recording(1), recording(2)].into_iter().find(|own| crate::ids::same(own, id))
    }
    fn named(&self, title: &str, artist: &str) -> Vec<String> {
        assert_eq!(artist, "Brindle Hollow");
        match title {
            "Isobar" => vec![recording(1), format!("album-song:7:{}", recording(1).strip_prefix("song:").unwrap())],
            "Untitled" => vec![recording(3), recording(4)],
            _ => Vec::new(),
        }
    }
    fn album(&self, id: &str) -> bool {
        id == release_group(101)
    }
}

fn text(text: &str) -> Text {
    Text::new(text).unwrap()
}

fn mbid(n: u64) -> Mbid {
    Mbid::new(&format!("a5000000-0000-4000-a000-{n:012}")).unwrap()
}

fn recording(n: u64) -> String {
    format!("song:recording:{}", mbid(n).as_str())
}

fn release_group(n: u64) -> String {
    format!("album:release-group:{}", mbid(n).as_str())
}

fn song(n: u64, title: &str) -> FoundSong {
    let song = Song { recording_id: Some(mbid(n)), album: Some(text("Cartography of Rain")), ..Song::named(text(title), text("Brindle Hollow")) };
    FoundSong { song, have: false, year: Some(1998), picture: None }
}

fn album(n: u64, title: &str) -> FoundAlbum {
    let album = Album { album_id: mbid(n), artist_id: mbid(1), title: text(title), artist: text("Brindle Hollow") };
    FoundAlbum { album, single: false, have: false, here: None, of: None, year: Some(1998), picture: None }
}

fn part(n: u64, title: &str) -> FoundAlbum {
    FoundAlbum { here: Some(4), of: Some(12), ..album(n, title) }
}

/// Some of it is here, and how many songs it has is not known.
fn some_of(n: u64, title: &str) -> FoundAlbum {
    FoundAlbum { here: Some(4), ..album(n, title) }
}

fn artist(n: u64) -> FoundArtist {
    FoundArtist { artist_id: mbid(n), name: text("Saffron Pylon"), about: Some(text("the folk trio")), picture: None }
}

fn row() -> RowId {
    RowId(1.try_into().unwrap())
}

/// "Couldn't look" is never shown as "nothing there".
#[test]
fn a_search_that_could_not_look_says_so_and_offers_to_try_again() {
    let said = |found| {
        let under = under(found, &Copy, |_| false);
        (under.words, under.try_again)
    };
    assert_eq!(said(Ok(Found::default())), (COULD_NOT_LOOK, true));
    let refused = |reason| Err(Trouble::Refused { reason });
    for trouble in [Err(Trouble::NoAnswer), Err(Trouble::Busy { wait_ms: 1 }), refused(Refusal::Unreachable), refused(Refusal::Busy)] {
        assert_eq!(said(trouble), (COULD_NOT_LOOK, true));
    }
    assert_eq!(said(refused(Refusal::SwitchedOff)), (Refusal::SwitchedOff.sentence(), false));
    assert_eq!(said(refused(Refusal::LinkNotReached)), (Refusal::LinkNotReached.sentence(), true));
    assert_eq!(said(refused(Refusal::LinkNotFound)), (Refusal::LinkNotFound.sentence(), false));
    assert_eq!(said(Ok(Found { looked: true, ..Found::default() })), ("", false), "it looked, and there is nothing");
    let had = Found { songs: vec![song(8, "Slow Rain")], ..Found::default() };
    assert_eq!(said(Ok(had)), (COULD_NOT_LOOK, true), "what it had to hand is shown all the same");
}

#[test]
fn what_the_results_above_show_is_not_offered_again() {
    let whole = FoundAlbum { have: true, ..album(101, "Lanterns") };
    let found = || Found {
        looked: true,
        songs: vec![song(1, "Isobar"), song(2, "Halfway Tram"), FoundSong { have: true, ..song(9, "Untagged") }, song(8, "Slow Rain")],
        albums: vec![whole.clone(), album(100, "Cartography of Rain")],
        artists: vec![artist(1), artist(5)],
    };
    let above = [recording(1), release_group(101), format!("artist:mbid:{}", mbid(1).as_str())];
    let laid = under(Ok(found()), &Copy, |id| above.iter().any(|shown| shown == id));
    assert_eq!((laid.words, laid.try_again), (REQUEST, false));
    // What the library has and the results do not show stays, with a tick.
    let songs = laid.songs.iter().map(|song| (song.found.song.title.as_str(), song.found.have, song.own.clone())).collect::<Vec<_>>();
    assert_eq!(songs, [("Halfway Tram", true, Some(recording(2))), ("Untagged", true, None), ("Slow Rain", false, None)]);
    assert_eq!(laid.albums, [UnderAlbum { found: album(100, "Cartography of Rain"), own: None }]);
    assert_eq!(laid.artists, [artist(5)]);
    let laid = under(Ok(found()), &Copy, |_| false);
    assert_eq!(laid.albums[0].own, Some(release_group(101)), "not shown above: it opens as the library's own");
    let only = Found { looked: true, songs: vec![song(1, "Isobar")], ..Found::default() };
    assert_eq!(under(Ok(only), &Copy, |id| id == recording(1)), Under::default(), "nothing is left to offer, and nothing is said");
}

#[test]
fn a_song_without_an_id_is_found_by_its_names_if_only_one_has_them() {
    let own = |title: &str| Song::named(text(title), text("Brindle Hollow")).own(&Copy);
    assert_eq!(own("Isobar"), Some(recording(1)), "one recording on two albums");
    assert_eq!(own("Untitled"), None);
    assert_eq!(own("Slow Rain"), None);
    assert_eq!(song(8, "Isobar").song.own(&Copy), None, "another recording of it is another song");
}

#[test]
fn an_album_says_how_it_stands_last() {
    let (one, some) = (album(100, "Tides"), part(102, "Tides"));
    for (mark, line, part_line, button, part_button) in [
        (Mark::Free, "Brindle Hollow • 1998", "Brindle Hollow • 4 of 12 here", Some("Request album"), Some("Request the rest (8)")),
        (Mark::Asking, "Brindle Hollow • Asking…", "Brindle Hollow • Asking…", Some("Asking…"), Some("Asking…")),
        (Mark::Requested(row()), "Brindle Hollow • Requested", "Brindle Hollow • Requested", Some("Requested"), Some("Requested")),
        (Mark::TryAgain(row()), "Brindle Hollow • Couldn't get it", "Brindle Hollow • 4 of 12 here", Some("Try again"), Some("Request the rest (8)")),
        (Mark::CannotAsk(row()), "Brindle Hollow • Couldn't get it", "Brindle Hollow • 4 of 12 here", None, None),
        (Mark::Here, "Brindle Hollow • In your library", "Brindle Hollow • In your library", None, None),
    ] {
        assert_eq!((one.line(mark, false).as_str(), one.button(mark).as_deref()), (line, button));
        assert_eq!((some.line(mark, false).as_str(), some.button(mark).as_deref()), (part_line, part_button));
    }
    assert_eq!((one.line(Mark::Free, true), some.line(Mark::Free, true)), ("1998".into(), "1998 • 4 of 12 here".into()));
    assert_eq!((one.page_line(), some.page_line()), ("1998 • Not in your library".into(), "1998 • 4 of 12 here".into()));
    assert_eq!((one.plus(), some.plus()), ("Request “Tides”".into(), "Request the rest of “Tides”".into()));
    assert_eq!(song(8, "Slow Rain").about(), "Cartography of Rain • 1998");
    // All of it, or none of it, is not a part.
    for (here, of) in [(0, 12), (12, 12)] {
        assert_eq!(FoundAlbum { here: Some(here), of: Some(of), ..album(1, "Tides") }.in_part(), None);
    }
}

/// Aurral has files of an album, and no whole list of its songs: all of it may be here, or not. It
/// is never called missing, and never offered as if nothing of it were here.
#[test]
fn an_album_with_some_songs_here_and_no_total_says_so() {
    let some = some_of(100, "Tides");
    for (mark, line, button) in [
        (Mark::Free, "Brindle Hollow • 4 songs here", Some("Request any missing songs")),
        (Mark::Asking, "Brindle Hollow • Asking…", Some("Asking…")),
        (Mark::Requested(row()), "Brindle Hollow • Requested", Some("Requested")),
        (Mark::TryAgain(row()), "Brindle Hollow • 4 songs here", Some("Request any missing songs")),
        (Mark::Here, "Brindle Hollow • In your library", None),
    ] {
        assert_eq!((some.line(mark, false).as_str(), some.button(mark).as_deref()), (line, button), "{mark:?}");
    }
    assert_eq!((some.line(Mark::Free, true), some.page_line()), ("1998 • 4 songs here".into(), "1998 • 4 songs here".into()));
    assert_eq!(some.plus(), "Request any missing songs of “Tides”");
    assert_eq!([some.entry(), part(1, "Tides").entry(), album(1, "Tides").entry()], ["Request any missing songs", "Request the rest", "Request album"]);
    assert_eq!(FoundAlbum { here: Some(1), ..some.clone() }.page_line(), "1998 • 1 song here");
    // A server that came before says as many here as it knows of, and not that it has all of it.
    assert_eq!(FoundAlbum { of: Some(4), ..some }.page_line(), "1998 • 4 songs here");
    assert_eq!(FoundAlbum { here: Some(0), ..album(1, "Tides") }.page_line(), "1998 • Not in your library");
}

#[test]
fn an_album_page_hides_its_button_when_all_listed_songs_are_here() {
    let some = some_of(100, "Tides");
    let partial = part(102, "Tides");
    let plain = album(103, "Tides");
    // Only where songs of this album are here with no known total (`some_here`), and only for
    // Free / TryAgain (plus CannotAsk / Here which button() already hides):
    for mark in [Mark::Free, Mark::TryAgain(row()), Mark::CannotAsk(row()), Mark::Here] {
        assert_eq!(some.page_button(mark, &[Mark::Here, Mark::Here]), None, "{mark:?}: all listed songs are here");
    }
    // SHOULD 1: an in-flight request stays visible (and clickable to Requests) even when all listed songs are ticked.
    assert_eq!(some.page_button(Mark::Asking, &[Mark::Here, Mark::Here]).as_deref(), Some("Asking…"));
    assert_eq!(some.page_button(Mark::Requested(row()), &[Mark::Here, Mark::Here]).as_deref(), Some("Requested"));
    // MUST 1: a single/album not here, or a partial album known to be short, keeps its button even
    // when every listed song is ticked via other albums in the library.
    assert_eq!(partial.page_button(Mark::Free, &[Mark::Here, Mark::Here]).as_deref(), Some("Request the rest (8)"));
    assert_eq!(plain.page_button(Mark::Free, &[Mark::Here, Mark::Here]).as_deref(), Some("Request album"));
    assert_eq!(plain.page_button(Mark::TryAgain(row()), &[Mark::Here, Mark::Here]).as_deref(), Some("Try again"));
    // Guard: one song missing still offers the ordinary button.
    assert_eq!(some.page_button(Mark::Free, &[Mark::Here, Mark::Free]).as_deref(), Some("Request any missing songs"));
    assert_eq!(partial.page_button(Mark::Free, &[Mark::Here, Mark::Free]).as_deref(), Some("Request the rest (8)"));
    assert_eq!(plain.page_button(Mark::Free, &[Mark::Free, Mark::Free]).as_deref(), Some("Request album"));
    assert_eq!(plain.page_button(Mark::TryAgain(row()), &[Mark::Here, Mark::TryAgain(row())]).as_deref(), Some("Try again"));
    assert_eq!(plain.page_button(Mark::CannotAsk(row()), &[Mark::Here, Mark::Free]), None);
    // Guard: an album whose track list could not be read (empty) still offers its button.
    assert_eq!(some.page_button(Mark::Free, &[]).as_deref(), Some("Request any missing songs"));
    assert_eq!(plain.page_button(Mark::Free, &[]).as_deref(), Some("Request album"));
}

/// Under "Not in your library" stands nothing the page shows as the library's own already, unless
/// songs of it are known to be missing.
#[test]
fn an_album_with_no_total_is_not_offered_under_itself() {
    let found = || Found { looked: true, albums: vec![some_of(101, "Lanterns"), part(100, "Cartography of Rain")], ..Found::default() };
    let laid = |above: &[String]| {
        let under = under(Ok(found()), &Copy, |id| above.iter().any(|shown| shown == id));
        under.albums.iter().map(|album| album.found.album.title.as_str().to_owned()).collect::<Vec<_>>()
    };
    assert_eq!(laid(&[release_group(101), release_group(100)]), ["Cartography of Rain"]);
    assert_eq!(laid(&[]), ["Lanterns", "Cartography of Rain"], "not shown above: it is there, and says what is here of it");
    let left = not_shown(vec![some_of(1, "Marsh Bell"), some_of(2, "Tides")], |title| title == "Marsh Bell");
    assert_eq!(left, [some_of(2, "Tides")]);
}

#[test]
fn the_shelf_of_an_artist_holds_what_the_page_does_not_list() {
    let single = FoundAlbum { single: true, ..album(3, "Isobar") };
    let whole = FoundAlbum { have: true, ..album(4, "Lanterns") };
    let left = not_shown(vec![album(1, "Tides"), part(2, "Marsh Bell"), single, whole, album(5, "Marsh Bell")], |title| title == "Marsh Bell");
    assert_eq!(left, [album(1, "Tides"), part(2, "Marsh Bell")]);
    assert_eq!((all_albums(9).as_deref(), all_albums(1)), (Some("Request all 9 albums"), None));
}

/// A page left open with the server away for a night of eight hours.
#[test]
fn a_page_left_open_overnight_does_not_ask_once_a_minute() {
    let looks = |hours: u64| {
        let mut left = hours * 3_600_000;
        (1..).take_while(|failures| {
            let wait = look_again_ms(Some(Trouble::NoAnswer), *failures).unwrap();
            let within = wait <= left;
            left = left.saturating_sub(wait);
            within
        }).count()
    };
    assert_eq!((looks(1), looks(8)), (62, 104));
}

/// The server goes away with a pasted link on screen, and comes back: the song comes by itself.
#[test]
fn what_could_not_be_looked_for_is_looked_for_again_while_it_is_on_screen() {
    let refused = |reason| Some(Trouble::Refused { reason });
    for why in [None, Some(Trouble::NoAnswer), Some(Trouble::Busy { wait_ms: 1_000 }), refused(Refusal::Unreachable), refused(Refusal::Busy), refused(Refusal::LinkNotReached)] {
        let waits: Vec<u64> = (1..=6).map(|failures| look_again_ms(why, failures).unwrap() / 1_000).collect();
        assert_eq!(waits, [5, 10, 20, 40, 60, 60], "{why:?}");
        assert_eq!(look_again_ms(why, u32::MAX), Some(600_000), "it goes on, however long it was away");
    }
    assert_eq!(look_again_ms(Some(Trouble::Busy { wait_ms: 90_000 }), 1), Some(90_000), "never before the server said");
    // Offline, typed on, or signed out; and what would only be said again.
    let not = [Some(Trouble::Stopped), refused(Refusal::LinkNotFound), refused(Refusal::LinkNotKnown), refused(Refusal::SwitchedOff), refused(Refusal::NotSetUp), refused(Refusal::NotDealtWith)];
    for why in not {
        assert_eq!(look_again_ms(why, 1), None, "{why:?}");
    }
}
