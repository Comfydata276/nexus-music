//! The live gate, registry and SQLite account fences over a real loopback listener.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, Once};
use std::thread::ThreadId;
use std::time::Duration;

use nexus_core::nexus::account::{
    self, AccountId, Credential, DeviceId, DeviceKind, DeviceSecret, ForceOut, ForcedOut, ListDevices,
    Name, NotAllowed, NotSignedIn, OneTimeCode, Password, Refusal, Reply, RequestHead, RequestId,
    Session, SessionId, SignIn, SignedIn,
};
use nexus_core::nexus::kept::{DataChange, Effects, Fingerprint, FreshSession, SessionKind, Update};
use nexus_core::nexus::line::{
    self, ClientFrame, Delivery, End, Kind, Nonce, Payload, PeerKind, PlaceId, Ready, Revisions,
    ServerFrame, ToPeer,
};
use nexus_core::nexus::proto::{self, Hello, SPEAKS, Version};
use nexus_core::nexus::queue;
use nexus_music_server::accounts::{
    admit::Admission, check::PasswordWorkers, desk::Desk, music::MusicSide,
    session::{Accounts, Clock}, setup::{CodeKey, SetUpCode, dummy_salt_key, make_code},
};
use nexus_music_server::jam::{GuestLine, Jams};
use nexus_music_server::live::{Config, Registry};
use nexus_music_server::music::MusicClient;
use nexus_music_server::serve::{self, Shell};
use nexus_music_server::settings::DATA_BUDGET_DEFAULT;
use nexus_music_server::store::crash;
use nexus_music_server::store::{data, keeper::{First, Keeper}, sharing::{self, Sharing}};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::task::JoinHandle;
use tokio::time::{Instant, timeout};

#[path = "live/app_guest.rs"]
mod app_guest;
#[path = "live/door.rs"]
mod door;
#[path = "live/host.rs"]
mod host;
#[path = "live/jam.rs"]
mod jam;
#[path = "live/queue.rs"]
mod queue_routes;
#[path = "live/record.rs"]
mod record;

const OPEN: &str = include_str!("../../core/tests/fixtures/line/open.http");
const EXAMPLE_BEARER: &str = "0707070707070707070707070707070707070707070707070707070707070707";
const NOW: u64 = 1_800_000_000_000;
const WAIT: Duration = Duration::from_secs(5);
const NO_FRAME: Duration = Duration::from_millis(35);
const ORIGIN: &str = "https://fixture.invalid:8443";

static COMMIT_PROBES: Mutex<Vec<(ThreadId, Arc<crash::Hook>)>> = Mutex::new(Vec::new());
static INSTALL_COMMIT_PROBES: Once = Once::new();

struct CommitProbe(ThreadId);

impl CommitProbe {
    fn register(writer: ThreadId, hook: crash::Hook) -> Self {
        INSTALL_COMMIT_PROBES.call_once(|| {
            assert!(crash::set(Box::new(|point| {
                let probe = COMMIT_PROBES.lock().unwrap().iter()
                    .find(|(writer, _)| *writer == std::thread::current().id())
                    .map(|(_, hook)| hook.clone());
                probe.is_some_and(|hook| hook(point))
            })));
        });
        COMMIT_PROBES.lock().unwrap().push((writer, Arc::new(hook)));
        Self(writer)
    }
}

impl Drop for CommitProbe {
    fn drop(&mut self) {
        COMMIT_PROBES.lock().unwrap().retain(|(writer, _)| *writer != self.0);
    }
}

fn secret(tag: u8, id: u64) -> [u8; 32] {
    let mut bytes = [tag; 32];
    bytes[..8].copy_from_slice(&id.to_be_bytes());
    bytes
}

fn request_head() -> RequestHead {
    RequestHead { speaks: SPEAKS, restore: 0 }
}

fn revisions(keeper: &Keeper, account: AccountId) -> Result<Revisions, Refusal> {
    let meta = keeper.data().meta().map_err(|_| Refusal::NotDealtWith)?;
    let (_, queue) = sharing::revisions(keeper, account)?;
    Ok(Revisions { record: meta.changes, queue, recent: 0 })
}

struct Device {
    account: AccountId,
    device: DeviceId,
    session: SessionId,
    bearer: Session,
}

struct Rig {
    at: SocketAddr,
    shell: Arc<Shell>,
    accounts: Arc<Accounts>,
    listener: JoinHandle<()>,
    devices: Vec<Device>,
    code: Option<OneTimeCode>,
    root: PathBuf,
    /// Where they are switched on.
    jams: Option<Arc<Jams>>,
}

impl Rig {
    async fn new(name: &str, cap: usize, groups: &[usize], with_code: bool) -> Self {
        Self::with_clock(name, Some(cap), groups, with_code, Arc::new(|| NOW)).await
    }

    async fn with_clock(name: &str, cap: Option<usize>, groups: &[usize], with_code: bool, clock: Clock) -> Self {
        let live = cap.map(|cap| (cap, revisions as nexus_music_server::live::ReadRevisions));
        Self::configured(name, groups, with_code, clock, live, DATA_BUDGET_DEFAULT).await
    }

    async fn configured(
        name: &str, groups: &[usize], with_code: bool, clock: Clock,
        live: Option<(usize, nexus_music_server::live::ReadRevisions)>, budget: u64,
    ) -> Self {
        let live = live.map(|(cap, revisions)| Config::new(cap, revisions));
        Self::with_config(name, groups, with_code, clock, live, budget).await
    }

    async fn with_config(name: &str, groups: &[usize], with_code: bool, clock: Clock, live: Option<Config>, budget: u64) -> Self {
        let jams = live.as_ref().and_then(|live| live.jams.clone());
        let root = std::env::temp_dir().join(format!("nexus-live-{}-{name}", std::process::id()));
        std::fs::create_dir_all(root.join("state")).unwrap();
        std::fs::create_dir_all(root.join("data")).unwrap();
        let (mut keeper, _) = Keeper::open(&root.join("state"), &root.join("data"), NOW).unwrap();
        keeper.mark_set_up(NOW).unwrap();
        let mut devices = Vec::new();
        for (group, count) in groups.iter().enumerate() {
            let stored = data::Password { hash: [23; 32], salt: [13; 16], memory: 19 * 1024, passes: 2, lanes: 1 };
            let number = keeper.make_account(
                &format!("group-{group}@example.org"), "A fixture account", true, First::Password(&stored), NOW,
            ).unwrap();
            for index in 0..*count {
                let page = match name {
                    "opening-auth" | "record-auth" | "jam-history-auth" => index == 1,
                    "queue-auth" => group == 0 && index == 3,
                    _ => false,
                };
                let kind = if page {
                    SessionKind::AdminPage
                } else {
                    SessionKind::App
                };
                devices.push(seed(&mut keeper, number, kind));
            }
        }
        let code = with_code.then(|| {
            let (code, print) = make_code(&CodeKey::of(&keeper)).unwrap();
            keeper.make_account(
                "another-fixture@example.org", "Another fixture", false, First::Code(&print, NOW + 600_000), NOW,
            ).unwrap();
            code
        });
        let backend = keeper.backend();
        let accounts = Arc::new(Accounts {
            workers: PasswordWorkers::new(dummy_salt_key(&keeper)).unwrap(),
            set_up_code: SetUpCode::at_start(true, NOW).0,
            admission: Arc::new(Admission::open(&mut keeper, clock.clone()).unwrap()),
            desk: Desk::open(keeper, clock.clone()).unwrap(),
            clock,
            backend,
            music: MusicSide::new(MusicClient::trusting(tokio_rustls::rustls::RootCertStore::empty()), "http://127.0.0.1:9".into()),
        });
        let listener = serve::listen(([127, 0, 0, 1], 0).into()).unwrap();
        if name == "jam-heard" {
            // A way that fills soon, as a slow network's does.
            socket2::SockRef::from(&listener).set_send_buffer_size(8 * 1024).unwrap();
        }
        if name == "jam-stuck" {
            // What little the system holds for a line whose other end has stopped, so that a
            // write stands still where a large one would on a slow connection.
            socket2::SockRef::from(&listener).set_send_buffer_size(4096).unwrap();
        }
        let at = listener.local_addr().unwrap();
        let shell = if let Some(live) = live {
            let mut has = vec![proto::HAS_ACCOUNTS, line::HAS_LIVE];
            has.extend(live.jams.is_some().then_some(nexus_core::nexus::jam::HAS_JAMS));
            let hello = Hello::new(nexus_music_server::version(), backend, SPEAKS, &has).unwrap();
            Shell::backend_with_live(at.ip(), &hello, accounts.clone(), Some(ORIGIN), budget, live)
        } else {
            let hello = nexus_music_server::hello(backend);
            Shell::backend(at.ip(), &hello, accounts.clone(), Some(ORIGIN), budget)
        };
        let listener = tokio::spawn(serve::serve(listener, shell.clone(), false));
        Self { at, shell, accounts, listener, devices, code, root, jams }
    }

    fn registry(&self) -> &Registry {
        self.accounts.live_registry().unwrap()
    }

    async fn open(&self, index: usize) -> (Wire, Ready) {
        self.open_with_buffer(index, None).await
    }

    async fn open_with_buffer(&self, index: usize, buffer: Option<usize>) -> (Wire, Ready) {
        let mut wire = Wire::connect(self.at, buffer).await;
        let head = wire.request(&opening(&self.devices[index].bearer)).await;
        assert_eq!(head.status, 101);
        assert_eq!(head.backend(), Some(self.accounts.backend));
        assert!(head.text.to_ascii_lowercase().contains("sec-websocket-accept: s3pplmbitxaq9kygzzhzrbk+xoo="));
        assert!(!head.text.to_ascii_lowercase().contains("sec-websocket-extensions"));
        assert!(!head.text.to_ascii_lowercase().contains("sec-websocket-protocol"));
        let Some(ServerFrame::Ready(ready)) = wire.frame().await else { panic!("ready is first") };
        assert_eq!(ready.places.find(ready.place).unwrap().device, self.devices[index].device);
        (wire, ready)
    }

    async fn post(&self, path: &str, bearer: Option<&Session>, body: &[u8]) -> (HttpHead, Vec<u8>) {
        let mut wire = Wire::connect(self.at, None).await;
        let bearer = bearer.map_or_else(String::new, |session| format!("Authorization: {}\r\n", session.authorization().as_str()));
        let request = format!(
            "POST {path} HTTP/1.1\r\nHost: fixture.invalid\r\nX-Nexus-Scheme: https\r\n{bearer}Connection: close\r\nContent-Length: {}\r\n\r\n",
            body.len(),
        );
        wire.send(request.as_bytes()).await.unwrap();
        wire.send(body).await.unwrap();
        let head = wire.head().await;
        let bytes = wire.body(&head).await;
        (head, bytes)
    }

    async fn force_out(&self, from: usize, target: usize) {
        let target = &self.devices[target];
        let body = account::encode(&ForceOut {
            head: request_head(), device: target.device, session: target.session,
        }).unwrap();
        let (head, body) = self.post(account::FORCE_OUT, Some(&self.devices[from].bearer), body.bytes()).await;
        assert!(matches!(account::read_reply::<ForcedOut>(head.status, &body).unwrap(), Reply::Done { .. }));
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.listener.abort();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

// Seed through the real kept decisions and persistence. The one sign-in measured under load
// uses HTTP and the normal Argon2 path. The seed avoids hashing hundreds of setup passwords.
fn seed(keeper: &mut Keeper, number: u64, kind: SessionKind) -> Device {
    let device = DeviceId::new(keeper.vacant_device()).unwrap();
    let session = keeper.fresh_session().unwrap();
    let bearer = Session::from_bytes(secret(7, session.get()));
    let fresh = FreshSession {
        id: session,
        hash: Fingerprint::of(bearer.expose_bytes()),
        sign_out: Fingerprint::of(&secret(8, session.get())),
    };
    let secret = DeviceSecret::from_bytes(secret(9, device.get()));
    let mut account = keeper.load(number).unwrap();
    let check = account.sign_in_turn(keeper.clock(NOW), |turn| {
        turn.check_sign_in(&secret, device, Fingerprint::from_bytes([23; 32]))
    }).apply(|effects| keeper.persist(effects, &[], NOW)).unwrap().unwrap();
    let proof = check.check(Fingerprint::from_bytes([23; 32]), keeper.clock(NOW)).unwrap();
    let version = if kind == SessionKind::AdminPage { "admin-page:0.41.1" } else { "0.41.1" };
    let description = data::Change::Describe {
        device: device.get(), name: "A made-up device", kind: "pc", version,
    };
    let grant = account.sign_in_turn(keeper.clock(NOW), |turn| {
        turn.sign_in_as(kind, proof, fresh, None)
    }).apply(|effects| keeper.persist(effects, &[description], NOW)).unwrap().unwrap();
    assert_eq!(grant.device, device);
    Device { account: AccountId::new(number).unwrap(), device, session, bearer }
}

struct HttpHead {
    status: u16,
    text: String,
    length: usize,
}

impl HttpHead {
    fn backend(&self) -> Option<nexus_core::nexus::proto::BackendId> {
        let mut found = self.text.lines().filter_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("x-nexus-backend").then_some(value.trim())
        });
        let first = found.next()?;
        assert!(found.next().is_none(), "one backend header");
        Some(proto::BackendId::from_hex(first).expect("backend ID"))
    }
}

struct Wire(BufReader<TcpStream>);

impl Wire {
    async fn connect(at: SocketAddr, buffer: Option<usize>) -> Self {
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        if let Some(buffer) = buffer {
            socket.set_recv_buffer_size(buffer.try_into().unwrap()).unwrap();
        }
        let stream = timeout(WAIT, socket.connect(at)).await.unwrap().unwrap();
        stream.set_nodelay(true).unwrap();
        Self(BufReader::new(stream))
    }

    async fn send(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        timeout(WAIT, self.0.get_mut().write_all(bytes)).await.unwrap()
    }

    async fn head(&mut self) -> HttpHead {
        let head = timeout(WAIT, async {
            let mut text = String::new();
            loop {
                let mut line = String::new();
                assert_ne!(self.0.read_line(&mut line).await.unwrap(), 0);
                text.push_str(&line);
                if line == "\r\n" {
                    break;
                }
            }
            text
        }).await.expect("HTTP head");
        let status = head.split_whitespace().nth(1).unwrap().parse().unwrap();
        let length = head.lines().filter_map(|line| line.split_once(':'))
            .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
            .map_or(0, |(_, value)| value.trim().parse().unwrap());
        HttpHead { status, text: head, length }
    }

    async fn body(&mut self, head: &HttpHead) -> Vec<u8> {
        let mut bytes = vec![0; head.length];
        timeout(WAIT, self.0.read_exact(&mut bytes)).await.unwrap().unwrap();
        bytes
    }

    async fn request(&mut self, head: &str) -> HttpHead {
        self.send(head.as_bytes()).await.unwrap();
        self.head().await
    }

    async fn frame(&mut self) -> Option<ServerFrame> {
        timeout(WAIT, self.read_frame()).await.expect("WebSocket frame or closure")
    }

    async fn frame_within(&mut self, duration: Duration) -> Result<Option<ServerFrame>, tokio::time::error::Elapsed> {
        // A timed wait never consumes the start of the next frame.
        timeout(duration, self.0.fill_buf()).await?.unwrap();
        Ok(self.frame().await)
    }

    async fn read_frame(&mut self) -> Option<ServerFrame> {
        let first = self.0.read_u8().await.ok()?;
        if first == 0x88 {
            return None;
        }
        assert_eq!(first, 0x81, "only complete server text and close frames");
        let size = match self.0.read_u8().await.unwrap() {
            126 => self.0.read_u16().await.unwrap() as usize,
            127 => self.0.read_u64().await.unwrap() as usize,
            size => size as usize,
        };
        assert!(size <= line::MAX_TEXT_BYTES);
        let mut bytes = vec![0; size];
        self.0.read_exact(&mut bytes).await.unwrap();
        Some(ServerFrame::read(&bytes).expect("strict server frame"))
    }

    async fn masked(&mut self, opcode: u8, bytes: &[u8]) -> std::io::Result<()> {
        self.send(&Self::masked_bytes(opcode, bytes)).await
    }

    fn masked_bytes(opcode: u8, bytes: &[u8]) -> Vec<u8> {
        let mask = [1, 4, 7, 9];
        let mut wire = vec![opcode];
        match bytes.len() {
            size @ 0..=125 => wire.push(0x80 | size as u8),
            size @ 126..=65535 => {
                wire.push(0xfe);
                wire.extend_from_slice(&(size as u16).to_be_bytes());
            }
            size => {
                wire.push(0xff);
                wire.extend_from_slice(&(size as u64).to_be_bytes());
            }
        }
        wire.extend_from_slice(&mask);
        wire.extend(bytes.iter().enumerate().map(|(i, byte)| byte ^ mask[i % 4]));
        wire
    }

    async fn client(&mut self, frame: ClientFrame) -> std::io::Result<()> {
        self.masked(0x81, frame.encode().unwrap().bytes()).await
    }
}

fn opening(bearer: &Session) -> String {
    let authorization = bearer.authorization();
    OPEN.replace('\n', "\r\n")
        .replace(EXAMPLE_BEARER, &authorization["Bearer ".len()..])
        .replace("X-Nexus-Restore: 41", "X-Nexus-Restore: 0\r\nX-Nexus-Scheme: https")
}

fn peer(to: PlaceId, marker: u8, bytes: usize) -> ClientFrame {
    let payload = format!(r#"{{"text":"{}"}}"#, "a".repeat(bytes));
    ClientFrame::Peer(ToPeer {
        to,
        nonce: Nonce::from_bytes([marker; 16]),
        kind: PeerKind::Ask,
        number: RequestId::new(u64::from(marker) + 1),
        payload: Payload::read(payload.as_bytes()).unwrap(),
    })
}

#[tokio::test]
async fn malformed_slow_and_redirected_openings_are_refused_at_the_gate() {
    let rig = Rig::new("opening-gate", 2, &[1], false).await;
    let good = opening(&rig.devices[0].bearer);
    for (bad, code) in [
        (good.replace("HTTP/1.1", "HTTP/1.0"), 400),
        (good.replace("/nexus/api/live", "/nexus/api/live?next=/"), 400),
        (good.replace("/nexus/api/live", "https://elsewhere.invalid/nexus/api/live"), 400),
        (good.replace("/nexus/api/live", "/nexus/api/live/"), 404),
        (good.replace("GET ", "POST "), 405),
        (good.replace("X-Nexus-Scheme: https", "X-Nexus-Scheme: http"), 400),
        (good.replace("X-Nexus-Scheme:", "Connection: Upgrade\r\nX-Nexus-Scheme:"), 400),
        (good.replace("X-Nexus-Scheme:", "Sec-WebSocket-Extensions: permessage-deflate\r\nX-Nexus-Scheme:"), 400),
        (good.replace("X-Nexus-Scheme:", "Sec-WebSocket-Protocol: fixture\r\nX-Nexus-Scheme:"), 400),
        (good.replace("X-Nexus-Scheme:", "Cookie: example=fixture\r\nX-Nexus-Scheme:"), 400),
        (good.replace("X-Nexus-Scheme:", "Content-Length: 1\r\nX-Nexus-Scheme:"), 413),
        (good.replace("X-Nexus-Scheme:", "Transfer-Encoding: chunked\r\nX-Nexus-Scheme:"), 400),
        (good.replace("X-Nexus-Scheme:", "X-Nexus-Speaks: 2,2\r\nX-Nexus-Scheme:"), 400),
        (good.replace("dGhlIHNhbXBsZSBub25jZQ==", "not-a-key"), 400),
        (good.replace("X-Nexus-Speaks: 2,2", "X-Nexus-Speaks: 02,2"), 400),
        (format!("{good}x"), 400),
    ] {
        let mut socket = Wire::connect(rig.at, None).await;
        let answer = socket.request(&bad).await;
        assert_eq!(answer.status, code, "{}", bad.lines().next().unwrap());
        assert!(!answer.text.to_ascii_lowercase().contains("location:"));
    }
    let mut slow = Wire::connect(rig.at, None).await;
    let start = Instant::now();
    assert_eq!(slow.request("GET /nexus/api/live HTTP/1.1\r\nHost: fixture").await.status, 400);
    assert!(start.elapsed() >= Duration::from_secs(2));
    rig.open(0).await;
}


#[tokio::test]
async fn nexus_replies_name_the_backend_and_keep_the_legacy_bodies() {
    let rig = Rig::new("answer-backend", 2, &[1], false).await;
    let id = rig.accounts.backend;
    let mut hello = Wire::connect(rig.at, None).await;
    let head = hello.request(&format!(
        "GET {} HTTP/1.1\r\nHost: fixture.invalid\r\nX-Nexus-Scheme: https\r\nConnection: close\r\n\r\n",
        proto::HELLO,
    )).await;
    assert_eq!(head.backend(), Some(id));
    let body = hello.body(&head).await;
    assert!(matches!(proto::classify(head.status, body.as_slice()), proto::Found::Backend(hello) if hello.id == id));

    let list = account::encode(&ListDevices { head: request_head(), after: None }).unwrap();
    let (head, body) = rig.post(account::LIST_DEVICES, Some(&rig.devices[0].bearer), list.bytes()).await;
    assert_eq!(head.backend(), Some(id));
    assert!(matches!(account::read_reply::<account::DevicePage>(head.status, &body), Ok(Reply::Done { .. })));

    let stranger = Session::from_bytes([55; 32]);
    let (head, body) = rig.post(account::LIST_DEVICES, Some(&stranger), list.bytes()).await;
    assert_eq!(head.backend(), Some(id));
    assert_eq!(account::read_reply::<account::DevicePage>(head.status, &body).unwrap(),
        Reply::Refused(Refusal::NotSignedIn(NotSignedIn::SessionEnded)));
    let (head, _) = rig.post(account::SIGN_IN, None, b"{}").await;
    assert_eq!(head.backend(), Some(id));

    rig.open(0).await;
    let mut gate = Wire::connect(rig.at, None).await;
    let rejected = gate.request("GET /nexus/api/hello HTTP/1.1\r\nHost: fixture.invalid\r\n\r\n").await;
    assert_eq!(rejected.status, 400);
    assert_eq!(rejected.backend(), None);

    let front = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let at = front.local_addr().unwrap();
    let proxy_error = tokio::spawn(async move {
        let (peer, _) = front.accept().await.unwrap();
        let mut from = BufReader::new(peer);
        loop {
            let mut line = String::new();
            assert_ne!(from.read_line(&mut line).await.unwrap(), 0);
            if line == "\r\n" {
                break;
            }
        }
        from.get_mut().write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 18\r\nConnection: close\r\n\r\n<html>Proxy</html>").await.unwrap();
    });
    let mut front = Wire::connect(at, None).await;
    let head = front.request("GET /nexus/api/hello HTTP/1.1\r\nHost: fixture.invalid\r\n\r\n").await;
    assert_eq!(head.status, 502);
    assert_eq!(head.backend(), None);
    assert_eq!(front.body(&head).await, b"<html>Proxy</html>");
    proxy_error.await.unwrap();
}

#[tokio::test]
async fn every_registered_http_route_stamps_what_reaches_its_service() {
    use nexus_core::nexus::line::{Kind, SharingPost};
    let rig = Rig::new("response-stamp-routes", 2, &[1], false).await;
    let id = rig.accounts.backend;
    let account_routes = nexus_music_server::head::ROUTES.iter().map(|route| (route.method, route.path));
    let sharing_routes = [
        SharingPost::Read(Kind::Record), SharingPost::RecordWrite,
        SharingPost::Read(Kind::Recent), SharingPost::Read(Kind::Queue), SharingPost::QueueSave,
    ].into_iter().map(|post| ("POST", post.path()));
    for (method, route) in account_routes.chain(sharing_routes) {
        let body = if method == "POST" { "{}" } else { "" };
        let mut wire = Wire::connect(rig.at, None).await;
        let head = wire.request(&format!(
            "{method} {route} HTTP/1.1\r\nHost: fixture.invalid\r\nX-Nexus-Scheme: https\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len(),
        )).await;
        assert_eq!(head.backend(), Some(id), "{method} {route} returned {}", head.status);
        if method == "POST" {
            assert!((400..500).contains(&head.status), "{route} accepted an incomplete unauthenticated request");
        } else if route == nexus_core::nexus::asks::SOUND_PATH {
            // The one GET that wants something of the caller: nothing is there without a ticket.
            assert_eq!(head.status, 404, "{route} without a ticket");
        } else {
            assert!((200..400).contains(&head.status), "{method} {route} returned {}", head.status);
        }
    }
}

#[tokio::test]
async fn only_the_app_session_kind_and_current_restore_can_upgrade() {
    let rig = Rig::new("opening-auth", 1, &[2], false).await;
    let app = opening(&rig.devices[0].bearer);
    let page = opening(&rig.devices[1].bearer);
    let first_auth = app.lines().find(|line| line.starts_with("Authorization")).unwrap();
    for (wire, expected) in [
        (page, Refusal::NotAllowed(NotAllowed::Denied)),
        (app.replace("Restore: 0", "Restore: 41"), Refusal::NotSignedIn(NotSignedIn::DataPutBack)),
        (app.replace(&format!("{first_auth}\r\n"), ""), Refusal::NotSignedIn(NotSignedIn::SessionEnded)),
        (app.replace(first_auth, &format!("{first_auth}\r\n{first_auth}")), Refusal::NotSignedIn(NotSignedIn::SessionEnded)),
        (opening(&Session::from_bytes([55; 32])), Refusal::NotSignedIn(NotSignedIn::SessionEnded)),
    ] {
        let mut socket = Wire::connect(rig.at, None).await;
        let answer = socket.request(&wire).await;
        assert_eq!(answer.backend(), Some(rig.accounts.backend));
        let body = socket.body(&answer).await;
        let Reply::Refused(refusal) = account::read_reply::<SignedIn>(answer.status, &body).unwrap() else {
            panic!("typed refusal")
        };
        assert_eq!(refusal, expected);
    }
    rig.open(0).await;
}

#[tokio::test]
async fn capacity_leaves_both_http_permits_free_and_refuses_line_257() {
    let mut rig = Rig::new("capacity", line::MAX_LINES, &[12; 22], true).await;
    let mut lines = Vec::new();
    for index in 0..line::MAX_LINES {
        let (wire, _) = rig.open(index).await;
        lines.push(wire);
    }
    assert_eq!(rig.shell.open(), 0);
    assert_eq!(rig.shell.serving(), 0);

    let mut extra = Wire::connect(rig.at, None).await;
    let status = extra.request(&opening(&rig.devices[line::MAX_LINES].bearer)).await;
    let body = extra.body(&status).await;
    assert_eq!(status.status, 429);
    assert!(!status.text.to_ascii_lowercase().contains("retry-after:"));
    assert!(matches!(
        account::read_reply::<SignedIn>(status.status, &body).unwrap(),
        Reply::Refused(Refusal::Busy { retry_after_seconds: None })
    ));

    let body = account::encode(&ListDevices { head: request_head(), after: None }).unwrap();
    let (stats, _) = rig.post(nexus_music_server::events::STATS_PATH, Some(&rig.devices[0].bearer), body.bytes()).await;
    assert_eq!(stats.status, 200);
    let sign_in = account::encode(&SignIn {
        credential: Credential::Code {
            code: rig.code.take().unwrap(),
            new_password: Password::new("A long test password for a new login").unwrap(),
        },
        device_secret: DeviceSecret::from_bytes([19; 32]),
        device_name: Name::new("An ordinary fixture phone").unwrap(),
        device_kind: DeviceKind::Phone,
        app_version: Version::parse("0.41.1").unwrap(),
        speaks: SPEAKS,
        restore: None,
    }).unwrap();
    let (reply, body) = rig.post(account::SIGN_IN, None, sign_in.bytes()).await;
    assert!(matches!(account::read_reply::<SignedIn>(reply.status, &body).unwrap(), Reply::Done { .. }));
    assert_eq!(lines.len(), line::MAX_LINES);
}

#[tokio::test]
async fn peer_frames_get_a_server_source_and_never_cross_accounts() {
    let rig = Rig::new("peers", 4, &[2, 1], false).await;
    let (mut first, a) = rig.open(0).await;
    let (mut second, b) = rig.open(1).await;
    let (mut other, c) = rig.open(2).await;
    let Some(ServerFrame::Places(places)) = first.frame().await else { panic!("membership") };
    assert_eq!(places.places.as_slice().len(), 2);
    assert_eq!(b.places.as_slice().len(), 2);
    assert_eq!(c.places.as_slice().len(), 1);
    assert!(places.places.find(c.place).is_none());
    assert!(!rig.registry().is_current(rig.devices[2].account, rig.devices[0].device, a.place));

    first.client(peer(b.place, 1, 1)).await.unwrap();
    let Some(ServerFrame::Peer(got)) = second.frame().await else { panic!("same-person delivery") };
    assert_eq!((got.from, got.device, got.nonce), (a.place, rig.devices[0].device, Nonce::from_bytes([1; 16])));
    first.client(peer(c.place, 2, 1)).await.unwrap();
    let Some(ServerFrame::Reply(got)) = first.frame().await else { panic!("negative reply") };
    assert_eq!((got.to, got.nonce, got.delivery), (c.place, Nonce::from_bytes([2; 16]), Delivery::NotThere));
    assert!(other.frame_within(NO_FRAME).await.is_err());
}

#[tokio::test]
async fn replacement_at_capacity_changes_the_proof_and_stale_close_leaves_it_current() {
    let rig = Rig::new("replace", 2, &[2, 1], false).await;
    let (mut old, previous) = rig.open(0).await;
    let (mut target, remote) = rig.open(1).await;
    assert!(matches!(old.frame().await, Some(ServerFrame::Places(_))));
    let (mut new, replacement) = rig.open(0).await;
    assert_ne!(previous.place, replacement.place);
    assert!(old.frame().await.is_none());
    drop(old);
    let device = &rig.devices[0];
    assert!(!rig.registry().is_current(device.account, device.device, previous.place));
    assert!(rig.registry().is_current(device.account, device.device, replacement.place));
    let Some(ServerFrame::Places(places)) = target.frame().await else { panic!("replacement membership") };
    assert!(places.places.find(previous.place).is_none());
    assert!(places.places.find(replacement.place).is_some());
    new.client(peer(remote.place, 4, 1)).await.unwrap();
    let Some(ServerFrame::Peer(got)) = target.frame().await else { panic!("replacement stayed live") };
    assert_eq!(got.from, replacement.place);
}

#[tokio::test]
async fn the_twelfth_place_is_the_last_for_one_account() {
    let rig = Rig::new("household", 14, &[13, 1], false).await;
    let mut lines = Vec::new();
    for index in 0..line::MAX_PLACES {
        lines.push(rig.open(index).await);
    }
    let mut extra = Wire::connect(rig.at, None).await;
    assert_eq!(extra.request(&opening(&rig.devices[line::MAX_PLACES].bearer)).await.status, 429);
    let (_, other) = rig.open(line::MAX_PLACES + 1).await;
    assert_eq!(other.places.as_slice().len(), 1);
    assert_eq!(lines.last().unwrap().1.places.as_slice().len(), line::MAX_PLACES);
}

#[tokio::test]
async fn force_out_retires_the_place_and_ends_an_idle_socket_immediately() {
    let rig = Rig::new("force-out", 2, &[2], false).await;
    let (mut first, _) = rig.open(0).await;
    let (mut second, ready) = rig.open(1).await;
    assert!(matches!(first.frame().await, Some(ServerFrame::Places(_))));
    rig.force_out(0, 1).await;
    assert!(matches!(second.frame().await, Some(ServerFrame::End(End::SessionEnded))));
    assert!(second.frame().await.is_none());
    let forced = &rig.devices[1];
    assert!(!rig.registry().is_current(forced.account, forced.device, ready.place));
    let Some(ServerFrame::Places(places)) = first.frame().await else { panic!("departure") };
    assert!(places.places.find(ready.place).is_none());

    let mut refused = Wire::connect(rig.at, None).await;
    assert_eq!(refused.request(&opening(&forced.bearer)).await.status, 401);
}

#[tokio::test]
async fn fragments_share_the_text_limit_and_binary_and_invalid_text_close_the_line() {
    let rig = Rig::new("frames", 1, &[1], false).await;
    let (mut socket, _) = rig.open(0).await;
    socket.masked(0x01, b"{\"heart").await.unwrap();
    socket.masked(0x80, b"beat\":{}}").await.unwrap();
    socket.client(peer(PlaceId::from_bytes([1; 16]), 1, 1)).await.unwrap();
    assert!(matches!(socket.frame().await, Some(ServerFrame::Reply(_))));
    let part = vec![b'a'; 150 * 1024];
    socket.masked(0x01, &part).await.unwrap();
    let _ = socket.masked(0x80, &part).await;
    assert!(socket.frame().await.is_none());

    for (opcode, bytes) in [
        (0x82, b"{\"heartbeat\":{}}".as_slice()),
        (0x81, b"\xff".as_slice()),
        (0x81, b"{\"heartbeat\":{},\"heartbeat\":{}}".as_slice()),
    ] {
        let (mut socket, _) = rig.open(0).await;
        socket.masked(opcode, bytes).await.unwrap();
        assert!(socket.frame().await.is_none());
    }
}

#[tokio::test]
async fn a_twenty_first_message_in_a_rolling_second_closes_the_line() {
    let rig = Rig::new("rate", 1, &[1], false).await;
    let (mut source, _) = rig.open(0).await;
    let nowhere = PlaceId::from_bytes([4; 16]);
    for i in 0..u8::try_from(line::MAX_MESSAGES_PER_SECOND).unwrap() {
        source.client(peer(nowhere, i, 1)).await.unwrap();
        assert!(matches!(source.frame().await, Some(ServerFrame::Reply(_))));
    }
    source.client(peer(nowhere, 99, 1)).await.unwrap();
    assert!(source.frame().await.is_none());
}

#[tokio::test]
async fn reconnecting_does_not_clear_the_device_message_budget() {
    let rig = Rig::new("rate-reopen", 1, &[1], false).await;
    let (mut old, _) = rig.open(0).await;
    let nowhere = PlaceId::from_bytes([9; 16]);
    for i in 0..u8::try_from(line::MAX_MESSAGES_PER_SECOND).unwrap() {
        old.client(peer(nowhere, i, 1)).await.unwrap();
        assert!(matches!(old.frame().await, Some(ServerFrame::Reply(_))));
    }
    let (mut replacement, _) = rig.open(0).await;
    assert!(old.frame().await.is_none());
    replacement.client(peer(nowhere, 99, 1)).await.unwrap();
    assert!(replacement.frame().await.is_none());
}

#[tokio::test]
async fn ready_reads_the_committed_watermark_and_notice_overflow_coalesces_to_one_fetch_all() {
    let rig = Rig::new("notices", 2, &[1, 1], false).await;
    let (mut line, ready) = rig.open(0).await;
    let (mut other, _) = rig.open(1).await;
    let account = rig.devices[0].account;
    let registry = rig.accounts.live_registry().unwrap().clone();
    let committed = rig.accounts.desk.ask(move |keeper| {
        keeper.write_data(NOW, |_| Ok(((), true))).unwrap();
        let committed = revisions(keeper, account).unwrap().record;
        registry.notice(account, Kind::Record, committed);
        committed
    }).await.unwrap();
    assert!(committed > ready.revisions.record);
    let Some(ServerFrame::Notice(got)) = line.frame().await else { panic!("notice after commit") };
    assert_eq!(got.revision, committed);

    // This batch runs in one turn on the listener's current-thread executor,
    // so it reliably exceeds the queued-message limit before the socket drains it.
    for revision in committed + 1..committed + 50 {
        rig.registry().notice(account, Kind::Record, revision);
    }
    assert!(matches!(line.frame().await, Some(ServerFrame::FetchAll {})));
    assert!(line.frame_within(NO_FRAME).await.is_err());
    assert!(other.frame_within(NO_FRAME).await.is_err());

    let (mut replacement, ready) = rig.open(0).await;
    assert_eq!(ready.revisions.record, committed + 49);
    rig.registry().notice(account, Kind::Record, committed + 50);
    assert!(matches!(replacement.frame().await, Some(ServerFrame::Notice(got)) if got.revision == committed + 50));
}

#[tokio::test]
async fn removing_a_queue_authority_commits_its_notice_and_preserves_the_write_floor() {
    for name in ["force-out-authority", "drop-authority-device"] {
        let rig = Rig::new(name, 2, &[2], false).await;
        let owner = &rig.devices[0];
        let account = owner.account;
        let device = owner.device;
        let hash = Fingerprint::of(owner.bearer.expose_bytes());
        let saved = rig.accounts.desk.ask(move |keeper| {
            let mut sharing = Sharing::open(keeper, &request_head(), &hash, NOW).unwrap();
            let second = NOW / 1000;
            let body = serde_json::to_vec(&serde_json::json!({
                "head": request_head(),
                "write": {"scope": sharing.scope(), "number": 1, "payload": {
                    "queue": {"ids": ["fern"], "current": "fern", "index": 0,
                        "position_ms": 0, "queued": 0, "context": "Fixture"},
                    "observed_revision": 0, "claimed_at": second, "captured_at": second,
                    "sounding": false, "place": null
                }},
                "sent_at": second,
                "clock": {"min_offset": 0, "max_offset": 0, "age_seconds": 0}
            })).unwrap();
            let request: queue::SaveRequest = account::read(&body).unwrap();
            let saved = sharing.save_queue(&request, NOW, DATA_BUDGET_DEFAULT, |_| None).unwrap();
            saved.notice.unwrap().revision
        }).await.unwrap();
        let (mut observer, ready) = rig.open(1).await;
        assert_eq!(ready.revisions.queue, saved);

        if name == "force-out-authority" {
            rig.force_out(1, 0).await;
        } else {
            // A device absent from the account's new rows is physically removed.
            rig.accounts.desk.ask(move |keeper| {
                let loaded = keeper.load(account.get()).unwrap();
                let mut rows = loaded.rows();
                let mut apart = loaded.apart();
                rows.devices.remove(&device).unwrap();
                apart.devices.remove(&device).unwrap();
                let effects = Effects {
                    high_water: NOW,
                    updates: vec![Update { apart_first: apart.clone(), data: rows,
                        change: DataChange::Keep, music: None, apart_last: apart }],
                };
                keeper.persist(&effects, &[], NOW).unwrap();
            }).await.unwrap();
        }

        let Some(ServerFrame::Notice(notice)) = observer.frame().await else { panic!("queue notice after removal") };
        assert_eq!((notice.kind, notice.revision), (Kind::Queue, saved + 1));
        let hash = Fingerprint::of(rig.devices[1].bearer.expose_bytes());
        rig.accounts.desk.ask(move |keeper| {
            let row: i64 = keeper.data().connection().query_row(
                "SELECT count(*) FROM sharing_floors WHERE account = ?1 AND device = ?2",
                [account.get() as i64, device.get() as i64], |row| row.get(0),
            ).unwrap();
            assert_eq!(row, 1);
            let view = Sharing::open(keeper, &request_head(), &hash, NOW).unwrap()
                .queue(|_| None).unwrap().current;
            assert!(view.authority.is_none());
            assert_eq!(view.revision, saved + 1);
        }).await.unwrap();
        assert!(observer.frame_within(NO_FRAME).await.is_err());
    }
}

#[tokio::test]
async fn a_peer_that_stops_reading_is_dropped_and_an_undelivered_command_is_answered() {
    let rig = Rig::new("backpressure", 2, &[2], false).await;
    let (mut sender, _) = rig.open(0).await;
    let (_stalled, ready) = rig.open_with_buffer(1, Some(4096)).await;
    assert!(matches!(sender.frame().await, Some(ServerFrame::Places(_))));

    // Give successful writes time to reach TCP. The target never reads a byte
    // after Ready, so eventually the in-flight write and queue hit the byte cap.
    let mut refused = false;
    for marker in 1..=40 {
        sender.client(peer(ready.place, marker, 245 * 1024)).await.unwrap();
        match sender.frame_within(Duration::from_millis(80)).await {
            Ok(Some(ServerFrame::Places(places))) => assert!(places.places.find(ready.place).is_none()),
            Ok(Some(ServerFrame::Reply(reply))) => {
                assert_eq!(reply.delivery, Delivery::NotDelivered);
                assert_eq!(reply.to, ready.place);
                refused = true;
                break;
            }
            Err(_) => {}
            _ => panic!("unexpected frame while the receiver stalls"),
        }
        if let Ok(Some(ServerFrame::Reply(reply))) = sender.frame_within(Duration::from_millis(20)).await {
            assert_eq!(reply.delivery, Delivery::NotDelivered);
            assert_eq!(reply.to, ready.place);
            refused = true;
            break;
        }
    }
    assert!(refused, "the sender was told its command could not fit");
    let target = &rig.devices[1];
    assert!(!rig.registry().is_current(target.account, target.device, ready.place));
    let (_, replacement) = rig.open(1).await;
    assert_ne!(replacement.place, ready.place);
}

#[tokio::test]
async fn the_server_sends_a_heartbeat_and_closes_after_a_quiet_peer() {
    let rig = Rig::new("heartbeat", 1, &[1], false).await;
    let (mut line, _) = rig.open(0).await;
    tokio::time::pause();
    tokio::time::advance(Duration::from_millis(line::HEARTBEAT_MS)).await;
    assert!(matches!(line.frame().await, Some(ServerFrame::Heartbeat {})));
    line.client(ClientFrame::Heartbeat {}).await.unwrap();
    // The peer can still send at the next beat, so it has one more silence
    // window. A known missing peer gives a real wire acknowledgement.
    line.client(peer(PlaceId::from_bytes([3; 16]), 1, 1)).await.unwrap();
    assert!(matches!(line.frame().await, Some(ServerFrame::Reply(_))));
    tokio::time::advance(Duration::from_millis(line::HEARTBEAT_MS)).await;
    assert!(matches!(line.frame().await, Some(ServerFrame::Heartbeat {})));
    tokio::time::advance(Duration::from_millis(line::SILENCE_MS)).await;
    while let Some(frame) = line.frame().await {
        assert!(matches!(frame, ServerFrame::Heartbeat {}));
    }
}

#[tokio::test]
async fn message_and_minute_rechecks_stop_a_line_when_the_data_restore_changes() {
    let rig = Rig::new("restore-recheck", 2, &[2], false).await;
    let (mut active, _) = rig.open(0).await;
    let (mut idle, target) = rig.open(1).await;
    assert!(matches!(active.frame().await, Some(ServerFrame::Places(_))));
    // put-back normally has exclusive store ownership. Simulate a changed read
    // snapshot here to check both fallback paths independently of the keeper hook.
    rig.accounts.desk.ask(|keeper| {
        keeper.write_data(NOW, |tx| {
            tx.execute("UPDATE meta SET restore = 1 WHERE one = 1", [])?;
            Ok(((), true))
        }).unwrap();
    }).await.unwrap();
    active.client(peer(target.place, 1, 1)).await.unwrap();
    assert!(matches!(active.frame().await, Some(ServerFrame::End(End::DataPutBack))));
    assert!(active.frame().await.is_none());

    tokio::time::pause();
    tokio::time::advance(Duration::from_millis(line::REVALIDATE_MS)).await;
    loop {
        match idle.frame().await {
            Some(ServerFrame::End(End::DataPutBack)) => break,
            Some(ServerFrame::Heartbeat {} | ServerFrame::Places(_)) => {}
            _ => panic!("idle line checks the restore within a minute"),
        }
    }
    assert!(idle.frame().await.is_none());
}
