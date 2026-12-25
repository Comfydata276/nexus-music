use super::*;

#[test]
fn empty_objects_mean_absence_but_invalid_answers_do_not() {
    assert_eq!(text(&serde_json::json!({"lyricsList":{}})).unwrap(), None);
    assert_eq!(text(&serde_json::json!({})), Err(Failure::BadItem));
    assert_eq!(text(&serde_json::json!({"lyricsList":{"structuredLyrics":42}})), Err(Failure::BadItem));
    let body = serde_json::json!({"lyricsList":{"structuredLyrics":[
        {"synced":false,"line":[{"value":"a plain line"}]},
        {"synced":true,"line":[{"start":500,"value":"  first  "},{"value":"next"}]}]}});
    assert_eq!(text(&body).unwrap().as_deref(), Some("first\nnext"));
    assert_eq!(text(&serde_json::json!({"lyricsList":{"structuredLyrics":[
        {"synced":false,"line":[{"value":"a plain line"}]}]}})).unwrap().as_deref(), Some("a plain line"));
}

#[test]
fn only_the_named_non_admin_can_fill_the_index() {
    let good = serde_json::json!({"user":{"username":"reader","adminRole":false}});
    assert_eq!(verify_reply(Ok(good.clone()), "reader"), Ok(()));
    assert_eq!(verify_reply(Err(Failure::BadItem), "reader"), Err(Failure::Denied));
    assert_eq!(verify_reply(Err(Failure::Later(91)), "reader"), Err(Failure::Later(91)));
    // Aurral keeps names in small letters: the file's own spelling signs in, and is the same person.
    assert_eq!(verify_reply(Ok(good.clone()), "Reader"), Ok(()));
    assert_eq!(verify_reply(Ok(serde_json::json!({"user":{"username":"reader","adminRole":true}})), "Reader"), Err(Failure::Denied));
    assert_eq!(verify_reply(Ok(good), "someone"), Err(Failure::Denied));
    assert_eq!(verify_reply(Ok(serde_json::json!({"user":{"username":"reader"}})), "reader"), Err(Failure::Denied));
    assert_eq!(verify_reply(Ok(serde_json::json!({"user":{"username":"reader","adminRole":true}})), "reader"), Err(Failure::Denied));
    assert_eq!(read_reply(200, Some(br#"{"subsonic-response":{"status":"failed","error":{"code":40}}}"#), None, 0), Err(Failure::Denied));
    assert_eq!(read_reply(429, None, Some("2000"), 0), Err(Failure::Later(2000)));
    assert_eq!(read_reply(503, None, Some("Fri, 02 Jan 1970 00:00:00 GMT"), 100), Err(Failure::Later(86300)));
    assert_eq!(read_reply(302, None, None, 0), Err(Failure::Later(0)));
}

fn rows(ids: &[&str]) -> Value {
    serde_json::json!({"searchResult3":{"song":ids.iter().map(|id| serde_json::json!({"id":id})).collect::<Vec<_>>()}})
}

const WREN: &str = "recording:0a11ce00-0000-4000-8000-000000000001";
const LARK: &str = "recording:0a11ce00-0000-4000-8000-000000000002";

#[test]
fn a_recording_on_three_albums_is_read_once_by_its_first_albums_id() {
    let mut listed = Listed::default();
    let (wren, lark) = (format!("song:{WREN}"), format!("song:{LARK}"));
    let (second, third) = (format!("album-song:12:{WREN}"), format!("album-song:7:{WREN}"));
    // The copies come first here, as an album's place in the order decides, not its number.
    assert_eq!(listed.page(&rows(&[&second, &lark])), Ok(2));
    assert_eq!(listed.page(&rows(&[&wren, &third])), Ok(2));
    assert_eq!(listed.recordings.len(), 2);
    assert_eq!(listed.songs(), [(wren, vec![second.clone(), third]), (lark, vec![])].into());
    // Only a copy listed: its own ID is as good.
    let mut listed = Listed::default();
    listed.page(&rows(&[&second])).unwrap();
    assert_eq!(listed.songs(), [(second, vec![])].into());
    // Its words are not looked for on every album of many.
    let mut listed = Listed::default();
    let many = (1..20).map(|n| format!("album-song:{n}:{WREN}")).collect::<Vec<_>>();
    listed.page(&rows(&many.iter().map(String::as_str).collect::<Vec<_>>())).unwrap();
    assert_eq!(listed.songs(), [(many[0].clone(), many[1..5].to_vec())].into());
}

#[test]
fn a_name_that_cannot_be_an_id_here_is_counted_and_left_out_alone() {
    let long = format!("song:name:{}", "x".repeat(4000));
    let mut listed = Listed::default();
    assert_eq!(listed.page(&rows(&["song:name:wren:first", &long])), Ok(2));
    assert_eq!(listed.recordings.len(), 2);
    assert_eq!(listed.songs(), [("song:name:wren:first".to_string(), vec![])].into());
}

#[test]
fn a_page_of_nothing_new_and_an_unreadable_page_are_refused() {
    let mut listed = Listed::default();
    let one = rows(&["song:name:a:b"]);
    assert_eq!(listed.page(&one), Ok(1));
    assert_eq!(listed.page(&one), Err(Failure::BadItem));
    // One row seen again beside a new one is a page that moved as it was read.
    assert_eq!(listed.page(&rows(&["song:name:a:b", "song:name:a:c"])), Ok(2));
    assert_eq!(listed.page(&serde_json::json!({"searchResult3":{}})), Ok(0));
    assert!(listed.page(&serde_json::json!({})).is_err());
    assert!(listed.page(&serde_json::json!({"searchResult3":{"song":[{}]}})).is_err());
}

#[tokio::test(start_paused = true)]
async fn no_credits_accumulate_during_an_idle_period() {
    let mut next = Instant::now();
    for pause in [0, 1, 2000, 0] {
        tokio::time::advance(Duration::from_millis(pause)).await;
        let start = Instant::now();
        pace(&mut next, APART).await;
        assert!(Instant::now() >= start);
        let first = Instant::now();
        pace(&mut next, APART).await;
        assert!(Instant::now() - first >= Duration::from_millis(250));
    }
}

#[cfg(unix)]
#[test]
fn reader_secret_must_be_a_private_read_only_file() {
    use std::os::unix::fs::PermissionsExt;
    let nonce = u128::from_ne_bytes(*random().unwrap());
    let file = std::env::temp_dir().join(format!("lyrics-reader-{nonce:x}"));
    drop(crate::store::private::create(&file).unwrap());
    for mode in [0o600, 0o440, 0o404, 0o700, 0o400] {
        fs::set_permissions(&file, fs::Permissions::from_mode(mode)).unwrap();
        assert_eq!(private_reader(&fs::metadata(&file).unwrap()), mode == 0o400);
    }
    fs::remove_file(file).unwrap();
}

pub(crate) type Transport = Box<dyn FnMut(&str, &str) -> crate::music::Detailed + Send + Sync>;

impl Reader {
    pub(crate) fn fake(clock: Clock, transport: Transport) -> Self {
        Self {
            fake: Some(transport),
            client: MusicClient::trusting(tokio_rustls::rustls::RootCertStore::empty()),
            internal: String::new(), name: "reader".into(), password: Zeroizing::new(String::new()),
            next: Instant::now(), apart: APART, clock, identity: "fixture".into(), uneven: None,
        }
    }
}

type Rows = Box<dyn FnMut(usize, usize) -> Option<Vec<String>> + Send + Sync>;

/// Aurral, holding what `shelves` says it does at each look in turn.
fn aurral(mut shelves: Vec<(u64, u64)>, mut rows: Rows) -> Reader {
    shelves.reverse();
    Reader::fake(std::sync::Arc::new(|| 0), Box::new(move |path, extra| {
        let value = match path {
            "/rest/getScanStatus" => serde_json::json!({"status":"ok","scanStatus":{"scanning":false,"count":shelves.last().unwrap().0}}),
            "/rest/getIndexes" => {
                assert_eq!(extra, "&ifModifiedSince=253402300799999");
                serde_json::json!({"status":"ok","indexes":{"ignoredArticles":"The","lastModified":shelves.pop().unwrap().1}})
            }
            "/rest/search3" => {
                let asked = |name: &str| extra.split('&').find_map(|part| part.strip_prefix(name)).unwrap().parse().unwrap();
                let Some(ids) = rows(asked("songCount="), asked("songOffset=")) else { return Some((200, None, None)); };
                serde_json::json!({"status":"ok","searchResult3":{"song":
                    ids.iter().map(|id| serde_json::json!({"id":id})).collect::<Vec<_>>()}})
            }
            _ => unreachable!(),
        };
        Some((200, Some(serde_json::json!({"subsonic-response":value}).to_string().into_bytes()), None))
    }))
}

fn name(i: usize) -> String { format!("song:name:{i}") }

#[tokio::test(start_paused = true)]
async fn oversized_pages_retry_the_same_place_and_keep_the_smaller_size() {
    let mut asked = [(200, 0), (200, 200), (100, 200), (50, 200), (50, 250), (50, 300)].into_iter();
    let mut reader = aurral(vec![(251, 5), (251, 5)], Box::new(move |size, place| {
        assert_eq!(asked.next(), Some((size, place)));
        (place != 200 || size <= 50).then(|| (place..(place + size).min(251)).map(name).collect())
    }));
    let shelf = reader.shelf().await.unwrap();
    assert_eq!(reader.list(shelf).await.unwrap(), (0..251).map(|n| (name(n), vec![])).collect());
}

#[tokio::test(start_paused = true)]
async fn a_short_page_in_the_middle_does_not_end_the_listing() {
    let mut reader = aurral(vec![(399, 5), (399, 6)], Box::new(|size, place|
        Some((place..(place + size).min(400)).filter(|&i| i != 7).map(name).collect())));
    let shelf = reader.shelf().await.unwrap();
    // The library's time moved while it was read, and yet every recording was met.
    assert_eq!(reader.list(shelf).await.unwrap().len(), 399);
}

#[tokio::test(start_paused = true)]
async fn a_recording_not_met_is_never_taken_for_one_that_went() {
    let short = || -> Rows { Box::new(|size, place| Some((place..(place + size).min(9)).map(name).collect())) };
    for (after, said) in [((10, 5), Failure::Mismatch), ((10, 6), Failure::Scanning), ((9, 6), Failure::Scanning)] {
        let mut reader = aurral(vec![(10, 5), after], short());
        let shelf = reader.shelf().await.unwrap();
        assert_eq!(reader.list(shelf).await, Err(said));
    }
}

/// Aurral may count a recording that it lists nowhere. Refusing the listing every time would
/// leave every lyric out for one song.
#[tokio::test(start_paused = true)]
async fn the_same_difference_twice_with_nothing_changed_is_how_aurral_counts() {
    let nine = || -> Rows { Box::new(|size, place| Some((place..(place + size).min(9)).map(name).collect())) };
    let mut reader = aurral(vec![(10, 5); 4], nine());
    let shelf = reader.shelf().await.unwrap();
    assert_eq!(reader.list(shelf).await, Err(Failure::Mismatch));
    let shelf = reader.shelf().await.unwrap();
    assert_eq!(reader.list(shelf).await.unwrap().len(), 9);
    // Another time of the library's is another library: it is asked twice again.
    let mut reader = aurral(vec![(10, 5), (10, 5), (10, 6), (10, 6)], nine());
    for _ in 0..2 {
        let shelf = reader.shelf().await.unwrap();
        assert_eq!(reader.list(shelf).await, Err(Failure::Mismatch));
    }
}

#[tokio::test(start_paused = true)]
async fn paging_that_goes_nowhere_stops() {
    let mut reader = aurral(vec![(10, 5)], Box::new(|_, _| Some((0..10).map(name).collect())));
    let shelf = reader.shelf().await.unwrap();
    assert_eq!(reader.list(shelf).await, Err(Failure::BadItem));
}

#[tokio::test(start_paused = true)]
async fn a_look_needs_a_count_and_a_time_and_waits_for_a_scan() {
    for (scan, indexes, said) in [
        (serde_json::json!({"scanning":true,"count":4}), serde_json::json!({}), Failure::Scanning),
        (serde_json::json!({"scanning":false}), serde_json::json!({}), Failure::BadItem),
        (serde_json::json!({"scanning":false,"count":4}), serde_json::json!({"ignoredArticles":""}), Failure::BadItem),
    ] {
        let mut reader = Reader::fake(std::sync::Arc::new(|| 0), Box::new(move |path, _| {
            let value = if path == "/rest/getScanStatus" { serde_json::json!({"status":"ok","scanStatus":scan}) }
                else { serde_json::json!({"status":"ok","indexes":indexes}) };
            Some((200, Some(serde_json::json!({"subsonic-response":value}).to_string().into_bytes()), None))
        }));
        assert_eq!(reader.shelf().await, Err(said));
    }
}

#[tokio::test(start_paused = true)]
async fn a_single_huge_song_stops_at_one() {
    let mut sizes = [200, 100, 50, 25, 12, 6, 3, 1].into_iter();
    let mut reader = aurral(vec![(1, 5)], Box::new(move |size, place| {
        assert_eq!((Some(size), place), (sizes.next(), 0));
        None
    }));
    let shelf = reader.shelf().await.unwrap();
    let start = Instant::now();
    assert_eq!(reader.list(shelf).await, Err(Failure::Oversized));
    assert!(start.elapsed() >= Duration::from_millis(7 * 250));
}

/// A piece as it comes over the wire, from something that answers each question as told.
#[tokio::test]
async fn a_piece_of_a_file_is_taken_only_if_it_is_that_piece_of_that_file() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut reader = Reader::fake(std::sync::Arc::new(|| 0), Box::new(|_, _| None)).slowed(Duration::ZERO);
    reader.fake = None;
    reader.internal = format!("http://{}", listener.local_addr().unwrap());
    let answers = [
        ("206 Partial Content\r\nContent-Range: bytes 4-7/90", "abcd", Ok(b"abcd".to_vec())),
        // Another size, another piece, too little, all of it, gone.
        ("206 Partial Content\r\nContent-Range: bytes 4-7/91", "abcd", Err(Failure::BadItem)),
        ("206 Partial Content\r\nContent-Range: bytes 0-3/90", "abcd", Err(Failure::BadItem)),
        ("206 Partial Content\r\nContent-Range: bytes 4-7/90", "abc", Err(Failure::BadItem)),
        ("200 OK", "the whole of the file", Err(Failure::BadItem)),
        ("404 Not Found", "", Err(Failure::BadItem)),
        ("401 Unauthorized", "", Err(Failure::Denied)),
        ("429 Too Many Requests\r\nRetry-After: 287", "later", Err(Failure::Later(287))),
        ("503 Service Unavailable", "", Err(Failure::Later(0))),
    ];
    for (head, body, expected) in answers {
        let answer = async {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut asked = Vec::new();
            while !asked.ends_with(b"\r\n\r\n") { asked.push(stream.read_u8().await.unwrap()); }
            stream.write_all(format!("HTTP/1.1 {head}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
            String::from_utf8(asked).unwrap().to_ascii_lowercase()
        };
        let (got, asked) = tokio::join!(reader.piece("song:recording:a", 90, 4, 4), answer);
        assert_eq!(got, expected, "{head}");
        assert!(asked.starts_with("get /rest/stream?") && asked.contains("format=raw") && asked.contains("range: bytes=4-7\r\n"));
    }
}

#[tokio::test(start_paused = true)]
async fn words_beside_another_albums_copy_are_found_and_nothing_is_asked_in_vain() {
    use std::sync::{Arc, Mutex};
    let asked = Arc::new(Mutex::new(Vec::new()));
    let seen = asked.clone();
    let mut reader = Reader::fake(Arc::new(|| 0), Box::new(move |_, extra| {
        let id = extra.strip_prefix("&id=").unwrap().to_owned();
        seen.lock().unwrap().push(id.clone());
        let line = |words: &str| serde_json::json!({"status":"ok","lyricsList":{"structuredLyrics":[{"synced":false,"line":[{"value":words}]}]}});
        let value = match id.as_str() {
            "words" => line("a tram halfway"),
            "odd" => serde_json::json!({"status":"failed","error":{"code":70}}),
            "busy" => return Some((429, None, Some("7".into()))),
            _ => serde_json::json!({"status":"ok","lyricsList":{}}),
        };
        Some((200, Some(serde_json::json!({"subsonic-response":value}).to_string().into_bytes()), None))
    }));
    let found = || Ok(Some("a tram halfway".to_string()));
    for (id, more, said, calls) in [
        ("words", vec!["none", "busy"], found(), 1),
        ("none", vec!["none", "words", "busy"], found(), 3),
        ("none", vec!["odd", "words"], found(), 3),
        ("none", vec!["odd", "none"], Ok(None), 3),
        ("none", vec![], Ok(None), 1),
        ("odd", vec!["words"], Err(Failure::BadItem), 1),
        ("none", vec!["busy", "words"], Err(Failure::Later(7)), 2),
    ] {
        asked.lock().unwrap().clear();
        let more = more.into_iter().map(String::from).collect::<Vec<_>>();
        assert_eq!(reader.words(id, &more).await, said, "{id} {more:?}");
        assert_eq!(asked.lock().unwrap().len(), calls, "{id} {more:?}");
    }
}
