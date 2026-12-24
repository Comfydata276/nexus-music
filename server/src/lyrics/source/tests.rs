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
    assert_eq!(listed.ids(), [wren, lark].into());
    // Only a copy listed: its own ID is as good.
    let mut listed = Listed::default();
    listed.page(&rows(&[&second])).unwrap();
    assert_eq!(listed.ids(), [second].into());
}

#[test]
fn a_name_that_cannot_be_an_id_here_is_counted_and_left_out_alone() {
    let long = format!("song:name:{}", "x".repeat(4000));
    let mut listed = Listed::default();
    assert_eq!(listed.page(&rows(&["song:name:wren:first", &long])), Ok(2));
    assert_eq!(listed.recordings.len(), 2);
    assert_eq!(listed.ids(), ["song:name:wren:first".to_string()].into());
    assert_eq!(recording("album-song:x:name:a"), ("album-song:x:name:a", false));
    assert_eq!(recording("album-song:3:"), ("album-song:3:", false));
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
        pace(&mut next).await;
        assert!(Instant::now() >= start);
        let first = Instant::now();
        pace(&mut next).await;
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

pub(super) type Transport = Box<dyn FnMut(&str, &str) -> crate::music::Detailed + Send + Sync>;

impl Reader {
    pub(in crate::lyrics) fn fake(clock: Clock, transport: Transport) -> Self {
        Self {
            fake: Some(transport),
            client: MusicClient::trusting(tokio_rustls::rustls::RootCertStore::empty()),
            internal: String::new(), name: "reader".into(), password: Zeroizing::new(String::new()),
            next: Instant::now(), clock, identity: "fixture".into(), uneven: None,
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
    assert_eq!(reader.list(shelf).await.unwrap(), (0..251).map(name).collect());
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
