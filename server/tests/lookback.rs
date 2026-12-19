//! S4 server integration tests for `POST /nexus/api/events/lookback` and `events::lookback::read_db`.
//! Made-up rows and names only.

#[path = "fixtures/loopback.rs"]
mod loopback;

use std::io::{BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use nexus_core::nexus::account::{
    self, Credential, DeleteListeningData, DeleteListeningDataTarget, DeviceKind, DeviceSecret,
    GrantChange, GrantIssued, GrantRequest, Name, OneTimeCode, Password, Reply, RequestHead,
    RequestId, Session, SignIn, SignedIn, SignedOut, Stamp,
};
use nexus_core::nexus::events::lookback::{self, CountRule, LocalDate, Lookback, Query};
use nexus_core::nexus::events::recap::{self, Credit, LocalTime, NoticeRequest, NoticeStatus, ResultOfUpload, StartFacts, Upload};
use nexus_core::nexus::events::{
    self, Batch, Began, EventId, Kind, Placed, PlayedFrom, Record, Sound, Stopped,
};
use nexus_core::nexus::proto::{SPEAKS, Version};
use nexus_music_server::accounts::{
    admit::Admission, check::PasswordWorkers, desk::Desk, music::MusicSide, session::Accounts,
    setup::{CodeKey, SetUpCode, dummy_salt_key, make_code},
};
use nexus_music_server::music::MusicClient;
use nexus_music_server::probe;
use nexus_music_server::serve::{self, Shell};
use nexus_music_server::settings::DATA_BUDGET_DEFAULT;
use nexus_music_server::store::data;
use nexus_music_server::store::keeper::{First, Keeper};
use rusqlite::{Connection, OpenFlags, params};

const PROGRAM: &str = env!("CARGO_BIN_EXE_nexus-music-server");
const EMAIL: &str = "lookback@example.org";
const PASSWORD: &str = "a good password for lookback tests";
const BAD_BROWSER: &str = "Origin: https://stranger.example.org\r\nX-Nexus-Admin: 1\r\n";

struct Fixture {
    root: PathBuf,
    address: SocketAddr,
    _lease: Option<socket2::Socket>,
    child: Option<Child>,
}

impl Fixture {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("nexus-lookback-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir(root.join("data")).unwrap();
        std::fs::create_dir(root.join("state")).unwrap();
        let (lease, address) = loopback::child();
        Self { root, address, _lease: Some(lease), child: None }
    }

    fn program(&self) -> Command {
        let mut cmd = Command::new(PROGRAM);
        cmd.env_clear()
            .env("NEXUS_MUSIC_SERVER", "http://navidrome:4533")
            .env("NEXUS_PROXY", "127.0.0.1")
            .env("NEXUS_LISTEN", self.address.to_string())
            .env("NEXUS_DATA", self.root.join("data"))
            .env("NEXUS_STATE", self.root.join("state"))
            .env("NEXUS_PUBLIC_ORIGIN", "https://nexus.example.org");
        cmd
    }

    fn set_up(&self) -> OneTimeCode {
        let out = self.program().args(["set-up", EMAIL, "Lookback owner"]).output().unwrap();
        assert!(out.status.success(), "set-up failed: {}", String::from_utf8_lossy(&out.stderr));
        let out = String::from_utf8(out.stdout).unwrap();
        let (_, code) = out.split_once("one-time code ").unwrap();
        OneTimeCode::typed(&code[..13]).unwrap()
    }

    fn start(&mut self) {
        self._lease.take();
        self.child = Some(self.program().stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap());
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if TcpStream::connect(self.address).is_ok() {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("server did not become ready");
    }

    fn post_with(&self, path: &str, session: Option<&Session>, extra: &str, body: &[u8]) -> (u16, Vec<u8>) {
        let mut stream = TcpStream::connect(self.address).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(15))).unwrap();
        write!(
            stream,
            "POST {path} HTTP/1.1\r\nHost: nexus\r\nX-Nexus-Scheme: https\r\nContent-Type: application/json\r\nContent-Length: {}\r\n",
            body.len()
        )
        .unwrap();
        if let Some(session) = session {
            write!(stream, "Authorization: {}\r\n", session.authorization().as_str()).unwrap();
        }
        write!(stream, "{extra}Connection: close\r\n\r\n").unwrap();
        stream.write_all(body).unwrap();
        let mut from = BufReader::new(stream);
        let head = probe::read_head(&mut from).unwrap().expect("an HTTP answer");
        let mut bytes = Vec::new();
        probe::body(&head, from).unwrap().read_to_end(&mut bytes).unwrap();
        (head.status, bytes)
    }

    fn post(&self, path: &str, session: Option<&Session>, body: &[u8]) -> (u16, Vec<u8>) {
        self.post_with(path, session, "", body)
    }

    fn sign_in(&self, code: OneTimeCode, device: u8) -> (SignedIn, Stamp) {
        let ask = account::encode(&SignIn {
            credential: Credential::Code {
                code,
                new_password: Password::new(PASSWORD).unwrap(),
            },
            device_secret: DeviceSecret::from_bytes([device; 32]),
            device_name: Name::new("Lookback PC").unwrap(),
            device_kind: DeviceKind::Pc,
            app_version: Version::parse("0.41.22").unwrap(),
            speaks: SPEAKS,
            restore: None,
        })
        .unwrap();
        let (status, body) = self.post(account::SIGN_IN, None, ask.bytes());
        let Reply::Done { result, receipt } = account::read_reply::<SignedIn>(status, &body).unwrap() else {
            panic!("sign-in refused: {status}");
        };
        (result, receipt.stamp)
    }

    fn accept_recap(&self, who: &SignedIn, stamp: &Stamp) -> Stamp {
        let ask = account::encode(&NoticeRequest {
            head: RequestHead { speaks: SPEAKS, restore: stamp.restore },
            version: Some(recap::NOTICE_VERSION),
        })
        .unwrap();
        let (status, body) = self.post(recap::NOTICE_PATH, Some(&who.session), ask.bytes());
        let Reply::Done { result: NoticeStatus { version, .. }, receipt } =
            account::read_reply::<NoticeStatus>(status, &body).unwrap()
        else {
            panic!("recap notice refused: {status} {}", String::from_utf8_lossy(&body));
        };
        assert_eq!(version, recap::NOTICE_VERSION);
        receipt.stamp
    }

    fn send_compact(&self, who: &SignedIn, stamp: &Stamp, events: &[Placed]) -> Stamp {
        let head = RequestHead { speaks: SPEAKS, restore: stamp.restore };
        let batch = Batch::prefix(head, stamp.life, events, events::BATCH_BYTES).unwrap();
        let wire = batch.write().unwrap();
        let (status, body) = self.post(events::SEND_PATH, Some(&who.session), wire.bytes());
        let Reply::Done { receipt, .. } = events::read_reply(status, &body, &batch).unwrap() else {
            panic!("compact send refused: {status}");
        };
        receipt.stamp
    }

    fn send_recap(&self, who: &SignedIn, stamp: &Stamp, rows: &[recap::Row]) -> Stamp {
        let head = RequestHead { speaks: SPEAKS, restore: stamp.restore };
        let upload = Upload::prefix(head, stamp.life, rows).unwrap();
        let wire = upload.write().unwrap();
        let (status, body) = self.post(recap::PATH, Some(&who.session), wire.bytes());
        let Reply::Done { result: ResultOfUpload::Events { .. }, receipt } =
            account::read_reply::<ResultOfUpload>(status, &body).unwrap()
        else {
            panic!("recap send refused: {status}");
        };
        receipt.stamp
    }

    fn lookback(&self, who: &SignedIn, stamp: &Stamp, query: Query) -> (Lookback, Stamp) {
        let head = RequestHead { speaks: SPEAKS, restore: stamp.restore };
        let wire = lookback::write_request(head, query).unwrap();
        let (status, body) = self.post(lookback::PATH, Some(&who.session), wire.bytes());
        let Reply::Done { result, receipt } = lookback::read_reply(status, &body).unwrap() else {
            panic!("lookback refused: {status} {}", String::from_utf8_lossy(&body));
        };
        (result, receipt.stamp)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn eid(n: u64) -> EventId {
    let mut b = [0u8; 16];
    b[8..16].copy_from_slice(&n.to_be_bytes());
    EventId::from_bytes(b)
}

fn make_start_kind(song: &str, title: &str, artist: &str, album: &str, pl: Option<&str>) -> Kind {
    Kind::Start {
        song_id: song.into(),
        title: title.into(),
        artist: artist.into(),
        album: album.into(),
        genres: vec!["Indie".into()],
        from: pl.map_or(PlayedFrom::Queue, |id| PlayedFrom::Playlist { id: id.into() }),
        began: Began::PressedHere,
        sound: Sound::Streamed,
        position_ms: 0,
    }
}

fn recap_start_row(id: u64, at_ms: u64, seq: u64, kind: Kind, facts: StartFacts) -> recap::Row {
    let placed = Record::new(eid(id), at_ms, kind).unwrap().place(seq).unwrap();
    recap::Row::start(&placed, facts).unwrap()
}

fn recap_stop_row(
    id: u64,
    start: u64,
    at_ms: u64,
    seq: u64,
    heard_ms: u32,
    why: Stopped,
    local: Option<(i16, &str)>,
) -> recap::Row {
    let placed = Record::new(
        eid(id),
        at_ms,
        Kind::Stop {
            start: eid(start),
            position_ms: Some(heard_ms),
            duration_ms: Some(heard_ms.max(180_000)),
            heard_ms: Some(heard_ms),
            why,
        },
    )
    .unwrap()
    .place(seq)
    .unwrap();
    let mut val = serde_json::to_value(&placed).unwrap();
    if let Some((offset_min, zone)) = local {
        val["local"] = serde_json::json!({ "offset_min": offset_min, "zone": zone });
    }
    recap::Row::read(&serde_json::to_vec(&val).unwrap()).unwrap()
}

fn open_temp_store(name: &str) -> (PathBuf, Connection, u64) {
    let root = std::env::temp_dir().join(format!("nexus-lb-db-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("data")).unwrap();
    std::fs::create_dir_all(root.join("state")).unwrap();
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as u64;
    let (mut keeper, _) = Keeper::open(&root.join("state"), &root.join("data"), now)
        .unwrap_or_else(|e| panic!("{e}"));
    let (_code, print) = nexus_music_server::accounts::setup::make_code(
        &nexus_music_server::accounts::setup::CodeKey::of(&keeper),
    )
    .unwrap();
    let account = keeper
        .make_account(EMAIL, "Owner", true, First::Code(&print, now + 600_000), now)
        .unwrap();
    keeper.close();
    let db = data::connect(
        &root.join("data").join("nexus.db"),
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .unwrap();
    (root, db, account)
}

fn insert_row(
    tx: &rusqlite::Transaction<'_>,
    account: u64,
    device: u64,
    id: EventId,
    at_ms: u64,
    is_start: bool,
    line: &str,
    raw_event: Option<&str>,
    received_ms: Option<u64>,
) {
    tx.execute(
        "INSERT INTO listening_events(account, device, event_id, at_ms, is_start, line, raw_event, received_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            account as i64,
            device as i64,
            id.to_hex(),
            at_ms as i64,
            i64::from(is_start),
            line,
            raw_event,
            received_ms.map(|ms| ms as i64),
        ],
    )
    .unwrap();
}

// 1. End-to-end HTTP test: auth gates, hello capability, mixed recap + compact, and Overview parity.
#[test]
fn http_lookback_enforces_auth_and_matches_overview_under_all_starts() {
    let mut fixture = Fixture::new("http-auth");
    let code = fixture.set_up();
    fixture.start();
    let (who, stamp) = fixture.sign_in(code, 7);
    let stamp = fixture.accept_recap(&who, &stamp);

    // 2026-12-10 12:00 +10:00 -> 2026-12-10T02:00:00Z
    let t0 = 1_796_868_000_000;
    let mut facts = StartFacts::default();
    facts.local = LocalTime { offset_min: Some(600), zone: Some("Australia/Brisbane".into()) };
    facts.artists = vec![
        Credit { id: Some("art-1".into()), name: "Harbour Band".into(), mbid: None },
        Credit { id: Some("art-2".into()), name: "Guest Vocal".into(), mbid: None },
    ];
    facts.album_id = Some("alb-1".into());
    facts.source_name = Some("Evening Mix".into());

    let r_start = recap_start_row(
        1,
        t0,
        1,
        make_start_kind("song-1", "Lantern", "Harbour Band feat. Guest Vocal", "Coast", Some("pl-1")),
        facts,
    );
    let r_stop = recap_stop_row(2, 1, t0 + 180_000, 2, 180_000, Stopped::Finished, Some((600, "Australia/Brisbane")));
    let stamp = fixture.send_recap(&who, &stamp, &[r_start, r_stop]);

    let c_start = Record::new(
        eid(3),
        t0 + 200_000,
        make_start_kind("song-2", "Driftwood", "Solo Folk", "Shore", None),
    )
    .unwrap()
    .place(3)
    .unwrap();
    let c_stop = Record::new(
        eid(4),
        t0 + 215_000,
        Kind::Stop {
            start: eid(3),
            position_ms: Some(15_000),
            duration_ms: Some(180_000),
            heard_ms: Some(15_000),
            why: Stopped::Next,
        },
    )
    .unwrap()
    .place(4)
    .unwrap();
    let stamp = fixture.send_compact(&who, &stamp, &[c_start, c_stop]);

    // Unauthenticated refused (401), browser refused (403)
    let q = Query {
        from_date: LocalDate::from_ymd(2026, 12, 10),
        through_date: LocalDate::from_ymd(2026, 12, 10),
        rule: CountRule::AllStarts,
        fallback_offset_min: 600,
    };
    let wire = lookback::write_request(RequestHead { speaks: SPEAKS, restore: stamp.restore }, q).unwrap();
    assert_eq!(fixture.post(lookback::PATH, None, wire.bytes()).0, 401);
    assert_eq!(fixture.post_with(lookback::PATH, Some(&who.session), BAD_BROWSER, wire.bytes()).0, 400);

    // Compare AllStarts with existing Overview over the same day!
    let (lb, stamp) = fixture.lookback(&who, &stamp, q);
    let ov_req = account::encode(&events::stats::Request {
        head: RequestHead { speaks: SPEAKS, restore: stamp.restore },
        span: events::stats::Span {
            from_ms: t0 - 12 * 3_600_000,
            before_ms: t0 + 12 * 3_600_000,
        },
    })
    .unwrap();
    let (st, ov_body) = fixture.post(events::stats::PATH, Some(&who.session), ov_req.bytes());
    let Reply::Done { result: ov, .. } = events::stats::read_reply(st, &ov_body).unwrap() else {
        panic!("overview failed");
    };
    assert_eq!(lb.starts, ov.starts);
    assert_eq!(lb.plays, ov.starts);
    assert_eq!(lb.heard_ms, ov.heard_ms);
    assert_eq!(lb.unique_songs, ov.unique_songs);
    assert_eq!(lb.playlists[0].name, "Evening Mix");
    assert_eq!(lb.unique_artists, 3); // Harbour Band + Guest Vocal + Solo Folk

    // Same day under Heard30s counts only song-1 (180s) and reports short_heard = 1
    let (lb30, _) = fixture.lookback(&who, &stamp, Query { rule: CountRule::Heard30s, ..q });
    assert_eq!(lb30.starts, 2);
    assert_eq!(lb30.plays, 1);
    assert_eq!(lb30.short_heard, 1);
    assert_eq!(lb30.unknown_heard, 0);
    assert_eq!(lb30.heard_ms, 180_000);
}

// 2. Failing-first server test: fetch follow-ups by PLAY (not by time) across midnight, late
//    offline Stops, and a Stop whose device clock stepped back within the 24-hour margin.
#[test]
fn fetches_stops_by_play_across_midnight_late_offline_and_clock_step_back() {
    let (root, mut db, account) = open_temp_store("by-play");
    // 2026-12-31 23:59 +10:00 == 2026-12-31T13:59:00Z
    let nye_ms = 1_798_725_540_000;
    // 2026-12-31 12:00 +10:00 == 2026-12-31T02:00:00Z
    let noon_ms = 1_798_682_400_000;
    // 2026-12-31 00:30 +10:00 == 2026-12-30T14:30:00Z
    let early_ms = 1_798_641_000_000;

    let mut f = StartFacts::default();
    f.local = LocalTime { offset_min: Some(600), zone: Some("Australia/Brisbane".into()) };

    let s1 = recap_start_row(1, nye_ms, 1, make_start_kind("s-1", "Midnight", "A", "B", None), f.clone());
    // Stop on 2027-01-01 00:02 +10:00 -> outside Dec 31 UTC window if bounded too tightly, and
    // specifically put a late offline Stop 5 days later (2027-01-05) well past the +14h pad!
    let e1 = recap_stop_row(2, 1, nye_ms + 3 * 86_400_000, 2, 180_000, Stopped::Finished, Some((600, "Australia/Brisbane")));

    let s2 = recap_start_row(3, noon_ms, 3, make_start_kind("s-2", "Offline", "A", "B", None), f.clone());
    // Late offline Stop recorded 6 days later
    let e2 = recap_stop_row(4, 3, noon_ms + 6 * 86_400_000, 4, 120_000, Stopped::Finished, Some((600, "Australia/Brisbane")));

    let s3 = recap_start_row(5, early_ms, 5, make_start_kind("s-3", "ClockBack", "A", "B", None), f);
    // Device clock stepped back 20 hours (within the 24-hour margin, BEFORE the -14h UTC pad!)
    let e3 = recap_stop_row(6, 5, early_ms - 20 * 3_600_000, 6, 60_000, Stopped::Finished, Some((600, "Australia/Brisbane")));

    {
        let tx = db.transaction().unwrap();
        for (row, is_start) in [(&s1, true), (&e1, false), (&s2, true), (&e2, false), (&s3, true), (&e3, false)] {
            let line = String::from_utf8(row.ordinary().unwrap().line().unwrap()).unwrap();
            insert_row(&tx, account, 1, row.id(), row.at_ms(), is_start, &line, Some(row.original()), Some(row.at_ms()));
        }
        tx.commit().unwrap();
    }

    let q = Query {
        from_date: LocalDate::from_ymd(2026, 12, 31),
        through_date: LocalDate::from_ymd(2026, 12, 31),
        rule: CountRule::Heard30s,
        fallback_offset_min: 600,
    };
    let res = nexus_music_server::events::lookback::read_db(&db, account, q, Instant::now() + Duration::from_secs(5)).unwrap();
    assert_eq!(res.starts, 3);
    assert_eq!(res.plays, 3);
    assert_eq!(res.heard_ms, 360_000);
    let _ = std::fs::remove_dir_all(&root);
}

// 3. Failing-first server test: paging past 32,000 starts without truncation.
#[test]
fn pages_past_32000_starts_without_truncation() {
    let (root, mut db, account) = open_temp_store("over-32k");
    let base_ms = 1_796_868_000_000u64;
    let total_plays = 32_500u64;
    {
        let tx = db.transaction().unwrap();
        let mut ins = tx.prepare(
            "INSERT INTO listening_events(account, device, event_id, at_ms, is_start, line, raw_event, received_ms)
             VALUES (?1, 1, ?2, ?3, ?4, ?5, NULL, NULL)",
        ).unwrap();
        for i in 0..total_plays {
            let start_id = eid(i * 2 + 1);
            let stop_id = eid(i * 2 + 2);
            let at = base_ms + i * 1_000;
            let start_line = format!(
                r#"{{"id":"{}","at_ms":{at},"event":{{"kind":"start","song_id":"s-{}","title":"T","artist":"A","album":"B","from":{{"kind":"queue"}},"began":"pressed_here","sound":"streamed","position_ms":0}},"sequence":{}}}"#,
                start_id.to_hex(), i % 50, i * 2 + 1
            );
            let stop_line = format!(
                r#"{{"id":"{}","at_ms":{},"event":{{"kind":"stop","start":"{}","position_ms":40000,"duration_ms":180000,"heard_ms":40000,"why":{{"kind":"finished"}}}},"sequence":{}}}"#,
                stop_id.to_hex(), at + 500, start_id.to_hex(), i * 2 + 2
            );
            ins.execute(params![account as i64, start_id.to_hex(), at as i64, 1i64, start_line]).unwrap();
            ins.execute(params![account as i64, stop_id.to_hex(), (at + 500) as i64, 0i64, stop_line]).unwrap();
        }
        drop(ins);
        tx.commit().unwrap();
    }

    let q = Query {
        from_date: None,
        through_date: None,
        rule: CountRule::Heard30s,
        fallback_offset_min: 600,
    };
    let res = nexus_music_server::events::lookback::read_db(&db, account, q, Instant::now() + Duration::from_secs(15)).unwrap();
    assert_eq!(res.starts, total_plays);
    assert_eq!(res.plays, total_plays);
    assert_eq!(res.heard_ms, total_plays * 40_000);
    let _ = std::fs::remove_dir_all(&root);
}

// 4. Failing-first server test: unreadable rows are counted in invalid_rows without failing valid plays.
#[test]
fn counts_unreadable_rows_in_invalid_rows_without_failing_valid_plays() {
    let (root, mut db, account) = open_temp_store("invalid-rows");
    let t0 = 1_796_868_000_000u64;
    let mut f = StartFacts::default();
    f.local = LocalTime { offset_min: Some(600), zone: Some("Australia/Brisbane".into()) };
    let s1 = recap_start_row(1, t0, 1, make_start_kind("s-1", "Valid", "A", "B", None), f);
    let e1 = recap_stop_row(2, 1, t0 + 60_000, 2, 60_000, Stopped::Finished, Some((600, "Australia/Brisbane")));

    {
        let tx = db.transaction().unwrap();
        let line1 = String::from_utf8(s1.ordinary().unwrap().line().unwrap()).unwrap();
        let line2 = String::from_utf8(e1.ordinary().unwrap().line().unwrap()).unwrap();
        insert_row(&tx, account, 1, s1.id(), s1.at_ms(), true, &line1, Some(s1.original()), Some(t0));
        insert_row(&tx, account, 1, e1.id(), e1.at_ms(), false, &line2, Some(e1.original()), Some(t0 + 60_000));
        // Two corrupt rows: one bad Start line, one bad follow-up raw_event
        insert_row(&tx, account, 1, eid(90), t0 + 1_000, true, "not valid json", None, None);
        insert_row(&tx, account, 1, eid(91), t0 + 2_000, false, "{}", Some("{broken raw"), Some(t0 + 2_000));
        tx.commit().unwrap();
    }

    let q = Query {
        from_date: LocalDate::from_ymd(2026, 12, 10),
        through_date: LocalDate::from_ymd(2026, 12, 10),
        rule: CountRule::AllStarts,
        fallback_offset_min: 600,
    };
    let res = nexus_music_server::events::lookback::read_db(&db, account, q, Instant::now() + Duration::from_secs(5)).unwrap();
    assert_eq!(res.plays, 1);
    assert_eq!(res.heard_ms, 60_000);
    assert_eq!(res.unreadable_rows_scanned, 2);
    let _ = std::fs::remove_dir_all(&root);
}

// 5. Failing-first server test: pre-switch period uses account's most-recorded zone from later months.
#[test]
fn pre_switch_period_uses_accounts_most_recorded_zone_from_later_months() {
    let (root, mut db, account) = open_temp_store("fallback-zone");
    // Compact play at 2026-11-30T15:00:00Z:
    //   In Australia/Brisbane (+600): 2026-12-01 01:00
    //   In asker's UTC (0):           2026-11-30 15:00
    let nov_ms = 1_796_050_800_000u64;
    // Later December recap plays establishing Australia/Brisbane (+600) as account's home zone
    let dec_ms = 1_796_868_000_000u64;
    let c_start = Record::new(eid(1), nov_ms, make_start_kind("s-old", "Old Song", "A", "B", None))
        .unwrap()
        .place(1)
        .unwrap();
    let c_line = String::from_utf8(c_start.line().unwrap()).unwrap();

    let mut f = StartFacts::default();
    f.local = LocalTime { offset_min: Some(600), zone: Some("Australia/Brisbane".into()) };
    let r1 = recap_start_row(2, dec_ms, 2, make_start_kind("s-new", "New Song", "A", "B", None), f.clone());
    let r2 = recap_start_row(3, dec_ms + 60_000, 3, make_start_kind("s-new2", "New Song 2", "A", "B", None), f);

    {
        let tx = db.transaction().unwrap();
        insert_row(&tx, account, 1, eid(1), nov_ms, true, &c_line, None, None);
        for r in [&r1, &r2] {
            let line = String::from_utf8(r.ordinary().unwrap().line().unwrap()).unwrap();
            insert_row(&tx, account, 1, r.id(), r.at_ms(), true, &line, Some(r.original()), Some(r.at_ms()));
        }
        tx.commit().unwrap();
    }

    // Query Dec 1 with asker in UTC (fallback_offset_min = 0); must find the play using account's +600!
    let q = Query {
        from_date: LocalDate::from_ymd(2026, 12, 1),
        through_date: LocalDate::from_ymd(2026, 12, 1),
        rule: CountRule::AllStarts,
        fallback_offset_min: 0,
    };
    let res = nexus_music_server::events::lookback::read_db(&db, account, q, Instant::now() + Duration::from_secs(5)).unwrap();
    assert_eq!(res.plays, 1);
    assert_eq!(res.fallback_local_plays, 1);
    assert_eq!(res.estimated_offset_min, Some(600));
    let _ = std::fs::remove_dir_all(&root);
}

// 6. Failing-first test (S5 Ruling 3 + R-S4 Should know 6): second-account isolation and
//    immediate eviction of an account's cached look-back answers when history is deleted.
#[test]
fn cache_is_evicted_immediately_on_history_delete_and_second_account_isolated() {
    use std::sync::{Arc, atomic::{AtomicU64, Ordering}};

    let mut fixture = Fixture::new("evict-isolate");
    let code1 = fixture.set_up();
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as u64
        + 2 * nexus_core::nexus::kept::CLOCK_MARK_INTERVAL_MS;
    let (mut keeper, _) = Keeper::open(&fixture.root.join("state"), &fixture.root.join("data"), now)
        .unwrap_or_else(|why| panic!("{why}"));
    let (code2, print2) = make_code(&CodeKey::of(&keeper)).unwrap();
    keeper.make_account("second-lb@example.org", "Second Owner", false, First::Code(&print2, now + 600_000), now).unwrap();

    let backend = keeper.backend();
    let clock_val = Arc::new(AtomicU64::new(now));
    let clock_srv = clock_val.clone();
    let clock: nexus_music_server::accounts::session::Clock = Arc::new(move || clock_srv.load(Ordering::SeqCst));
    let admission = Arc::new(Admission::open(&mut keeper, clock.clone()).unwrap());
    let admission_check = admission.clone();
    let accounts = Arc::new(Accounts {
        workers: PasswordWorkers::new(dummy_salt_key(&keeper)).unwrap(),
        set_up_code: SetUpCode::at_start(keeper.set_up(), now).0,
        admission,
        desk: Desk::open(keeper, clock.clone()).unwrap(),
        clock,
        backend,
        music: MusicSide::new(MusicClient::from_this_machine().0, "http://navidrome:4533".into()),
        lidarr: None,
    });
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let (ready, bound) = std::sync::mpsc::channel();
    let thread = std::thread::spawn(move || {
        tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap().block_on(async {
            let listener = serve::listen(([127, 0, 0, 1], 0).into()).unwrap();
            let addr = listener.local_addr().unwrap();
            let shell = Shell::backend(
                std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
                &nexus_music_server::hello(backend),
                accounts,
                Some("https://nexus.example.org"),
                DATA_BUDGET_DEFAULT,
            );
            let serving = tokio::spawn(serve::serve(listener, shell, false));
            let _ = ready.send(addr);
            let _ = stopped.await;
            serving.abort();
            let _ = serving.await;
        });
    });
    fixture.address = bound.recv_timeout(Duration::from_secs(10)).unwrap();

    let (who1, stamp1) = fixture.sign_in(code1, 7);
    let (who2, stamp2) = fixture.sign_in(code2, 8);
    let stamp1 = fixture.accept_recap(&who1, &stamp1);

    let t0 = 1_796_868_000_000;
    let mut f = StartFacts::default();
    f.local = LocalTime { offset_min: Some(600), zone: Some("Australia/Brisbane".into()) };
    let r_start = recap_start_row(1, t0, 1, make_start_kind("s-1", "Lantern", "Pine", "Coast", None), f);
    let r_stop = recap_stop_row(2, 1, t0 + 90_000, 2, 90_000, Stopped::Finished, Some((600, "Australia/Brisbane")));
    let stamp1 = fixture.send_recap(&who1, &stamp1, &[r_start, r_stop]);

    let q = Query {
        from_date: LocalDate::from_ymd(2026, 12, 10),
        through_date: LocalDate::from_ymd(2026, 12, 10),
        rule: CountRule::AllStarts,
        fallback_offset_min: 600,
    };
    let (lb1, stamp1) = fixture.lookback(&who1, &stamp1, q);
    assert_eq!(lb1.plays, 1);
    assert_eq!(admission_check.lookback_cached_for(stamp1.account.get()), 1);

    // Second account sees 0 of first account's plays.
    let (lb2, _) = fixture.lookback(&who2, &stamp2, q);
    assert_eq!(lb2.plays, 0);

    // Delete first account's listening history over HTTP: cached look-back must be evicted AT ONCE!
    let stats_ask = account::encode(&events::StatsRequest::summary(RequestHead { speaks: SPEAKS, restore: stamp1.restore })).unwrap();
    let (st, stats_body) = fixture.post(events::STATS_PATH, Some(&who1.session), stats_ask.bytes());
    let Reply::Done { result: page, .. } = events::read_stats_reply(st, &stats_body).unwrap() else { panic!("stats failed") };
    let rev = page.account_revision.unwrap();
    let req_id = RequestId::new(1).unwrap();
    let grant_ask = account::encode(&GrantRequest {
        head: RequestHead { speaks: SPEAKS, restore: stamp1.restore },
        change: GrantChange::DeleteListeningData { account: stamp1.account, target_revision: rev, request_id: req_id },
        password: Password::presented(PASSWORD).unwrap(),
    }).unwrap();
    let (st, grant_body) = fixture.post(account::GRANT, Some(&who1.session), grant_ask.bytes());
    let Reply::Done { result: GrantIssued { grant }, .. } = account::read_reply::<GrantIssued>(st, &grant_body).unwrap() else { panic!("grant failed") };
    let del_ask = account::encode(&DeleteListeningData {
        head: RequestHead { speaks: SPEAKS, restore: stamp1.restore },
        request_id: req_id,
        change: DeleteListeningDataTarget { account: stamp1.account, target_revision: rev },
        grant,
    }).unwrap();
    let (st, del_body) = fixture.post(account::DELETE_LISTENING_DATA, Some(&who1.session), del_ask.bytes());
    let Reply::Done { result: SignedOut {}, .. } = account::read_reply::<SignedOut>(st, &del_body).unwrap() else { panic!("delete failed") };

    // Immediately after deletion (before any further lookback query!), cache must hold 0 entries for account 1.
    assert_eq!(admission_check.lookback_cached_for(stamp1.account.get()), 0);

    let _ = stop.send(());
    let _ = thread.join();
}

fn proc_mem_kib(field: &str) -> u64 {
    let Ok(text) = std::fs::read_to_string("/proc/self/status") else { return 0 };
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix(field) {
            if let Some(val) = rest.split_whitespace().next() {
                return val.parse().unwrap_or(0);
            }
        }
    }
    0
}

fn build_synthetic_year_db(name: &str, accounts_count: u64, total_plays: u64) -> (PathBuf, Vec<u64>, u64) {
    let root = std::env::temp_dir().join(format!("nexus-lb-bench-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("data")).unwrap();
    std::fs::create_dir_all(root.join("state")).unwrap();
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as u64;
    let (mut keeper, _) = Keeper::open(&root.join("state"), &root.join("data"), now)
        .unwrap_or_else(|e| panic!("{e}"));
    let mut accounts = Vec::new();
    for a in 0..accounts_count {
        let (_code, print) = nexus_music_server::accounts::setup::make_code(
            &nexus_music_server::accounts::setup::CodeKey::of(&keeper),
        )
        .unwrap();
        let email = format!("bench-{a}@example.org");
        let num = keeper
            .make_account(&email, "Bench User", a == 0, First::Code(&print, now + 600_000), now)
            .unwrap();
        accounts.push(num);
    }
    keeper.close();

    let db_path = root.join("data").join("nexus.db");
    let mut db = data::connect(
        &db_path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .unwrap();
    db.execute_batch("PRAGMA synchronous = OFF; PRAGMA journal_mode = WAL;").unwrap();

    // 2026-01-01 00:00:00 +10:00 == 2025-12-31T14:00:00Z
    let year_start_ms: u64 = 1_767_189_600_000;
    let year_span_ms: u64 = 365 * 86_400_000;
    let step_ms = year_span_ms / total_plays.max(1);

    let mut total_rows = 0u64;
    {
        let tx = db.transaction().unwrap();
        let mut ins = tx
            .prepare(
                "INSERT INTO listening_events(account, device, event_id, at_ms, is_start, line, raw_event, received_ms)
                 VALUES (?1, 1, ?2, ?3, ?4, ?5, ?6, ?7)",
            )
            .unwrap();
        let mut next_id = 1u64;
        for i in 0..total_plays {
            let acc = accounts[(i % accounts_count) as usize] as i64;
            let at = year_start_ms + i * step_ms;
            let start_id = eid(next_id);
            next_id += 1;
            let stop_id = eid(next_id);
            next_id += 1;
            let song_n = i % 1_500;
            let art_n = i % 250;
            let alb_n = i % 400;
            let pl_n = i % 30;
            let start_hex = start_id.to_hex();
            let stop_hex = stop_id.to_hex();

            let start_line = format!(
                r#"{{"id":"{start_hex}","at_ms":{at},"event":{{"kind":"start","song_id":"song-{song_n}","title":"Synthetic Track Number {song_n}","artist":"Synthetic Artist {art_n} feat. Guest {pl_n}","album":"Synthetic Album {alb_n}","genres":["Indie Folk","Acoustic"],"from":{{"kind":"playlist","id":"pl-{pl_n}"}},"began":"pressed_here","sound":"streamed","position_ms":0}},"sequence":{}}}"#,
                i * 4 + 1
            );
            let start_raw = format!(
                r#"{{"id":"{start_hex}","at_ms":{at},"sequence":{},"local":{{"offset_min":600,"zone":"Australia/Brisbane"}},"event":{{"kind":"start","song_id":"song-{song_n}","title":"Synthetic Track Number {song_n}","artist":"Synthetic Artist {art_n} feat. Guest {pl_n}","album":"Synthetic Album {alb_n}","genres":["Indie Folk","Acoustic"],"from":{{"kind":"playlist","id":"pl-{pl_n}","name":"Synthetic Playlist Label {pl_n}"}},"began":"pressed_here","sound":"streamed","position_ms":0,"artists":[{{"id":"art-{art_n}","name":"Synthetic Artist {art_n}","mbid":"11111111-2222-3333-4444-555555555555"}},{{"id":"guest-{pl_n}","name":"Guest {pl_n}","mbid":"22222222-3333-4444-5555-666666666666"}}],"album_artists":[{{"id":"art-{art_n}","name":"Synthetic Artist {art_n}","mbid":"11111111-2222-3333-4444-555555555555"}}],"album_id":"alb-{alb_n}","release_year":2024,"track_length_ms":210000,"track_number":3,"disc_number":1,"recording_mbid":"aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee","album_mbid":"99999999-8888-7777-6666-555555555555","car_connected":false,"offline_mode":false,"shuffle":true,"repeat":"off"}}}}"#,
                i * 4 + 1
            );
            ins.execute(params![acc, start_hex, at as i64, 1i64, start_line, start_raw, (at + 1000) as i64])
                .unwrap();
            total_rows += 1;

            let heard: u32 = if i % 10 == 0 { 15_000 } else { 180_000 };
            let why = if i % 10 == 0 { "next" } else { "finished" };
            let stop_at = at + u64::from(heard);
            let stop_line = format!(
                r#"{{"id":"{stop_hex}","at_ms":{stop_at},"event":{{"kind":"stop","start":"{start_hex}","position_ms":{heard},"duration_ms":210000,"heard_ms":{heard},"why":{{"kind":"{why}"}}}},"sequence":{}}}"#,
                i * 4 + 4
            );
            let stop_raw = format!(
                r#"{{"id":"{stop_hex}","at_ms":{stop_at},"sequence":{},"local":{{"offset_min":600,"zone":"Australia/Brisbane"}},"event":{{"kind":"stop","start":"{start_hex}","position_ms":{heard},"duration_ms":210000,"heard_ms":{heard},"why":{{"kind":"{why}"}}}}}}"#,
                i * 4 + 4
            );
            ins.execute(params![acc, stop_hex, stop_at as i64, 0i64, stop_line, stop_raw, (stop_at + 1000) as i64])
                .unwrap();
            total_rows += 1;

            if i % 4 == 0 {
                let pause_id = eid(next_id);
                next_id += 1;
                let resume_id = eid(next_id);
                next_id += 1;
                let pause_hex = pause_id.to_hex();
                let resume_hex = resume_id.to_hex();
                let p_at = at + 30_000;
                let r_at = at + 40_000;
                let p_line = format!(
                    r#"{{"id":"{pause_hex}","at_ms":{p_at},"event":{{"kind":"pause","start":"{start_hex}","position_ms":30000}},"sequence":{}}}"#,
                    i * 4 + 2
                );
                let r_line = format!(
                    r#"{{"id":"{resume_hex}","at_ms":{r_at},"event":{{"kind":"resume","start":"{start_hex}","position_ms":30000}},"sequence":{}}}"#,
                    i * 4 + 3
                );
                ins.execute(params![acc, pause_hex, p_at as i64, 0i64, p_line, p_line, (p_at + 1000) as i64])
                    .unwrap();
                ins.execute(params![acc, resume_hex, r_at as i64, 0i64, r_line, r_line, (r_at + 1000) as i64])
                    .unwrap();
                total_rows += 2;
            }
        }
        drop(ins);
        tx.commit().unwrap();
    }
    drop(db);
    (root, accounts, total_rows)
}

#[test]
#[ignore = "synthetic year performance and memory measurement (run explicitly in --release)"]
fn synthetic_year_size_fixture_benchmark() {
    for (label, accounts_count) in [("5-person-fixture (21,900 plays/account, 109,500 total)", 5u64), ("1-person-heavy (109,500 plays in one account)", 1u64)] {
        let t_build = Instant::now();
        let (root, accounts, total_rows) = build_synthetic_year_db(
            if accounts_count == 5 { "5acc" } else { "1acc" },
            accounts_count,
            109_500,
        );
        let db_path = root.join("data").join("nexus.db");
        let db_bytes = std::fs::metadata(&db_path).map(|m| m.len()).unwrap_or(0);
        println!(
            "\n=== {label} ===\nDB built in {:.2}s: {total_rows} rows, {:.1} MiB on disk",
            t_build.elapsed().as_secs_f64(),
            db_bytes as f64 / (1024.0 * 1024.0)
        );

        let periods: [(&str, Option<LocalDate>, Option<LocalDate>); 5] = [
            ("Today (1d)", LocalDate::from_ymd(2026, 12, 31), LocalDate::from_ymd(2026, 12, 31)),
            ("This week (7d)", LocalDate::from_ymd(2026, 12, 25), LocalDate::from_ymd(2026, 12, 31)),
            ("This month (31d)", LocalDate::from_ymd(2026, 12, 1), LocalDate::from_ymd(2026, 12, 31)),
            ("A year (365d)", LocalDate::from_ymd(2026, 1, 1), LocalDate::from_ymd(2026, 12, 31)),
            ("Everything", None, None),
        ];

        let target_account = accounts[0];
        for (name, from_date, through_date) in periods {
            let mut db = data::connect(
                &db_path,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )
            .unwrap();
            let rss_before = proc_mem_kib("VmRSS:");
            let t0 = Instant::now();
            let tx = db.transaction().unwrap();
            let res = nexus_music_server::events::lookback::read_db(
                &tx,
                target_account,
                Query { from_date, through_date, rule: CountRule::Heard30s, fallback_offset_min: 600 },
                Instant::now() + Duration::from_secs(60),
            )
            .unwrap();
            let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
            let rss_after = proc_mem_kib("VmRSS:");
            let hwm = proc_mem_kib("VmHWM:");
            let answer_bytes = serde_json::to_vec(&res).map(|v| v.len()).unwrap_or(0);
            println!(
                "  {name:<18} | starts={:<6} plays={:<6} | {:>8.1} ms | VmRSS {:>5.1}->{:>5.1} MiB | VmHWM {:>5.1} MiB | answer={:.1} KiB",
                res.starts,
                res.plays,
                elapsed_ms,
                rss_before as f64 / 1024.0,
                rss_after as f64 / 1024.0,
                hwm as f64 / 1024.0,
                answer_bytes as f64 / 1024.0,
            );
            drop(tx);
            drop(db);
        }
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[test]
#[ignore = "account-zone pass measurement on December-shaped period (run explicitly in --release)"]
fn account_zone_pass_december_switch_benchmark() {
    // Models an account with compact rows (no saved offset) on 2026-12-01..2026-12-06
    // plus a full year of recap Starts carrying saved offsets/zones, so reading
    // "This month" (2026-12-01..2026-12-31) triggers the account-zone fallback pass.
    for (label, plays_per_account) in [("21,900 starts (typical year)", 21_900u64), ("109,500 starts (5x heavy year)", 109_500u64)] {
        let root = std::env::temp_dir().join(format!("nexus-lb-zone-{}-{plays_per_account}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("data")).unwrap();
        std::fs::create_dir_all(root.join("state")).unwrap();
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as u64;
        let (mut keeper, _) = Keeper::open(&root.join("state"), &root.join("data"), now)
            .unwrap_or_else(|e| panic!("{e}"));
        let (_code, print) = nexus_music_server::accounts::setup::make_code(
            &nexus_music_server::accounts::setup::CodeKey::of(&keeper),
        )
        .unwrap();
        let acc = keeper
            .make_account("zone-bench@example.org", "Zone Bench", true, First::Code(&print, now + 600_000), now)
            .unwrap();
        keeper.close();

        let db_path = root.join("data").join("nexus.db");
        let mut db = data::connect(
            &db_path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .unwrap();
        db.execute_batch("PRAGMA synchronous = OFF; PRAGMA journal_mode = WAL;").unwrap();
        let tx = db.transaction().unwrap();
        {
            let mut ins = tx
                .prepare(
                    "INSERT INTO listening_events(account, device, event_id, at_ms, is_start, line, raw_event, received_ms)
                     VALUES (?1, 1, ?2, ?3, ?4, ?5, ?6, ?7)",
                )
                .unwrap();
            let year_start: u64 = 1_767_189_600_000; // 2026-01-01 00:00 +10:00
            let year_span: u64 = 365 * 86_400_000;
            let step = year_span / plays_per_account.max(1);
            let dec1_ms: u64 = 1_796_047_200_000; // 2026-12-01 00:00 +10:00
            let dec7_ms: u64 = 1_796_565_600_000; // 2026-12-07 00:00 +10:00
            for i in 0..plays_per_account {
                let at = year_start + i * step;
                let id_hex = eid(i + 1).to_hex();
                let start_line = format!(
                    r#"{{"id":"{id_hex}","at_ms":{at},"event":{{"kind":"start","song_id":"song-{}","title":"Track {}","artist":"Artist {}","album":"Album {}","genres":["Indie"],"from":{{"kind":"library"}},"began":"pressed_here","sound":"streamed","position_ms":0}},"sequence":{}}}"#,
                    i % 1000, i % 1000, i % 100, i % 100, i + 1
                );
                // Early December rows have compact JSON only (raw_event = NULL) -> forces account-zone pass.
                let raw: Option<String> = if (dec1_ms..dec7_ms).contains(&at) {
                    None
                } else {
                    Some(format!(
                        r#"{{"id":"{id_hex}","at_ms":{at},"sequence":{},"local":{{"offset_min":600,"zone":"Australia/Brisbane"}},"event":{{"kind":"start","song_id":"song-{}","title":"Track {}","artist":"Artist {}","album":"Album {}","genres":["Indie"],"from":{{"kind":"library"}},"began":"pressed_here","sound":"streamed","position_ms":0}}}}"#,
                        i + 1, i % 1000, i % 1000, i % 100, i % 100
                    ))
                };
                ins.execute(params![acc as i64, id_hex, at as i64, 1i64, start_line, raw, (at + 1000) as i64]).unwrap();
            }
        }
        tx.commit().unwrap();
        drop(db);

        let mut db = data::connect(&db_path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX).unwrap();
        let t0 = Instant::now();
        let tx = db.transaction().unwrap();
        let res = nexus_music_server::events::lookback::read_db(
            &tx,
            acc,
            Query {
                from_date: LocalDate::from_ymd(2026, 12, 1),
                through_date: LocalDate::from_ymd(2026, 12, 31),
                rule: CountRule::AllStarts,
                fallback_offset_min: 0,
            },
            Instant::now() + Duration::from_secs(60),
        )
        .unwrap();
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        println!(
            "ZONE-PASS {label:<32} | dec starts={:<5} | {:.1} ms",
            res.starts, elapsed_ms
        );
        drop(tx);
        drop(db);
        let _ = std::fs::remove_dir_all(&root);
    }
}
