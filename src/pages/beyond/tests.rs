use super::*;
use nexus_core::nexus::account::RequestId;
use nexus_core::nexus::asks::{Album, Doubt, Held, HeldId, Story, Mbid, Refusal, Row, Song, State, Text, Why};

const ON: u64 = 7;

fn text(text: &str) -> Text {
    Text::new(text).unwrap()
}

fn mbid(n: u64) -> Mbid {
    Mbid::new(&format!("a5000000-0000-4000-a000-{n:012}")).unwrap()
}

fn song(n: u64, title: &str) -> FoundSong {
    let song = Song {
        recording_id: Some(mbid(n)), artist_id: Some(mbid(1)), album: Some(text("Cartography of Rain")), album_id: Some(mbid(100)), length_ms: Some(61_500),
        track: Some(n as u16), ..Song::named(text(title), text("Brindle Hollow"))
    };
    FoundSong { song, have: false, year: Some(1998), picture: None }
}

fn album_of(n: u64, title: &str) -> FoundAlbum {
    FoundAlbum {
        album: Album { album_id: mbid(n), artist_id: mbid(1), title: text(title), artist: text("Brindle Hollow") },
        single: false, have: false, here: None, of: None, year: Some(1998), picture: Picture::new("https://coverartarchive.org/release-group/x/front"),
    }
}

fn artist_of(n: u64, name: &str) -> FoundArtist {
    FoundArtist { artist_id: mbid(n), name: text(name), about: Some(text("the folk trio")), picture: None }
}

fn found(songs: Vec<FoundSong>, albums: Vec<FoundAlbum>, artists: Vec<FoundArtist>) -> Result<Found, Trouble> {
    Ok(Found { looked: true, songs, albums, artists })
}

fn recording(n: u64) -> String {
    format!("song:recording:{}", mbid(n).as_str())
}

fn release_group(n: u64) -> String {
    format!("album:release-group:{}", mbid(n).as_str())
}

fn mine(id: String, title: &str) -> crate::subsonic::Song {
    crate::subsonic::Song { id, title: title.into(), artist: "Brindle Hollow".into(), ..Default::default() }
}

/// The library has "Isobar" and the album "Lanterns".
fn index() -> Index {
    Index::new(crate::search::Library {
        songs: vec![mine(recording(1), "Isobar"), mine(recording(2), "Halfway Tram")],
        albums: vec![CardData { kind: Kind::Album, id: release_group(101), title: "Lanterns".into(), subtitle: "Brindle Hollow".into(), cover: "art-1".into() }],
        ..Default::default()
    })
}

fn row(n: u64, what: What, state: State) -> Row {
    Row {
        row: RowId(n.try_into().unwrap()), what, picture: None, asked_ms: 1_000, state, why: None, arrived_ms: None, here: 0, of: 1, percent: None,
        held: Vec::new(), may_decide: false, may_take_back: state != State::Here, may_try_again: state == State::Failed,
    }
}

fn known(rows: Vec<Row>) -> Known {
    let mut known = Known::default();
    known.select(ON);
    let look = known.look(0).unwrap();
    known.took(look, rows, false, 0);
    known
}

fn cards(page: &PageData) -> Vec<(&str, Vec<(&str, &str)>)> {
    page.tail.iter().map(|shelf| (shelf.title.as_str(), shelf.cards.iter().map(|card| (card.title.as_str(), card.subtitle.as_str())).collect())).collect()
}

#[test]
fn a_search_lays_out_songs_then_albums_then_artists() {
    let mut page = searched(&PageData::default(), ON, found(vec![song(8, "Slow Rain")], vec![album_of(100, "Cartography of Rain")], vec![artist_of(5, "Saffron Pylon")]), None);
    mark(&mut page, &known(Vec::new()), None);
    assert_eq!((page.offers_title.as_str(), page.offers_note.as_str(), page.offers_retry), ("Not in your library", "Request a song or a whole album.", false));
    let offer = &page.offers[0];
    assert_eq!((offer.title.as_str(), offer.about.as_str(), offer.seconds, offer.mark), ("Slow Rain", "Cartography of Rain • 1998", 62, Mark::Free));
    assert_eq!(cards(&page), [("Albums", vec![("Cartography of Rain", "Brindle Hollow • 1998")]), ("Artists", vec![("Saffron Pylon", "the folk trio")])]);
}

/// "Couldn't look" is never shown as "nothing there".
#[test]
fn a_search_that_could_not_look_says_so_and_offers_to_try_again() {
    let note = |found| {
        let page = searched(&PageData::default(), ON, found, None);
        assert!(page.beyond.unwrap().done);
        (page.offers_note, page.offers_retry)
    };
    let could_not = ("Couldn't look beyond your library just now.".to_owned(), true);
    assert_eq!(note(Ok(Found::default())), could_not);
    for trouble in [Trouble::NoAnswer, Trouble::Busy { wait_ms: 1_000 }, Trouble::Refused { reason: Refusal::Unreachable }] {
        assert_eq!(note(Err(trouble)), could_not);
    }
    assert_eq!(note(Err(Trouble::Refused { reason: Refusal::SwitchedOff })), (Refusal::SwitchedOff.sentence().to_owned(), false));
    assert_eq!(note(found(Vec::new(), Vec::new(), Vec::new())), (String::new(), false), "it looked, and there is nothing");
    let base = PageData { context: "“words”".into(), ..Default::default() };
    let nothing = searched(&base, ON, found(Vec::new(), Vec::new(), Vec::new()), None);
    assert_eq!((nothing.offers_title.as_str(), nothing.empty.as_str()), ("", "No matches for “words”."));
    let above = PageData { songs: vec![mine(recording(1), "Isobar")], ..base };
    let nothing = searched(&above, ON, found(vec![song(1, "Isobar")], Vec::new(), Vec::new()), Some(&index()));
    assert_eq!((nothing.offers_title.as_str(), nothing.empty.as_str(), nothing.offers.len()), ("", "", 0), "all of it is shown above");
}

#[test]
fn what_the_results_above_show_is_not_offered_again() {
    let base = PageData {
        songs: vec![mine(recording(1), "Isobar")],
        shelves: vec![ShelfData { title: "Albums".into(), cards: vec![index().library.albums[0].clone()], ..Default::default() }],
        lead: vec![ShelfData {
            title: "Artists".into(),
            cards: vec![CardData { kind: Kind::Artist, id: format!("artist:mbid:{}", mbid(1).as_str()), title: "Brindle Hollow".into(), ..Default::default() }],
            ..Default::default()
        }],
        ..Default::default()
    };
    let whole = FoundAlbum { have: true, ..album_of(101, "Lanterns") };
    let answer = || found(
        vec![song(1, "Isobar"), song(2, "Halfway Tram"), FoundSong { have: true, ..song(9, "Untagged") }, song(8, "Slow Rain")],
        vec![whole.clone(), album_of(100, "Cartography of Rain")], vec![artist_of(1, "Brindle Hollow")],
    );
    let mut page = searched(&base, ON, answer(), Some(&index()));
    mark(&mut page, &known(Vec::new()), None);
    // What the library has and the results do not show stays, with a tick.
    let own = page.offers.iter().map(|offer| (offer.title.as_str(), offer.own.clone(), offer.mark)).collect::<Vec<_>>();
    assert_eq!(own, [("Halfway Tram", Some(recording(2)), Mark::Here), ("Untagged", Some(String::new()), Mark::Here), ("Slow Rain", None, Mark::Free)]);
    assert_eq!(cards(&page), [("Albums", vec![("Cartography of Rain", "Brindle Hollow • 1998")])]);
    let page = searched(&PageData::default(), ON, answer(), Some(&index()));
    assert_eq!((page.tail[0].cards[0].kind, page.tail[0].cards[0].id.clone()), (Kind::Album, release_group(101)), "not shown above: it opens as the library's own");
}

#[test]
fn marks_follow_the_requests_without_another_search() {
    let part = FoundAlbum { here: Some(4), of: Some(12), ..album_of(102, "Tides") };
    let mut page = searched(&PageData::default(), ON, found(vec![song(8, "Slow Rain")], vec![album_of(100, "Cartography of Rain"), part], Vec::new()), None);
    let laid_out = page.offers.len();
    let mut requests = known(Vec::new());
    let what = What::Song(song(8, "Slow Rain").song);
    let whole = What::Album(album_of(100, "Cartography").album);
    requests.press(what.clone(), RequestId::new(1).unwrap());
    requests.press(whole.clone(), RequestId::new(2).unwrap());
    mark(&mut page, &requests, None);
    assert_eq!(page.offers[0].mark, Mark::Asking);
    assert_eq!(cards(&page), [("Albums", vec![("Cartography of Rain", "Brindle Hollow • Asking…"), ("Tides", "Brindle Hollow • 4 of 12 here")])]);
    requests.pressed(ON, RequestId::new(1).unwrap(), row(1, what, State::Asked), 0);
    requests.pressed(ON, RequestId::new(2).unwrap(), row(2, whole, State::Asked), 0);
    mark(&mut page, &requests, None);
    assert_eq!((page.offers[0].mark, page.offers.len()), (Mark::Requested(RowId(1.try_into().unwrap())), laid_out));
    assert_eq!(page.tail[0].cards[0].subtitle, "Brindle Hollow • Requested");
    // Another account's say nothing of it.
    requests.select(ON + 1);
    let before = page.clone();
    mark(&mut page, &requests, None);
    assert_eq!(page, before);
}

#[test]
fn an_artist_offers_all_albums_at_once_but_not_the_singles() {
    let single = FoundAlbum { single: true, ..album_of(103, "Isobar") };
    let have = FoundAlbum { have: true, ..album_of(101, "Lanterns") };
    let albums = vec![album_of(100, "Cartography of Rain"), have, album_of(102, "Tides"), single];
    let mut page = artist(ON, &artist_of(1, "Brindle Hollow"), albums, Beside::default(), Some(&index()));
    mark(&mut page, &known(Vec::new()), None);
    assert_eq!(cards(&page), [("Albums", vec![("Cartography of Rain", "1998"), ("Lanterns", "1998"), ("Tides", "1998")]), ("Singles and EPs", vec![("Isobar", "1998")])]);
    assert_eq!((page.action.as_str(), page.meta.as_str()), ("Request all 2 albums", "the folk trio"));
    let requests = known(vec![row(1, What::Album(album_of(102, "Tides").album), State::Waiting)]);
    mark(&mut page, &requests, None);
    assert_eq!((page.action.as_str(), page.tail[0].cards[2].subtitle.as_str()), ("", "1998 • Requested"), "one is asked for by its own button");
    let unclear = Row { why: Some(Why::Unclear), ..row(2, What::Album(album_of(102, "Tides").album), State::Failed) }.with_buttons();
    let requests = known(vec![unclear]);
    mark(&mut page, &requests, None);
    assert_eq!((page.action.as_str(), page.card_ui(&page.tail[0].cards[2]).offered), ("", crate::ui::Offered::CannotAsk), "unclear album is excluded from artist count and card button");
    let mut blocked_page = album(ON, album_of(102, "Tides"), &[], None);
    mark(&mut blocked_page, &requests, None);
    assert_eq!(blocked_page.action, "", "no Try again button on an unclear album page");
}

#[test]
fn an_album_says_how_much_of_it_is_here_and_each_song_has_its_own_button() {
    let part = FoundAlbum { here: Some(1), of: Some(9), ..album_of(100, "Cartography of Rain") };
    let songs = [song(1, "Isobar"), song(8, "Slow Rain")];
    let mut page = album(ON, part.clone(), &songs, Some(&index()));
    mark(&mut page, &known(Vec::new()), None);
    assert_eq!((page.meta.as_str(), page.action.as_str()), ("1998 • 1 of 9 here", "Request the rest (8)"));
    assert_eq!(page.offers.iter().map(|offer| (offer.number.as_str(), offer.mark)).collect::<Vec<_>>(), [("1", Mark::Here), ("8", Mark::Free)]);
    let whole = What::Album(part.album.clone());
    mark(&mut page, &known(vec![row(1, whole.clone(), State::Coming)]), None);
    assert_eq!(page.action, "Requested");
    let mut none = album(ON, album_of(100, "Cartography of Rain"), &[], None);
    mark(&mut none, &known(vec![row(1, whole, State::Failed)]), None);
    assert_eq!((none.meta.as_str(), none.action.as_str()), ("1998 • Not in your library", "Try again"));
    assert!(!none.empty.is_empty());
    let second = FoundSong { song: Song { disc: Some(2), track: Some(3), ..song(8, "Slow Rain").song }, ..song(8, "Slow Rain") };
    assert_eq!(album(ON, part, &[second], None).offers[0].number, "2-3");
}

/// Some songs are here, and nobody knows of how many: not "Not in your library".
#[test]
fn an_album_with_some_songs_here_and_no_total_is_not_called_missing() {
    let some = FoundAlbum { here: Some(2), ..album_of(100, "Cartography of Rain") };
    let mut page = album(ON, some.clone(), &[song(1, "Isobar"), song(8, "Slow Rain")], Some(&index()));
    mark(&mut page, &known(Vec::new()), None);
    assert_eq!((page.meta.as_str(), page.action.as_str()), ("1998 • 2 songs here", "Request any missing songs"));
    let mut page = searched(&PageData::default(), ON, found(Vec::new(), vec![some], Vec::new()), None);
    mark(&mut page, &known(Vec::new()), None);
    assert_eq!(cards(&page), [("Albums", vec![("Cartography of Rain", "Brindle Hollow • 2 songs here")])]);
    assert_eq!(page.card_ui(&page.tail[0].cards[0]).plus, "Request any missing songs of “Cartography of Rain”");
}

/// AT5: when every song listed on an album's page is already ticked as here, the page hides its
/// request button; when at least one listed song is missing (or no songs are listed), it keeps it.
#[test]
fn an_album_with_all_listed_songs_here_has_no_request_button() {
    let some = FoundAlbum { here: Some(2), ..album_of(100, "Cartography of Rain") };
    let all_in_copy = [song(1, "Isobar"), song(2, "Halfway Tram")];
    let mut page = album(ON, some.clone(), &all_in_copy, Some(&index()));
    mark(&mut page, &known(Vec::new()), Some(&index()));
    assert_eq!(page.offers.iter().map(|offer| offer.mark).collect::<Vec<_>>(), [Mark::Here, Mark::Here]);
    assert_eq!(page.action, "", "no 'Request any missing songs' button when every listed song is here");

    // Also when the server itself marks every listed song as have = true (no local index needed).
    let all_have = [FoundSong { have: true, ..song(8, "Slow Rain") }, FoundSong { have: true, ..song(9, "Tide") }];
    let mut page = album(ON, some.clone(), &all_have, None);
    mark(&mut page, &known(Vec::new()), None);
    assert_eq!(page.action, "", "no button when all listed songs carry have = true");

    // SHOULD 1: an open request for the album keeps its "Requested" button even with all songs ticked.
    let mut requested = album(ON, some.clone(), &all_in_copy, Some(&index()));
    mark(&mut requested, &known(vec![row(1, What::Album(some.album.clone()), State::Waiting)]), Some(&index()));
    assert_eq!(requested.offers.iter().map(|offer| offer.mark).collect::<Vec<_>>(), [Mark::Here, Mark::Here]);
    assert_eq!(requested.action, "Requested");

    // MUST 1: a single/album whose songs are here on other albums (here: None, of: None) keeps "Request album".
    let single = FoundAlbum { single: true, ..album_of(103, "Isobar") };
    let mut single_page = album(ON, single, &[song(1, "Isobar")], Some(&index()));
    mark(&mut single_page, &known(Vec::new()), Some(&index()));
    assert_eq!(single_page.offers.iter().map(|offer| offer.mark).collect::<Vec<_>>(), [Mark::Here]);
    assert_eq!((single_page.meta.as_str(), single_page.action.as_str()), ("1998 • Not in your library", "Request album"));

    // MUST 1: a partial album with a known total ("4 of 12 here") keeps "Request the rest (8)" even if
    // every listed song is ticked elsewhere in the library.
    let partial = FoundAlbum { here: Some(4), of: Some(12), ..album_of(102, "Tides") };
    let mut partial_page = album(ON, partial, &all_in_copy, Some(&index()));
    mark(&mut partial_page, &known(Vec::new()), Some(&index()));
    assert_eq!(partial_page.offers.iter().map(|offer| offer.mark).collect::<Vec<_>>(), [Mark::Here, Mark::Here]);
    assert_eq!((partial_page.meta.as_str(), partial_page.action.as_str()), ("1998 • 4 of 12 here", "Request the rest (8)"));

    // Guard: one song missing still offers the button.
    let mut one_missing = album(ON, some, &[song(1, "Isobar"), song(8, "Slow Rain")], Some(&index()));
    mark(&mut one_missing, &known(Vec::new()), Some(&index()));
    assert_eq!(one_missing.action, "Request any missing songs");

    // Guard: an album outside the library with nothing here keeps its ordinary button (listed or empty).
    let mut outside = album(ON, album_of(100, "Cartography of Rain"), &[song(8, "Slow Rain")], Some(&index()));
    mark(&mut outside, &known(Vec::new()), Some(&index()));
    assert_eq!(outside.action, "Request album");
    let mut unreadable = album(ON, album_of(100, "Cartography of Rain"), &[], Some(&index()));
    mark(&mut unreadable, &known(Vec::new()), Some(&index()));
    assert_eq!(unreadable.action, "Request album");

    // Guard: Requests off / another connection leaves the page untouched.
    let mut other = album(ON, album_of(100, "Cartography of Rain"), &[song(8, "Slow Rain")], Some(&index()));
    let before = other.clone();
    let mut disconnected = Known::default();
    disconnected.select(ON + 1);
    mark(&mut other, &disconnected, Some(&index()));
    assert_eq!(other, before);
}

/// The rows and the words are core's; here is where each goes in the window's list.
#[test]
fn the_requests_page_has_its_parts_each_with_a_heading_and_what_its_buttons_do() {
    let of = |n: u64, title: &str| What::Song(song(n, title).song);
    let rows = vec![row(5, of(5, "Tide"), State::Failed), row(4, of(4, "Fog"), State::Coming), row(3, of(3, "Dew"), State::Asked), row(2, of(1, "Isobar"), State::Here), row(1, of(9, "Gone"), State::Here)];
    let known = known(rows);
    let page = requests(&known.page(2_000, false), ON, Some(&index()), None);
    assert_eq!(page.songs.iter().map(|song| song.title.as_str()).collect::<Vec<_>>(), ["Isobar", "Gone", "Fog", "Dew", "Tide"]);
    assert_eq!(page.asked_sections, ["Arrived", "", "On their way (2)", "", "Couldn't get (1)"]);
    assert_eq!((page.songs[2].artist.as_str(), &page.song_notes[1..3]), ("Brindle Hollow", &["In your library".to_owned(), "Downloading".to_owned()][..]));
    assert_eq!((page.asked[0].own.clone(), page.asked[1].own.clone()), (Some(recording(1)), None), "no button before this PC's copy has it");
    assert_eq!((page.asked[0].may_play, page.asked[1].may_play), (true, false));
    assert_eq!((page.asked[4].may_take_back, page.asked[4].may_try_again), (true, true));
    assert_eq!((page.empty.as_str(), page.notice.as_str(), page.request_connection), ("", "", ON));
}

#[test]
fn the_words_of_the_page_are_in_place_of_the_rows_or_above_them() {
    let of = |known: &Known| { let page = requests(&known.page(0, false), ON, None, None); (page.songs.len(), page.empty, page.notice) };
    let mut fresh = Known::default();
    fresh.select(ON);
    assert_eq!(of(&fresh), (0, "Checking requests…".into(), String::new()));
    let (rows, words, notice) = of(&known(Vec::new()));
    assert!(rows == 0 && words == "No requests to show. Search for something that isn't in your library." && notice.is_empty());
    let mut away = known(vec![row(1, What::Song(song(1, "Isobar").song), State::Coming)]);
    let look = away.look(20_000).unwrap();
    away.failed(look, Trouble::NoAnswer, 20_000);
    let (rows, words, notice) = of(&away);
    assert!(rows == 1 && words.is_empty() && notice.contains("can't be reached"), "{notice}");
}

/// The line under an open album's title and its songs follow what came, whichever says it
/// first: the list of requests, or this PC's copy of the library.
#[test]
fn an_open_album_says_what_came_since_it_was_read() {
    let whole = What::Album(album_of(100, "Cartography of Rain").album);
    let songs = [song(1, "Isobar"), song(2, "Halfway Tram")];
    let opened = || {
        let mut page = album(ON, album_of(100, "Cartography of Rain"), &songs, None);
        mark(&mut page, &known(Vec::new()), None);
        assert_eq!((page.meta.as_str(), came_since(&page)), ("1998 • Not in your library", None));
        page
    };
    // (It was seen on its way before.)
    let mut here = known(vec![row(1, whole.clone(), State::Coming)]);
    let look = here.look(60_000).unwrap();
    here.took(look, vec![row(1, whole.clone(), State::Here)], false, 60_000);

    let mut page = opened();
    mark(&mut page, &here, None);
    assert_eq!((page.meta.as_str(), page.action.as_str(), came_since(&page)), ("1998 • In your library", "", Some((true, 0))));
    mark(&mut page, &here, Some(&index()));
    assert_eq!(page.offers.iter().map(|offer| offer.own.clone()).collect::<Vec<_>>(), [Some(recording(1)), Some(recording(2))]);

    let mut page = opened();
    mark(&mut page, &known(vec![row(1, whole, State::Coming)]), Some(&index()));
    assert_eq!((page.offers[0].mark, came_since(&page)), (Mark::Here, Some((false, 2))));

    // Read again, it says all of it itself; and one with a part here from the start has nothing new.
    let mut page = album(ON, FoundAlbum { have: true, ..album_of(100, "Cartography of Rain") }, &songs, None);
    mark(&mut page, &here, Some(&index()));
    assert_eq!(came_since(&page), None);
    let part = FoundAlbum { here: Some(2), of: Some(9), ..album_of(100, "Cartography of Rain") };
    let mut page = album(ON, part, &songs, Some(&index()));
    mark(&mut page, &known(Vec::new()), Some(&index()));
    assert_eq!((page.meta.as_str(), came_since(&page)), ("1998 • 2 of 9 here", None));
}

/// The songs of theirs people play most above the albums, who is like them below, and what is
/// written of them last; and nothing of it from a server that says nothing.
#[test]
fn an_artist_has_their_popular_songs_who_is_like_them_and_their_story() {
    let beside = Beside {
        popular: (1..=8).map(|n| song(n, &format!("Song {n}"))).collect(),
        similar: vec![artist_of(5, "Saffron Pylon"), artist_of(6, "Vesna Karrow")],
        story: Story::new("Three siblings.\nThey met at sea."),
    };
    // The library has one of those who are like them: that one opens as its own.
    let own = CardData { kind: Kind::Artist, id: format!("artist:mbid:{}", mbid(6).as_str()), title: "Vesna Karrow".into(), subtitle: "Artist".into(), cover: "art-6".into() };
    let library = Index::new(crate::search::Library { songs: vec![mine(recording(1), "Isobar")], artists: vec![own.clone()], ..Default::default() });
    let mut page = artist(ON, &artist_of(1, "Brindle Hollow"), vec![album_of(100, "Cartography of Rain")], beside, Some(&library));
    mark(&mut page, &known(Vec::new()), None);
    assert_eq!(page.tail[1].cards.iter().map(|card| card.kind).collect::<Vec<_>>(), [Kind::OutsideArtist, Kind::Artist]);
    assert_eq!(page.tail[1].cards[1], own);
    assert_eq!((page.offers_heading.as_str(), page.offers.len()), ("Popular", 5));
    assert_eq!((page.offers[0].mark, page.offers[4].mark), (Mark::Here, Mark::Free), "each with its own button");
    assert_eq!(cards(&page).iter().map(|(title, cards)| (*title, cards.len())).collect::<Vec<_>>(), [("Albums", 1), ("Similar artists", 2)]);
    assert_eq!(page.about, "Three siblings.\nThey met at sea.");
    let plain = artist(ON, &artist_of(1, "Brindle Hollow"), vec![], Beside::default(), None);
    assert!(plain.offers.is_empty() && plain.tail.is_empty() && plain.about.is_empty());
}

#[test]
fn home_has_a_shelf_of_suggested_artists_only_while_there_are_any() {
    let shelf = |title: &str, route: &str| ShelfData { title: title.into(), route: route.into(), ..Default::default() };
    let mut page = PageData { shelves: vec![shelf("Made for you", ""), shelf("Recently played", "albums:3"), shelf("Most played", "albums:4")], ..Default::default() };
    let before = page.clone();
    let one = Suggestion { artist: artist_of(5, "Saffron Pylon"), because: vec![text("Juniper Static"), text("Vesna Karrow")] };
    for _ in 0..2 {
        suggest(&mut page, &[&one]);
        assert_eq!(page.shelves.iter().map(|shelf| shelf.title.as_str()).collect::<Vec<_>>(), ["Made for you", "Recently played", "Artists you might like", "Most played"]);
    }
    let card = &page.shelves[2].cards[0];
    assert_eq!((card.title.as_str(), card.subtitle.as_str(), card.kind), ("Saffron Pylon", "Like Juniper Static and Vesna Karrow", Kind::OutsideArtist));
    suggest(&mut page, &[]);
    assert_eq!(page, before);
    // Nothing was played yet: it is the last.
    page.shelves.remove(1);
    suggest(&mut page, &[&one]);
    assert_eq!(page.shelves.last().unwrap().title, "Artists you might like");
}

/// A song's file is under its row; an album's are once its row is opened; nobody's are who may
/// not decide.
#[test]
fn the_files_that_need_a_check_are_under_the_rows_they_were_found_for() {
    let held = |n: u64, title: &str| Held { held: HeldId::new(&format!("job-{n}")).unwrap(), found_ms: n, title: text(title), doubts: vec![Doubt::Longer] };
    let checks = |n: u64, what: What, files: Vec<Held>| Row { held: files, may_decide: true, ..row(n, what, State::Check) };
    let album = What::Album(album_of(100, "Cartography of Rain").album);
    let rows = vec![checks(2, album, vec![held(1, "Isobar"), held(2, "Slow Rain")]), checks(1, What::Song(song(8, "Fog").song), vec![held(3, "Fog")])];
    let known = known(rows.clone());
    let of = |listed: Option<u64>| {
        let page = requests(&known.page(2_000, false), ON, None, listed.map(|n| RowId(n.try_into().unwrap())));
        let rows: Vec<_> = page.asked.iter().map(|asked| (asked.row.0.get(), asked.may_list(), page.held[asked.held.clone()].iter().map(|file| (file.title.clone(), file.words.clone())).collect::<Vec<_>>())).collect();
        rows
    };
    let file = |title: &str, words: &str| (title.to_owned(), words.to_owned());
    let mut closed = of(None);
    closed.sort_by_key(|row| row.0);
    assert_eq!(closed, [(1, false, vec![file("Fog", "")]), (2, true, vec![])]);
    let mut open = of(Some(2));
    open.sort_by_key(|row| row.0);
    assert_eq!(open[1], (2, true, vec![file("Isobar", "It's longer than the song"), file("Slow Rain", "It's longer than the song")]));
    assert_eq!(open[0].2, [file("Fog", "")]);

    let theirs: Vec<Row> = rows.into_iter().map(|row| Row { may_decide: false, ..row }).collect();
    let page = requests(&self::known(theirs).page(2_000, false), ON, None, Some(RowId(2.try_into().unwrap())));
    assert!(page.held.is_empty() && page.asked.iter().all(|asked| !asked.may_list()));
}

/// An arrived album whose local copy is still short keeps its `own` album id (so the person can
/// open it and play individual tracks) while withholding `may_play` and stating the local count.
#[test]
fn a_short_arrived_album_withholds_play_but_keeps_own_album_link() {
    let album_id = release_group(101);
    let songs = (1..=4).map(|n| crate::subsonic::Song {
        id: recording(n), title: format!("Song {n}"), artist: "Brindle Hollow".into(), album_id: album_id.clone(), ..Default::default()
    }).collect();
    let library = Index::new(crate::search::Library {
        songs,
        albums: vec![CardData { kind: Kind::Album, id: album_id.clone(), title: "Lanterns".into(), subtitle: "Brindle Hollow".into(), cover: "art-1".into() }],
        ..Default::default()
    });
    let arrived = Row { here: 12, of: 12, ..row(1, What::Album(album_of(101, "Lanterns").album), State::Here) };
    let known = known(vec![arrived]);
    let page = requests(&known.page_in(2_000, false, &Here::of(Some(&library)), nexus_core::nexus::asks::Here::Pc), ON, Some(&library), None);
    assert_eq!(page.song_notes, ["4 of 12 songs on this PC"]);
    assert_eq!(page.asked[0].own.as_deref(), Some(album_id.as_str()));
    assert!(!page.asked[0].may_play);
}

/// BA13 (`with_library_finds`): when newer library rows go above an existing beyond-library
/// answer, songs, complete/unknown-total albums and artists now shown above are taken out below by
/// the same rule as `asks::under`, while unshown library songs (with ticks), partial albums
/// ("4 of 12 here") and unowned offers stay; if nothing remains below, its section heading clears.
#[test]
fn with_library_finds_takes_out_what_rows_above_now_show() {
    let idx = index();
    let base = PageData { context: "“tide”".into(), ..Default::default() };
    let page = searched(
        &base,
        ON,
        found(
            vec![
                FoundSong { have: true, ..song(1, "Isobar") },
                FoundSong { have: true, ..song(2, "Halfway Tram") },
                song(3, "Unheard"),
            ],
            vec![
                FoundAlbum { have: true, ..album_of(101, "Lanterns") },
                FoundAlbum { here: Some(4), of: Some(12), ..album_of(102, "Half Album") },
                FoundAlbum { here: Some(3), of: None, ..album_of(103, "Some Here") },
            ],
            vec![artist_of(5, "Saffron Pylon"), artist_of(6, "Vesna Karrow")],
        ),
        Some(&idx),
    );
    let now = PageData {
        songs: vec![mine(recording(1), "Isobar")],
        lead: vec![ShelfData {
            title: "Artists".into(),
            cards: vec![CardData { kind: Kind::Artist, id: format!("artist:mbid:{}", mbid(5).as_str()), title: "Saffron Pylon".into(), ..Default::default() }],
            ..Default::default()
        }],
        shelves: vec![ShelfData {
            title: "Albums".into(),
            cards: vec![
                CardData { kind: Kind::Album, id: release_group(101), title: "Lanterns".into(), ..Default::default() },
                CardData { kind: Kind::Album, id: release_group(102), title: "Half Album".into(), ..Default::default() },
                CardData { kind: Kind::Album, id: release_group(103), title: "Some Here".into(), ..Default::default() },
            ],
            ..Default::default()
        }],
        ..Default::default()
    };

    let shown = super::super::with_library_finds(&page, now);
    let offer_titles: Vec<&str> = shown.offers.iter().map(|o| o.title.as_str()).collect();
    assert_eq!(offer_titles, ["Halfway Tram", "Unheard"], "shown song dropped; unshown library song and unowned offer stay");
    let album_ids: Vec<&str> = shown.tail.iter().filter(|s| s.title == "Albums").flat_map(|s| &s.cards).map(|c| c.id.as_str()).collect();
    assert_eq!(album_ids, [mbid(102).as_str()], "complete and unknown-total albums dropped; partial 4-of-12 album stays");
    let artist_ids: Vec<&str> = shown.tail.iter().filter(|s| s.title == "Artists").flat_map(|s| &s.cards).map(|c| c.id.as_str()).collect();
    assert_eq!(artist_ids, [mbid(6).as_str()], "shown artist dropped; other outside artist stays");
    assert_eq!(shown.offers_title, "Not in your library");

    // When the last remaining offer moves above, the empty "Not in your library" section clears.
    let single = searched(&base, ON, found(vec![FoundSong { have: true, ..song(1, "Isobar") }], vec![], vec![]), Some(&idx));
    let cleared = super::super::with_library_finds(&single, PageData { songs: vec![mine(recording(1), "Isobar")], ..Default::default() });
    assert!(cleared.offers.is_empty() && cleared.tail.is_empty());
    assert_eq!((cleared.offers_title.as_str(), cleared.offers_note.as_str(), cleared.empty.as_str()), ("", "", ""));
}
