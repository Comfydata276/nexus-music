use super::*;
use crate::nexus::account::{AccountId, Stamp, StampTag};
use crate::nexus::proto::{BackendId, SPEAKS};
use serde_json::json;

const RECORDING: &str = "bc26c623-4555-44ca-ac53-ea8d9851c0d9";
const RELEASE: &str = "bc2cc82b-0677-4b10-a1a6-49eedad1781a";
const ARTIST: &str = "35a1b8b2-8392-4f26-a8bc-f292658865a4";

fn mbid(text: &str) -> Mbid {
    Mbid::new(text).unwrap()
}
fn text(words: &str) -> Text {
    Text::new(words).unwrap()
}
fn song() -> Song {
    Song {
        recording_id: Some(mbid(RECORDING)), artist_id: Some(mbid(ARTIST)), album: Some(text("Cartography of Rain")), album_id: Some(mbid(RELEASE)),
        length_ms: Some(42_000), track: Some(1), disc: Some(1), ..Song::named(text("Isobar"), text("Brindle Hollow"))
    }
}
fn album() -> Album {
    Album { album_id: mbid(RELEASE), artist_id: mbid(ARTIST), title: text("Cartography of Rain"), artist: text("Brindle Hollow") }
}
fn picture() -> Option<Picture> {
    Picture::new(&format!("https://coverartarchive.org/release-group/{RELEASE}/front"))
}
fn number(n: u64) -> RowId {
    RowId(NonZeroU64::new(n).unwrap())
}
fn row(n: u64, state: State) -> Row {
    Row {
        row: number(n), what: What::Song(song()), picture: picture(), asked_ms: 1_798_077_868_285, arrived_ms: None, state, why: None, here: 0, of: 1, percent: None,
        held: Vec::new(), may_decide: false, may_take_back: false, may_try_again: false,
    }
    .with_buttons()
}
fn held(doubts: Vec<Doubt>) -> Held {
    Held { held: HeldId::new("42").unwrap(), found_ms: 1_798_077_900_000, title: text("Isobar"), doubts }
}
fn message(call: Call) -> Message {
    Message { head: RequestHead { speaks: SPEAKS, restore: 2 }, call }
}
fn done(result: Answer) -> Reply {
    let stamp = Stamp { backend: BackendId::from_bytes([3; 16]), restore: 2, account: AccountId::new(4).unwrap(), life: 3, change: 1, tag: StampTag::from_bytes([7; 32]) };
    Reply::Done { result, receipt: Receipt { stamp, music_login_count: 1 } }
}
/// The widest a name can be written: 200 characters of four bytes.
fn wide(n: usize) -> Text {
    text(&format!("{n:04}{}", "𐂂".repeat(196)))
}
fn widest(n: usize) -> What {
    What::Song(Song { title: wide(n), artist: wide(n), album: Some(wide(n)), ..song() })
}

#[test]
fn every_call_is_read_as_it_was_written() {
    let id = RequestId::new(77).unwrap();
    for call in [
        Call::Status,
        Call::Find { words: Words::new("isobar \"live\" 春").unwrap(), kinds: Kinds::All },
        Call::Artist { artist_id: mbid(ARTIST) },
        Call::Album { album_id: mbid(RELEASE) },
        Call::Ask { request_id: id, what: What::Album(album()) },
        Call::Ask { request_id: id, what: What::Song(Song::named(text("Isobar"), text("Brindle Hollow"))) },
        Call::AskMany { request_id: id, what: vec![What::Song(song()), What::Album(album())] },
        Call::Mine { before: None, which: Which::Open },
        Call::Mine { before: Some(number(7)), which: Which::All },
        Call::TakeBack { row: number(7) },
        Call::Again { row: number(7) },
        Call::Suggest,
        Call::Clip { song: song() },
        Call::Listen { this: held(Vec::new()).this(number(7)) },
        Call::Keep { this: held(Vec::new()).this(number(7)) },
        Call::Another { this: held(Vec::new()).this(number(7)) },
    ] {
        let asked = message(call);
        let body = write_call(&asked).unwrap();
        assert_eq!(read_call(body.bytes()), Ok(asked));
    }
}

/// The wire itself, for whoever reads it without this library.
#[test]
fn a_song_asked_for_is_written_so() {
    let call = Call::Ask { request_id: RequestId::new(77).unwrap(), what: What::Song(Song::named(text("Isobar"), text("Brindle Hollow"))) };
    assert_eq!(serde_json::to_value(message(call)).unwrap(), json!({
        "head": {"speaks": [2, 2], "restore": 2},
        "call": {"ask": "ask", "request_id": 77, "what": {"song": {"title": "Isobar", "artist": "Brindle Hollow"}}},
    }));
    assert_eq!(serde_json::to_value(row(7, State::Waiting)).unwrap(), json!({
        "row": 7, "asked_ms": 1_798_077_868_285_u64, "state": "waiting", "here": 0, "of": 1, "may_take_back": true, "may_try_again": false,
        "picture": format!("https://coverartarchive.org/release-group/{RELEASE}/front"),
        "what": {"song": {
            "title": "Isobar", "artist": "Brindle Hollow", "recording_id": RECORDING, "artist_id": ARTIST, "album": "Cartography of Rain",
            "album_id": RELEASE, "length_ms": 42_000, "track": 1, "disc": 1,
        }},
    }));
    let here = Row { arrived_ms: Some(1_798_077_999_000), ..row(7, State::Here) };
    assert_eq!(serde_json::to_value(&here).unwrap()["arrived_ms"], json!(1_798_077_999_000_u64));
    assert_eq!((here.came_ms(), row(7, State::Here).came_ms()), (1_798_077_999_000, 1_798_077_868_285), "else when it was asked for");
}

#[test]
fn what_is_not_a_call_is_refused() {
    let head = r#""head":{"speaks":[2,2],"restore":2}"#;
    for call in [
        r#"{"ask":"find","words":"","kinds":"all"}"#.to_owned(),
        r#"{"ask":"find","words":"a\u0000b","kinds":"all"}"#.to_owned(),
        format!(r#"{{"ask":"find","words":"{}","kinds":"all"}}"#, "x".repeat(WORDS_CHARS + 1)),
        r#"{"ask":"find","words":"x","kinds":"radio"}"#.to_owned(),
        r#"{"ask":"artist","artist_id":"hello"}"#.to_owned(),
        // An id is in small letters on the wire.
        format!(r#"{{"ask":"artist","artist_id":"{}"}}"#, ARTIST.to_uppercase()),
        r#"{"ask":"ask","request_id":0,"what":{"song":{"title":"a","artist":"b"}}}"#.to_owned(),
        r#"{"ask":"ask","request_id":1,"what":{"song":{"title":"a"}}}"#.to_owned(),
        r#"{"ask":"ask","request_id":1,"what":{"song":{"title":" a","artist":"b"}}}"#.to_owned(),
        format!(r#"{{"ask":"ask","request_id":1,"what":{{"album":{{"title":"a","artist":"b","album_id":"{RELEASE}"}}}}}}"#),
        r#"{"ask":"ask_many","request_id":1,"what":[]}"#.to_owned(),
        r#"{"ask":"take_back","row":0}"#.to_owned(),
        r#"{"ask":"begin"}"#.to_owned(),
        r#"{"ask":"keep","this":{"row":1,"held":"../jobs","found_ms":1}}"#.to_owned(),
        r#"{"ask":"take_back","row":1,"row":2}"#.to_owned(),
    ] {
        assert!(read_call(format!(r#"{{{head},"call":{call}}}"#).as_bytes()).is_err(), "{call}");
    }
    let many = Call::AskMany { request_id: RequestId::new(1).unwrap(), what: vec![What::Album(album()); MANY_MAX + 1] };
    assert!(write_call(&message(many)).is_err());
}

#[test]
fn every_answer_is_read_as_it_was_written() {
    let found = FoundSong { song: song(), have: true, year: Some(2023), picture: picture() };
    let release = FoundAlbum { album: album(), single: false, have: false, here: Some(3), of: Some(12), year: None, picture: None };
    let artist = FoundArtist { artist_id: mbid(ARTIST), name: text("Brindle Hollow"), about: Some(text("invented")), picture: None };
    for answer in [
        Answer::Status { on: true, reachable: false },
        Answer::Found { looked: false, songs: vec![found.clone()], albums: vec![release.clone()], artists: vec![artist.clone()] },
        Answer::Artist { artist: artist.clone(), albums: vec![release.clone()], beside: Beside::default() },
        Answer::Artist {
            artist: artist.clone(), albums: Vec::new(),
            beside: Beside { popular: vec![found.clone()], similar: vec![artist.clone()], story: Story::new("Made up for this.") },
        },
        Answer::Suggested { artists: vec![Suggestion { artist, because: vec![text("Juniper Static")] }] },
        Answer::Sound { sound: Sound::Clip(ClipAddress::new("https://audio.example.com/a.m4a").unwrap()) },
        Answer::Sound { sound: Sound::Held(Ticket::new(&"0f".repeat(32)).unwrap()) },
        Answer::Row { row: Row { held: vec![held(vec![Doubt::Longer])], ..row(7, State::Check) }.with_buttons() },
        Answer::Album { album: release, songs: vec![found] },
        Answer::Row { row: Row { why: Some(Why::NotFound), percent: Some(40), ..row(7, State::Failed) } },
        Answer::Taken { count: 499 },
        Answer::Mine { rows: vec![row(9, State::Here), row(7, State::Waiting)], more: true },
        Answer::Refused { reason: Refusal::SwitchedOff },
    ] {
        let reply = done(answer);
        let body = write_reply(&reply).unwrap();
        assert_eq!(read_reply(200, body.bytes()), Ok(reply));
    }
    for wrong in [
        Answer::Mine { rows: vec![], more: true },
        Answer::Mine { rows: vec![row(7, State::Here), row(9, State::Here)], more: false },
        Answer::Mine { rows: vec![row(7, State::Here); ROWS_MAX + 1], more: false },
    ] {
        assert!(write_reply(&done(wrong)).is_err());
    }
}

/// What a later server says that this version has no word for does not lose the whole list.
#[test]
fn a_word_of_a_later_server_is_not_an_error() {
    let mut value = serde_json::to_value(row(7, State::Failed)).unwrap();
    value["state"] = "being_polished".into();
    value["why"] = "moon".into();
    value["mood"] = "blue".into();
    let read: Row = serde_json::from_value(value).unwrap();
    assert_eq!((read.state, read.why), (State::Waiting, None));
    assert_eq!(serde_json::from_str::<Refusal>(r#""too_hot""#).unwrap(), Refusal::NotDealtWith);
}

#[test]
fn a_long_list_goes_in_calls_that_each_hold_it() {
    let id = RequestId::new(1).unwrap();
    let short: Vec<What> = (0..1_201).map(|n| What::Song(Song::named(text(&format!("Song {n}")), text("Brindle Hollow")))).collect();
    assert_eq!(in_calls(short.clone()).iter().map(Vec::len).collect::<Vec<_>>(), [500, 500, 201]);
    assert_eq!(in_calls(short.clone()).concat(), short);
    assert_eq!(in_calls(Vec::new()), Vec::<Vec<What>>::new());
    let long: Vec<What> = (0..600).map(widest).collect();
    let calls = in_calls(long.clone());
    // Fewer than the 500 a call may name: here it is the bytes that divide them.
    assert!(calls.len() > 1 && calls[0].len() < 500, "{}", calls[0].len());
    assert_eq!(calls.concat(), long);
    for what in calls {
        write_call(&message(Call::AskMany { request_id: id, what })).unwrap();
    }
}

#[test]
fn the_longest_answers_fit() {
    let songs: Vec<FoundSong> = (0..800)
        .map(widest)
        .filter_map(|what| match what { What::Song(song) => Some(FoundSong { song, have: false, year: Some(2023), picture: picture() }), What::Album(_) => None })
        .collect();
    let release = FoundAlbum { album: album(), single: false, have: false, here: Some(3), of: Some(12), year: None, picture: None };
    let songs = fitted(songs, LISTED_MAX);
    assert!((300..=LISTED_MAX).contains(&songs.len()), "{}", songs.len());
    write_reply(&done(Answer::Album { album: release, songs })).unwrap();
    let rows: Vec<Row> = (0..300).map(|n| Row { what: widest(n), ..row(1_000 - n as u64, State::Waiting) }).collect();
    let rows = fitted(rows, ROWS_MAX);
    assert_eq!(rows.len(), ROWS_MAX);
    write_reply(&done(Answer::Mine { rows, more: true })).unwrap();
    // One request with as many held songs as a row names.
    let full = Row { held: vec![Held { title: wide(1), ..held(vec![Doubt::Title]) }; HELD_MAX], ..row(7, State::Check) };
    write_reply(&done(Answer::Row { row: full.clone() })).unwrap();
    let over = Row { held: vec![held(Vec::new()); HELD_MAX + 1], ..full };
    assert!(write_reply(&done(Answer::Row { row: over })).is_err());
}

/// An app that came before these reads the rest, and a server that came before them is read.
#[test]
fn what_an_artist_has_beside_the_albums_may_be_missing() {
    let artist = FoundArtist { artist_id: mbid(ARTIST), name: text("Brindle Hollow"), about: None, picture: None };
    let answer = Answer::Artist { artist, albums: Vec::new(), beside: Beside::default() };
    let written = json!({"answer": "artist", "artist": {"artist_id": ARTIST, "name": "Brindle Hollow"}, "albums": []});
    assert_eq!(serde_json::to_value(&answer).unwrap(), written);
    assert_eq!(serde_json::from_value::<Answer>(written).unwrap(), answer);
}

#[test]
fn a_held_song_says_why_and_who_may_decide() {
    let doubts = vec![Doubt::Longer, Doubt::Title];
    let one = Row { held: vec![held(doubts)], ..row(7, State::Check) }.with_buttons();
    assert!(one.may_decide && one.may_take_back);
    assert_eq!(one.line(), "Found something that may not be it: it's longer than the song, and its title isn't quite the same. If nobody checks it in three days, it's looked for again");
    // It had failed, and the file was found since.
    let failed = Row { held: vec![held(vec![Doubt::Longer])], why: Some(Why::NotFound), ..row(7, State::Failed) }.with_buttons();
    assert_eq!((failed.state, failed.why, failed.may_decide, failed.may_take_back, failed.may_try_again), (State::Check, Some(Why::NeedsReview), true, true, false));
    assert!(failed.line().starts_with("Found something that may not be it: it's longer than the song."));
    let whole = |state, held| Row { what: What::Album(album()), here: 4, of: 12, held, ..row(7, state) }.with_buttons();
    assert_eq!(whole(State::Part, vec![held(Vec::new())]).state, State::Part, "an album says both");
    assert_eq!(whole(State::Check, vec![held(Vec::new())]).line(), "1 song needs a check. If nobody checks in three days, it's looked for again");
    assert_eq!(whole(State::Coming, vec![held(Vec::new()); 2]).line(), "Downloading, 4 of 12 here. 2 songs need a check");
    assert!(!whole(State::Coming, Vec::new()).may_decide);
    for over in [State::Here, State::TakenBack] {
        assert!(!whole(over, vec![held(Vec::new())]).may_decide, "there is nothing left to decide");
    }
}

#[test]
fn names_ids_and_pictures_are_made_plain_or_not_at_all() {
    assert_eq!(text("  Low\ttide\u{202e} ").as_str(), "Low tide");
    assert_eq!(text(&"春".repeat(300)).as_str().chars().count(), 200);
    assert_eq!(Text::new(" \u{200e}\n"), None);
    assert_eq!(mbid(&RECORDING.to_uppercase()).as_str(), RECORDING);
    for not in ["", "hello", &RECORDING[1..], "bc26c623-4555-44ca-ac53-ea8d9851c0dg", "bc26c623x4555-44ca-ac53-ea8d9851c0d9"] {
        assert_eq!(Mbid::new(not), None);
    }
    for not in ["/api/image-proxy/abc", "http://a.example.org/x.jpg", "https://", "https://me:you@a.example.org/x", "https://a.example.org/a b", &format!("https://a.example.org/{}", "x".repeat(PICTURE_BYTES))] {
        assert_eq!(Picture::new(not), None, "{not}");
    }
    assert!(!format!("{:?}", Call::Find { words: Words::new("private").unwrap(), kinds: Kinds::Songs }).contains("private"));
}

#[test]
fn two_requests_for_the_same_thing() {
    let known = What::Song(song());
    let typed = What::Song(Song::named(text("ISOBAR"), text("brindle hollow")));
    let elsewhere = What::Song(Song { album: Some(text("The Best Of")), album_id: None, track: Some(9), ..song() });
    let other = What::Song(Song { recording_id: Some(mbid(ARTIST)), ..song() });
    assert!(known.same(&known) && known.same(&typed) && typed.same(&known) && known.same(&elsewhere));
    assert!(!known.same(&other) && !known.same(&What::Album(album())));
    assert!(What::Album(album()).same(&What::Album(Album { title: text("Cartography"), ..album() })));
}

#[test]
fn what_aurrals_own_states_mean() {
    for (status, state) in [
        ("pending", State::Waiting), ("downloading", State::Coming), ("saved", State::Waiting), ("done", State::Coming),
        ("blocked", State::Check), ("failed", State::Failed), ("cancel_requested", State::TakenBack), ("cancelled", State::TakenBack),
    ] {
        assert_eq!(song_state(status, false), Some(state), "{status}");
        assert_eq!(song_state(status, true), Some(State::Here), "{status}: the library has it");
    }
    // `counts` as Aurral writes them, with the ones nothing here goes by.
    let jobs = |counts: &str| serde_json::from_str::<AlbumJobs>(&format!(r#"{{"total":5,"missing":1,"cancelled":1,"blocked":1,"failed":1,{counts}}}"#)).unwrap();
    let (coming, some, none) = (jobs(r#""available":2,"pending":1"#), jobs(r#""available":2"#), jobs(r#""available":0"#));
    let source = Some("download_source_missing");
    for (status, jobs, recovery, state, why) in [
        ("complete", some, None, State::Here, None),
        ("queued", coming, None, State::Waiting, None),
        ("missing", coming, None, State::Waiting, None),
        ("missing", none, None, State::Failed, None),
        ("downloading", coming, None, State::Coming, None),
        ("partial", coming, None, State::Coming, None),
        ("partial", some, None, State::Part, None),
        ("blocked", some, Some("review_required"), State::Check, Some(Why::NeedsReview)),
        ("blocked", none, None, State::Check, Some(Why::NeedsReview)),
        ("blocked", none, source, State::Failed, Some(Why::SourceFailed)),
        ("blocked", some, source, State::Part, Some(Why::SourceFailed)),
        ("unreleased", none, None, State::NotOut, None),
        ("failed", none, None, State::Failed, None),
        ("cancelled", none, None, State::TakenBack, None),
        ("cancelled", some, None, State::Part, None),
        // Taken back, and Aurral has not let go of everything.
        ("cancelled", coming, None, State::TakenBack, None),
    ] {
        assert_eq!(album_state(status, &jobs, recovery), Some((state, why)), "{status} {jobs:?} {recovery:?}");
    }
    for one in ["saved", "pending", "downloading", "done", "cancel_requested"] {
        assert!(jobs(&format!(r#""{one}":1"#)).open(), "{one}");
    }
    assert!(!some.open());
    assert_eq!((song_state("new", false), album_state("new", &some, None)), (None, None));
    for state in [State::Asked, State::Waiting, State::Coming, State::Check, State::Part, State::NotOut, State::Here, State::Failed, State::TakenBack] {
        // On its way, did not come (and may be looked for again), or finished: one of the three.
        let buttons = (state.may_take_back(), state.may_try_again());
        let expected = match state {
            State::Failed | State::Part => (true, true),
            State::TakenBack => (false, true),
            State::Here => (false, false),
            _ => (true, false),
        };
        assert_eq!((buttons, state.open() && state.missing()), (expected, false), "{state:?}");
        assert_eq!(serde_json::from_value::<State>(serde_json::to_value(state).unwrap()).unwrap(), state);
    }
}

#[test]
fn what_arrives_is_said_once() {
    let mut arrivals = Arrivals::default();
    // Already here when first seen: nothing to say.
    assert!(arrivals.look(&[row(5, State::Here), row(4, State::Waiting), row(3, State::Failed)]).is_empty());
    assert!(arrivals.waiting());
    assert_eq!(arrivals.oldest(), Some(number(3)));
    // It survives a restart.
    let mut arrivals: Arrivals = serde_json::from_str(&serde_json::to_string(&arrivals).unwrap()).unwrap();
    let rows = [row(5, State::Here), row(4, State::Here), row(3, State::Waiting)];
    assert_eq!(arrivals.look(&rows).iter().map(|row| row.row).collect::<Vec<_>>(), [number(4)]);
    assert!(arrivals.look(&rows).is_empty(), "once");
    // One that failed, was tried again and came is said too; one taken back is not, unless
    // it is asked for again.
    assert!(arrivals.look(&[row(3, State::TakenBack)]).is_empty());
    assert!(!arrivals.waiting(), "nothing to ask the server about");
    assert!(arrivals.look(&[row(3, State::Here)]).is_empty(), "it came all the same");
    arrivals.look(&[row(3, State::Asked)]);
    assert_eq!(arrivals.look(&[row(3, State::Here)]).len(), 1);
    assert!(!arrivals.waiting());
    assert_eq!(arrivals.oldest(), None);
    // One the server has forgotten is not waited for.
    arrivals.look(&[row(2, State::Failed)]);
    arrivals.only(&[row(5, State::Here)]);
    assert!(!arrivals.waiting());
}

#[test]
fn the_sentence_under_a_request() {
    let line = |what: What, state, why, here, of| Row { what, why, here, of, ..row(7, state) }.line();
    let one = |state, why| line(What::Song(song()), state, why, 0, 1);
    let whole = |state, why| line(What::Album(album()), state, why, 4, 12);
    assert_eq!(one(State::Asked, None), "Asked for");
    assert_eq!(one(State::Asked, Some(Why::Unreachable)), "Waiting for the server to pass it on");
    let broke = Some(Why::Interrupted);
    assert_eq!(one(State::Asked, broke), "The download didn't come through. It's tried again by itself");
    assert_eq!(line(What::Album(album()), State::Asked, broke, 0, 12), "Not every download came through. It's tried again by itself");
    assert_eq!(whole(State::Asked, broke), "4 of 12 here. Not every download came through. It's tried again by itself");
    assert_eq!(one(State::Failed, broke), "The download didn't come through. Try now, or it may be looked for again later");
    assert_eq!(whole(State::Part, broke), "4 of 12 here. Not every download came through. Try now, or it may be looked for again later");
    assert_eq!([one(State::Waiting, None), whole(State::Waiting, None)], ["Looking for it"; 2]);
    assert_eq!(one(State::Coming, None), "Downloading");
    assert_eq!(whole(State::Coming, None), "Downloading, 4 of 12 here");
    assert_eq!(line(What::Album(album()), State::Coming, None, 0, 0), "Downloading");
    assert!(one(State::Check, Some(Why::NeedsReview)).starts_with("Found something that may not be it."));
    assert_eq!(whole(State::NotOut, None), "Not released yet. It's looked for once it's out");
    assert_eq!(whole(State::Part, None), "4 of 12 here. The rest may be looked for again later");
    assert!(whole(State::Part, Some(Why::SourceFailed)).ends_with("Tell its admin"));
    for why in [None, Some(Why::NotFound)] {
        assert_eq!(one(State::Failed, why), "Couldn't get it. It may be looked for again later");
    }
    assert_eq!(one(State::Failed, Some(Why::SourceFailed)), "The server has nowhere to download from. Tell its admin");
    assert_eq!(one(State::Failed, Some(Why::NotAllowed)), "You can't ask for this");
    assert!(whole(State::Failed, Some(Why::Unclear)).ends_with("Ask for its songs one by one"));
    assert!(!one(State::Failed, Some(Why::Unclear)).contains("album"));
    assert_eq!(one(State::Failed, Some(Why::NotTaken)), "The service that gets music couldn't take this just now. Nobody is looking for it until you try again");
    assert_eq!(one(State::Failed, Some(Why::Gone)), "The server lost track of it");
    assert_eq!(one(State::Here, None), "In your library", "and not which album: it may be on another than was asked for");
    assert_eq!(whole(State::Here, None), "In your library");
    assert_eq!(one(State::TakenBack, None), "Taken off the list");
    assert_eq!(one(State::TakenBack, Some(Why::NotCleared)), "Taken off the list. Its download may not have stopped. Tell the server's admin");
}

/// Of a file that was wrong or too long, of one Aurral could not put away and of a song nobody
/// has, no more is said than that it did not come; and Aurral's daily search passes some by.
#[test]
fn what_did_not_come_says_neither_why_nor_that_it_is_surely_looked_for_again() {
    let song = |why| Row { why, ..row(7, State::Failed) }.line();
    let album = |state, why| Row { what: What::Album(album()), why, here: 4, of: 12, ..row(7, state) }.line();
    for why in [None, Some(Why::NotFound)] {
        for line in [song(why), album(State::Failed, why), album(State::Part, why)] {
            for not in ["Nobody", "every day", "It's looked for", "is looked for"] {
                assert!(!line.contains(not), "{line}");
            }
            assert!(line.ends_with(" may be looked for again later"), "{line}");
        }
    }
}

#[test]
fn what_would_only_fail_again_is_not_offered_again() {
    let buttons = |state, why| {
        let row = Row { why, ..row(7, state) }.with_buttons();
        (row.may_take_back, row.may_try_again)
    };
    for why in [None, Some(Why::NotFound), Some(Why::Interrupted), Some(Why::SourceFailed), Some(Why::NotTaken), Some(Why::Gone)] {
        assert_eq!(buttons(State::Failed, why), (true, true), "{why:?}");
    }
    for why in [Why::NotAllowed, Why::Unclear] {
        assert_eq!(buttons(State::Failed, Some(why)), (true, false), "{why:?}");
    }
    assert_eq!(buttons(State::Asked, Some(Why::Interrupted)), (true, false), "the server tries it, and it can be taken back");
    assert_eq!(serde_json::to_value(Why::Interrupted).unwrap(), "interrupted");
    assert_eq!(buttons(State::TakenBack, Some(Why::NotCleared)), (false, true));
    assert_eq!(serde_json::to_value(Why::NotCleared).unwrap(), "not_cleared", "it is in the admin's page");
    assert_eq!(buttons(State::Here, None), (false, false));
    assert_eq!(OPEN_PER_PERSON, 500, "it is in the sentence of TooManyOpen");
}
