//! S12 and S7 over the program's real HTTP listener. SQLite reads inspect committed
//! contents when a wire acknowledgement alone cannot prove the state.

#[path = "fixtures/loopback.rs"]
mod loopback;

use std::io::{BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Barrier, atomic::{AtomicU64, Ordering}};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use nexus_core::nexus::account::{
    self, Credential, DeleteListeningData, DeleteListeningDataTarget, DeviceId, DeviceKind,
    DeviceSecret, Email, GrantChange, GrantIssued, GrantRequest, ListDevices, Name, OneTimeCode,
    Password, Refusal, Reply, RequestHead, RequestId, Session, SignIn, SignedIn, SignedOut, Stamp,
};
use nexus_core::nexus::diag::{self, About, Report, Upload};
use nexus_core::nexus::events::{
    self, Batch, Began, EventId, Kind, Outcome, Placed, PlayedFrom, Record, Sound, Stopped,
};
use nexus_core::nexus::proto::{SPEAKS, Version};
use nexus_music_server::accounts::{
    admit::Admission, check::PasswordWorkers, desk::Desk, music::MusicSide, session::Accounts,
    setup::{CodeKey, SetUpCode, dummy_salt_key, make_code},
};
use nexus_music_server::music::MusicClient;
use nexus_music_server::serve::{self, Shell};
use nexus_music_server::settings::DATA_BUDGET_DEFAULT;
use nexus_music_server::probe;
use nexus_music_server::store::keeper::{First, Keeper};
use rusqlite::{Connection, params, types::FromSql};

const PROGRAM: &str = env!("CARGO_BIN_EXE_nexus-music-server");
const EMAIL: &str = "journal@example.org";
const OTHER: &str = "other@example.org";
const PASSWORD: &str = "a good password for journal tests";
const TITLE: &str = "Private song title from a test";
const BROWSER: &str = "Origin: https://nexus.example.org\r\nX-Nexus-Admin: 1\r\n";

// A parallel fixture's child can inherit the open lock files until exec,
// even after this fixture has closed its keeper. Let those launches finish
// before reopening the same store. New children cannot inherit closed files.
static LAUNCHES: std::sync::RwLock<()> = std::sync::RwLock::new(());

fn launch<T>(start: impl FnOnce() -> T) -> T {
    let _launch = LAUNCHES.read().unwrap();
    start()
}

fn before_reopen() {
    drop(LAUNCHES.write().unwrap());
}

struct Fixture {
    root: PathBuf,
    address: SocketAddr,
    _lease: Option<socket2::Socket>,
    child_listen: SocketAddr,
    child: Option<Child>,
    clock_server: Option<(tokio::sync::oneshot::Sender<()>, JoinHandle<()>)>,
    budget: Option<u64>,
    recap_allowance: Option<u64>,
    /// A2-CORE: the clock server says hello without the choice capability, as a server from
    /// before A2 does (its routes are this tree's).
    without_choices: bool,
}

impl Fixture {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("nexus-journals-{}-{name}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir(root.join("data")).unwrap();
        std::fs::create_dir(root.join("state")).unwrap();
        let (lease, address) = loopback::child();
        Self {
            root, address, _lease: Some(lease), child_listen: address,
            child: None, clock_server: None, budget: None, recap_allowance: None, without_choices: false,
        }
    }

    fn program(&self) -> Command {
        let mut cmd = Command::new(PROGRAM);
        cmd.env_clear()
            .env("NEXUS_MUSIC_SERVER", "http://navidrome:4533")
            .env("NEXUS_PROXY", "127.0.0.1")
            .env("NEXUS_LISTEN", self.child_listen.to_string())
            .env("NEXUS_DATA", self.root.join("data"))
            .env("NEXUS_STATE", self.root.join("state"))
            .env("NEXUS_PUBLIC_ORIGIN", "https://nexus.example.org");
        if let Some(budget) = self.budget {
            cmd.env("NEXUS_DATA_BUDGET", budget.to_string()).env("NEXUS_RECAP_ALLOWANCE", "1MB");
        }
        if let Some(allowance) = self.recap_allowance {
            cmd.env("NEXUS_RECAP_ALLOWANCE", allowance.to_string());
        }
        cmd
    }

    fn set_up(&self) -> OneTimeCode {
        let out = launch(|| self.program().args(["set-up", EMAIL, "Journal owner"]).output()).unwrap();
        assert!(out.status.success(), "set-up failed");
        let out = String::from_utf8(out.stdout).unwrap();
        let (_, code) = out.split_once("one-time code ").unwrap();
        OneTimeCode::typed(&code[..13]).unwrap()
    }

    fn other(&self) -> OneTimeCode {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as u64;
        let (mut keeper, _) = Keeper::open(&self.root.join("state"), &self.root.join("data"), now)
            .unwrap_or_else(|e| panic!("{e}"));
        let (code, print) = make_code(&CodeKey::of(&keeper)).unwrap();
        keeper.make_account(OTHER, "Other owner", false, First::Code(&print, now + 600_000), now).unwrap();
        keeper.close();
        code
    }

    fn start(&mut self) {
        before_reopen();
        self.address = self.child_listen;
        self.child = Some(launch(|| self.program().stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()).unwrap());
        self.wait_until_ready();
    }

    // The production router and loopback listener with a clock the test can
    // advance. Report acceptance is exercised over HTTP through the real Desk.
    fn start_with_clock(&mut self) -> Arc<AtomicU64> {
        // Let the real listener choose. Only the already launched S22 child
        // below has to listen on an address known in advance by its parent.
        self.start_clock_on(([127, 0, 0, 1], 0).into())
    }

    fn start_clock_on(&mut self, on: SocketAddr) -> Arc<AtomicU64> {
        before_reopen();
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as u64;
        // Start past the store's restart allowance so exact gap assertions
        // measure the injected clock from the first receipt.
        let now = now + 2 * nexus_core::nexus::kept::CLOCK_MARK_INTERVAL_MS;
        let clock = Arc::new(AtomicU64::new(now));
        let clock_for_server = clock.clone();
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let (ready, bound) = std::sync::mpsc::channel();
        let root = self.root.clone();
        let without_choices = self.without_choices;
        let thread = std::thread::spawn(move || {
            let (mut keeper, _) = Keeper::open(&root.join("state"), &root.join("data"), now)
                .unwrap_or_else(|why| panic!("{why}"));
            let backend = keeper.backend();
            let clock: nexus_music_server::accounts::session::Clock =
                Arc::new(move || clock_for_server.load(Ordering::SeqCst));
            let accounts = Arc::new(Accounts {
                workers: PasswordWorkers::new(dummy_salt_key(&keeper)).unwrap(),
                set_up_code: SetUpCode::at_start(keeper.set_up(), now).0,
                admission: Arc::new(Admission::open(&mut keeper, clock.clone()).unwrap()),
                desk: Desk::open(keeper, clock.clone()).unwrap(),
                clock,
                backend,
                music: MusicSide::new(MusicClient::from_this_machine().0, "http://navidrome:4533".into()),
                lidarr: None,
            });
            tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap().block_on(async {
                let listener = serve::listen(on).unwrap();
                let address = listener.local_addr().unwrap();
                let mut hello = nexus_music_server::hello(backend);
                if without_choices {
                    let has: Vec<&str> = hello.has().iter().map(String::as_str)
                        .filter(|name| *name != nexus_core::nexus::events::recap::CHOICE_CAPABILITY).collect();
                    hello = nexus_core::nexus::proto::Hello::new(nexus_music_server::version(), backend, SPEAKS, &has).unwrap();
                }
                let shell = Shell::backend(
                    std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), &hello, accounts,
                    Some("https://nexus.example.org"), DATA_BUDGET_DEFAULT,
                );
                let serving = tokio::spawn(serve::serve(listener, shell, false));
                let _ = ready.send(address);
                let _ = stopped.await;
                serving.abort();
                let _ = serving.await;
            });
        });
        self.clock_server = Some((stop, thread));
        self.address = bound.recv_timeout(Duration::from_secs(10)).expect("the clock server did not bind");
        clock
    }

    fn wait_until_ready(&self) {
        let start = Instant::now();
        loop {
            if TcpStream::connect(self.address).is_ok() {
                break;
            }
            assert!(start.elapsed() < Duration::from_secs(10), "the server never listened");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn stop(&mut self) -> String {
        // Always join or reap. A second panic in Drop would abort the binary
        // and hide the original assertion and every test still to run.
        if let Some((stop, thread)) = self.clock_server.take() {
            let _ = stop.send(());
            if let Err(failure) = thread.join() && !std::thread::panicking() {
                std::panic::resume_unwind(failure);
            }
        }
        let Some(mut child) = self.child.take() else { return String::new() };
        let _ = child.kill();
        let output = child.wait_with_output();
        if std::thread::panicking() { return String::new(); }
        let output = output.unwrap();
        [output.stdout, output.stderr].into_iter().map(|bytes| String::from_utf8(bytes).unwrap()).collect()
    }

    fn db(&self) -> Connection {
        Connection::open(self.root.join("data/nexus.db")).unwrap()
    }

    fn request(&self, path: &str, session: Option<&Session>, headers: &str, length: usize) -> TcpStream {
        let mut socket = TcpStream::connect(self.address).unwrap();
        socket.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
        write!(socket, "POST {path} HTTP/1.1\r\nHost: nexus\r\nX-Nexus-Scheme: https\r\nContent-Type: application/json\r\nContent-Length: {length}\r\n").unwrap();
        if let Some(session) = session {
            write!(socket, "Authorization: {}\r\n", session.authorization().as_str()).unwrap();
        }
        write!(socket, "{headers}Connection: close\r\n\r\n").unwrap();
        socket
    }

    fn post(&self, path: &str, who: Option<&SignedIn>, body: &[u8]) -> (u16, Vec<u8>) {
        self.post_with(path, who, "", body)
    }

    fn post_with(&self, path: &str, who: Option<&SignedIn>, headers: &str, body: &[u8]) -> (u16, Vec<u8>) {
        let mut socket = self.request(path, who.map(|who| &who.session), headers, body.len());
        socket.write_all(body).unwrap();
        response(socket)
    }

    fn sign_in(&self, credential: Credential, device: u8) -> (SignedIn, Stamp) {
        self.sign_in_with(credential, device, "")
    }

    fn sign_in_with(&self, credential: Credential, device: u8, headers: &str) -> (SignedIn, Stamp) {
        let request = account::encode(&SignIn {
            credential,
            device_secret: DeviceSecret::from_bytes([device; 32]),
            device_name: Name::new("Local device name").unwrap(),
            device_kind: DeviceKind::Pc,
            app_version: Version::parse("0.41.0").unwrap(),
            speaks: SPEAKS,
            restore: None,
        }).unwrap();
        let (status, body) = self.post_with(account::SIGN_IN, None, headers, request.bytes());
        match account::read_reply::<SignedIn>(status, &body).unwrap() {
            Reply::Done { result, receipt } => (result, receipt.stamp),
            refusal => panic!("sign-in refused: {refusal:?}"),
        }
    }

    fn stats(&self, who: &SignedIn, stamp: &Stamp, after: Option<DeviceId>) -> Vec<u8> {
        let (status, body) = self.post(nexus_music_server::events::STATS_PATH, Some(who), page(stamp, after).bytes());
        assert_eq!(status, 200);
        body
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.stop();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn response(socket: TcpStream) -> (u16, Vec<u8>) {
    let mut from = BufReader::new(socket);
    let head = probe::read_head(&mut from).unwrap().expect("an HTTP answer");
    let mut bytes = Vec::new();
    probe::body(&head, from).unwrap().read_to_end(&mut bytes).unwrap();
    (head.status, bytes)
}

fn with_code(code: OneTimeCode) -> Credential {
    Credential::Code { code, new_password: Password::new(PASSWORD).unwrap() }
}

fn with_password() -> Credential {
    Credential::Password { email: Email::new(EMAIL).unwrap(), password: Password::presented(PASSWORD).unwrap() }
}

fn head(stamp: &Stamp) -> RequestHead {
    RequestHead { speaks: SPEAKS, restore: stamp.restore }
}

fn page(stamp: &Stamp, after: Option<DeviceId>) -> account::WireBody {
    account::encode(&ListDevices { head: head(stamp), after }).unwrap()
}

fn json<T: FromSql>(body: &[u8], path: &str) -> T {
    let body = std::str::from_utf8(body).unwrap();
    Connection::open_in_memory().unwrap().query_row(
        "SELECT json_extract(?1, ?2)", params![body, path], |row| row.get(0)
    ).unwrap()
}

fn id(n: u64) -> EventId {
    let mut bytes = [0; 16];
    bytes[8..].copy_from_slice(&n.to_be_bytes());
    EventId::from_bytes(bytes)
}

fn start(n: u64, at: u64, pos: u32) -> Placed {
    Record::new(id(n), at, Kind::Start {
        genres: Vec::new(),
        song_id: format!("test-{n}"),
        title: TITLE.into(),
        artist: "A private artist".into(),
        album: "A private album".into(),
        from: PlayedFrom::Album { id: "a1".into() },
        began: Began::PressedHere,
        sound: Sound::Streamed,
        position_ms: pos,
    }).unwrap().place(n).unwrap()
}

fn batch(stamp: &Stamp, rows: &[Placed]) -> Batch {
    Batch::prefix(head(stamp), stamp.life, rows, events::BATCH_BYTES).unwrap()
}

fn send(fixture: &Fixture, who: &SignedIn, batch: &Batch) -> (u16, Vec<u8>) {
    fixture.post(events::SEND_PATH, Some(who), batch.write().unwrap().bytes())
}

fn assert_outcomes(reply: (u16, Vec<u8>), batch: &Batch, expected: &[Outcome]) {
    let (status, body) = reply;
    assert_eq!(status, 200);
    let Reply::Done { result, receipt: _ } = events::read_reply(status, &body, batch).unwrap() else {
        panic!("event batch not done");
    };
    assert_eq!(result.answers().iter().map(|item| item.outcome).collect::<Vec<_>>(), expected);
}

fn count(fixture: &Fixture, table: &str) -> i64 {
    fixture.db().query_row(&format!("SELECT count(*) FROM {table}"), [], |row| row.get(0)).unwrap()
}

#[test]
fn retries_keep_one_copy_and_a_bad_event_does_not_stop_good_events() {
    let mut fixture = Fixture::new("retry");
    let code = fixture.set_up();
    fixture.start();
    let (who, stamp) = fixture.sign_in(with_code(code), 1);
    let batch = batch(&stamp, &[start(1, 100, 0), start(2, 200, 1), start(3, 300, 0)]);
    let written = batch.write().unwrap();
    let mixed = std::str::from_utf8(written.bytes()).unwrap().replace("\"position_ms\":1", "\"position_ms\":-1");
    assert_ne!(mixed.as_bytes(), written.bytes());
    let first = fixture.post(events::SEND_PATH, Some(&who), mixed.as_bytes());
    let retry = fixture.post(events::SEND_PATH, Some(&who), mixed.as_bytes());
    assert_eq!(first, retry);
    assert_outcomes(first, &batch, &[Outcome::Taken, Outcome::Refused, Outcome::Taken]);
    assert_eq!(count(&fixture, "listening_events"), 2);
    let (other_device, _) = fixture.sign_in(with_password(), 2);
    assert_outcomes(send(&fixture, &other_device, &batch), &batch, &[Outcome::Refused, Outcome::Taken, Outcome::Refused]);
    assert_eq!(count(&fixture, "listening_events"), 3);
    let log = fixture.stop();
    assert!(!log.contains(TITLE));
    assert!(!log.contains("A private artist"));
    assert!(!log.contains("A private album"));
}

#[test]
fn older_clients_events_are_cleaned_without_losing_the_plays() {
    let mut fixture = Fixture::new("clean-upload");
    let code = fixture.set_up();
    fixture.start_with_clock();
    let (who, stamp) = fixture.sign_in(with_code(code), 1);
    let search = Record::new(id(2), 2, Kind::Search {
        words: "search".into(), found: 3, where_: events::SearchedIn::Library,
    }).unwrap().place(2).unwrap();
    let sent = batch(&stamp, &[start(1, 1, 0), search]);
    let mut value: serde_json::Value = serde_json::from_slice(sent.write().unwrap().bytes()).unwrap();
    let play = &mut value["events"][0]["event"];
    play["title"] = serde_json::json!("שיר\u{202e} לשלום");
    play["artist"] = serde_json::json!("فنا\u{061c}ن\u{7f}\u{0085}");
    play["album"] = serde_json::json!("A \u{2028}\u{2029}  B\n\u{2069}");
    play["from"] = serde_json::json!({"kind":"search", "words":"\u{2066}\u{2029}"});
    value["events"][1]["event"]["words"] = serde_json::json!("تملي\u{2028}  معاك\u{200f}");
    let raw = serde_json::to_vec(&value).unwrap();
    assert_outcomes(fixture.post(events::SEND_PATH, Some(&who), &raw), &sent, &[Outcome::Taken; 2]);

    let stored = |n| fixture.db().query_row(
        "SELECT line FROM listening_events WHERE event_id = ?1",
        [id(n).to_hex()], |row| row.get::<_, String>(0),
    ).unwrap();
    let play = stored(1);
    assert_eq!(json::<String>(play.as_bytes(), "$.event.title"), "שיר לשלום");
    assert_eq!(json::<String>(play.as_bytes(), "$.event.artist"), "فنان");
    assert_eq!(json::<String>(play.as_bytes(), "$.event.album"), "A B");
    assert_eq!(json::<String>(play.as_bytes(), "$.event.from.words"), "");
    assert_eq!(json::<String>(stored(2).as_bytes(), "$.event.words"), "تملي معاك");
    assert_eq!(json::<i64>(&fixture.stats(&who, &stamp, None), "$.done.result.starts"), 1);
}

#[test]
fn live_stats_refresh_the_revision_for_a_kept_sessions_delete_grant() {
    let mut fixture = Fixture::new("stats-revision");
    let code = fixture.set_up();
    fixture.start();
    let (who, stamp) = fixture.sign_in(with_code(code), 1);
    let revision = || {
        let body = fixture.stats(&who, &stamp, None);
        match events::read_stats_reply(200, &body).unwrap() {
            Reply::Done { result, .. } => result.account_revision.unwrap(),
            _ => panic!("stats refused"),
        }
    };
    let before = revision();
    let password = "winter-harbour-fixture-thirty";
    let change = account::encode(&account::ChangePassword {
        head: head(&stamp),
        request_id: RequestId::new(11).unwrap(),
        current_password: Password::presented(PASSWORD).unwrap(),
        new_password: Password::presented(password).unwrap(),
    }).unwrap();
    assert_eq!(fixture.post(account::CHANGE_PASSWORD, Some(&who), change.bytes()).0, 200);
    let current = revision();
    assert!(current > before);

    let grant = |target_revision| {
        let request = account::encode(&GrantRequest {
            head: head(&stamp),
            password: Password::presented(password).unwrap(),
            change: GrantChange::DeleteListeningData {
                account: who.person.id,
                target_revision,
                request_id: RequestId::new(12).unwrap(),
            },
        }).unwrap();
        fixture.post(account::GRANT, Some(&who), request.bytes()).0
    };
    assert_eq!(grant(before), 403);
    assert_eq!(grant(current), 200);
}

fn overview(fixture: &Fixture, who: &SignedIn, stamp: &Stamp, from_ms: u64, before_ms: u64) -> (events::stats::Overview, Stamp) {
    let ask = account::encode(&events::stats::Request {
        head: head(stamp), span: events::stats::Span { from_ms, before_ms },
    }).unwrap();
    let (status, body) = fixture.post(events::stats::PATH, Some(who), ask.bytes());
    let Reply::Done { result, receipt } = events::stats::read_reply(status, &body).expect("well-formed overview") else {
        panic!("overview refused: {status}");
    };
    (result, receipt.stamp)
}

fn heard_across_restarts(name: &str, first_run: Option<u32>, final_run: u32, expected: u64) {
    let mut fixture = Fixture::new(name);
    let code = fixture.set_up();
    fixture.start();
    let (who, stamp) = fixture.sign_in(with_code(code), 1);
    let stop = |sequence, why, heard_ms| Record::new(id(sequence), 500 + sequence, Kind::Stop {
        start: id(1), position_ms: Some(1_000), duration_ms: Some(events::PLAY_MAX_MS),
        heard_ms, why,
    }).unwrap().place(sequence).unwrap();
    let rows = [
        start(1, 100, 0),
        stop(2, Stopped::Unknown, first_run),
        Record::new(id(3), 600, Kind::Resume { start: id(1), position_ms: 1_000 }).unwrap().place(3).unwrap(),
        stop(4, Stopped::Finished, Some(final_run)),
    ];
    let in_flight = batch(&stamp, &rows);
    assert_outcomes(send(&fixture, &who, &in_flight), &in_flight, &[Outcome::Taken; 4]);
    let (stats, _) = overview(&fixture, &who, &stamp, 100, 300);
    assert_eq!(stats.starts, 1);
    assert_eq!(stats.heard_ms, expected);
}

#[test]
fn overview_adds_the_heard_time_from_before_desktop_quit_and_after_resume() {
    heard_across_restarts("overview-desktop-quit", Some(48_000), 35_000, 83_000);
}

#[test]
fn overview_counts_the_known_android_run_after_a_recovery_stop_without_time() {
    heard_across_restarts("overview-android-recovery", None, 27_000, 27_000);
}

#[test]
fn overview_caps_one_play_at_the_wire_duration_limit() {
    heard_across_restarts("overview-heard-limit", Some(events::PLAY_MAX_MS), 70_000, u64::from(events::PLAY_MAX_MS));
}

#[test]
fn overview_reads_two_devices_and_only_the_sessions_account() {
    let mut fixture = Fixture::new("overview-account");
    let code = fixture.set_up();
    let other_code = fixture.other();
    fixture.start();
    let (first, stamp) = fixture.sign_in(with_code(code), 1);
    let (second, second_stamp) = fixture.sign_in(with_password(), 2);
    let (other, other_stamp) = fixture.sign_in(with_code(other_code), 3);
    let (page, page_stamp) = fixture.sign_in_with(with_password(), 4, BROWSER);
    let stop = |n, playing, heard_ms| Record::new(id(n), 500, Kind::Stop {
        start: id(playing), position_ms: Some(heard_ms), duration_ms: Some(90_000),
        heard_ms: Some(heard_ms), why: Stopped::Next,
    }).unwrap().place(n).unwrap();
    let playlist_start = Record::new(id(2), 200, Kind::Start {
        genres: vec![" Art  Rock ".into(), "Post-Rock".into(), "Art Rock".into()],
        song_id: "test-1".into(), title: "Same song via a playlist".into(), artist: "A private artist".into(),
        album: "A private album".into(), from: PlayedFrom::Playlist { id: "playlist-1".into() },
        began: Began::PressedHere, sound: Sound::KeptCopy, position_ms: 0,
    }).unwrap().place(2).unwrap();
    for (who, stamp, rows) in [
        (&first, &stamp, vec![start(1, 100, 0), stop(4, 1, 45_000)]),
        (&second, &second_stamp, vec![playlist_start, start(3, 300, 0), stop(5, 2, 21_000), stop(6, 1, 90_000)]),
        (&other, &other_stamp, vec![start(1, 100, 0), stop(8, 1, 90_000)]),
    ] {
        let in_flight = batch(stamp, &rows);
        assert_outcomes(send(&fixture, who, &in_flight), &in_flight, &vec![Outcome::Taken; rows.len()]);
    }
    let (stats, receipt) = overview(&fixture, &first, &stamp, 100, 300);
    assert_eq!(receipt.account, first.person.id);
    assert_eq!(stats.starts, 2, "a start on the exclusive upper edge is outside the period");
    assert_eq!(stats.unique_songs, 1, "the same song ID on both devices is one distinct song");
    assert_eq!(stats.heard_ms, 66_000, "stops after the period count, but only with the original start's device");
    assert_eq!(stats.songs[0].name, "Same song via a playlist");
    assert_eq!(stats.playlists[0].key, "playlist-1");
    assert_eq!(stats.genres.iter().map(|rank| (rank.name.as_str(), rank.starts)).collect::<Vec<_>>(),
        [("Art Rock", 1), ("Post-Rock", 1)]);
    assert!(overview(&fixture, &first, &stamp, 0, 200).0.genres.is_empty());
    assert!(overview(&fixture, &other, &other_stamp, 0, 1_000).0.genres.is_empty());
    assert_eq!(stats.first_ms, Some(100));
    assert_eq!(overview(&fixture, &second, &second_stamp, 100, 300).0, stats);
    assert_eq!(overview(&fixture, &other, &other_stamp, 100, 300).0.starts, 1);
    let ask = account::encode(&events::stats::Request {
        head: head(&page_stamp), span: events::stats::Span { from_ms: 0, before_ms: 1_000 },
    }).unwrap();
    assert_eq!(fixture.post(events::stats::PATH, None, ask.bytes()).0, 401);
    assert_eq!(fixture.post_with(events::stats::PATH, Some(&page), BROWSER, ask.bytes()).0, 403);
    assert_eq!(fixture.post(events::stats::PATH, Some(&first), br#"{
        "head":{"speaks":[1,1],"restore":0},"span":{"from_ms":10,"before_ms":10}
    }"#).0, 400);

    let latest = fixture.stats(&first, &stamp, None);
    assert_eq!(json::<String>(&latest, "$.done.result.recent[1].event.event.genres[0]"), "Art Rock");
    let Reply::Done { result, receipt } = events::read_stats_reply(200, &latest).unwrap() else {
        panic!("stats refused");
    };
    let erase = events::HistoryDeletion::new(head(&stamp), &receipt.stamp, &result, RequestId::new(128).unwrap()).unwrap();
    let grant = erase.grant(Password::presented(PASSWORD).unwrap()).unwrap();
    let (status, body) = fixture.post(account::GRANT, Some(&first), grant.bytes());
    let change = erase.spend(status, &body).unwrap();
    let (status, body) = fixture.post(account::DELETE_LISTENING_DATA, Some(&first), change.bytes());
    assert_eq!(erase.confirmed_life(status, &body).unwrap(), stamp.life + 1);
    let (empty, after) = overview(&fixture, &second, &second_stamp, 0, 1_000);
    assert_eq!(after.life, stamp.life + 1);
    assert_eq!(empty, events::stats::Overview::default());
    assert_eq!(overview(&fixture, &other, &other_stamp, 0, 1_000).0.starts, 1);
}

#[test]
fn a_password_grant_erases_only_its_owners_history_and_fences_old_life() {
    let mut fixture = Fixture::new("life");
    let code = fixture.set_up();
    let other_code = fixture.other();
    fixture.start();
    let (who, stamp) = fixture.sign_in(with_code(code), 1);
    let (other, other_stamp) = fixture.sign_in(with_code(other_code), 2);
    let old = batch(&stamp, &[start(1, 100, 0)]);
    assert_outcomes(send(&fixture, &who, &old), &old, &[Outcome::Taken]);
    assert_eq!(json::<i64>(&fixture.stats(&other, &other_stamp, None), "$.done.result.starts"), 0);
    let body = fixture.stats(&who, &stamp, None);
    let Reply::Done { result, receipt } = events::read_stats_reply(200, &body).unwrap() else {
        panic!("stats refused");
    };
    assert_eq!(receipt.stamp.account, who.person.id);
    assert_eq!(result.starts, 1);
    let revision = result.account_revision.unwrap();
    assert_eq!(revision, who.person.revision);
    let id = RequestId::new(19).unwrap();
    let grant = account::encode(&GrantRequest {
        head: head(&stamp),
        password: Password::presented(PASSWORD).unwrap(),
        change: GrantChange::DeleteListeningData {
            account: who.person.id,
            target_revision: revision,
            request_id: id,
        },
    }).unwrap();
    assert_eq!(fixture.post(account::GRANT, Some(&other), grant.bytes()).0, 403);
    let (status, body) = fixture.post(account::GRANT, Some(&who), grant.bytes());
    let Reply::Done { result: GrantIssued { grant }, .. } = account::read_reply::<GrantIssued>(status, &body).unwrap() else {
        panic!("grant refused");
    };
    let delete = account::encode(&DeleteListeningData {
        head: head(&stamp),
        request_id: id,
        change: DeleteListeningDataTarget { account: who.person.id, target_revision: revision },
        grant,
    }).unwrap();
    assert_eq!(fixture.post(account::DELETE_LISTENING_DATA, Some(&other), delete.bytes()).0, 403);
    assert_eq!(count(&fixture, "listening_events"), 1);
    let racing = batch(&stamp, &[start(2, 200, 0)]);
    let barrier = Barrier::new(2);
    let (status, body) = std::thread::scope(|scope| {
        let racing = scope.spawn(|| {
            barrier.wait();
            let (status, body) = send(&fixture, &who, &racing);
            match events::read_reply(status, &body, &racing) {
                Ok(Reply::Done { result, .. }) => assert_eq!(result.outcome(racing.events()[0].record().id()), Outcome::Taken),
                Err(events::Wrong::LifeMoved { life }) => assert_eq!(life, stamp.life + 1),
                _ => panic!("racing batch did not finish"),
            }
        });
        barrier.wait();
        let reply = fixture.post(events::DELETE_PATH, Some(&who), delete.bytes());
        racing.join().unwrap();
        reply
    });
    let Reply::Done { receipt, .. } = account::read_reply::<SignedOut>(status, &body).unwrap()
        else { panic!("deletion refused") };
    assert_eq!(receipt.stamp.life, stamp.life + 1);
    assert_eq!(count(&fixture, "listening_events"), 0);
    assert_eq!(overview(&fixture, &who, &stamp, 0, 1_000).0, events::stats::Overview::default());
    assert_eq!(fixture.post(account::DELETE_LISTENING_DATA, Some(&who), delete.bytes()).0, 403);
    let (status, body) = send(&fixture, &who, &old);
    let Reply::Done { result, .. } = account::read_reply::<events::BatchAnswer>(status, &body).unwrap()
        else { panic!("stale batch did not carry the new receipt") };
    assert!(result.answers().is_empty());
    assert_eq!(events::read_reply(status, &body, &old), Err(events::Wrong::LifeMoved { life: receipt.stamp.life }));
    assert_eq!(count(&fixture, "listening_events"), 0);
    let new = batch(&receipt.stamp, &[start(1, 300, 0)]);
    assert_outcomes(send(&fixture, &who, &new), &new, &[Outcome::Taken]);
    assert_eq!(count(&fixture, "listening_events"), 1);
}

#[test]
fn length_is_refused_from_the_head_and_a_slow_body_does_not_hold_the_writer() {
    let mut fixture = Fixture::new("bounds");
    let code = fixture.set_up();
    fixture.start();
    let (who, stamp) = fixture.sign_in(with_code(code), 1);
    for (path, limit) in [(events::SEND_PATH, events::BATCH_BYTES), (diag::SEND_PATH, diag::CALL_BYTES)] {
        let socket = fixture.request(path, Some(&who.session), "", limit + 1);
        // Deliberately send none of the declared body.
        assert_eq!(response(socket).0, 413);
    }
    let slow = fixture.request(events::SEND_PATH, Some(&who.session), "", events::BATCH_BYTES);
    let _ = fixture.sign_in(with_password(), 2);
    drop(slow);

    let rows = (1..=events::BATCH_EVENTS as u64).map(|n| start(n, n, 0)).collect::<Vec<_>>();
    let full = batch(&stamp, &rows);
    let bytes = full.write().unwrap();
    let prefix = std::str::from_utf8(bytes.bytes()).unwrap().strip_suffix("]}").unwrap();
    let extra = String::from_utf8(start(501, 501, 0).line().unwrap()).unwrap();
    let oversized = format!("{prefix},{}]}}", extra.trim_end());
    assert!(oversized.len() < events::BATCH_BYTES);
    let (status, body) = fixture.post(events::SEND_PATH, Some(&who), oversized.as_bytes());
    assert_eq!(account::read_reply::<SignedOut>(status, &body).unwrap(), Reply::Refused(Refusal::Malformed));
    assert_outcomes(send(&fixture, &who, &full), &full, &vec![Outcome::Taken; events::BATCH_EVENTS]);
    let first = fixture.stats(&who, &stamp, None);
    assert_eq!(json::<i64>(&first, "$.done.result.starts"), 500);
    assert_eq!(json::<i64>(&first, "$.done.result.recent[0].event.sequence"), 500);
    let next = DeviceId::new(json::<i64>(&first, "$.done.result.next") as u64);
    let second = fixture.stats(&who, &stamp, next);
    assert_eq!(json::<i64>(&second, "$.done.result.recent[0].event.sequence"), 450);
}

#[test]
fn batch_places_belong_to_live_accounts() {
    let mut fixture = Fixture::new("batch-admission");
    let code = fixture.set_up();
    let other_code = fixture.other();
    fixture.start();
    let (who, stamp) = fixture.sign_in(with_code(code), 1);
    let (other, other_stamp) = fixture.sign_in(with_code(other_code), 2);
    let fake = Session::from_bytes([99; 32]);
    let forged = b"{";
    let mut socket = fixture.request(events::SEND_PATH, Some(&fake), "", forged.len());
    socket.write_all(forged).unwrap();
    // Session admission precedes JSON parsing and does not claim a batch place.
    assert_eq!(response(socket).0, 401);

    let rows = (1..=500).map(|n| start(n, n, 0)).collect::<Vec<_>>();
    let first = batch(&stamp, &rows);
    let second = batch(&other_stamp, &rows);
    let written = first.write().unwrap();
    let body = written.bytes();
    let stale = Batch::prefix(
        RequestHead { restore: stamp.restore + 1, ..head(&stamp) },
        stamp.life, &rows, events::BATCH_BYTES,
    ).unwrap().write().unwrap();
    // A stale restore number is told "data put back" (a real session: on data never put back,
    // a session the data does not have is "no one", refused before its body by the common
    // check; on data put back, it is judged from its body: `admit::Shown::Unproven`).
    let mut socket = fixture.request(events::SEND_PATH, Some(&who.session), "", stale.bytes().len());
    socket.write_all(stale.bytes()).unwrap();
    let (status, stale_reply) = response(socket);
    assert_eq!(account::read_reply::<SignedOut>(status, &stale_reply).unwrap(),
        Reply::Refused(Refusal::NotSignedIn(account::NotSignedIn::DataPutBack)));

    let barrier = Barrier::new(10);
    std::thread::scope(|scope| {
        let first_send = scope.spawn(|| {
            barrier.wait();
            assert_outcomes(send(&fixture, &who, &first), &first, &vec![Outcome::Taken; 500]);
        });
        let second_send = scope.spawn(|| {
            barrier.wait();
            assert_outcomes(send(&fixture, &other, &second), &second, &vec![Outcome::Taken; 500]);
        });
        for _ in 0..8 {
            scope.spawn(|| {
                barrier.wait();
                let mut socket = fixture.request(events::SEND_PATH, Some(&fake), "", body.len());
                socket.write_all(body).unwrap();
                assert_eq!(response(socket).0, 401);
            });
        }
        first_send.join().unwrap();
        second_send.join().unwrap();
    });
    assert_eq!(count(&fixture, "listening_events"), 1_000);
}

fn report(count: u64, populated: bool) -> Report {
    let mut record = diag::Record::default();
    if populated {
        for index in 0..diag::MAX_ENTRIES as u64 {
            let line = diag::Line::DownloadJobStopped(index as u8);
            record.note(1_767_225_600_000 + index * 1_000, line);
        }
        assert_eq!(record.entries().len(), diag::MAX_ENTRIES);
    }
    Report {
        about: About {
            version: Version::parse("0.41.0").unwrap(),
            os: Version::parse("10.0.0").unwrap(),
            device: if populated { DeviceKind::Phone } else { DeviceKind::Pc },
            signed_in: true,
            https: true,
            offline: false,
            local_permission: None,
            android_auto: None,
            loss: events::LossCounts { refused: count, ..Default::default() },
            pc: None,
        },
        record,
    }
}

fn upload(fixture: &Fixture, who: &SignedIn, stamp: &Stamp, n: u64, report: &Report) -> (u16, Vec<u8>) {
    let body = Upload::new(head(stamp), RequestId::new(n).unwrap(), report).unwrap().write().unwrap();
    let (status, response) = fixture.post(diag::SEND_PATH, Some(who), body.bytes());
    assert!(matches!(diag::read_reply(status, &response).unwrap(), Reply::Done { .. }));
    (status, response)
}

#[test]
fn diagnostics_cooldown_spares_the_writer_and_allows_known_device_sign_in() {
    let mut fixture = Fixture::new("report-admission");
    let code = fixture.set_up();
    let clock = fixture.start_with_clock();
    let (who, stamp) = fixture.sign_in(with_code(code), 1);
    let (other_device, other_stamp) = fixture.sign_in(with_password(), 2);
    upload(&fixture, &who, &stamp, 1, &report(1, true));
    // The cooldown is per device, including for devices on the same account.
    upload(&fixture, &other_device, &other_stamp, 1, &report(1, true));
    let next = Upload::new(head(&stamp), RequestId::new(2).unwrap(), &report(2, true)).unwrap().write().unwrap();
    let changes = || fixture.db().query_row("SELECT changes FROM meta", [], |row| row.get::<_, i64>(0)).unwrap();
    let before = changes();
    let (status, body) = fixture.post(diag::SEND_PATH, Some(&who), next.bytes());
    assert!(matches!(diag::read_reply(status, &body).unwrap(), Reply::Refused(Refusal::Busy { .. })));
    let head_end = next.bytes().iter().position(|&byte| byte == b'}').unwrap();
    let (status, _) = fixture.post(diag::SEND_PATH, Some(&who), &next.bytes()[..=head_end]);
    assert_eq!(status, 429, "a cooling device is refused before report parsing");
    assert_eq!(changes(), before);

    let barrier = Barrier::new(13);
    std::thread::scope(|scope| {
        let sign_in = scope.spawn(|| {
            barrier.wait();
            fixture.sign_in(with_password(), 2)
        });
        for _ in 0..12 {
            scope.spawn(|| {
                barrier.wait();
                let (status, body) = fixture.post(diag::SEND_PATH, Some(&who), next.bytes());
                assert!(matches!(diag::read_reply(status, &body).unwrap(), Reply::Refused(Refusal::Busy { .. })));
            });
        }
        sign_in.join().unwrap();
    });
    assert_eq!(count(&fixture, "diagnostic_reports"), 2);

    clock.fetch_add(diag::MIN_GAP_MS - 1, Ordering::SeqCst);
    let (status, body) = fixture.post(diag::SEND_PATH, Some(&who), next.bytes());
    assert_eq!(diag::read_reply(status, &body).unwrap(), Reply::Refused(Refusal::Busy {
        retry_after_seconds: account::Wait::new(1),
    }));
    clock.fetch_add(1, Ordering::SeqCst);
    upload(&fixture, &who, &stamp, 2, &report(2, true));
    assert_eq!(count(&fixture, "diagnostic_reports"), 3);
}

#[test]
fn diagnostics_refuse_private_text_without_echo() {
    let mut fixture = Fixture::new("diag-private");
    let code = fixture.set_up();
    fixture.start();
    let (who, stamp) = fixture.sign_in(with_code(code), 1);
    let written = Upload::new(head(&stamp), RequestId::new(1).unwrap(), &report(1, false)).unwrap().write().unwrap();
    let dirty = std::str::from_utf8(written.bytes()).unwrap().replace("0.41.0 on PC", "private-title on PC");
    assert_ne!(dirty.as_bytes(), written.bytes());
    let (status, body) = fixture.post(diag::SEND_PATH, Some(&who), dirty.as_bytes());
    assert_eq!(diag::read_reply(status, &body).unwrap(), Reply::Refused(Refusal::Malformed));
    assert!(!String::from_utf8(body).unwrap().contains("private-title"));
    assert!(!fixture.stop().contains("private-title"));
}

#[test]
fn diagnostics_keep_the_newest_per_device_and_require_a_page_session_for_text() {
    let mut fixture = Fixture::new("diag");
    let code = fixture.set_up();
    let other_code = fixture.other();
    let clock = fixture.start_with_clock();
    let (who, stamp) = fixture.sign_in(with_code(code), 1);
    let (other, other_stamp) = fixture.sign_in(with_code(other_code), 2);
    upload(&fixture, &who, &stamp, 1, &report(1, false));
    clock.fetch_add(diag::MIN_GAP_MS, Ordering::SeqCst);
    upload(&fixture, &who, &stamp, 1, &report(1, false));
    assert_eq!(count(&fixture, "diagnostic_reports"), 1);
    for n in 2..=diag::STORED_REPORTS as u64 + 1 {
        upload(&fixture, &who, &stamp, n, &report(n, false));
        clock.fetch_add(diag::MIN_GAP_MS, Ordering::SeqCst);
    }
    assert_eq!(count(&fixture, "diagnostic_reports"), diag::STORED_REPORTS as i64);
    let db = fixture.db();
    let oldest: String = db.query_row("SELECT text FROM diagnostic_reports ORDER BY row_id LIMIT 1", [], |row| row.get(0)).unwrap();
    assert_eq!(oldest, report(2, false).text().unwrap());
    upload(&fixture, &other, &other_stamp, 1, &report(50, false));
    let (status, body) = fixture.post(nexus_music_server::diag::LIST_PATH, Some(&who), page(&stamp, None).bytes());
    assert_eq!(status, 200);
    assert_eq!(json::<i64>(&body, "$.done.result.reports[30].id"), 2);
    assert_eq!(json::<Option<i64>>(&body, "$.done.result.reports[31].id"), None);
    assert_eq!(json::<Option<String>>(&body, "$.done.result.reports[0].text"), None);

    let path = nexus_music_server::diag::ADMIN_PATH;
    assert_eq!(fixture.post(path, Some(&who), page(&stamp, None).bytes()).0, 403);
    assert_eq!(fixture.post_with(path, Some(&other), BROWSER, page(&other_stamp, None).bytes()).0, 403);
    assert_eq!(fixture.post_with(path, Some(&who), BROWSER, page(&stamp, None).bytes()).0, 403);
    let (admin, admin_stamp) = fixture.sign_in_with(with_password(), 3, BROWSER);
    let (status, body) = fixture.post_with(path, Some(&admin), BROWSER, page(&admin_stamp, None).bytes());
    assert_eq!(status, 200);
    assert_eq!(json::<String>(&body, "$.done.result.reports[0].text"), report(50, false).text().unwrap());
    assert_eq!(json::<i64>(&body, "$.done.result.reports[0].account"), other.person.id.get() as i64);
    let event = batch(&other_stamp, &[start(1, 100, 0)]);
    assert_outcomes(send(&fixture, &other, &event), &event, &[Outcome::Taken]);
    let stats_path = nexus_music_server::events::STATS_PATH;
    assert_eq!(fixture.post_with(
        stats_path, Some(&admin), BROWSER, page(&admin_stamp, DeviceId::new(1)).bytes(),
    ).0, 403);
    let stats = fixture.stats(&who, &stamp, DeviceId::new(1));
    assert_eq!(json::<i64>(&stats, "$.done.result.starts"), 0);
    assert_eq!(json::<Option<String>>(&stats, "$.done.result.recent[0].event"), None);
}

#[test]
fn restart_keeps_acknowledged_events_and_reports() {
    let mut fixture = Fixture::new("restart");
    let code = fixture.set_up();
    fixture.start();
    let (who, stamp) = fixture.sign_in(with_code(code), 1);
    let kept = batch(&stamp, &[start(1, 100, 0)]);
    assert_outcomes(send(&fixture, &who, &kept), &kept, &[Outcome::Taken]);
    upload(&fixture, &who, &stamp, 1, &report(1, false));
    fixture.stop();
    fixture.start();
    assert_eq!(json::<i64>(&fixture.stats(&who, &stamp, None), "$.done.result.starts"), 1);
    assert_outcomes(send(&fixture, &who, &kept), &kept, &[Outcome::Taken]);
    let (status, body) = fixture.post(nexus_music_server::diag::LIST_PATH, Some(&who), page(&stamp, None).bytes());
    assert_eq!(status, 200);
    assert_eq!(json::<i64>(&body, "$.done.result.reports[0].id"), 1);
    assert_eq!(count(&fixture, "diagnostic_reports"), 1);
}

#[test]
fn the_writer_expires_old_reports_without_another_upload_from_the_device() {
    let mut fixture = Fixture::new("expiry");
    let code = fixture.set_up();
    let clock = fixture.start_with_clock();
    let (who, stamp) = fixture.sign_in(with_code(code), 1);
    upload(&fixture, &who, &stamp, 1, &report(1, false));
    clock.fetch_add(diag::MIN_GAP_MS, Ordering::SeqCst);
    upload(&fixture, &who, &stamp, 2, &report(2, false));

    // Leave the data mark due for the next idle turn, then advance past the
    // first report's lifetime. The device never uploads another report.
    let sent = batch(&stamp, &[start(1, 100, 0)]);
    assert_outcomes(send(&fixture, &who, &sent), &sent, &[Outcome::Taken]);
    clock.fetch_add(diag::MAX_AGE_MS - diag::MIN_GAP_MS + 1, Ordering::SeqCst);
    let (status, body) = fixture.post(nexus_music_server::diag::LIST_PATH, Some(&who), page(&stamp, None).bytes());
    assert_eq!(status, 200);
    assert_eq!(json::<i64>(&body, "$.done.result.reports[0].id"), 2);
    assert_eq!(json::<Option<i64>>(&body, "$.done.result.reports[1].id"), None);
    assert_eq!(count(&fixture, "diagnostic_reports"), 1);
}

fn fill_test_database(fixture: &Fixture) {
    fixture.db().execute_batch(
        "CREATE TABLE budget_fixture(reserved BLOB);
         INSERT INTO budget_fixture VALUES (zeroblob(1000000));",
    ).unwrap();
}

#[test]
fn invalid_budget_refuses_to_start() {
    let fixture = Fixture::new("invalid-budget");
    let output = launch(|| fixture.program().env("NEXUS_DATA_BUDGET", "four").output()).unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8(output.stderr).unwrap().contains("NEXUS_DATA_BUDGET is wrong"));
}

#[test]
fn a_full_budget_defers_new_events_without_losing_existing_ones() {
    let mut fixture = Fixture::new("budget");
    let code = fixture.set_up();
    fixture.start();
    let (who, stamp) = fixture.sign_in(with_code(code), 1);
    let kept = batch(&stamp, &[start(1, 100, 0)]);
    assert_outcomes(send(&fixture, &who, &kept), &kept, &[Outcome::Taken]);
    fixture.stop();
    fill_test_database(&fixture);
    fixture.budget = Some(1_000_000);
    fixture.start();
    let mixed = batch(&stamp, &[start(1, 100, 0), start(2, 200, 0)]);
    assert_outcomes(send(&fixture, &who, &mixed), &mixed, &[Outcome::Taken, Outcome::NotDealtWith]);
    assert_eq!(count(&fixture, "listening_events"), 1);
}

#[test]
fn crossing_the_budget_rolls_back_only_the_rows_that_do_not_fit() {
    let mut fixture = Fixture::new("budget-crossing");
    let code = fixture.set_up();
    fixture.start();
    let (who, stamp) = fixture.sign_in(with_code(code), 1);
    fixture.stats(&who, &stamp, None);
    fixture.stop();
    fill_test_database(&fixture);
    let cap = nexus_music_server::events::data_bytes(&fixture.db()).unwrap() + 1;
    fixture.budget = Some(cap);
    fixture.start();
    let rows = (1..=500).map(|n| start(n, n, 0)).collect::<Vec<_>>();
    let sent = batch(&stamp, &rows);
    let (status, body) = send(&fixture, &who, &sent);
    let Reply::Done { result, .. } = events::read_reply(status, &body, &sent).unwrap()
        else { panic!("batch not done") };
    let taken = result.answers().iter().filter(|row| row.outcome == Outcome::Taken).count();
    assert!((1..500).contains(&taken));
    assert!(result.answers()[taken..].iter().all(|row| row.outcome == Outcome::NotDealtWith));
    assert_eq!(count(&fixture, "listening_events"), taken as i64);
    assert_eq!(json::<i64>(&fixture.stats(&who, &stamp, None), "$.done.result.starts"), taken as i64);
    assert!(nexus_music_server::events::data_bytes(&fixture.db()).unwrap() <= cap);
}

#[test]
#[ignore = "measure SQLite pages and HTTP timing on demand"]
fn measure_storage_for_events_and_reports() {
    let mut fixture = Fixture::new("measure");
    let code = fixture.set_up();
    let clock = fixture.start_with_clock();
    let (who, stamp) = fixture.sign_in(with_code(code), 1);
    let bytes = || nexus_music_server::events::data_bytes(&fixture.db()).unwrap();
    fixture.stats(&who, &stamp, None);
    let baseline = bytes();
    let mut wire_bytes = 0;
    let mut milliseconds = Vec::new();
    for range in 0..10 {
        let records = (range * 500 + 1..=range * 500 + 500).map(|n| {
            if n % 2 == 1 {
                start(n, 1_767_225_600_000 + n * 2_000, 0)
            } else {
                Record::new(id(n), 1_767_225_600_000 + n * 2_000, Kind::Stop {
                    start: id(n - 1), position_ms: Some(180_000), duration_ms: Some(180_000),
                    heard_ms: Some(180_000), why: Stopped::Finished,
                }).unwrap().place(n).unwrap()
            }
        }).collect::<Vec<_>>();
        wire_bytes += records.iter().map(|event| event.line().unwrap().len()).sum::<usize>();
        let batch = batch(&stamp, &records);
        let at = Instant::now();
        assert_outcomes(send(&fixture, &who, &batch), &batch, &vec![Outcome::Taken; 500]);
        milliseconds.push(at.elapsed().as_secs_f64() * 1000.0);
    }
    let event_use = bytes() - baseline;
    upload(&fixture, &who, &stamp, 1, &report(1, true));
    let after_first = bytes();
    let mut report_bytes = 0;
    for n in 2..=31 {
        clock.fetch_add(diag::MIN_GAP_MS, Ordering::SeqCst);
        let report = report(n, true);
        report_bytes += report.text().unwrap().len();
        upload(&fixture, &who, &stamp, n, &report);
    }
    let report_use = bytes() - after_first;
    milliseconds.sort_by(f64::total_cmp);
    eprintln!("5000 events: {wire_bytes} bytes JSON, {event_use} allocated bytes. 500-event HTTP median {:.1} ms and max {:.1} ms (includes reply verification). 30 reports: {report_bytes} text bytes, {report_use} allocated bytes.",
        milliseconds[5], milliseconds[9]);
}

#[test]
fn admin_accounts_require_authority_and_a_live_page_session() {
    use nexus_core::nexus::admin;

    let mut fixture = Fixture::new("admin-accounts-idle");
    let admin_code = fixture.set_up();
    let other_code = fixture.other();
    let clock = fixture.start_with_clock();
    fixture.sign_in_with(with_code(admin_code), 1, BROWSER);
    let (other, other_stamp) = fixture.sign_in(with_code(other_code), 2);
    let list = |stamp: &Stamp| account::encode(&admin::ListAccounts {
        head: head(stamp),
        after: None,
    }).unwrap();

    assert_eq!(fixture.post(admin::LIST_ACCOUNTS, Some(&other), list(&other_stamp).bytes()).0, 403);
    let change = |number| account::encode(&admin::SetAccountEnabled {
        head: head(&other_stamp),
        request_id: RequestId::new(1).unwrap(),
        grant: account::GrantSecret::from_bytes([0; 32]),
        change: admin::AccountEnabled { account: account::AccountId::new(number).unwrap(), enabled: false },
    }).unwrap();
    let post = |number| fixture.post(admin::SET_ACCOUNT_ENABLED, Some(&other), change(number).bytes());
    let denied = post(other.person.id.get());
    assert_eq!(denied.0, 403);
    assert_eq!(denied, post(9001));

    let (admin, stamp) = fixture.sign_in_with(with_password(), 3, BROWSER);
    let body = list(&stamp);
    let (status, rows) = fixture.post_with(admin::LIST_ACCOUNTS, Some(&admin), BROWSER, body.bytes());
    assert_eq!(status, 200);
    assert_eq!(json::<i64>(&rows, "$.done.rows[0].id"), admin.person.id.get() as i64);
    assert_eq!(json::<String>(&rows, "$.done.rows[0].music"), "none_set");
    assert_eq!(json::<Option<String>>(&rows, "$.done.rows[0].password"), None);

    clock.fetch_add(admin::PAGE_SESSION_IDLE_MS + 1, Ordering::SeqCst);
    let (status, refusal) = fixture.post_with(admin::LIST_ACCOUNTS, Some(&admin), BROWSER, body.bytes());
    assert_eq!(status, 401);
    assert_eq!(json::<String>(&refusal, "$.refused.not_signed_in"), "session_ended");
}

#[test]
fn the_diagnostics_default_needs_a_matching_grant_and_reaches_hello() {
    use nexus_core::nexus::admin;

    let mut fixture = Fixture::new("admin-diagnostics");
    let code = fixture.set_up();
    fixture.start_with_clock();
    fixture.sign_in_with(with_code(code), 1, BROWSER);
    let (admin, stamp) = fixture.sign_in_with(with_password(), 2, BROWSER);
    let request_id = RequestId::new(41).unwrap();
    let request = account::encode(&admin::RequestGrant {
        head: head(&stamp),
        change: admin::NamedChange {
            request_id,
            action: admin::Action::SetDiagnosticsDefault(admin::DiagnosticsDefault { enabled: false }),
        },
        password: Password::presented(PASSWORD).unwrap(),
    }).unwrap();
    let (status, body) = fixture.post_with(admin::REQUEST_GRANT, Some(&admin), BROWSER, request.bytes());
    let grant = match admin::read_reply::<GrantIssued>(status, &body).unwrap() {
        admin::Reply::Done(issued) => issued.grant,
        _ => panic!("no grant issued"),
    };
    let change = |enabled| account::encode(&admin::SetDiagnosticsDefault {
        head: head(&stamp),
        request_id,
        grant: account::GrantSecret::from_bytes(*grant.expose_bytes()),
        change: admin::DiagnosticsDefault { enabled },
    }).unwrap();
    let wrong = change(true);
    let (status, body) = fixture.post_with(admin::SET_DIAGNOSTICS_DEFAULT, Some(&admin), BROWSER, wrong.bytes());
    assert_eq!(status, 403);
    assert_eq!(json::<String>(&body, "$.refused.not_allowed"), "grant_required");
    let change = change(false);
    let post = || fixture.post_with(admin::SET_DIAGNOSTICS_DEFAULT, Some(&admin), BROWSER, change.bytes());
    assert_eq!(post().0, 200);
    assert_eq!(post().0, 403);

    let mut socket = TcpStream::connect(fixture.address).unwrap();
    socket.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
    socket.write_all(b"GET /nexus/api/hello HTTP/1.1\r\nHost: nexus\r\nX-Nexus-Scheme: https\r\nConnection: close\r\n\r\n").unwrap();
    let (status, hello) = response(socket);
    assert_eq!(status, 200);
    assert_eq!(json::<bool>(&hello, "$.diagnostics"), false);
}

#[test]
fn admin_devices_show_live_page_sessions_and_omit_forced_out_or_idle_pages() {
    use nexus_core::nexus::admin;

    let mut fixture = Fixture::new("admin-page-devices");
    let code = fixture.set_up();
    let clock = fixture.start_with_clock();
    let (admin, stamp) = fixture.sign_in_with(with_code(code), 1, BROWSER);
    let (other, _) = fixture.sign_in_with(with_password(), 2, BROWSER);
    // This App session exercises only the native device list.
    let (app, app_stamp) = fixture.sign_in(with_password(), 3);

    let devices = |admin, stamp: &Stamp| {
        let request = admin::encode(&admin::ListDevices { head: head(stamp), after: None }).unwrap();
        let (status, body) = fixture.post_with(admin::LIST_DEVICES, Some(admin), BROWSER, request.bytes());
        match admin::read_reply::<admin::Devices>(status, &body).unwrap() {
            admin::Reply::Done(devices) => devices,
            _ => panic!("admin devices were refused"),
        }
    };
    let live = devices(&admin, &stamp);
    let is_other = |row: &admin::AdminDevice| row.device == other.device;
    assert_eq!(live.rows().len(), 3);
    let browser_row = live.rows().iter().find(|row| is_other(row)).unwrap();
    assert!(browser_row.page);
    assert_eq!(browser_row.session, Some(other.session_id));
    assert_eq!(browser_row.name.as_str(), "Admin page");
    assert!(browser_row.last_seen_ms > 0);
    let (status, native) = fixture.post(account::LIST_DEVICES, Some(&app), page(&app_stamp, None).bytes());
    assert_eq!(status, 200);
    assert_eq!(json::<i64>(&native, "$.done.result.devices[0].id"), app.device.get() as i64);
    assert_eq!(json::<Option<i64>>(&native, "$.done.result.devices[1].id"), None);

    let request_id = RequestId::new(41).unwrap();
    let target = || admin::SessionTarget {
        account: other.person.id, device: other.device, session: other.session_id,
    };
    let request = admin::encode(&admin::RequestGrant {
        head: head(&stamp),
        change: admin::NamedChange { request_id, action: admin::Action::ForceOut(target()) },
        password: Password::presented(PASSWORD).unwrap(),
    }).unwrap();
    let (status, body) = fixture.post_with(admin::REQUEST_GRANT, Some(&admin), BROWSER, request.bytes());
    let grant = match admin::read_reply::<GrantIssued>(status, &body).unwrap() {
        admin::Reply::Done(issued) => issued.grant,
        _ => panic!("no grant was issued"),
    };
    let force = admin::encode(&admin::ForceOut { head: head(&stamp), request_id, grant, change: target() }).unwrap();
    assert_eq!(fixture.post_with(admin::FORCE_OUT, Some(&admin), BROWSER, force.bytes()).0, 200);
    assert_eq!(devices(&admin, &stamp).rows().len(), 2);
    let list = admin::encode(&admin::ListDevices { head: head(&stamp), after: None }).unwrap();
    assert_eq!(fixture.post_with(admin::LIST_DEVICES, Some(&other), BROWSER, list.bytes()).0, 401);

    clock.fetch_add(admin::PAGE_SESSION_IDLE_MS, Ordering::SeqCst);
    let (fresh, fresh_stamp) = fixture.sign_in_with(with_password(), 4, BROWSER);
    let remaining = devices(&fresh, &fresh_stamp);
    assert_eq!(remaining.rows().len(), 2);
    assert_eq!(remaining.rows().iter().find(|row| row.page).unwrap().session, Some(fresh.session_id));
    assert!(remaining.rows().iter().any(|row| row.device == app.device && !row.page));
}

#[test]
fn a_page_cannot_spend_a_grant_that_locks_out_its_own_administrator() {
    let mut fixture = Fixture::new("protect-own-admin");
    let code = fixture.set_up();
    fixture.start_with_clock();
    let (admin, stamp) = fixture.sign_in_with(with_code(code), 1, BROWSER);
    let account = admin.person.id.get();
    let restore = stamp.restore;
    let off = format!(r#"{{"account":{account},"enabled":false}}"#);
    let demote = format!(r#"{{"account":{account},"admin":false}}"#);
    let remove = format!(r#"{{"account":{account}}}"#);
    let remove_target = account.to_string();
    for (id, (action, target, change)) in [
        ("set_account_enabled", off.as_str(), off.as_str()),
        ("delete_account", remove_target.as_str(), remove.as_str()),
        ("set_admin", demote.as_str(), demote.as_str()),
    ].into_iter().enumerate() {
        let request_id = id + 1;
        let request = format!(
            r#"{{"head":{{"speaks":[1,1],"restore":{restore}}},"change":{{"request_id":{request_id},"action":{{"{action}":{target}}}}},"password":"{PASSWORD}"}}"#,
        );
        let (status, grant) = fixture.post_with(nexus_core::nexus::admin::REQUEST_GRANT, Some(&admin), BROWSER, request.as_bytes());
        assert_eq!(status, 200, "grant issued for the spend test");
        let grant = json::<String>(&grant, "$.done.grant");
        let path = format!("/nexus/api/admin/{}", action.replace('_', "-"));
        let request = format!(
            r#"{{"head":{{"speaks":[1,1],"restore":{restore}}},"request_id":{request_id},"grant":"{grant}","change":{change}}}"#,
        );
        let (status, refusal) = fixture.post_with(&path, Some(&admin), BROWSER, request.as_bytes());
        assert_eq!(status, 403);
        assert_eq!(json::<String>(&refusal, "$.refused.not_allowed"), "denied");
    }
    let (again, _) = fixture.sign_in_with(with_password(), 2, BROWSER);
    assert_eq!(again.person.id, admin.person.id);
    assert!(again.person.admin);
}

mod listening {
    use super::*;
    use nexus_core::nexus::admin::{self, listening as wire};

    const DAY: u64 = 86_400_000;

    fn now() -> u64 {
        SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as u64
    }

    fn query(
        fixture: &Fixture, who: &SignedIn, stamp: &Stamp, account: Option<account::AccountId>,
        days: u64, page: Option<wire::Page>,
    ) -> (u16, Vec<u8>) {
        let body = admin::encode(&wire::Request {
            head: head(stamp), account, days: wire::Days::new(days).unwrap(), page,
        }).unwrap();
        let mut socket = fixture.request(wire::PATH, Some(&who.session), BROWSER, body.bytes().len());
        socket.write_all(body.bytes()).unwrap();
        let mut from = BufReader::new(socket);
        let head = probe::read_head(&mut from).unwrap().unwrap();
        assert_eq!(head.one("cache-control"), Some("no-store"));
        let mut bytes = Vec::new();
        probe::body(&head, from).unwrap().read_to_end(&mut bytes).unwrap();
        (head.status, bytes)
    }

    fn overview(
        fixture: &Fixture, who: &SignedIn, stamp: &Stamp, account: Option<account::AccountId>, days: u64,
    ) -> wire::Overview {
        let (status, body) = query(fixture, who, stamp, account, days, None);
        assert_eq!(status, 200);
        let admin::Reply::Done(result) = admin::read_reply(status, &body).unwrap()
            else { panic!("overview refused") };
        result
    }

    fn song(n: u64, when: u64, title: &str, artist: &str) -> Placed {
        Record::new(id(n), when, Kind::Start {
            genres: Vec::new(),
            song_id: format!("library-id-{n}"),
            title: title.into(),
            artist: artist.into(),
            album: "Same album title".into(),
            from: PlayedFrom::Queue,
            began: Began::PressedHere,
            sound: Sound::Streamed,
            position_ms: 0,
        }).unwrap().place(n).unwrap()
    }

    #[test]
    fn listening_uses_the_requested_utc_period_and_grouping_and_requires_the_browser_session() {
        let mut fixture = Fixture::new("listening-period");
        let code = fixture.set_up();
        let member_code = fixture.other();
        let clock = fixture.start_with_clock();
        let (owner, owner_stamp) = fixture.sign_in(with_code(code), 1);
        let (member, member_stamp) = fixture.sign_in(with_code(member_code), 2);
        let (page_session, stamp) = fixture.sign_in_with(with_password(), 3, BROWSER);
        let end = clock.load(Ordering::SeqCst);

        let empty = overview(&fixture, &page_session, &stamp, None, 90);
        assert_eq!((empty.start_ms, empty.end_ms, empty.starts), (end - 90 * DAY, end, 0));
        assert!(empty.artists.as_slice().is_empty() && empty.albums.as_slice().is_empty());
        assert!(empty.songs.as_slice().is_empty());
        assert!(empty.people.rows.as_slice().is_empty() && empty.people.next.is_none());
        assert!(empty.recent.rows.as_slice().is_empty() && empty.recent.next.is_none());

        // No request body is sent. The S9c gate gives the same refusal as on
        // the other admin routes before it asks for the declared body.
        let missing = response(fixture.request(wire::PATH, None, BROWSER, 100));
        assert_eq!(missing.0, 401);
        assert_eq!(missing, response(fixture.request(admin::LIST_ACCOUNTS, None, BROWSER, 100)));
        let app = fixture.request(wire::PATH, Some(&owner.session), BROWSER, 100);
        let other_admin = fixture.request(admin::LIST_ACCOUNTS, Some(&owner.session), BROWSER, 100);
        let refused = response(app);
        assert_eq!(refused.0, 403);
        assert_eq!(refused, response(other_admin));
        let ask = admin::encode(&wire::Request {
            head: head(&stamp), account: None, days: wire::Days::new(7).unwrap(), page: None,
        }).unwrap();
        let bad_origin = "Origin: https://other.example.org\r\nX-Nexus-Admin: 1\r\n";
        assert_eq!(fixture.post_with(wire::PATH, Some(&page_session), bad_origin, ask.bytes()).0, 400);
        let no_marker = "Origin: https://nexus.example.org\r\n";
        assert_eq!(fixture.post_with(wire::PATH, Some(&page_session), no_marker, ask.bytes()).0, 400);
        let oversized = fixture.request(
            wire::PATH, Some(&page_session.session), BROWSER, admin::REQUEST_MAX_BYTES + 1,
        );
        assert_eq!(response(oversized).0, 413);

        let open = Record::new(id(7), end - 1, Kind::Open {
            version: Version::parse("0.41.0").unwrap(), device: DeviceKind::Pc,
        }).unwrap().place(7).unwrap();
        let sent = batch(&owner_stamp, &[
            song(1, end - 1, "A song", "A artist"),
            song(2, end - 7 * DAY, "A song", "A artist"),
            song(3, end - 7 * DAY - 1, "Earlier", "A artist"),
            song(4, end - 90 * DAY, "Old", "A artist"),
            song(5, end, "At end", "A artist"),
            song(6, end - 90 * DAY - 1, "Outside", "A artist"),
            open,
        ]);
        let first = send(&fixture, &owner, &sent);
        assert_outcomes(first, &sent, &[Outcome::Taken; 7]);
        assert_outcomes(send(&fixture, &owner, &sent), &sent, &[Outcome::Taken; 7]);
        let sent = batch(&member_stamp, &[
            song(1, end - 2, "B song", "Z artist"),
            song(2, end - 3, "B song", "Z artist"),
            song(3, end - 30 * DAY, "At 30 days", "Z artist"),
        ]);
        assert_outcomes(send(&fixture, &member, &sent), &sent, &[Outcome::Taken; 3]);

        let (_, result) = query(&fixture, &page_session, &stamp, None, 7, None);
        assert_eq!(json::<i64>(&result, "$.done.starts"), 4);
        assert_eq!(json::<String>(&result, "$.done.artists[0].artist"), "A artist");
        assert_eq!(json::<String>(&result, "$.done.artists[1].artist"), "Z artist");
        assert_eq!(json::<i64>(&result, "$.done.albums[0].starts"), 2);
        assert_eq!(json::<i64>(&result, "$.done.albums[1].starts"), 2);
        assert_eq!(json::<i64>(&result, "$.done.songs[0].starts"), 2);
        assert_eq!(json::<String>(&result, "$.done.songs[0].title"), "A song");
        assert_eq!(json::<String>(&result, "$.done.songs[1].title"), "B song");

        for (days, count) in [(7, 4), (30, 6), (90, 7)] {
            let result = overview(&fixture, &page_session, &stamp, None, days);
            assert_eq!((result.start_ms, result.end_ms, result.starts), (end - days * DAY, end, count));
            assert!(result.limit.is_none());
        }
        let scoped = overview(&fixture, &page_session, &stamp, Some(member.person.id), 30);
        assert_eq!(scoped.starts, 3);
        assert_eq!(scoped.people.rows.as_slice().len(), 1);
        assert_eq!(scoped.people.rows.as_slice()[0].account, member.person.id);
    }

    fn open_store(fixture: &Fixture, now: u64) -> Keeper {
        before_reopen();
        Keeper::open(&fixture.root.join("state"), &fixture.root.join("data"), now)
            .unwrap_or_else(|why| panic!("{why}")).0
    }

    fn insert_seed<const N: usize>(
        insert: &mut rusqlite::Statement<'_>, account: i64, events: [Placed; N],
    ) -> rusqlite::Result<()> {
        for event in events {
            let line = event.line().unwrap();
            insert.execute(params![
                account, event.record().id().to_hex(), event.record().at_ms() as i64,
                std::str::from_utf8(&line).unwrap(),
            ])?;
        }
        Ok(())
    }

    const SEED: &str = "INSERT INTO listening_events(account,device,event_id,at_ms,is_start,line)
                        VALUES (?1,1,?2,?3,1,?4)";

    #[test]
    fn one_member_with_long_display_text_keeps_every_overview_available_and_exact() {
        let mut fixture = Fixture::new("listening-long-text");
        let code = fixture.set_up();
        let member_code = fixture.other();
        let clock = fixture.start_with_clock();
        let (member, stamp) = fixture.sign_in(with_code(member_code), 1);
        let (page, page_stamp) = fixture.sign_in_with(with_code(code), 2, BROWSER);
        assert!(!member.person.admin);
        let at = clock.load(Ordering::SeqCst) - 1;
        let long = "🦊".repeat(200);
        for first in (1..=8_000).step_by(200) {
            let rows: Vec<_> = (first..first + 200).map(|n| {
                Record::new(id(n), at, Kind::Start {
                    genres: Vec::new(),
                    song_id: n.to_string(), title: format!("{n:05}{long}"),
                    artist: long.clone(), album: long.clone(), from: PlayedFrom::Queue,
                    began: Began::PressedHere, sound: Sound::Streamed, position_ms: 0,
                }).unwrap().place(n).unwrap()
            }).collect();
            let sent = batch(&stamp, &rows);
            assert_outcomes(send(&fixture, &member, &sent), &sent, &[Outcome::Taken; 200]);
        }
        let former_budget: i64 = fixture.db().query_row(
            "SELECT sum(length(cast(json_extract(line,'$.event.title') AS BLOB))
                + length(cast(json_extract(line,'$.event.artist') AS BLOB))
                + length(cast(json_extract(line,'$.event.album') AS BLOB)))
             FROM listening_events",
            [], |row| row.get(0),
        ).unwrap();
        assert!(former_budget > 12 * 1024 * 1024);
        for days in [7, 30, 90] {
            let result = overview(&fixture, &page, &page_stamp, None, days);
            assert_eq!(result.starts, 8_000);
            assert!(result.limit.is_none());
            assert_eq!(result.people.rows.as_slice()[0].account, member.person.id);
        }
    }

    #[test]
    fn a_sample_and_an_exhausted_continuation_return_closed_limits() {
        let mut fixture = Fixture::new("listening-limits");
        let code = fixture.set_up();
        let start = now();
        let at = start - 60_000;
        let mut keeper = open_store(&fixture, start);
        let owner = keeper.account_named(EMAIL).unwrap().unwrap();
        let others: Vec<_> = (0..26).map(|n| {
            keeper.make_account(&format!("sample-{n}@example.org"), "Listener", false, First::Nothing, start).unwrap()
        }).collect();
        keeper.write_data(start, |db| {
            let mut row = db.prepare(SEED)?;
            for n in 1..=32_000 {
                insert_seed(&mut row, owner as i64, [song(n, at, "In sample", "Artist")])?;
            }
            for &account in &others[..25] {
                insert_seed(&mut row, account as i64, [song(1, at + 1, "In sample", "Artist")])?;
            }
            insert_seed(&mut row, others[25] as i64, [song(1, at - 1, "Outside sample", "Artist")])?;
            Ok(((), true))
        }).unwrap();
        keeper.close();
        fixture.start_with_clock();
        let (page, stamp) = fixture.sign_in_with(with_code(code), 1, BROWSER);

        let first = overview(&fixture, &page, &stamp, None, 7);
        assert_eq!(first.starts, 32_000);
        assert!(matches!(first.limit, Some(wire::Limit::NewestStarts)));
        assert_eq!(first.songs.as_slice()[0].starts, 32_000);
        let token = first.people.next.as_ref().unwrap();
        let next_people = || wire::Page::People(wire::Cursor::new(token.as_str().to_owned()).unwrap());
        let (status, body) = query(&fixture, &page, &stamp, None, 7, Some(next_people()));
        let admin::Reply::Done(next) = admin::read_reply::<wire::PeoplePage>(status, &body).unwrap()
            else { panic!("people page refused") };
        assert!(next.limit.is_none() && next.next.is_none());
        assert_eq!(next.rows.as_slice().len(), 1);
        assert_eq!(next.rows.as_slice()[0].account.get(), others[24]);

        // Backdated starts above the cursor's watermark consume the page's
        // scan budget without becoming part of the frozen sample.
        fixture.stop();
        let mut keeper = open_store(&fixture, now());
        keeper.write_data(now(), |db| {
            let mut row = db.prepare(SEED)?;
            for n in 32_001..=40_001 {
                insert_seed(&mut row, owner as i64, [song(n, at + 2, "Sent later", "Artist")])?;
            }
            Ok(((), true))
        }).unwrap();
        keeper.close();
        fixture.start_with_clock();
        let (status, body) = query(&fixture, &page, &stamp, None, 7, Some(next_people()));
        let admin::Reply::Done(stopped) = admin::read_reply::<wire::PeoplePage>(status, &body).unwrap()
            else { panic!("limited people page refused") };
        assert!(matches!(stopped.limit, Some(wire::Limit::ContinuationWork)));
        assert!(stopped.rows.as_slice().is_empty() && stopped.next.is_none());
    }

    pub(super) fn delete_history(fixture: &Fixture, who: &SignedIn, stamp: &Stamp) {
        let request_id = RequestId::new(20).unwrap();
        let request = account::encode(&GrantRequest {
            head: head(stamp), password: Password::presented(PASSWORD).unwrap(),
            change: GrantChange::DeleteListeningData {
                account: who.person.id, target_revision: who.person.revision, request_id,
            },
        }).unwrap();
        let (status, body) = fixture.post(account::GRANT, Some(who), request.bytes());
        let Reply::Done { result: GrantIssued { grant }, .. } = account::read_reply(status, &body).unwrap()
            else { panic!("history grant refused") };
        let delete = account::encode(&DeleteListeningData {
            head: head(stamp), request_id, grant,
            change: DeleteListeningDataTarget { account: who.person.id, target_revision: who.person.revision },
        }).unwrap();
        assert_eq!(fixture.post(events::DELETE_PATH, Some(who), delete.bytes()).0, 200);
    }

    pub(super) fn delete_account(fixture: &Fixture, who: &SignedIn, stamp: &Stamp, target: account::AccountId) {
        let request_id = RequestId::new(21).unwrap();
        let body = admin::encode(&admin::RequestGrant {
            head: head(stamp),
            password: Password::presented(PASSWORD).unwrap(),
            change: admin::NamedChange { request_id, action: admin::Action::DeleteAccount(target) },
        }).unwrap();
        let (status, body) = fixture.post_with(admin::REQUEST_GRANT, Some(who), BROWSER, body.bytes());
        let admin::Reply::Done(GrantIssued { grant }) = admin::read_reply(status, &body).unwrap()
            else { panic!("account deletion grant refused") };
        let body = admin::encode(&admin::DeleteAccount {
            head: head(stamp), request_id, grant, change: admin::DeleteTarget { account: target },
        }).unwrap();
        assert_eq!(fixture.post_with(admin::DELETE_ACCOUNT, Some(who), BROWSER, body.bytes()).0, 200);
    }

    fn admin_grant(
        fixture: &Fixture, who: &SignedIn, stamp: &Stamp, action: admin::Action,
    ) -> (RequestId, account::GrantSecret) {
        let request_id = RequestId::new(42).unwrap();
        let body = admin::encode(&admin::RequestGrant {
            head: head(stamp), password: Password::presented(PASSWORD).unwrap(),
            change: admin::NamedChange { request_id, action },
        }).unwrap();
        let (status, body) = fixture.post_with(admin::REQUEST_GRANT, Some(who), BROWSER, body.bytes());
        let admin::Reply::Done(GrantIssued { grant }) = admin::read_reply(status, &body).unwrap()
            else { panic!("grant refused"); };
        (request_id, grant)
    }

    #[test]
    fn removal_archives_only_projected_plays_and_a_put_back_never_restores_identity() {
        use nexus_music_server::store::{apart, copies, data, keeper};
        let mut fixture = Fixture::new("removed-history");
        let code = fixture.set_up();
        let member_code = fixture.other();
        fixture.start();
        let (owner, owner_stamp) = fixture.sign_in(with_code(code), 1);
        let (member, member_stamp) = fixture.sign_in(with_code(member_code), 2);
        let (page, stamp) = fixture.sign_in_with(with_password(), 3, BROWSER);
        let now = now();
        let search = Record::new(id(63), now - 3, Kind::Search {
            words: "Private phrase from removed person".into(), found: 0, where_: events::SearchedIn::Library,
        }).unwrap().place(63).unwrap();
        let play = Record::new(id(62), now - 4, Kind::Start {
            song_id: "private-library-key".into(), title: "Harbour Lights".into(),
            artist: "Jetty Club".into(), album: "Night Ferry".into(), genres: vec!["Rock".into()],
            from: PlayedFrom::Playlist { id: "private-playlist-key".into() },
            began: Began::PressedHere, sound: Sound::Download, position_ms: 0,
        }).unwrap().place(62).unwrap();
        let incoming = batch(&member_stamp, &[play, search]);
        assert_outcomes(send(&fixture, &member, &incoming), &incoming, &[Outcome::Taken; 2]);
        let owner_batch = batch(&owner_stamp, &[song(64, now - 4, "Harbour Lights", "Jetty Club")]);
        assert_outcomes(send(&fixture, &owner, &owner_batch), &owner_batch, &[Outcome::Taken]);
        upload(&fixture, &member, &member_stamp, 1, &report(1, false));
        let previous = overview(&fixture, &page, &stamp, Some(member.person.id), 7);
        let data_dir = fixture.root.join("data");
        let state_dir = fixture.root.join("state");
        let before = copies::nightly(&data_dir, now).unwrap();
        let member_id = member.person.id;
        delete_account(&fixture, &page, &stamp, member_id);
        assert_ne!(send(&fixture, &member, &incoming).0, 200);
        assert_eq!(count(&fixture, "diagnostic_reports"), 0);
        assert_eq!(count(&fixture, "listening_events"), 1);
        let apart::Reading::Found(apart) = apart::read(&state_dir) else { panic!("apart store missing") };
        let tombstone = &apart.accounts[&member_id.get()];
        assert_eq!(tombstone.apart.account.status, nexus_core::nexus::kept::Status::Deleted);
        assert_eq!(tombstone.name, [0; 32]);
        assert!(tombstone.apart.devices.is_empty());

        let all = overview(&fixture, &page, &stamp, None, 7);
        assert_eq!(all.starts, 2);
        assert_eq!(all.artists.as_slice()[0].starts, 2);
        let archived = all.people.rows.as_slice().iter().find(|p| p.account != owner.person.id).unwrap();
        assert_eq!(archived.name.as_str(), "A removed account (1)");
        let removed = wire::RemovedId::from_scope(archived.account).unwrap();
        assert_ne!(archived.account, member_id);
        let scoped = overview(&fixture, &page, &stamp, Some(removed.scope()), 7);
        assert_eq!(scoped.starts, 1);
        assert_ne!(scoped.recent.rows.as_slice()[0].id, previous.recent.rows.as_slice()[0].id);
        assert_eq!(overview(&fixture, &page, &stamp, Some(member_id), 7).starts, 0);
        assert_eq!(super::overview(&fixture, &owner, &owner_stamp, now - DAY, now + DAY).0.starts, 1);

        let (status, body) = query(&fixture, &page, &stamp, None, 7, None);
        assert_eq!(status, 200);
        let public_read = std::str::from_utf8(&body).unwrap();
        let absent = [OTHER, "Other owner", "Private phrase", "private-library-key", "private-playlist-key"];
        for word in absent { assert!(!public_read.contains(word)); }

        let after = copies::nightly(&data_dir, now + 1).unwrap();
        let copy = data::open_to_read(&after.path, "Test copy").unwrap();
        let stored: (String, String, String, String) = copy.query_row(
            "SELECT title, artist, album, genres FROM removed_plays", [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        ).unwrap();
        assert_eq!(stored, ("Harbour Lights".into(), "Jetty Club".into(), "Night Ferry".into(), "[\"Rock\"]".into()));
        let raw = std::fs::read(&after.path).unwrap();
        for word in absent { assert!(!raw.windows(word.len()).any(|w| w == word.as_bytes())); }
        drop(copy);

        let (rid, grant) = admin_grant(&fixture, &page, &stamp, admin::Action::CreateAccount(Email::new(OTHER).unwrap()));
        let created = admin::encode(&admin::CreateAccount {
            head: head(&stamp), request_id: rid, grant,
            change: admin::NewAccount { email: Email::new(OTHER).unwrap(), name: Name::new("New listener").unwrap() },
        }).unwrap();
        let (status, body) = fixture.post_with(admin::CREATE_ACCOUNT, Some(&page), BROWSER, created.bytes());
        let admin::Reply::Done(admin::AccountCreated { account: new_id, code: admin::CodeDelivery::Issued(code), .. }) =
            admin::read_reply(status, &body).unwrap() else { panic!("could not add the same email again"); };
        assert_ne!(new_id, member_id);
        let (replacement, replacement_stamp) = fixture.sign_in(with_code(code), 4);
        assert_eq!(replacement.person.id, new_id);
        assert_eq!(super::overview(&fixture, &replacement, &replacement_stamp, now - DAY, now + DAY).0.starts, 0);
        let replacement_batch = batch(&replacement_stamp, &[song(65, now - 2, "To be deleted", "Jetty Club")]);
        assert_outcomes(send(&fixture, &replacement, &replacement_batch), &replacement_batch, &[Outcome::Taken]);
        delete_history(&fixture, &replacement, &replacement_stamp);
        delete_account(&fixture, &page, &stamp, new_id);
        let (status, body) = query(&fixture, &page, &stamp, None, 7, Some(wire::Page::Removed(None)));
        let admin::Reply::Done(removed_page) = admin::read_reply::<wire::RemovedPage>(status, &body).unwrap()
            else { panic!("archive list refused"); };
        assert_eq!(removed_page.rows.as_slice(), [removed]);
        let log = fixture.stop();
        for word in absent { assert!(!log.contains(word)); }

        // A pre-removal copy still contains a name and raw events. The current
        // authority erases those rows before serving, without creating an archive.
        keeper::put_back(&state_dir, &data_dir, &before.path, now + 180_000).unwrap();
        fixture.start();
        let (page, stamp) = fixture.sign_in_with(with_password(), 3, BROWSER);
        assert_eq!(overview(&fixture, &page, &stamp, None, 7).starts, 1);
        assert_eq!(count(&fixture, "removed_listeners"), 0);
        assert_eq!(count(&fixture, "accounts"), 1);
        fixture.stop();

        // Restoring a copy that contains the archive takes back only the
        // already-projected play, under the same independent archive label.
        keeper::put_back(&state_dir, &data_dir, &after.path, now + 360_000).unwrap();
        fixture.start();
        let (page, stamp) = fixture.sign_in_with(with_password(), 3, BROWSER);
        assert_eq!(overview(&fixture, &page, &stamp, Some(removed.scope()), 7).starts, 1);
        let (rid, grant) = admin_grant(&fixture, &page, &stamp, admin::Action::DeleteRemovedHistory(removed));
        let erase = |listener| admin::encode(&admin::DeleteRemovedHistory {
            head: head(&stamp), request_id: rid, grant: account::GrantSecret::from_bytes(*grant.expose_bytes()),
            change: admin::DeleteRemovedTarget { listener },
        }).unwrap();
        assert_eq!(fixture.post_with(admin::DELETE_REMOVED_HISTORY, Some(&page), BROWSER,
            erase(wire::RemovedId::new(2).unwrap()).bytes()).0, 403);
        let (rid, grant) = admin_grant(&fixture, &page, &stamp, admin::Action::DeleteRemovedHistory(removed));
        let body = admin::encode(&admin::DeleteRemovedHistory {
            head: head(&stamp), request_id: rid, grant, change: admin::DeleteRemovedTarget { listener: removed },
        }).unwrap();
        assert_eq!(fixture.post_with(admin::DELETE_REMOVED_HISTORY, Some(&page), BROWSER, body.bytes()).0, 200);
        assert_eq!(count(&fixture, "removed_plays"), 0);
        assert_eq!(overview(&fixture, &page, &stamp, None, 7).starts, 1);
    }

    #[test]
    fn damaged_starts_do_not_block_removal_or_restart() {
        let mut fixture = Fixture::new("damaged-starts-on-removal");
        let code = fixture.set_up();
        let member_code = fixture.other();
        fixture.start();
        fixture.sign_in(with_code(code), 1);
        let (member, member_stamp) = fixture.sign_in(with_code(member_code), 2);
        let (page, stamp) = fixture.sign_in_with(with_password(), 3, BROWSER);
        let at = now() - 1_000;
        let valid = batch(&member_stamp, &[
            song(1, at, "Good start one", "Artist"),
            song(5, at + 4, "Good start two", "Artist"),
        ]);
        assert_outcomes(send(&fixture, &member, &valid), &valid, &[Outcome::Taken; 2]);
        let db = fixture.db();
        for (n, line) in [
            (2, "{"),
            (3, r#"{"event":{"title":45,"artist":"Artist","album":"Album"}}"#),
            (4, ""),
        ] {
            db.execute(
                "INSERT INTO listening_events(account, device, event_id, at_ms, is_start, line)
                 VALUES (?1, ?2, ?3, ?4, 1, ?5)",
                params![member.person.id.get() as i64, member.device.get() as i64, id(n).to_hex(), (at + n - 1) as i64, line],
            ).unwrap();
        }
        drop(db);

        delete_account(&fixture, &page, &stamp, member.person.id);
        assert_eq!(count(&fixture, "listening_events"), 0);
        assert_eq!(count(&fixture, "removed_plays"), 2);
        fixture.stop();
        fixture.start();
        let (page, stamp) = fixture.sign_in_with(with_password(), 3, BROWSER);
        let kept = overview(&fixture, &page, &stamp, None, 7);
        assert_eq!(kept.starts, 2);
        assert_eq!(kept.people.rows.as_slice()[0].name.as_str(), "A removed account (1)");
    }

    #[test]
    fn only_recent_accepted_streams_for_the_current_address_count_as_evidence() {
        use admin::{CheckMusicServer, MusicCheckTarget, MusicReach, MusicServerChecked, MusicServerAddress};
        use nexus_core::nexus::kept::{DataChange, Effects, Update};
        use nexus_core::nexus::music::{CredentialBinding, MusicInstallation, SealingKey};

        let mut fixture = Fixture::new("apps-address-play-evidence");
        let code = fixture.set_up();
        let at = now();
        let mut keeper = open_store(&fixture, at);
        let owner = keeper.account_named(EMAIL).unwrap().unwrap();
        let account = keeper.load(owner).unwrap();
        let (mut rows, mut apart) = (account.rows(), account.apart());
        rows.account.music_login = 1;
        apart.account.music_login = 1;
        let binding = CredentialBinding {
            backend: keeper.backend(), account: rows.account.id, count: 1,
            internal: "http://navidrome:4533".into(), name: Name::new("Fixture listener").unwrap(),
        };
        let sealed = SealingKey::new(keeper.seal_key()).seal(&binding, b"a fixture music passphrase", [3; 24]).unwrap();
        keeper.persist(&Effects {
            high_water: keeper.clock(at).effective(),
            updates: vec![Update {
                apart_first: apart.clone(), data: rows, apart_last: apart,
                change: DataChange::InstallMusicLogin(MusicInstallation { binding, sealed }), music: None,
            }],
        }, &[], at).unwrap();
        keeper.close();
        let clock = fixture.start_with_clock();
        // Exercise the authorization restart allowance without carrying
        // that software clock's future floor into the playback verdict.
        clock.fetch_sub(150_000, Ordering::SeqCst);
        let (app, stamp) = fixture.sign_in(with_code(code), 1);
        let (page, page_stamp) = fixture.sign_in_with(with_password(), 2, BROWSER);
        // A local port with no server needs neither a DNS response nor a
        // connection outside the fixture.
        let (_guard, closed) = loopback::closed();
        let address = |suffix| account::MusicAddress::new(&format!("https://{closed}/{suffix}")).unwrap();
        let set = |suffix| {
            let public = address(suffix);
            let (request_id, grant) = admin_grant(&fixture, &page, &page_stamp, admin::Action::SetMusicServer(public.clone()));
            let body = admin::encode(&admin::SetMusicServer {
                head: head(&page_stamp), request_id, grant, change: MusicServerAddress { public },
            }).unwrap();
            assert_eq!(fixture.post_with(admin::SET_MUSIC_SERVER, Some(&page), BROWSER, body.bytes()).0, 200);
        };
        let check = |target| {
            let body = admin::encode(&CheckMusicServer { head: head(&page_stamp), target }).unwrap();
            let (status, body) = fixture.post_with(admin::CHECK_MUSIC_SERVER, Some(&page), BROWSER, body.bytes());
            let admin::Reply::Done(result) = admin::read_reply::<MusicServerChecked>(status, &body).unwrap()
                else { panic!("check refused"); };
            result
        };
        assert_eq!(check(MusicCheckTarget::Apps).reach, MusicReach::NotSet);
        assert!(matches!(app.music, account::MusicLoginResult::UnusableNow));
        let initial = clock.load(Ordering::SeqCst);
        set("a");
        let verdict = || check(MusicCheckTarget::Apps);
        assert_eq!(verdict().reach, MusicReach::Unreachable);
        assert!(verdict().awaiting_devices);
        clock.fetch_add(10, Ordering::SeqCst);
        let played = |n, when, sound| Record::new(id(n), when, Kind::Start {
            song_id: "music".into(), title: "Song".into(), artist: "Artist".into(), album: "".into(),
            genres: Vec::new(), from: PlayedFrom::Queue, began: Began::PressedHere, sound, position_ms: 0,
        }).unwrap().place(n).unwrap();
        let send_one = |who, stamp, play| {
            let batch = batch(stamp, &[play]);
            assert_outcomes(send(&fixture, who, &batch), &batch, &[Outcome::Taken]);
        };
        send_one(&app, &stamp, played(1, initial + 1, Sound::Streamed));
        assert!(verdict().awaiting_devices, "the first sign-in was never given a playable address");

        let music_request = account::encode(&account::GetMusicLogin { head: head(&stamp) }).unwrap();
        let (status, body) = fixture.post(account::MUSIC_LOGIN, Some(&app), music_request.bytes());
        let Reply::Done { result: account::MusicLoginResult::Login(login), .. } =
            account::read_reply(status, &body).unwrap() else { panic!("renewal refused"); };
        assert_eq!(login.address, address("a"));
        assert!(!verdict().awaiting_devices);
        send_one(&app, &stamp, played(2, initial + 10, Sound::Download));
        send_one(&app, &stamp, played(3, initial + 10, Sound::KeptCopy));
        send_one(&app, &stamp, played(4, initial + 9, Sound::Streamed));
        assert_eq!(verdict().last_stream_received_ms, None, "an uploaded stream before the handout is too early");
        let proved = played(5, initial + 10, Sound::Streamed);
        send_one(&app, &stamp, proved.clone());
        assert_eq!(verdict().last_stream_received_ms, Some(initial + 10));
        set("a");
        assert_eq!(verdict().last_stream_received_ms, Some(initial + 10));
        set("b");
        set("a");
        clock.fetch_add(10, Ordering::SeqCst);
        send_one(&app, &stamp, played(6, initial + 20, Sound::Streamed));
        assert!(verdict().awaiting_devices, "the old revision cannot qualify even after saving the same URL again");
        assert_eq!(verdict().last_stream_received_ms, None);

        let (new_app, new_stamp) = fixture.sign_in(with_password(), 3);
        assert!(matches!(&new_app.music, account::MusicLoginResult::Login(login) if login.address == address("a")));
        assert!(!verdict().awaiting_devices);
        let retry = batch(&stamp, &[proved]);
        assert_outcomes(send(&fixture, &app, &retry), &retry, &[Outcome::Taken]);
        assert_eq!(verdict().last_stream_received_ms, None, "a second device on the new revision cannot qualify the old device");
        send_one(&new_app, &new_stamp, played(7, initial + 20, Sound::Streamed));
        assert_eq!(verdict().last_stream_received_ms, Some(initial + 20));

        // Re-sign into the page after the idle limit, then check expiry.
        clock.fetch_add(DAY + 1, Ordering::SeqCst);
        let (page, stamp) = fixture.sign_in_with(with_password(), 2, BROWSER);
        let body = admin::encode(&CheckMusicServer { head: head(&stamp), target: MusicCheckTarget::Apps }).unwrap();
        let (status, body) = fixture.post_with(admin::CHECK_MUSIC_SERVER, Some(&page), BROWSER, body.bytes());
        let admin::Reply::Done(result) = admin::read_reply::<MusicServerChecked>(status, &body).unwrap()
            else { panic!("check refused"); };
        assert_eq!(result.last_stream_received_ms, None);
        assert!(!result.awaiting_devices);
    }

    #[test]
    fn a_demoted_administrator_cannot_continue_listening_pages() {
        let mut fixture = Fixture::new("listening-demotion");
        let code = fixture.set_up();
        let start = now();
        let mut keeper = open_store(&fixture, start);
        let owner = keeper.account_named(EMAIL).unwrap().unwrap();
        let (second_code, print) = make_code(&CodeKey::of(&keeper)).unwrap();
        keeper.make_account(OTHER, "Other admin", true, First::Code(&print, start + 600_000), start).unwrap();
        keeper.write_data(start, |db| {
            let mut row = db.prepare(SEED)?;
            for n in 1..=26 {
                insert_seed(&mut row, owner as i64, [song(n, start - 1, "Song", "Artist")])?;
            }
            Ok(((), true))
        }).unwrap();
        keeper.close();
        fixture.start_with_clock();
        let (owner, owner_stamp) = fixture.sign_in_with(with_code(code), 1, BROWSER);
        let (second, stamp) = fixture.sign_in_with(with_code(second_code), 2, BROWSER);
        let first = overview(&fixture, &second, &stamp, None, 7);
        let cursor = first.recent.next.unwrap();

        let request_id = RequestId::new(22).unwrap();
        let demote = || admin::AdminRole { account: second.person.id, admin: false };
        let grant_request = admin::encode(&admin::RequestGrant {
            head: head(&owner_stamp), password: Password::presented(PASSWORD).unwrap(),
            change: admin::NamedChange { request_id, action: admin::Action::SetAdmin(demote()) },
        }).unwrap();
        let (status, body) = fixture.post_with(admin::REQUEST_GRANT, Some(&owner), BROWSER, grant_request.bytes());
        let admin::Reply::Done(GrantIssued { grant }) = admin::read_reply(status, &body).unwrap()
            else { panic!("demotion grant refused") };
        let apply = admin::encode(&admin::SetAdmin {
            head: head(&owner_stamp), request_id, grant, change: demote(),
        }).unwrap();
        assert_eq!(fixture.post_with(admin::SET_ADMIN, Some(&owner), BROWSER, apply.bytes()).0, 200);

        let refused = query(&fixture, &second, &stamp, None, 7, Some(wire::Page::Recent(cursor)));
        assert!(matches!(refused.0, 401 | 403));
        let list = admin::encode(&admin::ListAccounts { head: head(&stamp), after: None }).unwrap();
        assert_eq!(refused, fixture.post_with(admin::LIST_ACCOUNTS, Some(&second), BROWSER, list.bytes()));
    }

    #[test]
    fn listening_continuations_follow_stable_keys_hide_deleted_history_and_exclude_late_uploads() {
        let mut fixture = Fixture::new("listening-pages");
        let code = fixture.set_up();
        let member_code = fixture.other();
        let start = now();
        // These starts age out of a fresh seven-day window when the clock
        // advances after the first page, but stay inside that page's interval.
        let played_when = start - 7 * DAY + 4 * 60_000;
        let mut keeper = open_store(&fixture, start);
        let mut accounts = Vec::new();
        for n in 0..26 {
            let email = format!("listener-{n}@example.org");
            let name = format!("Listener {n}");
            accounts.push(keeper.make_account(&email, &name, false, First::Nothing, start).unwrap());
        }
        keeper.write_data(start, |db| {
            let mut row = db.prepare(SEED)?;
            for &account in &accounts {
                insert_seed(&mut row, account as i64, [
                    song(1, played_when, "Seed one", "Artist"),
                    song(2, played_when, "Seed two", "Artist"),
                ])?;
            }
            Ok(((), true))
        }).unwrap();
        keeper.close();
        // The store must index existing starts when it upgrades form 2.
        let db = fixture.db();
        db.execute_batch(include_str!("fixtures/remove-form-11-test-schema.sql")).unwrap();
        db.execute_batch(include_str!("fixtures/remove-form-10-test-schema.sql")).unwrap();
        db.execute_batch(include_str!("fixtures/remove-form-9-test-schema.sql")).unwrap();
        db.execute_batch(include_str!("fixtures/remove-form-8-test-schema.sql")).unwrap();
        db.execute_batch(include_str!("fixtures/remove-form-6-test-columns.sql")).unwrap();
        db.execute_batch(include_str!("fixtures/remove-form-5-test-tables.sql")).unwrap();
        db.execute_batch(
            "ALTER TABLE meta DROP COLUMN lidarr_checked_seal;
             DROP INDEX listening_by_time;
             PRAGMA user_version = 2;",
        ).unwrap();
        drop(db);
        let clock = fixture.start_with_clock();
        let (owner, owner_stamp) = fixture.sign_in(with_code(code), 1);
        let (member, member_stamp) = fixture.sign_in(with_code(member_code), 2);
        let (page_session, stamp) = fixture.sign_in_with(with_password(), 3, BROWSER);
        let sent = batch(&member_stamp, &[song(7, played_when - 1, "Will be removed", "Artist")]);
        assert_outcomes(send(&fixture, &member, &sent), &sent, &[Outcome::Taken]);

        let initial = overview(&fixture, &page_session, &stamp, None, 7);
        assert_eq!(initial.starts, 53);
        let token = initial.recent.next.as_ref().unwrap().as_str();
        let cursor = || wire::Cursor::new(token.into()).unwrap();
        for (days, account, wrong) in [
            (30, None, wire::Page::Recent(cursor())),
            (7, Some(owner.person.id), wire::Page::Recent(cursor())),
            (7, None, wire::Page::People(cursor())),
        ] {
            assert_eq!(query(&fixture, &page_session, &stamp, account, days, Some(wrong)).0, 400);
        }
        let mut tampered = token.to_owned();
        let replacement = if tampered.starts_with('A') { "B" } else { "A" };
        tampered.replace_range(..1, replacement);
        assert_eq!(query(&fixture, &page_session, &stamp, None, 7, Some(wire::Page::Recent(
            wire::Cursor::new(tampered).unwrap(),
        ))).0, 400);

        let late = batch(&owner_stamp, &[song(9, played_when - 2, "Sent late", "Artist")]);
        assert_outcomes(send(&fixture, &owner, &late), &late, &[Outcome::Taken]);
        delete_history(&fixture, &member, &member_stamp);
        let (status, body) = send(&fixture, &member, &sent);
        assert!(matches!(events::read_reply(status, &body, &sent), Err(events::Wrong::LifeMoved { .. })));

        assert_eq!(overview(&fixture, &page_session, &stamp, Some(owner.person.id), 7).starts, 1);
        clock.fetch_add(5 * 60_000, Ordering::SeqCst);
        assert_eq!(overview(&fixture, &page_session, &stamp, None, 7).starts, 0);

        let mut recent = initial.recent;
        let mut last = (u64::MAX, u64::MAX);
        let mut plays = 0;
        for _ in 0..3 {
            for play in recent.rows.as_slice() {
                let key = (play.at_ms, play.id);
                assert!(key < last);
                last = key;
                assert_eq!(play.at_ms, played_when);
                plays += 1;
            }
            let Some(next) = recent.next.take() else { break };
            let (status, body) = query(&fixture, &page_session, &stamp, None, 7, Some(wire::Page::Recent(next)));
            let admin::Reply::Done(result) = admin::read_reply(status, &body).unwrap()
                else { panic!("recent page refused") };
            recent = result;
        }
        assert_eq!(plays, 52);
        assert!(recent.next.is_none());
        assert_eq!(recent.rows.as_slice().len(), 2);

        let first_people = initial.people;
        let expected_first = accounts[..25].iter().copied();
        assert!(first_people.rows.as_slice().iter().map(|person| person.account.get()).eq(expected_first));
        let (status, body) = query(
            &fixture, &page_session, &stamp, None, 7,
            Some(wire::Page::People(first_people.next.unwrap())),
        );
        let admin::Reply::Done(people) = admin::read_reply::<wire::PeoplePage>(status, &body).unwrap()
            else { panic!("people page refused") };
        assert!(people.next.is_none());
        assert_eq!(people.rows.as_slice().len(), 1);
        assert_eq!(people.rows.as_slice()[0].account.get(), accounts[25]);
        assert_eq!(overview(&fixture, &page_session, &stamp, Some(member.person.id), 30).starts, 0);

        let removed = account::AccountId::new(accounts[25]).unwrap();
        delete_account(&fixture, &page_session, &stamp, removed);
        assert_eq!(overview(&fixture, &page_session, &stamp, Some(removed), 30).starts, 0);
        assert_eq!(overview(&fixture, &page_session, &stamp, None, 30).starts, 53);
    }

    #[test]
    #[ignore = "measure an overview over one heavy listener's year"]
    fn measure_listening_overview() {
        let mut fixture = Fixture::new("listening-measure");
        let code = fixture.set_up();
        let end = now();
        let mut keeper = open_store(&fixture, end);
        let account = keeper.account_named(EMAIL).unwrap().unwrap() as i64;
        keeper.write_data(end, |db| {
            let mut row = db.prepare(SEED)?;
            for n in 0..109_500 {
                let when = end - (n / 300) * DAY - (n % 300) * 1000 - 180_000;
                insert_seed(&mut row, account, [song(
                    n + 1, when, &format!("Song {}", n % 2000), &format!("Artist {}", n % 200),
                )])?;
            }
            Ok(((), true))
        }).unwrap();
        keeper.close();
        fixture.start_with_clock();
        let (page_session, stamp) = fixture.sign_in_with(with_code(code), 1, BROWSER);
        for scope in [None, Some(page_session.person.id)] {
            let start = Instant::now();
            let answer = overview(&fixture, &page_session, &stamp, scope, 90);
            let elapsed = start.elapsed().as_secs_f64() * 1000.0;
            assert_eq!(answer.starts, 27_000);
            eprintln!("90 days, {} scope: {:.1} ms for {} starts in a year of 109500",
                if scope.is_some() { "one account" } else { "all accounts" }, elapsed, answer.starts);
        }
    }
}

// ---- S22: recording with no temporary storage on the machine ----

/// SQLite's own files for the program, and none of the temporary files it would make for a
/// statement's or a savepoint's journal, a sort or a temporary table: each refused, as on a
/// machine with no temporary folder (the image's `scratch`), whatever this machine has.
/// Installed only in a child of this test program.
mod no_temp {
    use rusqlite::ffi;
    use std::ffi::c_int;
    use std::sync::OnceLock;

    static REAL: OnceLock<usize> = OnceLock::new();
    const TEMPORARY: c_int = ffi::SQLITE_OPEN_TEMP_DB | ffi::SQLITE_OPEN_TEMP_JOURNAL | ffi::SQLITE_OPEN_TRANSIENT_DB | ffi::SQLITE_OPEN_SUBJOURNAL | ffi::SQLITE_OPEN_SUPER_JOURNAL;

    unsafe extern "C" fn open(_: *mut ffi::sqlite3_vfs, name: ffi::sqlite3_filename, file: *mut ffi::sqlite3_file, flags: c_int, out: *mut c_int) -> c_int {
        if name.is_null() || flags & TEMPORARY != 0 {
            return ffi::SQLITE_IOERR_GETTEMPPATH;
        }
        let real = *REAL.get().unwrap() as *mut ffi::sqlite3_vfs;
        // SAFETY: the VFS SQLite found as its default, alive for the program's life.
        unsafe { ((*real).xOpen.unwrap())(real, name, file, flags, out) }
    }

    pub fn install() {
        // SAFETY: SQLite's own default VFS, copied whole but for its name and its open; the
        // copy is leaked, as SQLite keeps it for the program's life.
        unsafe {
            let real = ffi::sqlite3_vfs_find(std::ptr::null());
            assert!(!real.is_null());
            REAL.set(real as usize).unwrap();
            let mut shim: ffi::sqlite3_vfs = *real;
            shim.zName = c"journals-no-temporary-storage".as_ptr();
            shim.xOpen = Some(open);
            assert_eq!(ffi::sqlite3_vfs_register(Box::leak(Box::new(shim)), 1), ffi::SQLITE_OK);
        }
    }
}

/// The child: the server, in process, on a fixture's folders and port, its SQLite refused
/// every temporary file. It serves until the test that started it stops it.
#[test]
fn no_temp_server_child() {
    let (Ok(root), Ok(at)) = (std::env::var("S22_ROOT"), std::env::var("S22_LISTEN")) else { return };
    no_temp::install();
    let address: SocketAddr = at.parse().unwrap();
    assert!(address.ip().is_loopback());
    let mut fixture = Fixture {
        root: PathBuf::from(root), address, _lease: None, child_listen: address,
        child: None, clock_server: None, budget: None, recap_allowance: None, without_choices: false,
    };
    fixture.start_clock_on(address);
    loop {
        std::thread::sleep(Duration::from_secs(60));
    }
}

#[test]
fn one_account_records_past_10000_plays_with_no_temporary_storage() {
    // Before S22, recording one account's plays failed (503) at about 2,000 to 4,000 of them
    // on a machine with no temporary folder: each event is kept under a savepoint, and the
    // savepoint's journal spills to a temporary file once a page split makes it large.
    let mut fixture = Fixture::new("no-temp-recording");
    let code = fixture.set_up();
    // Kept in the fixture, which stops and reaps it whatever happens below.
    fixture.child = Some(launch(|| Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "no_temp_server_child", "--nocapture", "--test-threads=1"])
        .env("S22_ROOT", &fixture.root)
        .env("S22_LISTEN", fixture.address.to_string())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()).unwrap());
    fixture.wait_until_ready();
    let (who, stamp) = fixture.sign_in(with_code(code), 1);
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as u64;
    let mut n = 0;
    let mut refused = None;
    while n < 10_500 && refused.is_none() {
        let rows: Vec<Placed> = (0..25).map(|_| {
            n += 1;
            start(n, now - 20_000_000 + n, 0)
        }).collect();
        let sent = batch(&stamp, &rows);
        let (status, body) = send(&fixture, &who, &sent);
        if status != 200 {
            refused = Some((n, status));
            break;
        }
        assert_outcomes((status, body), &sent, &vec![Outcome::Taken; rows.len()]);
    }
    fixture.stop();
    assert_eq!(refused, None, "recording was refused (play, HTTP status)");
    assert_eq!(count(&fixture, "listening_events"), 10_500);
}

#[test]
fn recap_keeps_original_objects_and_holds_the_whole_call_until_account_acceptance() {
    let mut fixture = Fixture::new("recap-original");
    let code = fixture.set_up();
    fixture.start();
    let (who, stamp) = fixture.sign_in(with_code(code), 1);
    let (other_device, other_stamp) = fixture.sign_in(with_password(), 2);
    assert_eq!(who.notice, account::Notice::recording_at(account::Notice::GENRES_VERSION));
    assert_eq!(other_device.notice, who.notice);
    let old = start(1, 100, 0);
    assert_outcomes(send(&fixture, &who, &batch(&stamp, &[old.clone()])), &batch(&stamp, &[old]), &[Outcome::Taken]);
    let known = String::from_utf8(start(2, 200, 0).line().unwrap()).unwrap();
    let known = known.trim_end()
        .replacen('{', r#"{ "future"  : [1e2, "text"] ,"#, 1)
        .replacen(r#""event":{"#, r#""event":{ "unknown_payload": 1e999,"#, 1);
    let unknown = format!(r#"{{ "sequence": 3, "id":"{}", "at_ms":300, "event":{{"kind":"new_story", "value":1e-2}} }}"#, id(3).to_hex());
    let head = serde_json::to_string(&head(&stamp)).unwrap();
    let body = format!(r#"{{"head":{head},"life":{},"notice_version":4,"events":[{known},{unknown}]}}"#, stamp.life);
    let (status, held) = fixture.post("/nexus/api/events/send/recap", Some(&who), body.as_bytes());
    assert_eq!(status, 200);
    assert_eq!(json::<String>(&held, "$.done.result.kind"), "notice_needed");
    assert_eq!(count(&fixture, "listening_events"), 1);
    let accept = format!(r#"{{"head":{},"version":4}}"#, serde_json::to_string(&self::head(&other_stamp)).unwrap());
    assert_eq!(fixture.post("/nexus/api/events/recap/notice", Some(&other_device), accept.as_bytes()).0, 200);
    let (status, reply) = fixture.post("/nexus/api/events/send/recap", Some(&who), body.as_bytes());
    assert_eq!(status, 200);
    assert_eq!(json::<String>(&reply, "$.done.result.kind"), "events");
    let connection = fixture.db();
    let mut statement = connection.prepare("SELECT raw_event, is_start FROM listening_events ORDER BY row_id").unwrap();
    let rows: Vec<(Option<String>, i64)> = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?))).unwrap().collect::<Result<_, _>>().unwrap();
    assert_eq!(rows, [(None, 1), (Some(known), 1), (Some(unknown), 0)]);
    assert_eq!(json::<i64>(&fixture.stats(&who, &stamp, None), "$.done.result.starts"), 2);
}

fn recap_notice(fixture: &Fixture, who: &SignedIn, stamp: &Stamp, version: Option<u64>) -> (u16, Vec<u8>) {
    let body = serde_json::json!({"head":head(stamp),"version":version}).to_string();
    fixture.post("/nexus/api/events/recap/notice", Some(who), body.as_bytes())
}

fn recap_upload(fixture: &Fixture, who: &SignedIn, stamp: &Stamp, events: &[String]) -> (u16, Vec<u8>) {
    fixture.post("/nexus/api/events/send/recap", Some(who), recap_body(stamp, events).as_bytes())
}

fn recap_body(stamp: &Stamp, events: &[String]) -> String {
    format!(r#"{{"head":{},"life":{},"notice_version":4,"events":[{}]}}"#,
        serde_json::to_string(&head(stamp)).unwrap(), stamp.life, events.join(","))
}

fn future_event(n: u64, size: usize) -> String {
    let start = format!(r#"{{"id":"{}","at_ms":100,"sequence":{},"event":{{"kind":"future","fact":""#,id(n).to_hex(),n);
    let tail = "\"}}";
    assert!(size >= start.len() + tail.len());
    format!("{start}{}{tail}", "x".repeat(size - start.len() - tail.len()))
}

#[test]
fn recap_upload_limits_hold_batches_whole_and_keep_legacy_open() {
    let mut fixture = Fixture::new("recap-limits");
    fixture.recap_allowance = Some(1024);
    let code = fixture.set_up();
    fixture.start();
    let (who, stamp) = fixture.sign_in(with_code(code), 1);
    assert_eq!(recap_notice(&fixture, &who, &stamp, Some(4)).0, 200);
    let (status, body) = recap_upload(&fixture, &who, &stamp, &[future_event(1, 200), future_event(2, 700)]);
    assert_eq!(status, 200);
    assert_eq!(json::<String>(&body, "$.done.result.kind"), "account_full");
    assert_eq!(count(&fixture, "listening_events"), 0);
    let (_, body) = recap_notice(&fixture, &who, &stamp, None);
    assert_eq!(json::<i64>(&body, "$.done.result.account_full"), 1);
    let legacy = batch(&stamp, &[start(9, 900, 0)]);
    assert_outcomes(send(&fixture, &who, &legacy), &legacy, &[Outcome::Taken]);
    fixture.stop();
    fixture.recap_allowance = Some(1_000_000);
    fill_test_database(&fixture);
    fixture.budget = Some(1_000_000);
    fixture.start();
    let (_, body) = recap_upload(&fixture, &who, &stamp, &[future_event(1, 200)]);
    assert_eq!(json::<String>(&body, "$.done.result.kind"), "data_full");
    assert_eq!(count(&fixture, "listening_events"), 1);
    assert_eq!(count(&fixture, "listening_device_labels"), 0);
}

#[test]
fn recap_five_hundred_rows_at_the_batch_cap_and_a_row_at_eight_kib() {
    let mut fixture = Fixture::new("recap-caps");
    let code = fixture.set_up();
    fixture.start();
    let (who, stamp) = fixture.sign_in(with_code(code), 1);
    assert_eq!(recap_notice(&fixture, &who, &stamp, Some(4)).0, 200);
    let mut rows: Vec<_> = (1..=499).map(|id| future_event(id, 1040)).collect();
    rows.push(future_event(500, 200));
    let remaining = events::BATCH_BYTES - recap_body(&stamp, &rows).len();
    rows[499] = future_event(500, 200 + remaining);
    assert_eq!(recap_body(&stamp, &rows).len(), events::BATCH_BYTES);
    let (status, reply) = recap_upload(&fixture, &who, &stamp, &rows);
    assert_eq!(status, 200);
    assert_eq!(json::<String>(&reply, "$.done.result.result.answers[#-1].outcome"), "taken");
    assert_eq!(count(&fixture, "listening_events"), 500);
    let (_, reply) = recap_upload(&fixture, &who, &stamp, &[
        future_event(501, 8192), future_event(502, 8193),
    ]);
    assert_eq!(json::<String>(&reply, "$.done.result.result.answers[0].outcome"), "taken");
    assert_eq!(json::<String>(&reply, "$.done.result.result.answers[1].outcome"), "refused");
    assert_eq!(count(&fixture, "listening_events"), 501);
}

#[test]
fn recap_history_erase_removes_raw_rows_and_device_labels_and_clears_charge() {
    let mut fixture = Fixture::new("recap-erase");
    fixture.recap_allowance = Some(1024);
    let code = fixture.set_up();
    fixture.start();
    let (who, stamp) = fixture.sign_in(with_code(code), 1);
    assert_eq!(recap_notice(&fixture, &who, &stamp, Some(4)).0, 200);
    assert_eq!(recap_upload(&fixture, &who, &stamp, &[future_event(1, 200)]).0, 200);
    assert_eq!(count(&fixture, "listening_device_labels"), 1);

    let (_, full) = recap_upload(&fixture, &who, &stamp, &[future_event(2, 700)]);
    assert_eq!(json::<String>(&full, "$.done.result.kind"), "account_full");
    let (_, full) = recap_notice(&fixture, &who, &stamp, None);
    assert_eq!(json::<i64>(&full, "$.done.result.account_full"), 1);

    let revision = json::<i64>(&fixture.stats(&who, &stamp, None), "$.done.result.account_revision") as u64;
    let id = RequestId::new(17).unwrap();
    let grant = account::encode(&GrantRequest {
        head: head(&stamp), password: Password::presented(PASSWORD).unwrap(),
        change: GrantChange::DeleteListeningData { account: who.person.id, target_revision: revision, request_id: id },
    }).unwrap();
    let (status, body) = fixture.post(account::GRANT, Some(&who), grant.bytes());
    let Reply::Done { result: GrantIssued { grant }, .. } = account::read_reply::<GrantIssued>(status, &body).unwrap() else {
        panic!("grant refused");
    };
    let delete = account::encode(&DeleteListeningData {
        head: head(&stamp), request_id: id,
        change: DeleteListeningDataTarget { account: who.person.id, target_revision: revision }, grant,
    }).unwrap();
    assert_eq!(fixture.post(account::DELETE_LISTENING_DATA, Some(&who), delete.bytes()).0, 200);
    assert_eq!(count(&fixture, "listening_events"), 0);
    assert_eq!(count(&fixture, "listening_device_labels"), 0);
    let state: (i64, i64) = fixture.db().query_row("SELECT recap_bytes, recap_notice_version FROM accounts", [],
        |row| Ok((row.get(0)?, row.get(1)?))).unwrap();
    assert_eq!(state, (0, 4));
    let (_, open) = recap_notice(&fixture, &who, &stamp, None);
    assert_eq!(json::<i64>(&open, "$.done.result.account_full"), 0);

    use events::recap::ResultOfUpload;
    let (status, reply) = recap_upload(&fixture, &who, &stamp, &[future_event(2, 700)]);
    let Reply::RefusedWithReceipt(refused) = account::read_reply::<ResultOfUpload>(status, &reply).unwrap()
        else { panic!("the old life must get a stamped refusal"); };
    assert_eq!(refused.receipt().stamp.life, stamp.life + 1);
    assert_eq!(count(&fixture, "listening_events"), 0);
    let accepted = recap_upload(&fixture, &who, &refused.receipt().stamp, &[future_event(2, 700)]);
    assert_recap_outcomes(accepted, &["taken"]);
}

#[test]
fn recap_allowance_cannot_exceed_the_data_budget() {
    let fixture = Fixture::new("recap-allowance-setting");
    let output = launch(|| fixture.program().env("NEXUS_DATA_BUDGET", "1MB").env("NEXUS_RECAP_ALLOWANCE", "2MB")
        .args(["set-up", EMAIL, "Fixture"]).output()).unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("NEXUS_RECAP_ALLOWANCE must be at or below NEXUS_DATA_BUDGET"));
}

#[test]
fn recap_form_nine_is_atomic_at_each_schema_step_and_refused_by_the_form_eight_opener() {
    use nexus_music_server::store::data::{Data, MIGRATIONS, Migration, Opened};
    use nexus_core::nexus::proto::BackendId;
    let fixture = Fixture::new("recap-form-nine");
    let root = fixture.root.join("data");
    let old = &MIGRATIONS[..8];
    let steps = MIGRATIONS[8].sql.to_owned();
    assert_eq!(MIGRATIONS[8].form, 9);
    let backend = BackendId::from_bytes([3; 16]);
    for end in steps.match_indices(";\n").map(|(offset, _)| offset + 1) {
        if steps[..end].contains("BEGIN") && !steps[..end].contains("END;") { continue; }
        let inserted_failure = format!("{}\nINSERT INTO missing_table VALUES (1);", &steps[..end]);
        let mut withheld = old.to_vec();
        withheld.push(Migration { form: 9, sql: inserted_failure.leak() });
        if !root.join("nexus.db").exists() {
            Data::create_with(&root, &backend, 1000, old).unwrap().close();
        }
        assert!(Data::open_with(&root, end as u64 + 3000, &withheld).is_err());
        let Opened::Open(still_old) = Data::open_with(&root, 1000, old).unwrap() else { panic!("missing data"); };
        assert_eq!(still_old.form().unwrap(), 8);
        assert!(still_old.connection().prepare("SELECT raw_event FROM listening_events").is_err());
        still_old.close();
    }
    let Opened::Open(new) = Data::open_with(&root, 9000, &MIGRATIONS[..9]).unwrap() else { panic!("missing data"); };
    assert_eq!(new.form().unwrap(), 9);
    new.close();
    let before = std::fs::read(root.join("nexus.db")).unwrap();
    let error = Data::open_with(&root, 10000, old).err().unwrap();
    assert!(error.contains("newer Nexus server"));
    assert_eq!(std::fs::read(root.join("nexus.db")).unwrap(), before);
}

fn assert_recap_outcomes(reply: (u16, Vec<u8>), expected: &[&str]) {
    let (status, body) = reply;
    assert_eq!(status, 200);
    assert_eq!(json::<String>(&body, "$.done.result.kind"), "events");
    for (index, outcome) in expected.iter().enumerate() {
        assert_eq!(json::<String>(&body, &format!("$.done.result.result.answers[{index}].outcome")), *outcome);
    }
}

#[test]
fn recap_does_not_accept_a_notice_the_server_does_not_hold() {
    let mut fixture = Fixture::new("recap-future-notice");
    let code = fixture.set_up();
    fixture.start();
    let (who, stamp) = fixture.sign_in(with_code(code), 1);
    assert_eq!(recap_notice(&fixture, &who, &stamp, Some(5)).0, 400);
    let (_, body) = recap_notice(&fixture, &who, &stamp, None);
    assert_eq!(json::<i64>(&body, "$.done.result.version"), 0);
    assert_eq!(recap_notice(&fixture, &who, &stamp, Some(4)).0, 200);
}

#[test]
fn recap_keeps_future_values_and_rejects_wrong_types() {
    let mut fixture = Fixture::new("recap-future-values");
    let code = fixture.set_up();
    fixture.start();
    let (who, stamp) = fixture.sign_in(with_code(code), 1);
    assert_eq!(recap_notice(&fixture, &who, &stamp, Some(4)).0, 200);
    let start_row = |n| String::from_utf8(start(n, 100, 0).line().unwrap()).unwrap().trim_end().to_owned();
    let repeat = start_row(1).replacen(r#""event":{"#, r#""event":{"repeat":"until_dawn","#, 1);
    let source = start_row(2).replacen(r#""kind":"album""#, r#""kind":"future_source""#, 1);
    let stop = format!(r#"{{"id":"{}","at_ms":200,"sequence":3,"event":{{"kind":"stop","start":"{}","position_ms":50,"duration_ms":500,"heard_ms":50,"why":{{"kind":"new_reason"}}}}}}"#,
        id(3).to_hex(), id(1).to_hex());
    let wrong = start_row(4).replacen(r#""event":{"#, r#""event":{"repeat":true,"#, 1);
    assert_recap_outcomes(recap_upload(&fixture, &who, &stamp, &[repeat.clone(), source.clone(), stop.clone(), wrong]),
        &["taken", "taken", "taken", "refused"]);
    let db = fixture.db();
    let mut query = db.prepare("SELECT raw_event, line, is_start FROM listening_events ORDER BY row_id").unwrap();
    let rows: Vec<(String, String, i64)> = query.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .unwrap().collect::<Result<_, _>>().unwrap();
    assert_eq!(rows.iter().map(|row| row.0.as_str()).collect::<Vec<_>>(), [repeat, source, stop]);
    assert_eq!(rows[0].2, 1);
    assert!(!rows[0].1.contains("until_dawn"));
    assert_eq!(rows[1].2, 1);
    assert!(serde_json::from_str::<serde_json::Value>(&rows[1].1).unwrap()["event"].get("from").is_none());
    assert_eq!(json::<String>(rows[2].1.as_bytes(), "$.event.why.kind"), "unknown");
    assert_eq!(json::<i64>(rows[2].1.as_bytes(), "$.event.heard_ms"), 50);
}

fn recap_row_storage(fixture: &Fixture) -> (String, i64, i64) {
    fixture.db().query_row(
        "SELECT raw_event, received_ms, recap_bytes FROM listening_events JOIN accounts ON accounts.number = listening_events.account WHERE raw_event IS NOT NULL",
        [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    ).unwrap()
}

#[test]
fn recap_retry_keeps_the_original_bytes_time_and_charge_and_refuses_id_collisions() {
    let mut fixture = Fixture::new("recap-retry");
    let code = fixture.set_up();
    let clock = fixture.start_with_clock();
    let (who, stamp) = fixture.sign_in(with_code(code), 1);
    let (other, other_stamp) = fixture.sign_in(with_password(), 2);
    assert_eq!(recap_notice(&fixture, &who, &stamp, Some(4)).0, 200);

    let raw = future_event(1, 200);
    assert_recap_outcomes(recap_upload(&fixture, &who, &stamp, std::slice::from_ref(&raw)), &["taken"]);
    let initial = recap_row_storage(&fixture);
    assert_eq!(initial.0, raw);
    clock.fetch_add(5000, Ordering::SeqCst);
    let modified = future_event(1, 300);
    assert_recap_outcomes(recap_upload(&fixture, &who, &stamp, &[modified]), &["taken"]);
    assert_eq!(recap_row_storage(&fixture), initial);
    assert_recap_outcomes(recap_upload(&fixture, &other, &other_stamp, &[raw]), &["refused"]);

    let legacy = batch(&other_stamp, &[start(2, 200, 0)]);
    assert_outcomes(send(&fixture, &other, &legacy), &legacy, &[Outcome::Taken]);
    let stored: (Option<String>, Option<i64>) = fixture.db().query_row(
        "SELECT raw_event, received_ms FROM listening_events WHERE raw_event IS NULL",
        [], |row| Ok((row.get(0)?, row.get(1)?)),
    ).unwrap();
    assert_eq!(stored, (None, None));
    assert_eq!(count(&fixture, "listening_device_labels"), 1);
    assert_recap_outcomes(recap_upload(&fixture, &other, &other_stamp, &[future_event(2, 200)]), &["refused"]);
    assert_eq!(count(&fixture, "listening_events"), 2);
    assert_eq!(recap_row_storage(&fixture), initial);
}

#[test]
fn recap_history_held_keeps_rows_labels_and_charge_when_the_life_moves() {
    let mut fixture = Fixture::new("recap-history-held");
    let code = fixture.set_up();
    fixture.start();
    let (who, stamp) = fixture.sign_in(with_code(code), 1);
    assert_eq!(recap_notice(&fixture, &who, &stamp, Some(4)).0, 200);
    assert_recap_outcomes(recap_upload(&fixture, &who, &stamp, &[future_event(1, 200)]), &["taken"]);
    let initial = recap_row_storage(&fixture);
    let label = |fixture: &Fixture| fixture.db().query_row(
        "SELECT device, name, kind FROM listening_device_labels",
        [], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?)),
    ).unwrap();
    let initial_label = label(&fixture);
    fixture.stop();
    // Exercise the same stored-state transition the restore fence writes.
    // An explicit owner erase clears history_held and is tested separately.
    fixture.db().execute("UPDATE accounts SET life = life + 1, history_held = 1", []).unwrap();
    assert_eq!(recap_row_storage(&fixture), initial);
    assert_eq!(label(&fixture), initial_label);
}

#[test]
fn recap_starts_with_future_facts_count_in_totals_and_overview() {
    let mut fixture = Fixture::new("recap-future-starts");
    let code = fixture.set_up();
    fixture.start();
    let (who, stamp) = fixture.sign_in(with_code(code), 1);
    assert_eq!(recap_notice(&fixture, &who, &stamp, Some(4)).0, 200);
    let examples = [
        ("from", r#""kind":"album""#, r#""kind":"unrecognised_source""#),
        ("began", r#""pressed_here""#, r#""unrecognised_trigger""#),
        ("sound", r#""streamed""#, r#""unrecognised_sound""#),
    ];
    for (index, (field, old, new)) in examples.into_iter().enumerate() {
        let number = (index + 1) as u64;
        let original = String::from_utf8(start(number, 100 + number, 0).line().unwrap()).unwrap();
        let future = original.trim_end().replacen(old, new, 1);
        assert_recap_outcomes(recap_upload(&fixture, &who, &stamp, std::slice::from_ref(&future)), &["taken"]);
        let (raw, line): (String, String) = fixture.db().query_row(
            "SELECT raw_event, line FROM listening_events WHERE event_id = ?1 AND is_start = 1",
            [id(number).to_hex()], |row| Ok((row.get(0)?, row.get(1)?)),
        ).unwrap();
        assert_eq!(raw, future);
        assert!(serde_json::from_str::<serde_json::Value>(&line).unwrap()["event"].get(field).is_none());
        assert_eq!(overview(&fixture, &who, &stamp, 0, 1000).0.starts, number);
        let stats = fixture.stats(&who, &stamp, None);
        assert_eq!(json::<i64>(&stats, "$.done.result.starts"), number as i64);
        let Reply::Done { result, .. } = account::read_reply::<events::StatsPage>(200, &stats).unwrap()
            else { panic!("the released stats shape must still be readable"); };
        assert_eq!(result.recent.len(), number as usize);
    }
}

#[test]
fn a_shipped_apps_unmeasured_stop_does_not_change_the_measured_play() {
    let mut fixture = Fixture::new("recap-downgrade-extra-stop");
    let code = fixture.set_up();
    fixture.start();
    let (who, stamp) = fixture.sign_in(with_code(code), 1);
    let legacy = batch(&stamp, &[start(1, 100, 0)]);
    assert_outcomes(send(&fixture, &who, &legacy), &legacy, &[Outcome::Taken]);
    assert_eq!(recap_notice(&fixture, &who, &stamp, Some(4)).0, 200);

    let measured = events::recap::Checkpoint {
        start: id(1), life: stamp.life, opened: 1, position_ms: 70_000, heard_ms: Some(70_000),
    };
    let stop = events::recap::recovered_stop(id(1), stamp.life, 1, Some(measured), id(2), 70_100)
        .unwrap().place(2).unwrap();
    let raw = String::from_utf8(stop.line().unwrap()).unwrap();
    assert_recap_outcomes(recap_upload(&fixture, &who, &stamp, &[raw]), &["taken"]);
    let before = overview(&fixture, &who, &stamp, 0, 100_000).0;
    assert_eq!((before.starts, before.heard_ms), (1, 70_000));
    let read_totals = || {
        let body = fixture.stats(&who, &stamp, None);
        let Reply::Done { result, .. } = account::read_reply::<events::StatsPage>(200, &body).unwrap()
            else { panic!("expected listening totals"); };
        result
    };
    let totals = read_totals();

    // A shipped writer can see the legacy Start but cannot see its recap Stop.
    let stop = events::end_open_start(id(1), None, id(3), 70_200).unwrap().place(3).unwrap();
    let legacy = batch(&stamp, &[stop]);
    assert_outcomes(send(&fixture, &who, &legacy), &legacy, &[Outcome::Taken]);
    assert_eq!(overview(&fixture, &who, &stamp, 0, 100_000).0, before);
    assert_eq!(read_totals(), totals);
}

/// H1: a history a put-back copy brought back, over the program's own calls.
mod held_history {
    use super::*;
    use nexus_core::nexus::events::held::{self, Answer, History, Now};
    use nexus_music_server::store::{copies, keeper};

    const DENIED: &str = r#"{"refused":{"not_allowed":"denied"}}"#;

    fn now_ms() -> u64 {
        SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as u64
    }

    fn ask(fixture: &Fixture, who: Option<&SignedIn>, stamp: &Stamp, answer: Option<Answer>) -> (u16, Vec<u8>) {
        fixture.post(held::PATH, who, account::encode(&held::Request { head: head(stamp), answer }).unwrap().bytes())
    }

    fn history(reply: (u16, Vec<u8>)) -> History {
        match account::read_reply::<Now>(reply.0, &reply.1).unwrap() {
            Reply::Done { result, .. } => result.history,
            refused => panic!("{refused:?}"),
        }
    }

    fn delete_again(password: &str) -> Option<Answer> {
        Some(Answer::DeleteAgain { request_id: RequestId::new(7).unwrap(), password: Password::presented(password).unwrap() })
    }

    fn revision(who: &SignedIn) -> u64 { who.person.revision }

    /// "Delete my listening data", as every app out there does it: the two old calls.
    fn delete(fixture: &Fixture, who: &SignedIn, stamp: &Stamp) -> u16 {
        let request_id = RequestId::new(17).unwrap();
        let grant = account::encode(&GrantRequest {
            head: head(stamp), password: Password::presented(PASSWORD).unwrap(),
            change: GrantChange::DeleteListeningData { account: who.person.id, target_revision: revision(who), request_id },
        }).unwrap();
        let (status, body) = fixture.post(account::GRANT, Some(who), grant.bytes());
        let Reply::Done { result: GrantIssued { grant }, .. } = account::read_reply(status, &body).unwrap() else { panic!("grant refused") };
        let delete = account::encode(&DeleteListeningData {
            head: head(stamp), request_id, grant,
            change: DeleteListeningDataTarget { account: who.person.id, target_revision: revision(who) },
        }).unwrap();
        fixture.post(account::DELETE_LISTENING_DATA, Some(who), delete.bytes()).0
    }

    /// Two people with a play each (the first an admin, with a recap row too); a copy; the
    /// first deletes their history; the copy put back; both signed in again.
    struct Held { fixture: Fixture, who: (SignedIn, Stamp), other: (SignedIn, Stamp) }

    fn other_password() -> Credential {
        Credential::Password { email: Email::new(OTHER).unwrap(), password: Password::presented(PASSWORD).unwrap() }
    }

    fn held(name: &str) -> Held {
        let mut fixture = Fixture::new(name);
        let code = fixture.set_up();
        let other = fixture.other();
        fixture.start();
        let (who, stamp) = fixture.sign_in(with_code(code), 1);
        let (other, other_stamp) = fixture.sign_in(with_code(other), 2);
        assert_eq!(recap_notice(&fixture, &who, &stamp, Some(4)).0, 200);
        for (who, stamp, n) in [(&who, &stamp, 1), (&other, &other_stamp, 2)] {
            let play = batch(stamp, &[start(n, 100, 0)]);
            assert_outcomes(send(&fixture, who, &play), &play, &[Outcome::Taken]);
            assert_eq!(history(ask(&fixture, Some(who), stamp, None)), History::Open, "nothing is held yet");
        }
        assert_recap_outcomes(recap_upload(&fixture, &who, &stamp, &[future_event(3, 200)]), &["taken"]);
        let copy = copies::nightly(&fixture.root.join("data"), now_ms()).unwrap();
        assert_eq!(delete(&fixture, &who, &stamp), 200);
        assert_eq!(count(&fixture, "listening_events"), 1);
        fixture.stop();
        keeper::put_back(&fixture.root.join("state"), &fixture.root.join("data"), &copy.path, now_ms() + 180_000).unwrap();
        fixture.start();
        let who = fixture.sign_in(with_password(), 1);
        let other = fixture.sign_in(other_password(), 2);
        assert_eq!(who.1.life, stamp.life + 1, "the deletion is still known");
        Held { fixture, who, other }
    }

    fn kept(fixture: &Fixture, who: &SignedIn) -> i64 {
        fixture.db().query_row("SELECT count(*) FROM listening_events WHERE account = ?1", [who.person.id.get() as i64], |row| row.get(0)).unwrap()
    }

    /// What an app that never asks is told, exactly as before H1.
    fn as_ever(held: &Held) {
        let (who, stamp) = (&held.who.0, &held.who.1);
        let play = batch(stamp, &[start(9, 900, 0)]);
        let stats = page(stamp, None);
        for (path, body) in [
            (events::SEND_PATH, play.write().unwrap().bytes().to_vec()),
            (events::recap::PATH, recap_body(stamp, &[future_event(8, 200)]).into_bytes()),
            (events::STATS_PATH, stats.bytes().to_vec()),
        ] {
            let (status, body) = held.fixture.post(path, Some(who), &body);
            assert_eq!((status, std::str::from_utf8(&body).unwrap()), (403, DENIED), "{path}");
        }
    }

    #[test]
    fn only_the_person_whose_history_it_is_is_told_and_may_answer() {
        let held = held("held-whose");
        let (fixture, (who, stamp), (other, other_stamp)) = (&held.fixture, &held.who, &held.other);
        as_ever(&held);
        assert_eq!(history(ask(fixture, Some(who), stamp, None)), History::Held);
        as_ever(&held);

        // Another account has no history to answer for, and cannot answer for somebody else.
        assert_eq!(history(ask(fixture, Some(other), other_stamp, None)), History::Open);
        for answer in [Some(Answer::Keep {}), delete_again(PASSWORD)] {
            assert_eq!(ask(fixture, Some(other), other_stamp, answer).0, 403);
        }
        // Nobody signed in, and an admin's page (its own kind of session): refused.
        let (admin, admin_stamp) = fixture.sign_in_with(with_password(), 3, BROWSER);
        for answer in [None, Some(Answer::Keep {}), delete_again(PASSWORD)] {
            let body = account::encode(&held::Request { head: head(stamp), answer }).unwrap();
            assert_eq!(fixture.post(held::PATH, None, body.bytes()).0, 401);
        }
        for answer in [None, Some(Answer::Keep {}), delete_again(PASSWORD)] {
            let body = account::encode(&held::Request { head: head(&admin_stamp), answer }).unwrap();
            assert_eq!(fixture.post_with(held::PATH, Some(&admin), BROWSER, body.bytes()).0, 403);
        }
        // A wrong password answers nothing.
        assert_eq!(ask(fixture, Some(who), stamp, delete_again("not the password at all")).0, 403);
        assert_eq!(history(ask(fixture, Some(who), stamp, None)), History::Held);
        assert_eq!((kept(fixture, who), kept(fixture, other)), (2, 1));
        assert_eq!(overview(fixture, other, other_stamp, 0, 1_000).0.starts, 1);
    }

    #[test]
    fn kept_it_is_read_and_added_to_again_and_an_answer_is_taken_once() {
        let mut held = held("held-keep");
        // The server started again meanwhile: it is held still.
        held.fixture.stop();
        held.fixture.start();
        let (fixture, (who, stamp)) = (&held.fixture, &held.who);
        as_ever(&held);
        assert_eq!(history(ask(fixture, Some(who), stamp, Some(Answer::Keep {}))), History::Open);
        assert_eq!(ask(fixture, Some(who), stamp, Some(Answer::Keep {})).0, 403, "there is nothing to answer now");
        assert_eq!(ask(fixture, Some(who), stamp, delete_again(PASSWORD)).0, 403, "a late answer does not undo the first");
        let plays = batch(stamp, &[start(9, 900, 0), start(10, 950, 0)]);
        for _ in 0..2 {
            assert_outcomes(send(fixture, who, &plays), &plays, &[Outcome::Taken; 2]);
        }
        assert_eq!(overview(fixture, who, stamp, 0, 1_000).0.starts, 3);
        assert_eq!(delete(fixture, who, stamp), 200, "it can be deleted as ever");
        assert_eq!((kept(fixture, who), count(fixture, "listening_events")), (0, 1));
        let log = held.fixture.stop();
        assert_eq!(log.matches("was kept: its person said so").count(), 1);
        for private in [EMAIL, OTHER, "Journal owner", TITLE, PASSWORD] { assert!(!log.contains(private)); }
    }

    /// The plays a device kept while it was held were made after the deletion: they go up
    /// after "delete it again" too, so the life they were made under stays.
    #[test]
    fn deleted_again_only_what_the_copy_brought_back_goes() {
        let mut held = held("held-again");
        let (fixture, (who, stamp), (other, _)) = (&held.fixture, &held.who, &held.other);
        let (status, body) = ask(fixture, Some(who), stamp, delete_again(PASSWORD));
        let Reply::Done { result, receipt } = account::read_reply::<Now>(status, &body).unwrap() else { panic!("refused") };
        assert_eq!((result.history, receipt.stamp.life), (History::Open, stamp.life));
        assert_eq!((kept(fixture, who), kept(fixture, other)), (0, 1));
        assert_eq!(json::<i64>(&fixture.stats(who, stamp, None), "$.done.result.starts"), 0);
        let labels: i64 = fixture.db().query_row("SELECT count(*) FROM listening_device_labels", [], |row| row.get(0)).unwrap();
        let recap: (i64, i64) = fixture.db().query_row("SELECT recap_bytes, recap_notice_version FROM accounts WHERE number = ?1",
            [who.person.id.get() as i64], |row| Ok((row.get(0)?, row.get(1)?))).unwrap();
        assert_eq!((labels, recap), (0, (0, 4)), "the yes to the recap stays, as it does at any deletion");
        let plays = batch(stamp, &[start(9, 900, 0), start(10, 950, 0)]);
        assert_outcomes(send(fixture, who, &plays), &plays, &[Outcome::Taken; 2]);
        assert_recap_outcomes(recap_upload(fixture, who, stamp, &[future_event(8, 200)]), &["taken"]);
        assert_eq!(json::<i64>(&fixture.stats(who, stamp, None), "$.done.result.starts"), 2);
        let log = held.fixture.stop();
        assert_eq!(log.matches("was deleted again: its person said so").count(), 1);
        for private in [EMAIL, OTHER, "Journal owner", TITLE, PASSWORD] { assert!(!log.contains(private)); }
        held.fixture.start();
        assert_eq!(history(ask(&held.fixture, Some(&held.who.0), &held.who.1, None)), History::Open);
    }

    /// The calls an app before H1 deletes with do what they did: the life moves on.
    #[test]
    fn an_older_app_s_deletion_of_a_held_history_is_as_it_was() {
        let held = held("held-older");
        let (fixture, (who, stamp)) = (&held.fixture, &held.who);
        assert_eq!(delete(fixture, who, stamp), 200);
        let (status, body) = ask(fixture, Some(who), stamp, None);
        let Reply::Done { result, receipt } = account::read_reply::<Now>(status, &body).unwrap() else { panic!("refused") };
        assert_eq!((result.history, receipt.stamp.life, kept(fixture, who)), (History::Open, stamp.life + 1, 0));
    }

    /// The night's copy made while it was held, and put back after the answer: held again.
    #[test]
    fn a_copy_made_while_held_is_asked_about_again() {
        let mut held = held("held-copy");
        let copy = copies::nightly(&held.fixture.root.join("data"), now_ms()).unwrap();
        assert_eq!(history(ask(&held.fixture, Some(&held.who.0), &held.who.1, delete_again(PASSWORD))), History::Open);
        held.fixture.stop();
        keeper::put_back(&held.fixture.root.join("state"), &held.fixture.root.join("data"), &copy.path, now_ms() + 360_000).unwrap();
        held.fixture.start();
        let (who, stamp) = held.fixture.sign_in(with_password(), 1);
        assert_eq!(kept(&held.fixture, &who), 2);
        assert_eq!(history(ask(&held.fixture, Some(&who), &stamp, None)), History::Held);
    }
}

/// A2 (19 Dec): yearly recap recording on by default. `shown` is sent when the person pressed OK
/// on the one-time notice; `off` when they pressed Switch off, or later in Settings.
mod recap_choice {
    use super::*;

    const CHOICE: &str = "/nexus/api/events/recap/choice";

    fn choose(fixture: &Fixture, who: &SignedIn, stamp: &Stamp, choice: Option<&str>) -> (u16, Vec<u8>) {
        let body = serde_json::json!({"head": head(stamp), "choice": choice}).to_string();
        fixture.post(CHOICE, Some(who), body.as_bytes())
    }

    /// The state as the choice call answers it: (recording, version, in comparisons).
    fn state(reply: (u16, Vec<u8>)) -> (String, i64, i64) {
        assert_eq!(reply.0, 200, "{}", String::from_utf8_lossy(&reply.1));
        let body = &reply.1;
        (json(body, "$.done.result.recording"), json(body, "$.done.result.version"), json(body, "$.done.result.in_comparisons"))
    }

    fn old_version(fixture: &Fixture, who: &SignedIn, stamp: &Stamp, accept: bool) -> i64 {
        let (status, body) = recap_notice(fixture, who, stamp, accept.then_some(4));
        assert_eq!(status, 200);
        json(&body, "$.done.result.version")
    }

    /// (told, off, out, accepted) as stored.
    fn facts(fixture: &Fixture) -> (Option<i64>, Option<i64>, i64, Option<i64>) {
        fixture.db().query_row(
            "SELECT recap_told_ms, recap_off_ms, recap_compare_out, recap_notice_accepted_ms FROM accounts WHERE email = ?1",
            [EMAIL], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        ).unwrap()
    }

    fn play_row(n: u64, at: u64) -> String {
        String::from_utf8(start(n, at, 0).line().unwrap()).unwrap().trim_end().to_owned()
    }

    fn action_row(n: u64, at: u64) -> String {
        format!(r#"{{"id":"{}","at_ms":{at},"sequence":{n},"event":{{"kind":"future","fact":"x"}}}}"#, id(n).to_hex())
    }

    /// (raw kept, received kept, line) of an event, by its number.
    fn stored(fixture: &Fixture, n: u64) -> (bool, bool, String) {
        fixture.db().query_row(
            "SELECT raw_event IS NOT NULL, received_ms IS NOT NULL, line FROM listening_events WHERE event_id = ?1",
            [id(n).to_hex()], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        ).unwrap()
    }

    fn charge(fixture: &Fixture) -> i64 {
        fixture.db().query_row("SELECT recap_bytes FROM accounts WHERE email = ?1", [EMAIL], |row| row.get(0)).unwrap()
    }

    #[test]
    fn the_server_says_it_takes_choices() {
        let capabilities = nexus_music_server::hello(nexus_core::nexus::proto::BackendId::from_bytes([1; 16]));
        assert!(capabilities.does(events::recap::CHOICE_CAPABILITY));
        assert_eq!(events::recap::CHOICE_PATH, CHOICE);
    }

    #[test]
    fn an_unanswered_account_is_held_until_ok_is_pressed_then_recorded_and_each_choice_repeats_safely() {
        let mut fixture = Fixture::new("a2-states");
        let code = fixture.set_up();
        fixture.start();
        let (who, stamp) = fixture.sign_in(with_code(code), 1);
        assert_eq!(state(choose(&fixture, &who, &stamp, None)), ("not_told".into(), 0, 1));
        let (_, held) = recap_upload(&fixture, &who, &stamp, &[play_row(1, 100)]);
        assert_eq!(json::<String>(&held, "$.done.result.kind"), "notice_needed");

        assert_eq!(state(choose(&fixture, &who, &stamp, Some("shown"))), ("on".into(), 0, 1));
        let told = facts(&fixture).0.expect("the time OK was pressed");
        assert_eq!(state(choose(&fixture, &who, &stamp, Some("shown"))), ("on".into(), 0, 1));
        assert_eq!(facts(&fixture), (Some(told), None, 0, None), "a repeat changes nothing; default-on is no Accept");
        assert_eq!(old_version(&fixture, &who, &stamp, false), 0, "an old app sees it not accepted");
        assert_recap_outcomes(recap_upload(&fixture, &who, &stamp, &[play_row(1, 100)]), &["taken"]);
        assert!(stored(&fixture, 1).0, "on by default keeps the recap form");

        assert_eq!(state(choose(&fixture, &who, &stamp, Some("leave_comparisons"))), ("on".into(), 0, 0));
        assert_eq!(state(choose(&fixture, &who, &stamp, Some("leave_comparisons"))), ("on".into(), 0, 0));
        assert_eq!(state(choose(&fixture, &who, &stamp, Some("rejoin_comparisons"))), ("on".into(), 0, 1));

        assert_eq!(state(choose(&fixture, &who, &stamp, Some("off"))), ("off".into(), 0, 1));
        let off = facts(&fixture).1.expect("the time it was switched off");
        assert_eq!(state(choose(&fixture, &who, &stamp, Some("off"))), ("off".into(), 0, 1));
        assert_eq!(facts(&fixture).1, Some(off));
        assert_eq!(state(choose(&fixture, &who, &stamp, Some("shown"))), ("off".into(), 0, 1), "OK again does not switch it on");
        assert_eq!(count(&fixture, "listening_events"), 1, "switching off deletes nothing");

        assert_eq!(state(choose(&fixture, &who, &stamp, Some("on"))), ("on".into(), 0, 1));
        let again = facts(&fixture).0.unwrap();
        assert!(again > off);
        assert_eq!(state(choose(&fixture, &who, &stamp, Some("on"))), ("on".into(), 0, 1));
        assert_eq!(facts(&fixture).0, Some(again));

        assert_eq!(old_version(&fixture, &who, &stamp, true), 4);
        assert_eq!(state(choose(&fixture, &who, &stamp, None)), ("accepted".into(), 4, 1));
        assert_eq!(state(choose(&fixture, &who, &stamp, Some("shown"))), ("accepted".into(), 4, 1));
    }

    #[test]
    fn a_choice_needs_an_app_session_and_a_known_choice() {
        let mut fixture = Fixture::new("a2-refusals");
        let code = fixture.set_up();
        fixture.start();
        let (who, stamp) = fixture.sign_in(with_code(code), 1);
        let body = serde_json::json!({"head": head(&stamp), "choice": "maybe"}).to_string();
        assert_eq!(fixture.post(CHOICE, Some(&who), body.as_bytes()).0, 400);
        let body = serde_json::json!({"head": head(&stamp), "choice": null}).to_string();
        assert_ne!(fixture.post(CHOICE, None, body.as_bytes()).0, 200);
        let (page, page_stamp) = fixture.sign_in_with(with_password(), 2, BROWSER);
        assert_ne!(choose(&fixture, &page, &page_stamp, Some("off")).0, 200);
        assert_eq!(facts(&fixture), (None, None, 0, None));
    }

    #[test]
    fn plays_from_while_it_was_off_keep_only_the_short_form_and_other_rows_are_refused() {
        let mut fixture = Fixture::new("a2-off-window");
        let code = fixture.set_up();
        fixture.start();
        let (who, stamp) = fixture.sign_in(with_code(code), 1);
        assert_eq!(old_version(&fixture, &who, &stamp, true), 4);
        assert_eq!(state(choose(&fixture, &who, &stamp, Some("off"))), ("off".into(), 0, 1));
        let off = facts(&fixture).1.unwrap() as u64;
        // A device that had not heard yet: one play from before the off, one after, and an action after.
        assert_recap_outcomes(recap_upload(&fixture, &who, &stamp, &[play_row(2, off + 5), action_row(3, off + 6)]),
            &["taken", "refused"]);
        assert_eq!(count(&fixture, "listening_device_labels"), 0, "a short play alone brings no recap label");
        assert_recap_outcomes(recap_upload(&fixture, &who, &stamp, &[play_row(1, off - 5)]), &["taken"]);
        assert_eq!(stored(&fixture, 1).0, true);
        let short = stored(&fixture, 2);
        assert_eq!((short.0, short.1), (false, false), "no recap facts are kept from while it was off");
        assert_eq!(count(&fixture, "listening_device_labels"), 1, "the label came with play 1");
        assert_eq!(short.2, String::from_utf8(start(2, off + 5, 0).line().unwrap()).unwrap(), "kept as the old route keeps a play");
        let charged = charge(&fixture);
        assert_recap_outcomes(recap_upload(&fixture, &who, &stamp, &[play_row(2, off + 5)]), &["taken"]);
        assert_eq!((count(&fixture, "listening_events"), charge(&fixture)), (2, charged), "a retry settles once, uncharged");

        assert_eq!(state(choose(&fixture, &who, &stamp, Some("on"))), ("accepted".into(), 4, 1));
        let on = facts(&fixture).0.unwrap() as u64;
        // Held through the off and sent after it was switched on again: still from while it was off.
        assert_recap_outcomes(recap_upload(&fixture, &who, &stamp, &[play_row(4, off + 7), action_row(5, off + 8), play_row(6, on + 1)]),
            &["taken", "refused", "taken"]);
        assert_eq!(stored(&fixture, 4).0, false);
        assert_eq!(stored(&fixture, 6).0, true);
        assert_eq!(json::<i64>(&fixture.stats(&who, &stamp, None), "$.done.result.starts"), 4, "every play is in the history");
    }

    #[test]
    fn an_old_app_s_accept_on_a_switched_off_account_switches_it_back_on() {
        let mut fixture = Fixture::new("a2-old-accept");
        let code = fixture.set_up();
        fixture.start();
        let (who, stamp) = fixture.sign_in(with_code(code), 1);
        assert_eq!(old_version(&fixture, &who, &stamp, true), 4);
        let accepted = facts(&fixture).3;
        assert_eq!(state(choose(&fixture, &who, &stamp, Some("off"))), ("off".into(), 0, 1));
        assert_eq!(old_version(&fixture, &who, &stamp, false), 0, "switched off looks not accepted to an old app");
        assert_eq!(old_version(&fixture, &who, &stamp, true), 4, "a real press switches it back on");
        let (told, off, _, still) = facts(&fixture);
        assert_eq!(still, accepted, "the accepted time keeps its write rule");
        assert!(told.unwrap() > off.unwrap());
        assert_eq!(state(choose(&fixture, &who, &stamp, None)), ("accepted".into(), 4, 1));
    }

    #[test]
    fn the_three_facts_outlive_a_history_deletion_and_go_with_the_account() {
        let mut fixture = Fixture::new("a2-deletions");
        let code = fixture.set_up();
        let member_code = fixture.other();
        fixture.start();
        let (who, stamp) = fixture.sign_in(with_code(code), 1);
        state(choose(&fixture, &who, &stamp, Some("shown")));
        state(choose(&fixture, &who, &stamp, Some("off")));
        state(choose(&fixture, &who, &stamp, Some("leave_comparisons")));
        let before = facts(&fixture);
        super::listening::delete_history(&fixture, &who, &stamp);
        assert_eq!(facts(&fixture), before);

        let (member, member_stamp) = fixture.sign_in(with_code(member_code), 2);
        state(choose(&fixture, &member, &member_stamp, Some("shown")));
        state(choose(&fixture, &member, &member_stamp, Some("leave_comparisons")));
        let (page, page_stamp) = fixture.sign_in_with(with_password(), 3, BROWSER);
        super::listening::delete_account(&fixture, &page, &page_stamp, member.person.id);
        let left: i64 = fixture.db().query_row(
            "SELECT count(*) FROM accounts WHERE recap_told_ms IS NOT NULL OR recap_compare_out = 1", [], |row| row.get(0)).unwrap();
        assert_eq!(left, 1, "only the owner's facts remain");
    }

    #[test]
    fn switched_off_before_ever_being_on_then_on_records_from_the_on() {
        let mut fixture = Fixture::new("a2-off-first");
        let code = fixture.set_up();
        fixture.start();
        let (who, stamp) = fixture.sign_in(with_code(code), 1);
        assert_eq!(state(choose(&fixture, &who, &stamp, Some("off"))), ("off".into(), 0, 1));
        let off = facts(&fixture).1.unwrap() as u64;
        // Nothing made before the off was made while it was on.
        assert_recap_outcomes(recap_upload(&fixture, &who, &stamp, &[play_row(1, off - 5)]), &["taken"]);
        assert_eq!(stored(&fixture, 1).0, false);
        assert_eq!(state(choose(&fixture, &who, &stamp, Some("on"))), ("on".into(), 0, 1));
        let on = facts(&fixture).0.unwrap() as u64;
        assert!(on > off);
        assert_recap_outcomes(recap_upload(&fixture, &who, &stamp, &[play_row(2, off), play_row(3, on - 1), play_row(4, on)]),
            &["taken", "taken", "taken"]);
        assert_eq!((stored(&fixture, 2).0, stored(&fixture, 3).0, stored(&fixture, 4).0), (false, false, true),
            "the off time is in the window, the on time is not");
    }

    #[test]
    fn ok_from_a_new_app_after_an_old_app_s_accept_keeps_the_accepted_plays_whole() {
        let mut fixture = Fixture::new("a2-off-accept-ok");
        let code = fixture.set_up();
        fixture.start();
        let (who, stamp) = fixture.sign_in(with_code(code), 1);
        state(choose(&fixture, &who, &stamp, Some("off")));
        assert_eq!(old_version(&fixture, &who, &stamp, true), 4);
        let accepted = facts(&fixture).3.unwrap() as u64;
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(state(choose(&fixture, &who, &stamp, Some("shown"))), ("accepted".into(), 4, 1));
        assert_recap_outcomes(recap_upload(&fixture, &who, &stamp, &[play_row(1, accepted + 1)]), &["taken"]);
        assert!(stored(&fixture, 1).0, "made while accepted, sent after the OK: kept whole");
    }

    #[test]
    fn form_eleven_is_atomic_at_each_statement() {
        use nexus_music_server::store::data::{Data, MIGRATIONS, Migration, Opened};
        use nexus_core::nexus::proto::BackendId;
        let fixture = Fixture::new("a2-form-eleven-cut");
        let root = fixture.root.join("data");
        let ten = &MIGRATIONS[..10];
        let step = MIGRATIONS[10].sql;
        Data::create_with(&root, &BackendId::from_bytes([5; 16]), 1000, ten).unwrap().close();
        let ends: Vec<_> = step.match_indices(";\n").map(|(at, _)| at + 1).collect();
        assert_eq!(ends.len(), 3);
        for (n, end) in ends.into_iter().enumerate() {
            let cut = format!("{}\nINSERT INTO missing_table VALUES (1);", &step[..end]);
            let mut known = ten.to_vec();
            known.push(Migration { form: 11, sql: cut.leak() });
            let why = Data::open_with(&root, 2000 + n as u64, &known).err().unwrap();
            assert!(why.contains("from form 10 to form 11"), "{why}");
            let Opened::Open(still) = Data::open_with(&root, 3000, ten).unwrap() else { panic!("missing data"); };
            assert_eq!(still.form().unwrap(), 10);
            assert!(still.connection().prepare("SELECT recap_told_ms FROM accounts").is_err(), "statement {n} was kept");
            still.close();
        }
    }

    #[test]
    fn form_eleven_adds_three_empty_facts_in_one_step_and_an_older_server_refuses_it() {
        use nexus_music_server::store::data::{Data, MIGRATIONS, Opened};
        use nexus_core::nexus::proto::BackendId;
        let fixture = Fixture::new("a2-form-eleven");
        let root = fixture.root.join("data");
        assert_eq!(MIGRATIONS.last().unwrap().form, 11);
        let ten = &MIGRATIONS[..10];
        let old = Data::create_with(&root, &BackendId::from_bytes([4; 16]), 1000, ten).unwrap();
        old.connection().execute_batch(
            "INSERT INTO accounts (number, email, shown, life, status, password_changes, reset_required, code_used, admin,
                music_login, music_managed, history_held, revision, recap_notice_version, recap_notice_accepted_ms)
             VALUES (1, 'wren@example.org', 'Wren', 1, 'on', 0, 0, 0, 1, 0, 0, 0, 1, 4, 500),
                    (2, 'finch@example.org', 'Finch', 1, 'on', 0, 0, 0, 0, 0, 0, 0, 1, 0, NULL);").unwrap();
        old.close();
        let Opened::Open(new) = Data::open(&root, 2000).unwrap() else { panic!("missing data"); };
        assert_eq!(new.form().unwrap(), 11);
        let rows: Vec<(i64, Option<i64>, Option<i64>, Option<i64>, i64)> = new.connection()
            .prepare("SELECT recap_notice_version, recap_notice_accepted_ms, recap_told_ms, recap_off_ms, recap_compare_out FROM accounts ORDER BY number").unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?))).unwrap()
            .collect::<Result<_, _>>().unwrap();
        assert_eq!(rows, [(4, Some(500), None, None, 0), (0, None, None, None, 0)]);
        new.close();
        let before = std::fs::read(root.join("nexus.db")).unwrap();
        let error = Data::open_with(&root, 3000, ten).err().unwrap();
        assert!(error.contains("newer Nexus server"), "{error}");
        assert_eq!(std::fs::read(root.join("nexus.db")).unwrap(), before);
    }

    /// A2-CORE: core's own client, as both apps drive it, against this tree's real server: its
    /// reads, presses, views and the journal form it decides. The test plays only the app's
    /// part: it records each play in the form core decides, keeps the switch file as the app
    /// does, and hands core the rows it asks for.
    mod core_client {
        use super::*;
        use nexus_core::nexus::account::NexusOrigin;
        use nexus_core::nexus::client::{
            AnswerBody, App, Ask, Client, DeviceKey, Do, Failure, Given, Happened, How, JournalDo, Keep, Kept, Look, Method,
            Press, Random, RecapChoiceView, RecapInput, RecapJournalDo, RecapPress, Saved, Typed,
        };
        use nexus_core::nexus::events::recap::{self as form, OffMarker, OnDisk, Recording, RecordingForm, Switch, SwitchedOff};

        const ADDRESS: &str = "nexus.example.org";

        /// One device running core, and what its journals hold not yet settled. What decides the
        /// form is kept on disk in `dir`, as the apps keep it (the switch file, the off marker,
        /// and a recap journal file of the life once one is written), so a restart reads it back.
        struct Device<'a> {
            fixture: &'a Fixture,
            client: Client,
            dir: PathBuf,
            /// What signing in left, kept for a restart.
            saved: Option<Saved>,
            secret: Option<DeviceKey>,
            /// Calls reach the server; when false every call fails with no connection opened.
            connected: bool,
            life: u64,
            legacy: Vec<Placed>,
            recap: Vec<form::Row>,
            /// Every path core called, in order, with the choice it carried.
            called: Vec<(String, Option<String>)>,
            next: u64,
            /// The line's clock, as the apps hand it in (moved on by hand to pass core's pacing).
            line: u64,
        }

        fn now_ms() -> u64 {
            SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as u64
        }

        fn given() -> Given {
            Given { now_ms: now_ms(), local_offset_minutes: 600, random: Some(Random::new([0x5a; 32])) }
        }

        impl<'a> Device<'a> {
            /// Signed in through core with the account's password.
            fn signed_in(fixture: &'a Fixture) -> Self {
                let app = App { version: Version::parse("0.41.0").unwrap(), kind: DeviceKind::Pc, device_name: Name::new("Test PC").unwrap() };
                let mut client = Client::default();
                let line = 1_000_000;
                let start = client.start_with_line_at(app, Kept::default(), line, &given()).things;
                let dir = fixture.root.join(format!("device-{}", now_ms()));
                std::fs::create_dir_all(&dir).unwrap();
                let mut device = Device {
                    fixture, client, dir, saved: None, secret: None, connected: true, life: 0,
                    legacy: Vec::new(), recap: Vec::new(), called: Vec::new(), next: 1, line,
                };
                device.drive(start);
                device.happen(Happened::Recap(RecapInput::Enable));
                device.happen(Happened::Pressed(Press::SignIn {
                    address: ADDRESS.into(), email: EMAIL.into(), password: Typed::new(PASSWORD), look: Look::default(),
                }));
                assert!(device.client.app_session().is_some(), "signed in through core: {:?}", device.called);
                device.life = device.client.recap_status().expect("recap recording enabled").life;
                device
            }

            /// The app closed and started again with what it kept; `connected` says whether
            /// its calls reach the server in the new run.
            fn restart(&mut self, connected: bool) {
                let app = App { version: Version::parse("0.41.0").unwrap(), kind: DeviceKind::Pc, device_name: Name::new("Test PC").unwrap() };
                let kept = Kept { saved: self.saved.take(), device_secret: self.secret.take(), ..Kept::default() };
                assert!(kept.saved.is_some(), "the sign-in was kept");
                self.client = Client::default();
                self.connected = connected;
                self.line += 60_000;
                let start = self.client.start_with_line_at(app, kept, self.line, &given()).things;
                self.drive(start);
                self.happen(Happened::Recap(RecapInput::Enable));
            }

            /// The switch file, the off marker and the recap file of the life, as on disk.
            fn on_disk(&self) -> OnDisk {
                let read = |name: &str| std::fs::read(self.dir.join(name)).ok();
                let switch = read(form::SWITCH_FILE).and_then(|bytes| serde_json::from_slice::<Switch>(&bytes).ok());
                let off = match read(form::OFF_FILE) {
                    None => OffMarker::Absent,
                    Some(bytes) => serde_json::from_slice::<SwitchedOff>(&bytes).map_or(OffMarker::Unreadable, OffMarker::Kept),
                };
                OnDisk { switch, off, recap_file_of_life: self.dir.join(format!("recap-{}.journal", self.life)).exists() }
            }

            /// Core's SwitchOn / SwitchOff, kept on disk in the order both apps keep it.
            fn switch(&self, life: u64, on: bool) {
                let (switch, off) = (self.dir.join(form::SWITCH_FILE), self.dir.join(form::OFF_FILE));
                let marker = serde_json::to_vec(&serde_json::json!({ "life": life })).unwrap();
                if on {
                    std::fs::write(&switch, &marker).unwrap();
                    let _ = std::fs::remove_file(&off);
                } else {
                    std::fs::write(&off, &marker).unwrap();
                    let _ = std::fs::remove_file(&switch);
                }
            }

            fn happen(&mut self, event: Happened) {
                let out = self.client.happened_with_line(event, self.line, &given()).things;
                self.drive(out);
            }

            /// As the apps drive it, `ms` later on the line's clock.
            fn after(&mut self, ms: u64, event: Happened) {
                self.line += ms;
                self.happen(event);
            }

            /// Every call core asks is made to the server and its answer handed back; every read
            /// of a journal is answered from what this device holds; until nothing more is asked.
            fn drive(&mut self, first: Vec<Do>) {
                let mut things = first;
                for _ in 0..200 {
                    let mut next = Vec::new();
                    for thing in std::mem::take(&mut things) {
                        match thing {
                            Do::Ask(ask) => {
                                if !self.client.waits_for(ask.id) { continue; }
                                if !self.connected {
                                    next.push(Happened::Failed { ask: ask.id, failure: Failure { how: How::Connect, inside: None, permission: None } });
                                    continue;
                                }
                                let (status, body) = self.call(&ask);
                                next.push(Happened::Answered { ask: ask.id, status, body: AnswerBody::new(body) });
                            }
                            Do::Keep(Keep::Saved(saved)) => self.saved = Some(saved),
                            Do::Keep(Keep::DeviceSecret(secret)) => self.secret = Some(secret),
                            Do::Journal(JournalDo::ReadEvents { read, account, life, from_sequence, .. }) => {
                                let events = self.legacy.iter().filter(|row| row.sequence() >= from_sequence).cloned().collect();
                                next.push(Happened::EventsRead { read, account, life, events });
                            }
                            Do::Journal(JournalDo::Taken { ids, .. } | JournalDo::Refused { ids, .. }) => {
                                self.legacy.retain(|row| !ids.contains(&row.record().id()));
                            }
                            _ => {}
                        }
                    }
                    for effect in self.client.take_recap_journal() {
                        match effect {
                            RecapJournalDo::Read { read, account, life, from_sequence, .. } => {
                                let rows = self.recap.iter().filter(|row| row.sequence() >= from_sequence).cloned().collect();
                                next.push(Happened::Recap(RecapInput::Read { read, account, life, rows }));
                            }
                            RecapJournalDo::Taken { ids, .. } | RecapJournalDo::Refused { ids, .. } => {
                                self.recap.retain(|row| !ids.contains(&row.id()));
                            }
                            RecapJournalDo::SwitchOn { life, .. } => self.switch(life, true),
                            RecapJournalDo::SwitchOff { life, .. } => self.switch(life, false),
                            _ => {}
                        }
                    }
                    if next.is_empty() { return; }
                    for event in next {
                        things.extend(self.client.happened_with_line(event, self.line, &given()).things);
                    }
                }
                panic!("core kept asking: a loop");
            }

            fn call(&mut self, ask: &Ask) -> (u16, Vec<u8>) {
                let origin = NexusOrigin::typed(ADDRESS).unwrap().origin().to_string();
                let path = ask.url.strip_prefix(origin.as_str()).expect("a call to the session's server").to_owned();
                let body = ask.body.as_ref().map(|body| body.expose().as_bytes().to_vec()).unwrap_or_default();
                let choice = (path == form::CHOICE_PATH).then(|| serde_json::from_slice::<serde_json::Value>(&body).unwrap()["choice"].as_str().map(str::to_owned)).flatten();
                self.called.push((path.clone(), choice));
                let mut socket = TcpStream::connect(self.fixture.address).unwrap();
                socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                let method = match ask.method { Method::Get => "GET", Method::Post => "POST" };
                write!(socket, "{method} {path} HTTP/1.1\r\nHost: nexus\r\nX-Nexus-Scheme: https\r\n").unwrap();
                if !body.is_empty() {
                    write!(socket, "Content-Type: application/json\r\nContent-Length: {}\r\n", body.len()).unwrap();
                }
                if let Some(authorization) = &ask.authorization {
                    write!(socket, "Authorization: {}\r\n", authorization.expose()).unwrap();
                }
                write!(socket, "Connection: close\r\n\r\n").unwrap();
                socket.write_all(&body).unwrap();
                response(socket)
            }

            /// Whether core's status says the recap form (the server's last yes in this run).
            fn recorded(&self) -> bool {
                self.client.recap_status().is_some_and(|status| status.confirmed)
            }

            fn view(&self) -> RecapChoiceView {
                self.client.recap_choice().expect("a server that takes choices")
            }

            fn press(&mut self, press: RecapPress) {
                self.happen(Happened::Recap(RecapInput::Choose(press)));
            }

            /// The choices core sent, in order.
            fn chosen(&self) -> Vec<String> {
                self.called.iter().filter_map(|(_, choice)| choice.clone()).collect()
            }

            /// A play, recorded in the form core decides (as the app's journal does) and handed
            /// to core to send: its number and whether it went in the recap form.
            fn play(&mut self) -> (u64, bool) {
                let played = self.record();
                self.tell_waiting();
                played
            }

            /// A play recorded in the form core decides, not yet handed to core (as with no
            /// connection): its number and whether it went in the recap form.
            fn record(&mut self) -> (u64, bool) {
                let n = self.next;
                self.next += 1;
                // With no connection there is no status: nothing is confirmed.
                let confirmed = self.client.recap_status().is_some_and(|status| status.confirmed);
                let in_recap = match form::recap_form(self.life, self.on_disk(), confirmed) {
                    RecordingForm::Legacy => false,
                    RecordingForm::InstallSwitch(switch) => {
                        std::fs::write(self.dir.join(form::SWITCH_FILE), serde_json::to_vec(&switch).unwrap()).unwrap();
                        true
                    }
                    RecordingForm::Recap => true,
                };
                if in_recap {
                    std::fs::write(self.dir.join(format!("recap-{}.journal", self.life)), b"").unwrap();
                }
                let placed = start(n, now_ms(), 0);
                if in_recap {
                    self.recap.push(form::Row::read(&placed.line().unwrap()).unwrap());
                } else {
                    self.legacy.push(placed);
                }
                (n, in_recap)
            }

            /// Both journals tell core what is waiting, as the app's writer does.
            fn tell_waiting(&mut self) {
                let status = self.client.recap_status().expect("recap recording enabled");
                let (account, life) = (status.account, status.life);
                let n = self.next;
                let first = |sequences: &mut dyn Iterator<Item = u64>| sequences.min().unwrap_or(n);
                let legacy_from = first(&mut self.legacy.iter().map(Placed::sequence));
                self.happen(Happened::EventsWaiting { account, life, pending: self.legacy.len() as u64, from_sequence: legacy_from });
                let recap_from = first(&mut self.recap.iter().map(form::Row::sequence));
                self.happen(Happened::Recap(RecapInput::Waiting { account, life, pending: self.recap.len() as u64, from_sequence: recap_from }));
            }

            /// Nothing of either journal is left unsettled.
            fn all_settled(&self) -> bool {
                self.legacy.is_empty() && self.recap.is_empty()
            }
        }

        /// The account set up, its password set on another device, and the server running.
        fn server(name: &str) -> Fixture {
            let mut fixture = Fixture::new(name);
            let code = fixture.set_up();
            fixture.start();
            fixture.sign_in(with_code(code), 1);
            fixture
        }

        /// not_told, then OK: the notice is wanted until the server's answer, and a play after
        /// it goes in the recap form and is kept whole.
        #[test]
        fn core_on_a_new_account_records_the_recap_form_after_ok() {
            let fixture = server("a2-core-ok");
            let mut device = Device::signed_in(&fixture);
            let view = device.view();
            assert_eq!((view.recording, view.notice_wanted, device.recorded()), (Some(Recording::NotTold), true, false));
            assert!(!device.called.iter().any(|(path, _)| path.ends_with("/recap/notice")), "the old notice is not read");
            let (before, in_recap) = device.play();
            assert!(!in_recap, "nothing in the recap form before OK");
            device.press(RecapPress::Ok);
            assert_eq!(device.chosen(), ["shown"]);
            let view = device.view();
            assert_eq!((view.recording, view.notice_wanted, device.recorded(), view.line), (Some(Recording::On), false, true, None));
            let (after, in_recap) = device.play();
            assert!(in_recap, "a play after OK goes in the recap form");
            assert!(device.all_settled(), "both plays taken");
            assert!(!stored(&fixture, before).0, "the play before OK in the old form only");
            assert!(stored(&fixture, after).0, "the play after OK kept whole");
            assert!(facts(&fixture).0.is_some() && facts(&fixture).3.is_none(), "told, never an Accept");
        }

        /// not_told, then Switch off: nothing goes in the recap form, and a play is kept in the
        /// old form only.
        #[test]
        fn core_switched_off_from_the_notice_keeps_the_old_form_only() {
            let fixture = server("a2-core-off");
            let mut device = Device::signed_in(&fixture);
            assert!(device.view().notice_wanted);
            device.press(RecapPress::SwitchOff);
            assert_eq!(device.chosen(), ["off"]);
            let view = device.view();
            assert_eq!((view.recording, view.notice_wanted, view.switch_on, device.recorded(), view.comparisons),
                (Some(Recording::Off), false, Some(false), false, None));
            let (n, in_recap) = device.play();
            assert!(!in_recap && device.on_disk().switch.is_none());
            assert!(device.all_settled());
            assert_eq!((stored(&fixture, n).0, stored(&fixture, n).1), (false, false), "the old form only");
            assert_eq!(count(&fixture, "listening_events"), 1);
        }

        /// on, off, on with a play in each stretch: recap form, old form (the switch removed),
        /// recap form again (the switch installed again), all settled with nothing left.
        #[test]
        fn core_on_off_on_records_each_stretch_in_its_form() {
            let fixture = server("a2-core-on-off-on");
            let mut device = Device::signed_in(&fixture);
            device.press(RecapPress::Ok);
            let (first, in_recap) = device.play();
            assert!(in_recap && device.on_disk().switch.is_some());
            device.press(RecapPress::SwitchOff);
            assert_eq!(device.view().switch_on, Some(false));
            let (second, in_recap) = device.play();
            assert!(!in_recap && device.on_disk().switch.is_none(), "off: the old form, the switch removed");
            device.press(RecapPress::SwitchOn);
            assert_eq!((device.view().switch_on, device.view().recording), (Some(true), Some(Recording::On)));
            let (third, in_recap) = device.play();
            assert!(in_recap && device.on_disk().switch.is_some());
            assert_eq!(device.chosen(), ["shown", "off", "on"]);
            assert!(device.all_settled(), "nothing left to send");
            assert_eq!((stored(&fixture, first).0, stored(&fixture, second).0, stored(&fixture, third).0), (true, false, true));
        }

        /// A device that still thinks `on` after another device switched off: its recap rows
        /// inside the off window are stripped or refused and dropped, nothing is left to send,
        /// and it learns the state at its next read.
        #[test]
        fn core_on_a_second_device_ends_with_nothing_left_after_another_switched_off() {
            let fixture = server("a2-core-second");
            let mut device = Device::signed_in(&fixture);
            device.press(RecapPress::Ok);
            let (before, _) = device.play();
            // The other device (the fixture's own sign-in) switches recording off.
            let (who, stamp) = fixture.sign_in(with_password(), 1);
            assert_eq!(state(choose(&fixture, &who, &stamp, Some("off"))).0, "off");
            assert_eq!(device.view().switch_on, Some(true), "not known here yet");
            let (inside, in_recap) = device.play();
            assert!(in_recap, "still on here");
            assert!(device.all_settled(), "taken stripped, nothing held");
            assert_eq!((stored(&fixture, inside).0, stored(&fixture, inside).1), (false, false), "stored short, as the old form");
            assert!(stored(&fixture, before).0);
            device.after(20_000, Happened::Recap(RecapInput::Wanted));
            assert_eq!((device.view().switch_on, device.recorded()), (Some(false), false), "learnt at the next read");
        }

        /// Switched off with a play of the recap form still waiting (recorded while on, not yet
        /// sent): it still goes, is kept whole (it is before the off window), and nothing is
        /// left to send.
        #[test]
        fn core_switched_off_still_sends_what_was_recorded_while_on() {
            let fixture = server("a2-core-waiting");
            let mut device = Device::signed_in(&fixture);
            device.press(RecapPress::Ok);
            let (waiting, in_recap) = device.record();
            assert!(in_recap);
            device.press(RecapPress::SwitchOff);
            assert_eq!(device.recorded(), false);
            device.tell_waiting();
            assert!(device.all_settled(), "sent while off, nothing left");
            assert!(stored(&fixture, waiting).0, "recorded while on: kept whole");
            let (after, in_recap) = device.play();
            assert!(!in_recap && device.all_settled());
            assert!(!stored(&fixture, after).0);
        }

        /// Round 2, must fix 1, against the real server with the switch kept on disk: on, a
        /// play, then switched off with no play after it. The next run has no connection: its
        /// play goes in the old form (the off marker wins over the recap file of the life on
        /// disk). Connected again, the state is read and nothing of the recap form is sent for
        /// it; it is kept in the old form only.
        #[test]
        fn core_switched_off_then_a_new_run_with_no_connection_records_the_old_form() {
            let fixture = server("a2-core-restart");
            let mut device = Device::signed_in(&fixture);
            device.press(RecapPress::Ok);
            let (first, in_recap) = device.play();
            assert!(in_recap && device.on_disk().switch.is_some());
            device.press(RecapPress::SwitchOff);
            assert_eq!(device.view().switch_on, Some(false));
            let disk = device.on_disk();
            assert_eq!((disk.switch, disk.off, disk.recap_file_of_life), (None, OffMarker::Kept(SwitchedOff { life: device.life }), true),
                "kept on disk at the answer, before any play");
            device.restart(false);
            assert!(device.client.recap_status().is_none_or(|status| !status.confirmed));
            let (offline, in_recap) = device.record();
            assert!(!in_recap, "no connection: the old form, as the disk says");
            // Connected again: the app reports the change, and core checks the server again on
            // its own schedule.
            device.connected = true;
            device.after(1_000, Happened::TransportChanged);
            for _ in 0..20 {
                if device.client.recap_choice().is_some_and(|view| view.recording.is_some()) { break; }
                device.after(30_000, Happened::Wake);
            }
            assert_eq!(device.view().recording, Some(Recording::Off), "read again once connected: {:?}", device.called);
            device.tell_waiting();
            assert!(device.all_settled(), "nothing left to send");
            assert!(stored(&fixture, first).0, "the play while on: kept whole");
            assert_eq!((stored(&fixture, offline).0, stored(&fixture, offline).1), (false, false), "the play with no connection: the old form only");
            assert_eq!(device.chosen(), ["shown", "off"], "nothing chosen by itself");
        }

        /// A server without the choice capability: core sends it nothing new, offers the old
        /// notice and records as before.
        #[test]
        fn core_against_a_server_without_choices_sends_nothing_new() {
            let mut fixture = Fixture::new("a2-core-old");
            fixture.without_choices = true;
            let code = fixture.set_up();
            fixture.start_with_clock();
            fixture.sign_in(with_code(code), 1);
            let mut device = Device::signed_in(&fixture);
            assert!(device.client.recap_choice().is_none());
            let status = device.client.recap_status().unwrap();
            assert!(status.notice.is_some() && !status.confirmed, "the old notice, as before");
            for each in [RecapPress::Ok, RecapPress::SwitchOff, RecapPress::SwitchOn, RecapPress::LeaveComparisons,
                RecapPress::RejoinComparisons, RecapPress::Closed]
            {
                device.press(each);
            }
            let (n, in_recap) = device.play();
            assert!(!in_recap);
            assert!(device.all_settled());
            assert!(!stored(&fixture, n).0);
            assert!(!device.called.iter().any(|(path, _)| path == form::CHOICE_PATH), "no choice call: {:?}", device.called);
            assert!(device.called.iter().any(|(path, _)| path.ends_with("/recap/notice")), "the notice read as before");
        }
    }
}
