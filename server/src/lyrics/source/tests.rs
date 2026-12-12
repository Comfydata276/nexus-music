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

#[test]
fn page_assembly_rejects_duplicate_missing_or_extra_ids() {
    let mut ids = BTreeSet::new();
    let one = serde_json::json!({"searchResult3":{"song":[{"id":"abc"}]}});
    assert_eq!(append(&mut ids, &one, 2), Ok(1));
    assert!(append(&mut ids, &one, 2).is_err());
    assert!(append(&mut ids, &serde_json::json!({}), 2).is_err());
    assert!(append(&mut ids, &serde_json::json!({"searchResult3":{"song":[{}]}}), 2).is_err());
    assert!(append(&mut ids, &serde_json::json!({"searchResult3":{"song":[{"id":"new"}]}}), 1).is_err());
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
            next: Instant::now(), clock, identity: "fixture".into(),
        }
    }
}

#[tokio::test(start_paused = true)]
async fn oversized_pages_retry_the_same_offset_and_keep_the_smaller_size() {
    let mut requests = [(200, 0), (200, 200), (100, 200), (50, 200), (50, 250)].into_iter();
    let mut reader = Reader::fake(std::sync::Arc::new(|| 0), Box::new(move |path, extra| {
        let value = if path == "/rest/search3" {
            let (size, start) = requests.next().unwrap();
            assert!(extra.ends_with(&format!("&songCount={size}&songOffset={start}")));
            if start == 200 && size > 50 { return Some((200, None, None)); }
            let songs: Vec<_> = (start..(start + size).min(251))
                .map(|i| serde_json::json!({"id":i.to_string()})).collect();
            serde_json::json!({"status":"ok","searchResult3":{"song":songs}})
        } else {
            assert_eq!(path, "/rest/getScanStatus");
            assert!(requests.next().is_none());
            serde_json::json!({"status":"ok","scanStatus":{"count":251,"lastScan":"s","scanning":false}})
        };
        Some((200, Some(serde_json::json!({"subsonic-response":value}).to_string().into_bytes()), None))
    }));
    let scan = Scan { count: 251, last_scan: "s".into(), scanning: false };
    assert_eq!(reader.list(&scan).await.unwrap(), (0..251).map(|i| i.to_string()).collect());
}

#[tokio::test(start_paused = true)]
async fn a_single_huge_song_stops_at_one() {
    let mut sizes = [200, 100, 50, 25, 12, 6, 3, 1].into_iter();
    let mut reader = Reader::fake(std::sync::Arc::new(|| 0), Box::new(move |_, extra| {
        let size = sizes.next().unwrap();
        assert!(extra.ends_with(&format!("&songCount={size}&songOffset=0")));
        Some((200, None, None))
    }));
    let scan = Scan { count: 1, last_scan: "s".into(), scanning: false };
    let start = Instant::now();
    assert_eq!(reader.list(&scan).await, Err(Failure::Oversized));
    assert!(start.elapsed() >= Duration::from_millis(7 * 250));
}
