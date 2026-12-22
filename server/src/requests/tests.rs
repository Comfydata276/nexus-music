use super::*;

use std::io::{BufRead, BufReader, Read as _, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream as Socket};
use std::thread;

use nexus_core::http::Http;
use serde_json::{Value, json};

#[path = "../../tests/fixtures/loopback.rs"]
mod loopback;
mod reading_tests;
mod search_tests;

pub(super) const TEST_KEY: &str = "standinkeystandinkeystandinkey12";
const REFUSED_KEY: &str = "rejected-standin-key";
const ARTIST: &str = "10000000-0000-0000-0000-000000000001";
const ALBUM: &str = "10000000-0000-0000-0000-000000000101";

struct Question {
    method: String,
    target: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

fn question(socket: &mut Socket) -> Option<Question> {
    socket.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
    let mut reader = BufReader::new(socket);
    let mut line = String::new();
    if reader.read_line(&mut line).ok()? == 0 {
        return None;
    }
    let mut parts = line.split_whitespace();
    let method = parts.next()?.to_owned();
    let target = parts.next()?.to_owned();
    let mut headers = HashMap::new();
    loop {
        line.clear();
        reader.read_line(&mut line).unwrap();
        if line == "\r\n" || line.is_empty() {
            break;
        }
        let (name, value) = line.split_once(':').unwrap();
        headers.insert(name.to_ascii_lowercase(), value.trim().to_owned());
    }
    let length = headers.get("content-length").map(|len| len.parse().unwrap()).unwrap_or_default();
    let mut body = vec![0; length];
    reader.read_exact(&mut body).unwrap();
    Some(Question { method, target, headers, body })
}

fn response(socket: &mut Socket, status: &str, headers: &str, body: &[u8]) -> std::io::Result<()> {
    write!(socket, "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n{headers}\r\n", body.len())?;
    socket.write_all(body)
}

fn once(reply: impl FnOnce(&mut Socket, Question) + Send + 'static) -> (SocketAddr, thread::JoinHandle<()>) {
    listen_for_test_call(false, reply)
}

fn once_after_check(reply: impl FnOnce(&mut Socket, Question) + Send + 'static) -> (SocketAddr, thread::JoinHandle<()>) {
    listen_for_test_call(true, reply)
}

fn listen_for_test_call(
    check_first: bool, reply: impl FnOnce(&mut Socket, Question) + Send + 'static,
) -> (SocketAddr, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let running = thread::spawn(move || {
        let receive = || {
            let (mut socket, _) = listener.accept().unwrap();
            let ask = question(&mut socket).expect("the transport sent no request");
            assert!(ask.headers.get("x-api-key").is_some_and(|key| key == TEST_KEY));
            (socket, ask)
        };
        if check_first {
            let (mut socket, check) = receive();
            assert_eq!((check.method.as_str(), check.target.as_str()), ("GET", "/api/v1/system/status"));
            response(&mut socket, "200 OK", "", br#"{"version":"2.0.0"}"#).unwrap();
        }
        let (mut socket, ask) = receive();
        reply(&mut socket, ask);
    });
    (address, running)
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap()
}

fn endpoint(address: SocketAddr) -> Endpoint {
    Endpoint::new(admin::InternalAddress::new(&format!("http://{address}")).unwrap()).unwrap()
}

#[test]
fn the_fixed_line_will_not_follow_a_redirect_or_dial_a_different_origin() {
    let trap = TcpListener::bind("127.0.0.1:0").unwrap();
    trap.set_nonblocking(true).unwrap();
    let trap_url = format!("http://{}/api/v1/trap", trap.local_addr().unwrap());
    let location = trap_url.clone();
    let (address, upstream) = once(move |socket, request| {
        assert_eq!((request.method.as_str(), request.target.as_str()), ("GET", "/api/v1/artist"));
        assert!(request.body.is_empty());
        response(socket, "302 Found", &format!("Location: {location}\r\n"), TEST_KEY.as_bytes()).unwrap();
    });
    let runtime = runtime();
    let endpoint = endpoint(address);
    let line = Line { endpoint: endpoint.clone(), runtime: runtime.handle().clone(), deadline: None,
        within: UPSTREAM_TIMEOUT, before_write: None, batch_outage: None, ran_out: None, refusing: None, aside: Aside::default() };
    assert!(line.send(&http::Request::get(&trap_url)).is_err());
    let lidarr = endpoint.lidarr(runtime.handle().clone(), TEST_KEY, None);
    let error = lidarr.artist_numbers().unwrap_err();
    assert_eq!(wire::refusal_for(&error, None), Refusal::LidarrBehindSignIn);
    assert!(!error.contains(TEST_KEY));
    assert_eq!(trap.accept().unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
    upstream.join().unwrap();
}

#[test]
fn the_line_refuses_down_slow_garbage_and_one_byte_over_the_ceiling() {
    let runtime = runtime();
    let (_guard, down) = loopback::closed();
    let ask = |addr| endpoint(addr).lidarr(runtime.handle().clone(), TEST_KEY, None).artist_numbers();
    let reason = |result: Result<HashMap<String, i64>, String>| wire::refusal_for(&result.unwrap_err(), None);
    assert_eq!(reason(ask(down)), Refusal::LidarrUnavailable);

    let (address, upstream) = once(|socket, _| {
        thread::sleep(Duration::from_millis(180));
        let _ = response(socket, "200 OK", "", b"[]");
    });
    let arrived = Instant::now();
    let lidarr = endpoint(address).lidarr(runtime.handle().clone(), TEST_KEY, Some(arrived + Duration::from_millis(100)));
    assert_eq!(reason(lidarr.artist_numbers()), Refusal::LidarrUnavailable);
    assert!(arrived.elapsed() < Duration::from_secs(1));
    upstream.join().unwrap();

    let (address, upstream) = once(|socket, _| {
        response(socket, "200 OK", "", format!("not JSON {TEST_KEY}").as_bytes()).unwrap();
    });
    assert_eq!(reason(ask(address)), Refusal::LidarrUnrecognized);
    upstream.join().unwrap();

    let (address, upstream) = once(|socket, _| {
        let mut body = vec![b' '; http::BODY_LIMIT as usize + 1];
        body[..2].copy_from_slice(b"[]");
        let _ = response(socket, "200 OK", "", &body);
    });
    assert_eq!(reason(ask(address)), Refusal::LidarrUnavailable);
    upstream.join().unwrap();
}

fn album(monitored: bool) -> Value {
    json!({
        "id":9,"title":"Glass Orchard","foreignAlbumId":ALBUM,"albumType":"Album","secondaryTypes":[],
        "releaseDate":"2019-04-12T00:00:00Z","monitored":monitored,"artistId":5,
        "remoteCover":"https://covers.invalid/glass-orchard.jpg","ratings":{"votes":120,"value":8.1},
        "statistics":{"trackFileCount":0,"trackCount":10},"artist":{"id":5,"artistName":"Quillon Vane","foreignArtistId":ARTIST}
    })
}

#[test]
fn one_invalid_search_row_does_not_hide_its_neighbours() {
    let runtime = runtime();
    let (address, upstream) = once(|socket, request| {
        assert_eq!(request.target, "/api/v1/album/lookup?term=Glass%20Orchard");
        let first = album(false);
        let mut bad = first.clone();
        bad["releaseDate"] = json!("bad-date");
        let mut last = first.clone();
        last["title"] = json!("Paper Tides");
        last["foreignAlbumId"] = json!("10000000-0000-0000-0000-000000000102");
        response(socket, "200 OK", "", json!([first, bad, last]).to_string().as_bytes()).unwrap();
    });
    let lidarr = endpoint(address).lidarr(runtime.handle().clone(), TEST_KEY, None);
    let read = Read::FindAny(Search::new("Glass Orchard").unwrap());
    let Answer::FoundAny { albums, .. } = read.ask(&lidarr).unwrap() else { panic!("wrong read answer") };
    assert_eq!(albums.iter().map(|album| album.title.as_str()).collect::<Vec<_>>(), ["Glass Orchard", "Paper Tides"]);
    upstream.join().unwrap();
}

#[test]
fn snapshot_cursor_must_match_session_and_exact_read() {
    let mut books = Books::default();
    let session = SessionId::new(1).unwrap();
    let another = SessionId::new(2).unwrap();
    let read = Read::FindAny(Search::new("Glass Orchard").unwrap());
    let other = Read::FindAny(Search::new("Paper Tides").unwrap());
    let album = AlbumView::try_from(Offer {
        album: ALBUM.into(), artist_id: ARTIST.into(), title: "Glass Orchard".into(), ..Offer::default()
    }).unwrap();
    let found = Answer::FoundAny { albums: vec![album; wire::PAGE_MAX_ITEMS + 1], next: None };
    let Answer::FoundAny { albums, next: Some(next) } = books.first(AccountId::new(1).unwrap(), session, &read, found).unwrap() else {
        panic!("a continuation is required");
    };
    assert_eq!(albums.len(), wire::PAGE_MAX_ITEMS);
    assert_eq!(books.peek(another, &read, next).err(), Some(Refusal::SearchAgain));
    assert_eq!(books.peek(session, &other, next).err(), Some(Refusal::SearchAgain));
    let Answer::FoundAny { albums, next: None } = books.peek(session, &read, next).unwrap() else {
        panic!("expected the last page");
    };
    assert_eq!(albums.len(), 1);
}

#[test]
fn an_account_gets_only_one_upstream_place() {
    let rooms = Arc::<Mutex<Rooms>>::default();
    let first = Place::upstream(rooms.clone(), 1).unwrap();
    assert!(Place::upstream(rooms.clone(), 1).is_none());
    let mut others: Vec<_> = (2..=wire::RUNNING_MAX as u64)
        .map(|account| Place::upstream(rooms.clone(), account).unwrap()).collect();
    assert!(Place::upstream(rooms.clone(), 10).is_none());
    drop(first);
    others.push(Place::upstream(rooms, 10).unwrap());
}

#[test]
fn claimed_jobs_wait_without_taking_upstream_places() {
    let rooms = Arc::<Mutex<Rooms>>::default();
    let jobs: Vec<_> = (1..=wire::RUNNING_MAX as u64)
        .map(|account| JobReservation::take(rooms.clone(), account as i64, account, false).unwrap())
        .collect();
    assert!(JobReservation::take(rooms.clone(), 20, 20, false).is_none());
    let upstream: Vec<_> = (1..=wire::RUNNING_MAX as u64)
        .map(|account| Place::upstream(rooms.clone(), account).unwrap())
        .collect();
    let held = lock(&rooms);
    assert_eq!(held.jobs.len(), jobs.len());
    assert_eq!(held.upstream.len(), upstream.len());
    assert!(held.working_jobs.is_empty());
}

#[test]
fn s19b_one_request_may_be_beside_an_import_of_its_account_once_that_has_looked_everything_up() {
    let rooms = Arc::<Mutex<Rooms>>::default();
    let take = |row, account, batch| JobReservation::take(rooms.clone(), row, account, batch);
    let import = take(1, 1, true).unwrap();
    assert!(take(2, 1, false).is_none(), "it is still looking up");
    lock(&rooms).jobs.get_mut(&1).unwrap().between = true;
    assert!(take(1, 1, true).is_none() && take(1, 1, false).is_none(), "it is at work itself");
    assert!(take(3, 1, true).is_none(), "a second import");
    let beside = take(2, 1, false).unwrap();
    assert!(take(4, 1, false).is_none(), "a second request");
    // The import went back in line: it waits for the request that was beside it.
    drop(import);
    assert!(take(1, 1, true).is_none() && take(4, 1, false).is_none());
    drop(beside);
    assert!(take(1, 1, true).is_some());
}

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Condvar, atomic::AtomicU64};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::accounts::{
    admit::Admission,
    check::PasswordWorkers,
    desk::Desk,
    music::MusicSide,
    setup::{CodeKey, SetUpCode, dummy_salt_key, make_code},
};
use crate::probe;
use crate::serve::{self, Shell};
use crate::store::keeper::First;
use account::{
    Credential as SignInCredential, DeviceKind, DeviceSecret, GrantIssued, Name, OneTimeCode,
    Password, SignIn, SignedIn,
};
use nexus_core::nexus::proto::{SPEAKS, Version};

const TEST_ORIGIN: &str = "https://nexus.example.org";
const TEST_PAGE: &str = "Origin: https://nexus.example.org\r\nX-Nexus-Admin: 1\r\n";
const PASSWORD: &str = "a long password for the Requests walk";

#[derive(Default)]
struct LidarrState {
    monitored: bool,
    arrived: bool,
    status_down: bool,
    mismatched_arrival_artist: bool,
    ambiguous_pending_number: bool,
    new_releases: Option<String>,
    single_mode: bool,
    fail_batch_settle: bool,
    second_artist: bool,
    other_monitored: bool,
    dirty_names: bool,
    fail_artist_list: bool,
    fail_artist_list_count: usize,
    fail_artist_after_monitor: bool,
    fail_album_lookup: bool,
    fail_album_list: bool,
    fail_album_list_count: usize,
    long_artist_cover: Option<(String, String)>,
    mutation_delay_ms: u64,
    extra_albums: Vec<(i64, String, String, bool)>,
    /// Albums Lidarr has files of.
    held: Vec<i64>,
    many_artists: Vec<(i64, String, String, i64, String, String, bool)>,
    new_artist_albums: Option<(bool, Vec<(i64, String, String, bool)>)>,
    /// An album of the new artist that Lidarr lists, wanted, once all of theirs is asked for.
    late_album: Option<(i64, String, String, bool)>,
    monitored_order: Vec<i64>,
    calls: Vec<String>,
    /// Every read answered this late.
    read_delay_ms: u64,
    /// Calls answered with this status and nothing else, each as many times as it is here.
    failing: Vec<(&'static str, String, &'static str)>,
    /// Whether every read is answered with an error each time it is asked for anew, and
    /// rightly the time after; and the reads it did that to last.
    reads_stumble: bool,
    stumbled: HashSet<String>,
    /// A change made, whose answer never comes: once.
    unanswered: Option<(&'static str, &'static str)>,
    /// How many markings are undone as soon as they are made.
    undone: usize,
    /// How many looks at the jobs find an artist being set up.
    busy_looks: usize,
    /// The searches it was sent, each as its list of jobs has it.
    searches: Vec<Value>,
    /// A Lidarr that reads artists in a few at a time.
    reading_in: Option<reading_tests::ReadingIn>,
}

type HeldResponse = (Mutex<Option<(&'static str, &'static str)>>, Condvar);

struct MockLidarr {
    address: SocketAddr,
    state: Arc<Mutex<LidarrState>>,
    stop: Arc<AtomicBool>,
    hold: Arc<HeldResponse>,
    overlap_seen: Arc<AtomicBool>,
    /// Calls taken in, calls done with, and passes of the door that found nobody waiting
    /// ([`MockLidarr::settle`]).
    taken: Arc<std::sync::atomic::AtomicUsize>,
    done: Arc<std::sync::atomic::AtomicUsize>,
    empty_passes: Arc<std::sync::atomic::AtomicUsize>,
    thread: Option<thread::JoinHandle<()>>,
}

/// Counts a call as done with however its worker ends.
struct DoneWith(Arc<std::sync::atomic::AtomicUsize>);

impl Drop for DoneWith {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

impl MockLidarr {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let state = Arc::<Mutex<LidarrState>>::default();
        let available = state.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let hold: Arc<HeldResponse> = Arc::default();
        let blocked = hold.clone();
        let in_flight = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let overlap_seen = Arc::new(AtomicBool::new(false));
        let overlap = overlap_seen.clone();
        let taken: Arc<std::sync::atomic::AtomicUsize> = Arc::default();
        let done: Arc<std::sync::atomic::AtomicUsize> = Arc::default();
        let empty_passes: Arc<std::sync::atomic::AtomicUsize> = Arc::default();
        let (taking, doing, passing) = (taken.clone(), done.clone(), empty_passes.clone());
        let thread = thread::spawn(move || {
            let mut workers = Vec::new();
            while !stopped.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut socket, _)) => {
                        taking.fetch_add(1, Ordering::SeqCst);
                        let done_with = DoneWith(doing.clone());
                        let available = available.clone();
                        let blocked = blocked.clone();
                        let in_flight = in_flight.clone();
                        let overlap = overlap.clone();
                        workers.push(thread::spawn(move || {
                            let _done_with = done_with;
                            let Some(incoming) = question(&mut socket) else { return };
                            if incoming.target == "/api/v1/system/status" {
                                let mut state = lock(&available);
                                if incoming.headers.get("x-api-key").is_some_and(|key| key == REFUSED_KEY) {
                                    state.calls.push("GET system/status".into());
                                    let _ = response(&mut socket, "403 Forbidden", "", REFUSED_KEY.as_bytes());
                                    return;
                                }
                                if state.status_down {
                                    state.calls.push("GET system/status".into());
                                    return;
                                }
                            }
                            assert!(incoming.headers.get("x-api-key").is_some_and(|key| key == TEST_KEY));
                            if incoming.method == "GET" && incoming.target == "/api/v1/artist" {
                                let mut s = lock(&available);
                                if s.fail_artist_list || s.fail_artist_list_count > 0 {
                                    if s.fail_artist_list_count > 0 { s.fail_artist_list_count -= 1; }
                                    s.calls.push("GET artist".into());
                                    return;
                                }
                            }
                            if incoming.method == "GET" && incoming.target.starts_with("/api/v1/album/lookup") && lock(&available).fail_album_lookup {
                                lock(&available).calls.push(format!("GET {}", incoming.target.strip_prefix("/api/v1/").unwrap()));
                                let _ = response(&mut socket, "504 Gateway Timeout", "", b"");
                                return;
                            }
                            if incoming.method == "GET" && incoming.target.starts_with("/api/v1/album?artistId=") {
                                let mut s = lock(&available);
                                if s.fail_album_list || s.fail_album_list_count > 0 {
                                    if s.fail_album_list_count > 0 { s.fail_album_list_count -= 1; }
                                    s.calls.push(format!("GET {}", incoming.target.strip_prefix("/api/v1/").unwrap()));
                                    let _ = response(&mut socket, "504 Gateway Timeout", "", b"");
                                    return;
                                }
                            }
                            let path = incoming.target.strip_prefix("/api/v1/").unwrap();
                            let refused = {
                                let mut s = lock(&available);
                                let at = s.failing.iter().position(|(method, target, _)| incoming.method == *method && path == target);
                                let stumbles = s.reads_stumble && incoming.method == "GET" && path != "system/status"
                                    && !s.stumbled.remove(path) && s.stumbled.insert(path.into());
                                let status = at.map(|at| s.failing.remove(at).2).or(stumbles.then_some("500 Internal Server Error"));
                                if status.is_some() { s.calls.push(format!("{} {path}", incoming.method)); }
                                status
                            };
                            if let Some(status) = refused {
                                let _ = response(&mut socket, status, "", b"");
                                return;
                            }
                            let is_write = incoming.method != "GET";
                            if is_write && in_flight.fetch_add(1, Ordering::SeqCst) > 0 {
                                overlap.store(true, Ordering::SeqCst);
                            }
                            let delay = if is_write { lock(&available).mutation_delay_ms } else { lock(&available).read_delay_ms };
                            if delay > 0 {
                                thread::sleep(Duration::from_millis(delay));
                            }
                            let body = mock(&incoming, &mut lock(&available));
                            let matches = |held| held == Some((incoming.method.as_str(), incoming.target.as_str()));
                            if matches(*lock(&blocked.0)) {
                                let gate = lock(&blocked.0);
                                drop(blocked.1.wait_while(gate, |held| {
                                    *held == Some((incoming.method.as_str(), incoming.target.as_str()))
                                }).unwrap());
                            }
                            if is_write {
                                in_flight.fetch_sub(1, Ordering::SeqCst);
                            }
                            if lock(&available).unanswered.take_if(|lost| *lost == (incoming.method.as_str(), path)).is_some() {
                                return;
                            }
                            let _ = response(&mut socket, "200 OK", "Content-Type: application/json\r\n", body.to_string().as_bytes());
                        }));
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        passing.fetch_add(1, Ordering::SeqCst);
                        thread::sleep(Duration::from_millis(2));
                    }
                    Err(err) => panic!("stand-in accept failed: {err}"),
                }
            }
            for answer in workers {
                answer.join().unwrap();
            }
        });
        Self { address, state, stop, hold, overlap_seen, taken, done, empty_passes, thread: Some(thread) }
    }

    fn hold_response(&self, exchange: Option<(&'static str, &'static str)>) {
        *lock(&self.hold.0) = exchange;
        self.hold.1.notify_all();
    }

    fn wait_for_call(&self, expected: &str) {
        self.wait_for_calls(expected, 1);
    }

    fn wait_for_calls(&self, expected: &str, count: usize) {
        let until = Instant::now() + Duration::from_secs(30);
        while lock(&self.state).calls.iter().filter(|&call| call == expected).count() < count {
            assert!(Instant::now() < until, "Lidarr did not receive {expected}");
            thread::sleep(Duration::from_millis(15));
        }
    }

    /// Waits until every call that has reached it is done with. A call is written down when
    /// it is answered, after any delay the test has set, so one a server sent just before it
    /// was stopped can be written down after that. Whoever counts calls from a point on, with
    /// the server that sent them gone, settles first.
    fn settle(&self) {
        // A pass of the door begun after now that found nobody waiting: whatever had come
        // before it has been taken in, and counted.
        let after = self.empty_passes.load(Ordering::SeqCst) + 2;
        let until = Instant::now() + Duration::from_secs(30);
        while self.empty_passes.load(Ordering::SeqCst) < after || self.done.load(Ordering::SeqCst) < self.taken.load(Ordering::SeqCst) {
            assert!(Instant::now() < until, "Lidarr's stand-in did not finish the calls it had");
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn take_calls(&self) -> Vec<String> {
        std::mem::take(&mut lock(&self.state).calls)
    }

    fn assert_no_write_overlap(&self) {
        assert!(!self.overlap_seen.load(Ordering::SeqCst), "concurrent mutating Lidarr calls overlapped");
    }
}

impl Drop for MockLidarr {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.hold_response(None);
        let finished = self.thread.take().unwrap().join();
        if !thread::panicking() {
            finished.unwrap();
            self.assert_no_write_overlap();
        }
    }
}

fn mock(request: &Question, state: &mut LidarrState) -> Value {
    let target = request.target.strip_prefix("/api/v1/").unwrap();
    state.calls.push(format!("{} {target}", request.method));
    if let Some(answer) = state.reading_in.as_mut().and_then(|reading| reading.answer(request, target)) {
        return answer;
    }
    let dirty = state.dirty_names;
    let name = if dirty { "فرقة\u{200f}\u{2029}  الوادي\u{0085}" } else { "Quillon Vane" };
    let mut artist = json!({"id":5,"monitored":true,"artistName":name,"foreignArtistId":ARTIST,
        "monitorNewItems":state.new_releases.as_deref().unwrap_or("all"),"metadataProfileId":1});
    if let Some((long_name, long_cover)) = &state.long_artist_cover {
        artist["artistName"] = json!(long_name);
        artist["images"] = json!([{"coverType":"poster","remoteUrl":long_cover}]);
    }
    let release = |monitored| {
        let mut record = album(monitored);
        if dirty {
            record["title"] = json!("שיר\u{202e}\u{2028}  לשלום\t");
            record["artist"]["artistName"] = json!(name);
        }
        record
    };
    let mut offer = release(state.monitored);
    if state.single_mode {
        offer["albumType"] = json!("Single");
    }
    let other_artist = json!({"id":6,"artistName":"Paper Tides","monitored":true,
        "foreignArtistId":"20000000-0000-0000-0000-000000000222"});
    let mut other_album = album(state.other_monitored);
    other_album["id"] = json!(10);
    other_album["artistId"] = json!(6);
    other_album["title"] = json!("Quiet Coast");
    other_album["artist"] = other_artist.clone();
    other_album["foreignAlbumId"] = json!("10000000-0000-0000-0000-000000000222");
    let extra_record = |id: i64, mbid: &str, title: &str, monitored: bool, artist_id: i64, artist_obj: &Value| {
        let mut r = album(monitored);
        r["id"] = json!(id);
        r["title"] = json!(title);
        r["foreignAlbumId"] = json!(mbid);
        r["artistId"] = json!(artist_id);
        r["artist"] = artist_obj.clone();
        r["statistics"]["trackFileCount"] = json!(u8::from(state.held.contains(&id)));
        r
    };
    let cinder_artist = |added: bool| json!({
        "id": if added { 7 } else { 0 }, "monitored": added, "artistName": "Cinder Harbor",
        "foreignArtistId": "30000000-0000-0000-0000-000000000007", "monitorNewItems": "all", "metadataProfileId": 1
    });
    match (request.method.as_str(), target) {
        ("GET", "system/status") => json!({"version":"2.0.0"}),
        ("GET", "rootfolder") => json!([{"id":1,"path":"/music","defaultQualityProfileId":1,"defaultMetadataProfileId":1,"defaultMonitorOption":"all","defaultNewItemMonitorOption":"all"}]),
        ("GET", "metadataprofile") if !state.single_mode => json!([{"id":1,"name":"Standard","primaryAlbumTypes":[{"allowed":true,"albumType":{"name":"Album"}}]}]),
        ("GET", "album/lookup?term=Extra") => json!(state.extra_albums.iter().map(|(id, mbid, title, m)| extra_record(*id, mbid, title, *m, 5, &artist)).collect::<Vec<_>>()),
        ("GET", "album/lookup?term=Cinder") => {
            let Some((added, albums)) = &state.new_artist_albums else { return json!([]) };
            let ca = cinder_artist(*added);
            json!(albums.iter().map(|(id, mbid, title, m)| extra_record(if *added { *id } else { 0 }, mbid, title, *m, if *added { 7 } else { 0 }, &ca)).collect::<Vec<_>>())
        }
        ("GET", "artist/lookup?term=Cinder%20Harbor") => json!([cinder_artist(false)]),
        ("GET", "album/lookup?term=Cinder%20One%20Cinder%20Harbor") => {
            let Some((added, albums)) = &state.new_artist_albums else { return json!([]) };
            json!(albums.iter().take(1).map(|(id, mbid, title, m)| extra_record(if *added { *id } else { 0 }, mbid, title, *m, 7, &cinder_artist(*added))).collect::<Vec<_>>())
        }
        ("PUT", "artist/7") => {
            let late = state.late_album.take();
            if let Some((_, albums)) = &mut state.new_artist_albums {
                albums.extend(late);
            }
            json!({})
        }
        ("POST", "artist") => {
            let input: Value = serde_json::from_slice(&request.body).unwrap();
            if let Some((added, albums)) = &mut state.new_artist_albums {
                *added = true;
                let wanted: Vec<_> = input["addOptions"]["albumsToMonitor"].as_array().into_iter().flatten()
                    .filter_map(Value::as_str).collect();
                for (id, mbid, _, monitored) in albums.iter_mut() {
                    if wanted.contains(&mbid.as_str()) {
                        *monitored = true;
                        state.monitored_order.push(*id);
                    }
                }
            }
            cinder_artist(true)
        }
        ("GET", "artist/7") => cinder_artist(true),
        ("GET", "album?artistId=7") => {
            let Some((added, albums)) = &state.new_artist_albums else { return json!([]) };
            let ca = cinder_artist(*added);
            json!(albums.iter().map(|(id, mbid, title, m)| extra_record(*id, mbid, title, *m, 7, &ca)).collect::<Vec<_>>())
        }
        ("GET", "album") => {
            let mut current = release(state.monitored);
            current["statistics"]["trackFileCount"] = json!(u8::from(state.arrived));
            if state.mismatched_arrival_artist {
                current["artist"] = other_artist;
            }
            json!([current])
        }
        ("GET", "artist/lookup?term=Quillon%20Vane") => json!([artist]),
        ("GET", "album/lookup?term=Glass%20Orchard" | "album/lookup?term=Glass%20Orchard%20Quillon%20Vane") =>
            json!([offer]),
        ("GET", lookup) if lookup == format!("album/lookup?term=lidarr%3A{ALBUM}") =>
            json!([release(state.monitored)]),
        ("GET", "album/lookup?term=Quiet%20Coast%20Paper%20Tides") if state.second_artist => json!([other_album]),
        ("GET", "artist") if state.fail_batch_settle && state.new_releases.as_deref() == Some("none") =>
            json!({"fixture":"artist lookup failed during settling"}),
        ("GET", lookup) if lookup.starts_with("album/lookup?term=BatchAlbum") && !state.many_artists.is_empty() => {
            let found: Vec<_> = state.many_artists.iter()
                .filter(|(_, _, aname, _, _, atitle, _)| lookup.contains(&atitle.replace(' ', "%20")) && lookup.contains(&aname.replace(' ', "%20")))
                .map(|(aid, ambid, aname, id, mbid, title, m)| {
                    let a = json!({"id":aid,"artistName":aname,"monitored":true,"foreignArtistId":ambid,"monitorNewItems":"all","metadataProfileId":1});
                    extra_record(*id, mbid, title, *m, *aid, &a)
                }).collect();
            json!(found)
        }
        ("GET", path) if path.starts_with("album?artistId=") && !state.many_artists.is_empty() => {
            let aid: i64 = path.strip_prefix("album?artistId=").unwrap().parse().unwrap_or(0);
            let found: Vec<_> = state.many_artists.iter()
                .filter(|(a, ..)| *a == aid)
                .map(|(aid, ambid, aname, id, mbid, title, m)| {
                    let a = json!({"id":aid,"artistName":aname,"monitored":true,"foreignArtistId":ambid,"monitorNewItems":"all","metadataProfileId":1});
                    extra_record(*id, mbid, title, *m, *aid, &a)
                }).collect();
            json!(found)
        }
        ("GET", "artist") if !state.many_artists.is_empty() => {
            let mut list: Vec<_> = state.many_artists.iter()
                .map(|(aid, ambid, aname, ..)| json!({"id":aid,"artistName":aname,"monitored":true,"foreignArtistId":ambid,"monitorNewItems":"all","metadataProfileId":1}))
                .collect();
            list.push(artist);
            json!(list)
        }
        ("GET", "artist") if state.second_artist => json!([artist, other_artist]),
        ("GET", "album?artistId=6") if state.second_artist => json!([other_album]),
        ("GET", "artist") => {
            let mut list = vec![artist];
            if state.new_artist_albums.as_ref().is_some_and(|(added, _)| *added) {
                list.push(cinder_artist(true));
            }
            json!(list)
        }
        ("GET", path) if path.starts_with("artist/") && !path.contains("lookup") && !state.many_artists.is_empty() => {
            let aid: i64 = path.strip_prefix("artist/").unwrap().parse().unwrap_or(0);
            if let Some((aid, ambid, aname, ..)) = state.many_artists.iter().find(|(a, ..)| *a == aid) {
                json!({"id":aid,"artistName":aname,"monitored":true,"foreignArtistId":ambid,"monitorNewItems":"all","metadataProfileId":1})
            } else {
                artist
            }
        }
        ("GET", "artist/5") => artist,
        ("GET", "artist/6") if state.second_artist => other_artist,
        ("GET", "command") if state.busy_looks > 0 => {
            state.busy_looks -= 1;
            json!([{"name":"RefreshArtist","status":"started","body":{"artistId":5}}])
        }
        ("GET", "command") => json!(state.searches),
        ("GET", "metadataprofile") if state.single_mode => {
            let profile = |id, name, list: &[&str]| {
                let list: Vec<_> = list.iter().map(|kind| json!({"allowed":true,"albumType":{"name":kind}})).collect();
                json!({"id":id,"name":name,"primaryAlbumTypes":list})
            };
            json!([profile(1, "Standard", &["Album"]), profile(2, "Albums, EPs and singles", &["Album", "Single"])])
        }
        ("GET", "album?artistId=5") if state.single_mode => {
            if state.new_releases.as_deref() != Some("none") {
                offer["id"] = json!(99);
                offer["foreignAlbumId"] = json!("10000000-0000-0000-0000-000000000999");
                offer["albumType"] = json!("Album");
            }
            json!([offer])
        }
        ("GET", "album?artistId=5") => {
            let mut list = vec![release(state.monitored)];
            list.extend(state.extra_albums.iter().map(|(id, mbid, title, m)| extra_record(*id, mbid, title, *m, 5, &artist)));
            json!(list)
        }
        ("GET", "album/9") => release(state.monitored),
        ("GET", "album/10") if state.second_artist => other_album,
        ("GET", album_path) if album_path.starts_with("album/") => {
            let wanted: i64 = album_path.strip_prefix("album/").unwrap().parse().unwrap();
            if let Some((id, mbid, title, m)) = state.extra_albums.iter().find(|(id, ..)| *id == wanted) {
                extra_record(*id, mbid, title, *m, 5, &artist)
            } else if let Some((added, albums)) = &state.new_artist_albums
                && let Some((id, mbid, title, m)) = albums.iter().find(|(id, ..)| *id == wanted)
            {
                extra_record(*id, mbid, title, *m, 7, &cinder_artist(*added))
            } else if let Some((aid, ambid, aname, id, mbid, title, m)) = state.many_artists.iter().find(|(_, _, _, id, ..)| *id == wanted) {
                let a = json!({"id":aid,"artistName":aname,"monitored":true,"foreignArtistId":ambid,"monitorNewItems":"all","metadataProfileId":1});
                extra_record(*id, mbid, title, *m, *aid, &a)
            } else {
                panic!("unexpected album id {wanted}");
            }
        }
        ("GET", "wanted/missing?includeArtist=true&page=1&pageSize=500") => {
            let mut found: Vec<_> = (state.monitored && !state.arrived).then(|| release(true)).into_iter().collect();
            for (id, mbid, title, m) in &state.extra_albums {
                if *m { found.push(extra_record(*id, mbid, title, true, 5, &artist)); }
            }
            if state.ambiguous_pending_number {
                let mut competing = album(true);
                competing["foreignAlbumId"] = json!("10000000-0000-0000-0000-000000000999");
                found.push(competing);
            }
            json!({"records":found,"totalRecords":found.len()})
        }
        ("GET", "queue?page=1&pageSize=500") => json!({"records":[{"albumId":9,"size":100,"sizeleft":27}],"totalRecords":1}),
        ("PUT", "artist/5") => {
            let input: Value = serde_json::from_slice(&request.body).unwrap();
            assert_eq!(input["id"], 5);
            state.new_releases = Some(input["monitorNewItems"].as_str().unwrap().to_owned());
            json!({})
        }
        ("PUT", "album/monitor") => {
            let input: Value = serde_json::from_slice(&request.body).unwrap();
            let monitored = input["monitored"].as_bool().unwrap();
            let ids: Vec<i64> = input["albumIds"].as_array().unwrap().iter().map(|v| v.as_i64().unwrap()).collect();
            if state.second_artist && ids == [10] {
                state.other_monitored = monitored;
            } else if ids.len() == 1 && let Some(row) = state.extra_albums.iter_mut().find(|(id, ..)| *id == ids[0]) {
                row.3 = monitored;
                if monitored { state.monitored_order.push(ids[0]); }
            } else if ids.len() == 1 && let Some((_, albums)) = &mut state.new_artist_albums
                && let Some(row) = albums.iter_mut().find(|(id, ..)| *id == ids[0])
            {
                row.3 = monitored;
                if monitored { state.monitored_order.push(ids[0]); }
            } else if ids.len() == 1 && let Some(row) = state.many_artists.iter_mut().find(|(_, _, _, id, ..)| *id == ids[0]) {
                row.6 = monitored;
                if monitored {
                    state.monitored_order.push(ids[0]);
                    if state.fail_artist_after_monitor {
                        state.fail_artist_list_count = 1;
                    }
                }
            } else {
                assert_eq!(ids, [9]);
                state.monitored = monitored;
                if monitored { state.monitored_order.push(9); }
            }
            if monitored && state.undone > 0 {
                state.undone -= 1;
                for id in ids {
                    if id == 9 { state.monitored = false; }
                    state.extra_albums.iter_mut().filter(|(known, ..)| *known == id).for_each(|row| row.3 = false);
                }
            }
            json!({})
        }
        ("POST", "command") => {
            let input: Value = serde_json::from_slice(&request.body).unwrap();
            if input["name"] == "AlbumSearch" {
                let ids: Vec<i64> = input["albumIds"].as_array().unwrap().iter().map(|v| v.as_i64().unwrap()).collect();
                let known = ids == [9]
                    || (state.second_artist && ids == [10])
                    || (ids.len() == 1 && state.extra_albums.iter().any(|(id, ..)| *id == ids[0]))
                    || (ids.len() == 1 && state.many_artists.iter().any(|(_, _, _, id, ..)| *id == ids[0]))
                    || (ids.len() == 1 && state.new_artist_albums.as_ref().is_some_and(|(_, a)| a.iter().any(|(id, ..)| *id == ids[0])));
                assert!(known, "unexpected albumIds in command: {ids:?}");
            }
            state.searches.push(json!({"name":input["name"],"status":"completed","body":input}));
            json!({"id":100})
        }
        _ => panic!("unexpected stand-in call {} {target}", request.method),
    }
}

// The production socket listener, the one writer, and real signed-in sessions.
struct TestServer {
    root: PathBuf,
    _lease: Option<socket2::Socket>,
    address: SocketAddr,
    accounts: Option<Arc<Accounts>>,
    shell: Option<std::sync::Weak<Shell>>,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    thread: Option<thread::JoinHandle<()>>,
    child: Option<Child>,
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as u64
}

impl TestServer {
    fn start(name: &str, endpoint: Option<Endpoint>) -> (Self, [OneTimeCode; 3]) {
        Self::start_with_clock(name, endpoint, Arc::new(now))
    }

    fn start_with_clock<const N: usize>(
        name: &str, endpoint: Option<Endpoint>, clock: crate::accounts::session::Clock,
    ) -> (Self, [OneTimeCode; N]) {
        Self::start_on(name, endpoint, clock, "127.0.0.1:0".parse().unwrap())
    }

    fn start_at<const N: usize>(name: &str, address: SocketAddr) -> (Self, [OneTimeCode; N]) {
        Self::start_on(name, None, Arc::new(now), address)
    }

    fn start_on<const N: usize>(
        name: &str, endpoint: Option<Endpoint>, clock: crate::accounts::session::Clock, on: SocketAddr,
    ) -> (Self, [OneTimeCode; N]) {
        let (root, keeper, codes) = fixture(name);
        let accounts = fixture_accounts(keeper, clock, endpoint.map(|endpoint| endpoint.address));
        let id = accounts.backend;
        let server = accounts.clone();
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let (ready, address) = std::sync::mpsc::channel();
        let thread = thread::spawn(move || runtime().block_on(async move {
            let listener = serve::listen(on).unwrap();
            let address = listener.local_addr().unwrap();
            let shell = Shell::backend(address.ip(), &crate::hello(id), server,
                Some(TEST_ORIGIN), crate::settings::DATA_BUDGET_DEFAULT);
            ready.send((address, Arc::downgrade(&shell))).unwrap();
            let serving = tokio::spawn(serve::serve(listener, shell, false));
            let _ = stopped.await;
            serving.abort();
            let _ = serving.await;
        }));
        let (address, shell) = address.recv_timeout(Duration::from_secs(30)).unwrap();
        (Self { root, address, _lease: None, accounts: Some(accounts), shell: Some(shell), stop: Some(stop), thread: Some(thread), child: None }, codes)
    }

    fn start_child(name: &str, endpoint: SocketAddr) -> (Self, [OneTimeCode; 3]) {
        let (root, keeper, codes) = fixture(name);
        keeper.close();
        (Self::launch_saved(root, endpoint), codes)
    }

    fn launch_saved(root: PathBuf, endpoint: SocketAddr) -> Self {
        Self::launch_saved_at(root, endpoint, loopback::child())
    }

    fn launch_saved_at(root: PathBuf, endpoint: SocketAddr, (lease, address): (socket2::Socket, SocketAddr)) -> Self {
        let mut server = Self { root, address, _lease: Some(lease), accounts: None, shell: None, stop: None, thread: None, child: None };
        server.launch(endpoint);
        server
    }

    fn launch(&mut self, lidarr: SocketAddr) {
        self.child = Some(Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "requests::tests::serve_in_a_child_for_the_restart_case"])
            .env("NEXUS_REQUESTS_TEST_DATA", &self.root)
            .env("NEXUS_REQUESTS_TEST_LISTEN", self.address.to_string())
            .env("NEXUS_REQUESTS_TEST_LIDARR", lidarr.to_string())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn().unwrap());
        // One that first brings older data forward takes longer, and any of them on a busy
        // machine. It is waited for as long as it lives.
        let until = Instant::now() + Duration::from_secs(60);
        while Socket::connect(self.address).is_err() {
            assert!(Instant::now() < until, "the loopback fixture did not start");
            assert!(self.child.as_mut().unwrap().try_wait().unwrap().is_none(), "the loopback fixture exited");
            thread::sleep(Duration::from_millis(20));
        }
    }

    fn kill_child(&mut self) {
        if let Some(mut child) = self.child.take() {
            child.kill().unwrap();
            child.wait().unwrap();
        }
    }

    fn socket(&self, path: &str, who: Option<&SignedIn>, headers: &str, length: usize) -> Socket {
        let mut socket = Socket::connect(self.address).unwrap();
        socket.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
        write!(socket, "POST {path} HTTP/1.1\r\nHost: nexus\r\nX-Nexus-Scheme: https\r\nContent-Type: application/json\r\nContent-Length: {length}\r\n").unwrap();
        if let Some(who) = who {
            write!(socket, "Authorization: {}\r\n", who.session.authorization().as_str()).unwrap();
        }
        write!(socket, "{headers}Connection: close\r\n\r\n").unwrap();
        socket
    }

    fn post(&self, path: &str, who: Option<&SignedIn>, headers: &str, body: &[u8]) -> (u16, Vec<u8>) {
        let mut socket = self.socket(path, who, headers, body.len());
        socket.write_all(body).unwrap();
        let answer = read_http(socket);
        for key in [TEST_KEY, REFUSED_KEY] {
            assert!(!answer.1.windows(key.len()).any(|window| window == key.as_bytes()));
        }
        assert!(!answer.1.windows(self.address.to_string().len()).any(|window| window == self.address.to_string().as_bytes()));
        answer
    }

    fn redeem(&self, code: OneTimeCode, device: u8, headers: &str) -> Person {
        let credential = SignInCredential::Code { code, new_password: Password::new(PASSWORD).unwrap() };
        self.sign_in(credential, device, headers)
    }

    fn sign_in(&self, credential: SignInCredential, device: u8, headers: &str) -> Person {
        let body = account::encode(&SignIn {
            credential,
            device_secret: DeviceSecret::from_bytes([device; 32]),
            device_name: Name::new("Requests test").unwrap(),
            device_kind: DeviceKind::Pc,
            app_version: Version::parse("0.41.0").unwrap(),
            speaks: SPEAKS,
            restore: None,
        }).unwrap();
        let (status, body) = self.post(account::SIGN_IN, None, headers, body.bytes());
        match account::read_reply::<SignedIn>(status, &body).unwrap() {
            account::Reply::Done { result, receipt } => Person { signed_in: result, restore: receipt.stamp.restore, headers: headers.to_owned() },
            refusal => panic!("sign-in failed: {refusal:?}"),
        }
    }

    fn admin_app(&self, page: &Person) -> Person {
        self.sign_in(SignInCredential::Password {
            email: page.signed_in.person.email.clone(),
            password: Password::presented(PASSWORD).unwrap(),
        }, 5, "")
    }

    fn grant(&self, who: &Person, headers: &str, action: admin::Action, number: u64) -> admin::Reply<GrantIssued> {
        let request = admin::encode(&admin::RequestGrant {
            head: RequestHead { speaks: SPEAKS, restore: who.restore },
            change: admin::NamedChange { request_id: wire::RequestId::new(number).unwrap(), action },
            password: Password::presented(PASSWORD).unwrap(),
        }).unwrap();
        let (status, body) = self.post(admin::REQUEST_GRANT, Some(&who.signed_in), headers, request.bytes());
        admin::read_reply(status, &body).unwrap()
    }

    fn call(&self, who: &Person, call: Call) -> Answer {
        let body = body(who.restore, call);
        let path = if who.headers.is_empty() { wire::REQUESTS } else { wire::ADMIN_REQUESTS };
        let (status, reply) = self.post(path, Some(&who.signed_in), &who.headers, &body);
        match wire::read_reply(status, &reply).unwrap() {
            account::Reply::Done { result, .. } => result,
            refusal => panic!("requests not answered: {refusal:?}"),
        }
    }

    fn offer(&self, who: &Person) -> wire::OfferName {
        let answer = self.call(who, Call::FindAny { search: Search::new("Glass Orchard").unwrap(), after: None });
        let Answer::FoundAny { albums, next: None } = answer else { panic!("offer search failed") };
        assert_eq!(albums.len(), 1);
        albums[0].album.clone()
    }

    fn done(&self, who: &Person, job: JobId) -> Completed {
        self.outcome(who, job).expect("job failed")
    }

    fn outcome(&self, who: &Person, job: JobId) -> Result<Completed, Refusal> {
        let start = Instant::now();
        loop {
            match self.call(who, Call::After { job }) {
                Answer::Done { result } => return Ok(result),
                Answer::Working => {}
                Answer::Failed { reason } => return Err(reason),
                _ => panic!("unexpected job answer"),
            }
            if start.elapsed() >= Duration::from_secs(8) {
                let db = Connection::open(self.root.join("data/nexus.db")).unwrap();
                let saved = db.query_row("SELECT stage, result FROM requests_jobs WHERE id = ?1",
                    [row_id(job).unwrap()], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Option<String>>(1)?))).unwrap();
                panic!("job did not finish: {saved:?}");
            }
            thread::sleep(Duration::from_millis(40));
        }
    }

    fn apply<T: Serialize, R: admin::ResultBody>(
        &self, who: &Person, headers: &str, path: &str, change: T, number: u64,
        grant: admin::GrantSecret,
    ) -> admin::Reply<R> {
        let request = serde_json::to_vec(&admin::Granted {
            head: RequestHead { speaks: SPEAKS, restore: who.restore },
            request_id: wire::RequestId::new(number).unwrap(),
            grant,
            change,
        }).unwrap();
        let (status, body) = self.post(path, Some(&who.signed_in), headers, &request);
        admin::read_reply(status, &body).unwrap()
    }

    fn lidarr_setting(&self, page: &Person) -> admin::LidarrSetting {
        let body = admin::encode(&admin::GetLidarrSetting {
            head: RequestHead { speaks: SPEAKS, restore: page.restore },
        }).unwrap();
        let (status, response) = self.post(admin::GET_LIDARR_SETTING, Some(&page.signed_in), TEST_PAGE, body.bytes());
        let admin::Reply::Done(setting) = admin::read_reply(status, &response).unwrap() else {
            panic!("the page could not read Lidarr's setting");
        };
        setting
    }

    fn configure(&self, page: &Person) -> admin::LidarrKeyCheck {
        let admin::Reply::Done(issued) =
            self.grant(page, TEST_PAGE, admin::Action::SetLidarr(key_change(TEST_KEY)), 100)
        else {
            panic!("the admin page could not get a Lidarr grant");
        };
        let admin::Reply::Done(saved) = self.apply::<_, admin::LidarrKeySaved>(page, TEST_PAGE, admin::SET_LIDARR,
            key_change(TEST_KEY), 100, issued.grant) else {
            panic!("the Lidarr key could not be saved");
        };
        saved.check
    }

    fn set_switch(&self, page: &Person, person: &Person, enabled: bool) {
        let change = || admin::RequestsEnabled { account: person.signed_in.person.id, enabled };
        let admin::Reply::Done(issued) =
            self.grant(page, TEST_PAGE, admin::Action::SetRequestsEnabled(change()), 101)
        else {
            panic!("the admin page could not get a request-switch grant");
        };
        assert!(matches!(self.apply::<_, admin::Applied>(page, TEST_PAGE, admin::SET_REQUESTS_ENABLED,
            change(), 101, issued.grant), admin::Reply::Done(_)));
    }

}

impl Drop for TestServer {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(thread) = self.thread.take() {
            thread.join().unwrap();
        }
        self.kill_child();
        drop(self.accounts.take());
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn key_change(key: &str) -> admin::LidarrKeyChange {
    admin::LidarrKeyChange { key: admin::LidarrKey::new(key).unwrap() }
}

struct Person {
    signed_in: SignedIn,
    restore: u64,
    headers: String,
}

fn read_http(socket: Socket) -> (u16, Vec<u8>) {
    let mut stream = BufReader::new(socket);
    let reply = probe::read_head(&mut stream).unwrap().unwrap();
    let mut body = Vec::new();
    probe::body(&reply, stream).unwrap().read_to_end(&mut body).unwrap();
    (reply.status, body)
}

fn body(restore: u64, call: Call) -> Vec<u8> {
    wire::write_call(&wire::Message { head: RequestHead { speaks: SPEAKS, restore }, call }).unwrap().bytes().to_vec()
}

fn begin(number: u64, change: Change) -> Call {
    Call::Begin { request_id: wire::RequestId::new(number).unwrap(), change }
}

fn begun(answer: Answer) -> JobId {
    match answer {
        Answer::Begun { job } => job,
        Answer::Refused { reason } => panic!("begin refused: {reason:?}"),
        _ => panic!("unexpected begin answer"),
    }
}

fn cancelled() -> Change {
    Change::Cancel { album: LidarrNumber::new(9).unwrap(), release: MusicBrainzId::new(ALBUM).unwrap() }
}

#[test]
fn authenticated_loopback_requests_keep_order_and_ownership_and_survive_the_client_leaving() {
    let lidarr = MockLidarr::start();
    let (server, [admin_code, first_code, other_code]) = TestServer::start("walk", Some(endpoint(lidarr.address)));
    let admin = server.redeem(admin_code, 1, TEST_PAGE);
    server.configure(&admin);
    assert_eq!(lidarr.take_calls(), ["GET system/status"]);
    let first = server.redeem(first_code, 2, "");
    let other = server.redeem(other_code, 3, "");

    let unknown = account::Session::from_bytes([17; 32]);
    let forged = format!("Authorization: {}\r\n", unknown.authorization().as_str());
    for headers in ["", forged.as_str()] {
        let unauthenticated = server.socket(wire::REQUESTS, None, headers, 4096);
        let (status, body) = read_http(unauthenticated);
        assert_eq!(status, 401, "the listener waited for a stranger's body");
        assert!(matches!(wire::read_reply(status, &body).unwrap(),
            account::Reply::Refused(account::Refusal::NotSignedIn(NotSignedIn::SessionEnded))));
    }
    assert!(lidarr.take_calls().is_empty());

    let offer = server.offer(&first);
    let change = Change::Request { offer };
    let job = begun(server.call(&first, begin(1, change.clone())));
    assert_eq!(begun(server.call(&first, begin(1, change.clone()))), job);
    assert!(matches!(server.call(&first, begin(1, cancelled())), Answer::Refused { reason: Refusal::Malformed }));
    assert!(matches!(server.call(&other, Call::After { job }), Answer::Refused { reason: Refusal::JobNotFound }));

    // The connection that received Begun is closed. The work and its poll
    // receipt belong to the server and finish without that connection.
    assert_eq!(server.done(&first, job), Completed::Requested { placed: true });
    assert_eq!(begun(server.call(&first, begin(1, change.clone()))), job);
    let mut calls = lidarr.take_calls();
    // The two looks after the marking are made together: either may arrive first.
    calls[6..8].sort();
    assert_eq!(calls, [
        "GET album/lookup?term=Glass%20Orchard",
        "GET artist",
        "GET album?artistId=5",
        "GET command",
        "GET artist/5",
        "PUT album/monitor",
        "GET album/9",
        "GET artist/5",
        "POST command",
    ]);

    assert!(matches!(server.call(&first, Call::Pending { after: None }),
        Answer::Pending { albums, .. } if albums.len() == 1 && albums[0].removable && albums[0].progress == Some(73)));
    assert!(matches!(server.call(&other, Call::Pending { after: None }), Answer::Pending { albums, .. } if albums.is_empty()));

    lock(&lidarr.state).arrived = true;
    assert!(matches!(server.call(&first, Call::Pending { after: None }), Answer::Pending { albums, .. } if albums.is_empty()));
    let same_account = server.sign_in(SignInCredential::Password {
        email: first.signed_in.person.email.clone(),
        password: Password::presented(PASSWORD).unwrap(),
    }, 4, "");
    assert!(matches!(server.call(&same_account, Call::AskedHistory { after: None }),
        Answer::AskedHistory { rows, next: None } if rows.len() == 1 && rows[0].release.as_str() == ALBUM));
    assert!(matches!(server.call(&other, Call::AskedHistory { after: None }),
        Answer::AskedHistory { rows, next: None } if rows.is_empty()));
    lock(&lidarr.state).arrived = false;

    assert!(matches!(server.call(&other, begin(1, cancelled())), Answer::Refused { reason: Refusal::AskedByOthers }));
    let stale = Change::Cancel { album: LidarrNumber::new(10).unwrap(), release: MusicBrainzId::new(ALBUM).unwrap() };
    let stale = begun(server.call(&first, begin(4, stale)));
    assert_eq!(server.outcome(&first, stale), Err(Refusal::NoLongerListed));

    lock(&lidarr.state).ambiguous_pending_number = true;
    let ambiguous = begun(server.call(&first, begin(5, cancelled())));
    assert_eq!(server.outcome(&first, ambiguous), Err(Refusal::NoLongerListed));
    lock(&lidarr.state).ambiguous_pending_number = false;
    assert!(lock(&lidarr.state).monitored);
    assert!(!lidarr.take_calls().iter().any(|call| call.starts_with("PUT ")));

    server.offer(&other);
    let coowned = begun(server.call(&other, begin(2, change)));
    assert_eq!(server.done(&other, coowned), Completed::Requested { placed: false });
    let read = wire::write_attribution(&wire::AttributionRead {
        head: RequestHead { speaks: SPEAKS, restore: admin.restore }, after: None,
    }).unwrap();
    let (code, reply) = server.post(wire::ADMIN_ATTRIBUTION, Some(&admin.signed_in), TEST_PAGE, read.bytes());
    let admin::Reply::Done(page) = wire::read_attribution_reply(code, &reply).unwrap() else {
        panic!("the admin page could not read attribution");
    };
    let accounts: HashSet<_> = page.rows.into_iter().map(|row| (row.account, row.asked.release)).collect();
    let release = MusicBrainzId::new(ALBUM).unwrap();
    assert_eq!(accounts, HashSet::from([
        (first.signed_in.person.id, release.clone()), (other.signed_in.person.id, release),
    ]));
    assert_eq!(server.post(wire::ADMIN_ATTRIBUTION, Some(&first.signed_in), TEST_PAGE, read.bytes()).0, 403);
    assert!(matches!(server.call(&first, begin(2, cancelled())), Answer::Refused { reason: Refusal::AskedByOthers }));
    let admin_app = server.admin_app(&admin);
    assert!(matches!(server.call(&admin_app, begin(1, cancelled())),
        Answer::Refused { reason: Refusal::AskedByOthers }));
    let cancel = begun(server.call(&admin, begin(1, cancelled())));
    assert_eq!(server.done(&admin, cancel), Completed::Cancelled);
    assert!(matches!(server.call(&first, Call::Pending { after: None }), Answer::Pending { albums, .. } if albums.is_empty()));
    assert!(!lidarr.take_calls().iter().any(|line| line == "POST command"));

    server.set_switch(&admin, &first, false);
    assert!(matches!(server.call(&first, Call::Pending { after: None }), Answer::Refused { reason: Refusal::SwitchedOff }));
    assert!(matches!(server.call(&first, begin(3, cancelled())), Answer::Refused { reason: Refusal::SwitchedOff }));
    assert!(matches!(server.call(&first, Call::After { job }), Answer::Refused { reason: Refusal::SwitchedOff }));
}

#[test]
fn a_finished_job_releases_its_worker_before_reporting_completion() {
    let (root, mut keeper, _) = fixture::<3>("completed-worker");
    let rooms = Arc::new(Mutex::new(Rooms::default()));
    let actor = Actor {
        account: AccountId::new(1).unwrap(),
        session: SessionId::new(1).unwrap(),
        admin_page: false,
        restore: keeper.restore(),
        now: now(),
    };
    let change = cancelled();
    let plan = Plan::resolve(&change, &Books::default(), actor, [0; 32], 0).unwrap();
    let job = enqueue(
        &mut keeper, actor, wire::RequestId::new(1).unwrap(), &change, &encode(&change).unwrap(), &plan,
    ).unwrap();
    let row = row_id(job).unwrap();
    let reservation = JobReservation::take(rooms.clone(), row, actor.account.get(), false).unwrap();
    let place = Place::take_upstream(rooms.clone(), actor.account.get(), Some(row)).unwrap();
    finish_job(&mut keeper, actor.now, row, &JobResult::Done(Completed::Cancelled), &[], None).unwrap();
    assert!(matches!(after_job(keeper.data().connection(), actor, job, &rooms), Ok(Answer::Working)));
    drop(place);
    drop(reservation);
    assert!(matches!(after_job(keeper.data().connection(), actor, job, &rooms),
        Ok(Answer::Done { result: Completed::Cancelled })));
    keeper.close();
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_member_can_complete_the_full_walk_using_the_page_configured_key() {
    let lidarr = MockLidarr::start();
    let (server, [admin, member, other]) = TestServer::start("member-walk", Some(endpoint(lidarr.address)));
    server.configure(&server.redeem(admin, 1, TEST_PAGE));
    let member = server.redeem(member, 2, "");
    let other = server.redeem(other, 3, "");
    let offer = server.offer(&member);
    let job = begun(server.call(&member, begin(1, Change::Request { offer })));
    assert_eq!(server.done(&member, job), Completed::Requested { placed: true });
    let Answer::Pending { albums, .. } = server.call(&member, Call::Pending { after: None }) else {
        panic!("the member could not read pending requests");
    };
    assert_eq!(albums.len(), 1);
    assert_eq!(albums[0].progress, Some(73));
    assert!(albums[0].removable);
    assert!(matches!(server.call(&other, Call::Pending { after: None }),
        Answer::Pending { albums, .. } if albums.is_empty()));
    assert!(matches!(server.call(&member, Call::AskedHistory { after: None }),
        Answer::AskedHistory { rows, next: None } if rows.len() == 1 && rows[0].release.as_str() == ALBUM));
    assert!(matches!(server.call(&other, Call::AskedHistory { after: None }),
        Answer::AskedHistory { rows, next: None } if rows.is_empty()));
    assert!(matches!(server.call(&other, begin(1, cancelled())),
        Answer::Refused { reason: Refusal::AskedByOthers }));
    let target = &albums[0];
    let removal = Change::Cancel { album: target.id, release: target.album.clone() };
    let job = begun(server.call(&member, begin(2, removal)));
    assert_eq!(server.done(&member, job), Completed::Cancelled);
    assert!(matches!(server.call(&member, Call::Pending { after: None }),
        Answer::Pending { albums, .. } if albums.is_empty()));
}

#[test]
fn a_request_works_after_upgrading_the_deployed_form() {
    let lidarr = MockLidarr::start();
    let (root, mut keeper, [admin, member, _]) = fixture::<3>("deployed-form");
    let binding = binding(&endpoint(lidarr.address));
    keeper.write_data(now(), |tx| {
        tx.execute(
            "INSERT INTO requests_owners (binding, account, release, asked_ms)
             SELECT ?1, number, ?2, 1 FROM accounts WHERE email = 'person1@example.org'",
            params![binding.as_slice(), ALBUM],
        ).map(|count| ((), count != 0))
    }).unwrap();
    keeper.close();

    let db = Connection::open(root.join("data/nexus.db")).unwrap();
    db.execute_batch(include_str!("../../tests/fixtures/remove-form-11-test-schema.sql")).unwrap();
    db.execute_batch(include_str!("../../tests/fixtures/remove-form-10-test-schema.sql")).unwrap();
    db.execute_batch(include_str!("../../tests/fixtures/remove-form-9-test-schema.sql")).unwrap();
    db.execute_batch(include_str!("../../tests/fixtures/remove-form-8-test-schema.sql")).unwrap();
    db.execute_batch(include_str!("../../tests/fixtures/remove-form-6-test-columns.sql")).unwrap();
    db.execute_batch(include_str!("../../tests/fixtures/remove-form-5-test-tables.sql")).unwrap();
    db.execute_batch("ALTER TABLE meta DROP COLUMN lidarr_checked_seal;
        DROP INDEX listening_by_time;
        DROP TRIGGER requests_owners_placed_stays;
        ALTER TABLE requests_owners DROP COLUMN placed;
        ALTER TABLE requests_owners DROP COLUMN metadata;
        PRAGMA user_version = 1; PRAGMA journal_mode = DELETE;").unwrap();
    let deployed = Connection::open_in_memory().unwrap();
    deployed.execute_batch(include_str!("../../tests/fixtures/form-1-4097756.sql")).unwrap();
    let old_rows = |db: &Connection| {
        db.prepare("SELECT name, type FROM pragma_table_info('requests_owners') ORDER BY cid").unwrap()
            .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))).unwrap()
            .map(Result::unwrap).collect::<Vec<_>>()
    };
    assert_eq!(old_rows(&db), old_rows(&deployed));
    drop(db);

    let server = TestServer::launch_saved(root, lidarr.address);
    let page = server.redeem(admin, 1, TEST_PAGE);
    server.configure(&page);
    let member = server.redeem(member, 2, "");
    let db = Connection::open(server.root.join("data/nexus.db")).unwrap();
    let stored: (Vec<u8>, bool) = db.query_row("SELECT metadata, placed FROM requests_owners",
        [], |row| Ok((row.get(0)?, row.get(1)?))).unwrap();
    assert_eq!(stored, (Vec::new(), false));
    assert!(matches!(server.call(&member, Call::AskedHistory { after: None }),
        Answer::AskedHistory { rows, .. } if rows.is_empty()));

    let offer = server.offer(&member);
    let job = begun(server.call(&member, begin(1, Change::Request { offer })));
    assert_eq!(server.done(&member, job), Completed::Requested { placed: true });
    assert!(matches!(server.call(&member, Call::AskedHistory { after: None }),
        Answer::AskedHistory { rows, .. } if rows.len() == 1 && rows[0].release.as_str() == ALBUM));
    let job = begun(server.call(&member, begin(2, cancelled())));
    assert_eq!(server.done(&member, job), Completed::Cancelled);
    let form: i64 = db.query_row("PRAGMA user_version", [], |row| row.get(0)).unwrap();
    assert_eq!(form, crate::store::data::FORM);
}

#[test]
fn asking_for_an_already_monitored_album_does_not_grant_removal() {
    let lidarr = MockLidarr::start();
    lock(&lidarr.state).monitored = true;
    let (server, [admin, member, _]) = TestServer::start("existing-album", Some(endpoint(lidarr.address)));
    let admin = server.redeem(admin, 1, TEST_PAGE);
    server.configure(&admin);
    let member = server.redeem(member, 2, "");
    let offer = server.offer(&member);
    let job = begun(server.call(&member, begin(1, Change::Request { offer })));
    assert_eq!(server.done(&member, job), Completed::Requested { placed: false });
    assert!(matches!(server.call(&member, Call::AskedHistory { after: None }),
        Answer::AskedHistory { rows, .. } if rows.len() == 1 && rows[0].release.as_str() == ALBUM));
    assert!(matches!(server.call(&member, Call::Pending { after: None }),
        Answer::Pending { albums, .. } if albums.len() == 1 && !albums[0].removable));
    lidarr.take_calls();
    assert!(matches!(server.call(&member, begin(2, cancelled())),
        Answer::Refused { reason: Refusal::NotAllowed }));
    assert!(lock(&lidarr.state).monitored);
    assert!(!lidarr.take_calls().iter().any(|call| call.starts_with("PUT ") || call.starts_with("POST ")));
    let admin_app = server.admin_app(&admin);
    assert!(matches!(server.call(&admin_app, begin(1, cancelled())),
        Answer::Refused { reason: Refusal::AskedByOthers }));
    let job = begun(server.call(&admin, begin(1, cancelled())));
    assert_eq!(server.done(&admin, job), Completed::Cancelled);
}

#[test]
fn the_page_can_switch_off_every_requests_call_for_a_signed_in_member() {
    let lidarr = MockLidarr::start();
    let (server, [admin, member, _]) = TestServer::start("switch", Some(endpoint(lidarr.address)));
    let admin = server.redeem(admin, 1, TEST_PAGE);
    server.configure(&admin);
    assert_eq!(lidarr.take_calls(), ["GET system/status"]);
    let member = server.redeem(member, 2, "");
    server.set_switch(&admin, &member, false);

    let job = job_id(1).unwrap();
    for call in [
        Call::Status,
        find_artist_call(),
        Call::Pending { after: None },
        Call::AskedHistory { after: None },
        Call::After { job },
        Call::BatchLines { job, after: None },
        Call::ResolveBatchLine { job, index: 0, release: None },
        begin(1, cancelled()),
    ] {
        assert!(matches!(server.call(&member, call), Answer::Refused { reason: Refusal::SwitchedOff }));
    }
    assert!(lidarr.take_calls().is_empty());
}

#[test]
fn without_a_container_address_neither_the_page_nor_the_app_can_enable_requests() {
    let (server, [admin, member, _]) = TestServer::start("no-lidarr", None);
    let page = server.redeem(admin, 1, TEST_PAGE);
    let app = server.redeem(member, 2, "");
    for call in [find_artist_call(), Call::AskedHistory { after: None }, begin(1, cancelled())] {
        assert!(matches!(server.call(&app, call), Answer::Refused { reason: Refusal::LidarrNotSetUp }));
    }
    let body = admin::encode(&admin::GetLidarrSetting {
        head: RequestHead { speaks: SPEAKS, restore: page.restore },
    }).unwrap();
    let (status, reply) = server.post(admin::GET_LIDARR_SETTING, Some(&page.signed_in), TEST_PAGE, body.bytes());
    assert!(matches!(admin::read_reply::<admin::LidarrSetting>(status, &reply).unwrap(),
        admin::Reply::Done(admin::LidarrSetting { address: None, configured: false, checked: false })));
    assert!(matches!(server.grant(&page, TEST_PAGE, admin::Action::SetLidarr(key_change(TEST_KEY)), 1),
        admin::Reply::Refused(_)));
}

#[test]
fn only_the_admin_page_can_configure_a_key_for_the_read_only_address() {
    let lidarr = MockLidarr::start();
    let (server, [admin_code, member_code, _]) = TestServer::start("page", Some(endpoint(lidarr.address)));
    let page = server.redeem(admin_code, 1, TEST_PAGE);
    let app = server.redeem(member_code, 2, "");
    let app_admin = server.sign_in(SignInCredential::Password {
        email: page.signed_in.person.email.clone(),
        password: Password::presented(PASSWORD).unwrap(),
    }, 4, "");
    let head = RequestHead { speaks: SPEAKS, restore: page.restore };
    let body = admin::encode(&admin::GetLidarrSetting { head }).unwrap();
    let setting = || {
        let (status, reply) = server.post(admin::GET_LIDARR_SETTING, Some(&page.signed_in), TEST_PAGE, body.bytes());
        let admin::Reply::Done(setting) = admin::read_reply::<admin::LidarrSetting>(status, &reply).unwrap()
        else {
            panic!("the admin page could not read the configured address");
        };
        assert_eq!(setting.address, Some(endpoint(lidarr.address).address));
        setting.configured
    };
    assert!(!setting());
    assert!(matches!(server.call(&app, Call::Pending { after: None }),
        Answer::Refused { reason: Refusal::LidarrNotSetUp }));

    for (who, headers) in [(&page.signed_in, ""), (&app.signed_in, TEST_PAGE), (&app_admin.signed_in, TEST_PAGE)] {
        assert_eq!(server.post(admin::GET_LIDARR_SETTING, Some(who), headers, body.bytes()).0, 403);
    }
    let unrelated = "a-replacement-key";
    assert!(matches!(server.grant(&app_admin, TEST_PAGE, admin::Action::SetLidarr(key_change(TEST_KEY)), 20),
        admin::Reply::Refused(admin::Refusal::NotAllowed(admin::Denial::Denied))));
    let admin::Reply::Done(issued) =
        server.grant(&page, TEST_PAGE, admin::Action::SetLidarr(key_change(TEST_KEY)), 20)
    else {
        panic!("the page could not request a matching grant");
    };
    let grant = || admin::GrantSecret::from_bytes(*issued.grant.expose_bytes());
    assert!(matches!(server.apply::<_, admin::LidarrKeySaved>(&app_admin, TEST_PAGE, admin::SET_LIDARR,
        key_change(TEST_KEY), 20, grant()), admin::Reply::Refused(_)));
    assert!(matches!(server.apply::<_, admin::LidarrKeySaved>(&page, TEST_PAGE, admin::SET_LIDARR,
        key_change(unrelated), 20, grant()), admin::Reply::Refused(_)));
    assert!(matches!(server.apply::<_, admin::LidarrKeySaved>(&page, TEST_PAGE, admin::SET_LIDARR,
        key_change(TEST_KEY), 21, grant()), admin::Reply::Refused(_)));
    assert!(!setting());
    lidarr.hold_response(Some(("GET", "/api/v1/system/status")));
    thread::scope(|scope| {
        let probe = scope.spawn(|| server.apply::<_, admin::LidarrKeySaved>(&page, TEST_PAGE, admin::SET_LIDARR,
            key_change(TEST_KEY), 20, grant()));
        lidarr.wait_for_call("GET system/status");
        let while_waiting = server.call(&app, Call::AskedHistory { after: None });
        lidarr.hold_response(None);
        assert!(matches!(while_waiting, Answer::Refused { reason: Refusal::LidarrNotSetUp }));
        assert_eq!(probe.join().unwrap(), admin::Reply::Done(admin::LidarrKeySaved { check: admin::LidarrKeyCheck::Works }));
    });
    assert!(setting());
    assert!(matches!(server.apply::<_, admin::LidarrKeySaved>(&page, TEST_PAGE, admin::SET_LIDARR,
        key_change(TEST_KEY), 20, grant()), admin::Reply::Refused(_)));

    let toggle = || admin::Action::SetRequestsEnabled(admin::RequestsEnabled {
        account: app.signed_in.person.id,
        enabled: false,
    });
    assert!(matches!(server.grant(&app_admin, TEST_PAGE, toggle(), 21),
        admin::Reply::Refused(admin::Refusal::NotAllowed(admin::Denial::Denied))));
    assert!(matches!(server.grant(&page, TEST_PAGE, toggle(), 21), admin::Reply::Done(_)));
    assert_eq!(lidarr.take_calls(), ["GET system/status"]);
}

#[test]
fn a_refused_key_spends_the_grant_and_leaves_the_working_key_untouched() {
    let lidarr = MockLidarr::start();
    let (server, [admin, member, _]) = TestServer::start("refused-key", Some(endpoint(lidarr.address)));
    let page = server.redeem(admin, 1, TEST_PAGE);
    assert_eq!(server.configure(&page), admin::LidarrKeyCheck::Works);
    assert_eq!(lidarr.take_calls(), ["GET system/status"]);
    let checked = server.lidarr_setting(&page);
    assert!(checked.configured && checked.checked);

    let admin::Reply::Done(issued) =
        server.grant(&page, TEST_PAGE, admin::Action::SetLidarr(key_change(REFUSED_KEY)), 102)
    else { panic!("the page could not get a Lidarr grant") };
    let submit = || server.apply::<_, admin::LidarrKeySaved>(&page, TEST_PAGE, admin::SET_LIDARR,
        key_change(REFUSED_KEY), 102, admin::GrantSecret::from_bytes(*issued.grant.expose_bytes()));
    assert_eq!(submit(), admin::Reply::Refused(admin::Refusal::NotAllowed(admin::Denial::LidarrLoginRefused)));
    assert_eq!(submit(), admin::Reply::Refused(admin::Refusal::NotAllowed(admin::Denial::GrantRequired)));
    assert_eq!(lidarr.take_calls(), ["GET system/status"]);
    assert_eq!(server.lidarr_setting(&page), checked);
    let member = server.redeem(member, 2, "");
    assert!(matches!(server.call(&member, Call::Status), Answer::Status { lidarr: Availability::Ready }));
}

#[test]
fn an_unreachable_key_check_saves_the_key_as_unchecked_and_spends_the_grant() {
    let lidarr = MockLidarr::start();
    lock(&lidarr.state).status_down = true;
    let (server, [admin, member, _]) = TestServer::start("unchecked-key", Some(endpoint(lidarr.address)));
    let page = server.redeem(admin, 1, TEST_PAGE);
    let admin::Reply::Done(issued) =
        server.grant(&page, TEST_PAGE, admin::Action::SetLidarr(key_change(TEST_KEY)), 102)
    else { panic!("the page could not get a Lidarr grant") };
    let submit = || server.apply::<_, admin::LidarrKeySaved>(&page, TEST_PAGE, admin::SET_LIDARR,
        key_change(TEST_KEY), 102, admin::GrantSecret::from_bytes(*issued.grant.expose_bytes()));
    assert_eq!(submit(), admin::Reply::Done(admin::LidarrKeySaved { check: admin::LidarrKeyCheck::Unreachable }));
    assert_eq!(submit(), admin::Reply::Refused(admin::Refusal::NotAllowed(admin::Denial::GrantRequired)));
    assert_eq!(lidarr.take_calls(), ["GET system/status"]);

    lock(&lidarr.state).status_down = false;
    let member = server.redeem(member, 2, "");
    for _ in 0..10 {
        assert!(matches!(server.call(&member, Call::Status), Answer::Status { lidarr: Availability::Unavailable }));
    }
    assert!(lidarr.take_calls().is_empty(), "status calls use the existing observation, even after upstream returns");
}

#[test]
fn upstream_display_names_are_clean_in_offers_storage_and_attribution() {
    let lidarr = MockLidarr::start();
    lock(&lidarr.state).dirty_names = true;
    let (server, [admin, member, _]) = TestServer::start("clean-requests", Some(endpoint(lidarr.address)));
    let page = server.redeem(admin, 1, TEST_PAGE);
    assert_eq!(server.configure(&page), admin::LidarrKeyCheck::Works);
    let member = server.redeem(member, 2, "");

    let Answer::FoundAny { albums, .. } = server.call(&member, Call::FindAny {
        search: Search::new("Glass Orchard").unwrap(), after: None,
    }) else { panic!("expected the cleaned offer") };
    let [album] = albums.as_slice() else { panic!("expected one offer") };
    assert_eq!(album.title, "שיר לשלום");
    assert_eq!(album.artist, "فرقة الوادي");
    let job = begun(server.call(&member, begin(1, Change::Request { offer: album.album.clone() })));
    assert_eq!(server.done(&member, job), Completed::Requested { placed: true });

    let db = Connection::open(server.root.join("data/nexus.db")).unwrap();
    let metadata: Vec<u8> = db.query_row(
        "SELECT metadata FROM requests_owners WHERE release = ?1",
        [ALBUM], |row| row.get(0),
    ).unwrap();
    let kept: AskedRelease = serde_json::from_slice(&metadata).unwrap();
    assert_eq!(kept.title, album.title);
    assert_eq!(kept.artist, album.artist);
    let Answer::AskedHistory { rows, .. } = server.call(&member, Call::AskedHistory { after: None })
        else { panic!("expected asked history") };
    assert_eq!(rows, [kept.clone()]);

    let read = wire::write_attribution(&wire::AttributionRead {
        head: RequestHead { speaks: SPEAKS, restore: page.restore }, after: None,
    }).unwrap();
    let (status, reply) = server.post(wire::ADMIN_ATTRIBUTION, Some(&page.signed_in), TEST_PAGE, read.bytes());
    let admin::Reply::Done(found) = wire::read_attribution_reply(status, &reply).unwrap() else {
        panic!("expected request attribution");
    };
    let [row] = found.rows.as_slice() else { panic!("expected one attributed request") };
    assert_eq!(row.asked, kept);
}

#[test]
fn lidarr_check_status_survives_restart_and_updates_when_the_same_key_is_checked() {
    let lidarr = MockLidarr::start();
    lock(&lidarr.state).status_down = true;
    let (mut server, [admin, _, _]) = TestServer::start_child("durable-key-check", lidarr.address);
    let first = server.redeem(admin, 1, TEST_PAGE);
    assert_eq!(server.configure(&first), admin::LidarrKeyCheck::Unreachable);
    let unchecked = admin::LidarrSetting {
        address: Some(endpoint(lidarr.address).address), configured: true, checked: false,
    };
    assert_eq!(server.lidarr_setting(&first), unchecked);

    server.kill_child();
    server.launch(lidarr.address);
    let second = server.sign_in(SignInCredential::Password {
        email: first.signed_in.person.email.clone(),
        password: Password::presented(PASSWORD).unwrap(),
    }, 2, TEST_PAGE);
    assert_eq!(server.lidarr_setting(&second), unchecked);
    assert_eq!(lidarr.take_calls(), ["GET system/status", "GET system/status"]);

    lock(&lidarr.state).status_down = false;
    assert_eq!(server.configure(&second), admin::LidarrKeyCheck::Works);
    let checked = admin::LidarrSetting { checked: true, ..unchecked };
    assert_eq!(server.lidarr_setting(&first), checked);
    assert_eq!(server.lidarr_setting(&second), checked);
    server.kill_child();
    server.launch(lidarr.address);
    assert_eq!(server.lidarr_setting(&second), checked);
    assert_eq!(lidarr.take_calls(), ["GET system/status", "GET system/status"]);
}

/// While a server is down for its restart, another test's server may be given the port it had.
/// All of them know the same made-up people, so that one answered the sign-in in its place:
/// "wrong login", as nobody had used a code there yet.
#[test]
fn a_server_started_again_is_reached_though_another_one_was_given_its_port() {
    let lidarr = MockLidarr::start();
    // The other one's address is kept for it from the beginning: bound and not listening, so
    // that no test running beside this one is given it, while a bind that names it still gets
    // it. A number somebody has there already is not taken.
    let (at, there, _kept) = (0..100).find_map(|_| {
        let at = loopback::child();
        let there = SocketAddr::from(([127, 0, 0, 1], at.1.port()));
        let kept = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::STREAM, None).unwrap();
        kept.set_reuse_address(true).unwrap();
        kept.bind(&there.into()).ok().map(|()| (at, there, kept))
    }).expect("a port that nobody has on 127.0.0.1");
    let (root, keeper, [admin, _, _]) = fixture("port-taken");
    keeper.close();
    let mut server = TestServer::launch_saved_at(root, lidarr.address, at);
    let first = server.redeem(admin, 1, TEST_PAGE);
    server.kill_child();

    let (other, _codes) = TestServer::start_at::<3>("port-taken-by", there);
    server.launch(lidarr.address);
    server.sign_in(SignInCredential::Password {
        email: first.signed_in.person.email.clone(),
        password: Password::presented(PASSWORD).unwrap(),
    }, 2, TEST_PAGE);
    drop(other);
}

#[test]
fn an_unreadable_saved_key_disables_requests_until_replaced() {
    use crate::store::apart::{self, Reading};
    use wire::{AppRoute, RequestError};

    let lidarr = MockLidarr::start();
    let (mut server, [admin, member, _]) = TestServer::start_child("unreadable-lidarr-key", lidarr.address);
    let page = server.redeem(admin, 1, TEST_PAGE);
    let member = server.redeem(member, 2, "");
    assert_eq!(server.configure(&page), admin::LidarrKeyCheck::Works);
    assert!(server.lidarr_setting(&page).checked);
    assert!(matches!(server.call(&member, Call::Status), Answer::Status { lidarr: Availability::Ready }));
    lidarr.take_calls();

    server.kill_child();
    let state = server.root.join("state");
    let Reading::Found(mut store) = apart::read(&state) else { panic!("missing saved state") };
    let mut sealed = store.lidarr.sealed.clone().unwrap();
    sealed[0] ^= 1;
    for unreadable in [sealed, vec![0]] {
        store.lidarr.sealed = Some(unreadable);
        apart::write(&state, &store).unwrap();
        server.launch(lidarr.address);

        let Answer::Refused { reason } = server.call(&member, Call::Status) else {
            panic!("expected a refusal for the saved key")
        };
        assert_eq!(reason, Refusal::LidarrNotSetUp);
        assert_eq!(wire::app_route(&Err(RequestError::Refused(reason))), AppRoute::Disabled);
        assert_eq!(server.lidarr_setting(&page), admin::LidarrSetting {
            address: Some(endpoint(lidarr.address).address), configured: true, checked: false,
        });
        assert!(lidarr.take_calls().is_empty());
        server.kill_child();
    }

    server.launch(lidarr.address);
    assert_eq!(server.configure(&page), admin::LidarrKeyCheck::Works);
    assert!(server.lidarr_setting(&page).checked);
    assert!(matches!(server.call(&member, Call::Status), Answer::Status { lidarr: Availability::Ready }));
}

#[test]
fn passive_reads_do_not_renew_the_admin_page_session() {
    let minute = 60_000;
    for (path, passive) in [admin::GET_NAVIDROME, admin::GET_LIDARR_SETTING, wire::ADMIN_ATTRIBUTION]
        .into_iter().flat_map(|path| [(path, true), (path, false)])
    {
        let offset = Arc::new(AtomicU64::new(0));
        let clock = {
            let offset = offset.clone();
            Arc::new(move || now() + offset.load(Ordering::Relaxed))
        };
        let name = path.rsplit('/').next().unwrap();
        let (server, [code, _, _]) = TestServer::start_with_clock(&format!("passive-{name}-{passive}"), None, clock);
        let page = server.redeem(code, 1, TEST_PAGE);
        let body = serde_json::to_vec(&serde_json::json!({
            "head": { "speaks": [1, 1], "restore": page.restore },
            "after": null,
        })).unwrap();
        let headers = format!("{TEST_PAGE}X-Nexus-Passive: 1\r\n");
        offset.store(20 * minute, Ordering::Relaxed);
        let first = server.post(path, Some(&page.signed_in), if passive { &headers } else { TEST_PAGE }, &body);
        assert_eq!(first.0, 200, "{path}: a live page can read");
        offset.store(45 * minute, Ordering::Relaxed);
        let after = server.post(path, Some(&page.signed_in), &headers, &body);
        assert_eq!(after.0, if passive { 401 } else { 200 }, "{path}: passive={passive}");
    }
}

#[test]
fn attribution_marks_the_exact_release_arrived_only_after_positive_lidarr_evidence() {
    let lidarr = MockLidarr::start();
    let (server, [admin, member, _]) = TestServer::start("attribution-arrival", Some(endpoint(lidarr.address)));
    let page = server.redeem(admin, 1, TEST_PAGE);
    assert_eq!(server.configure(&page), admin::LidarrKeyCheck::Works);
    let member = server.redeem(member, 2, "");
    let offer = server.offer(&member);
    let job = begun(server.call(&member, begin(1, Change::Request { offer })));
    assert_eq!(server.done(&member, job), Completed::Requested { placed: true });

    let read = wire::write_attribution(&wire::AttributionRead {
        head: RequestHead { speaks: SPEAKS, restore: page.restore }, after: None,
    }).unwrap();
    let check = |arrived| {
        let (status, body) = server.post(wire::ADMIN_ATTRIBUTION, Some(&page.signed_in), TEST_PAGE, read.bytes());
        let admin::Reply::Done(found) = wire::read_attribution_reply(status, &body).unwrap() else {
            panic!("the admin page could not read attribution");
        };
        assert_eq!(found.rows.len(), 1);
        let row = &found.rows[0];
        assert_eq!(row.account, member.signed_in.person.id);
        assert_eq!(row.asked.release.as_str(), ALBUM);
        assert_eq!(row.arrived, arrived);
        let wire: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(wire["done"]["rows"][0].get("arrived"), arrived.map(Value::Bool).as_ref());
    };
    check(None);
    {
        let mut state = lock(&lidarr.state);
        state.arrived = true;
        state.mismatched_arrival_artist = true;
    }
    check(None);
    lock(&lidarr.state).mismatched_arrival_artist = false;
    check(Some(true));
}

fn fixture<const N: usize>(name: &str) -> (PathBuf, Keeper, [OneTimeCode; N]) {
        let root = std::env::temp_dir().join(format!("nexus-requests-{name}-{}", std::process::id()));
        std::fs::create_dir_all(root.join("state")).unwrap();
        std::fs::create_dir_all(root.join("data")).unwrap();
        let now = now();
        let (mut keeper, _) = Keeper::open(&root.join("state"), &root.join("data"), now).unwrap();
        let key = CodeKey::of(&keeper);
        let codes = std::array::from_fn(|index| {
            let (code, print) = make_code(&key).unwrap();
            keeper.make_account(&format!("person{index}@example.org"), "Requests walk", index == 0,
                First::Code(&print, now + 600_000), now).unwrap();
            code
        });
        (root, keeper, codes)
}

fn fixture_accounts(
    mut keeper: Keeper, clock: crate::accounts::session::Clock, lidarr: Option<admin::InternalAddress>,
) -> Arc<Accounts> {
        let now = clock();
        let id = keeper.backend();
        let admission = Arc::new(Admission::open(&mut keeper, clock.clone()).unwrap());
        Arc::new(Accounts {
            workers: PasswordWorkers::new(dummy_salt_key(&keeper)).unwrap(),
            set_up_code: SetUpCode::at_start(keeper.set_up(), now).0,
            admission,
            lidarr,
            desk: Desk::open(keeper, clock.clone()).unwrap(),
            clock,
            backend: id,
            music: MusicSide::new(
                crate::music::MusicClient::trusting(RootCertStore::empty()),
                "http://127.0.0.1:1".into(),
            ),
        })
}

fn reopen(root: &Path) -> Keeper {
    Keeper::open(&root.join("state"), &root.join("data"), now()).unwrap().0
}

#[test]
#[ignore = "child process entry point, invoked by the restart case"]
fn serve_in_a_child_for_the_restart_case() {
    let Some(root) = std::env::var_os("NEXUS_REQUESTS_TEST_DATA").map(PathBuf::from) else { return };
    let address: SocketAddr = std::env::var("NEXUS_REQUESTS_TEST_LISTEN").unwrap().parse().unwrap();
    let lidarr: SocketAddr = std::env::var("NEXUS_REQUESTS_TEST_LIDARR").unwrap().parse().unwrap();
    assert!(address.ip().is_loopback() && lidarr.ip().is_loopback());
    let accounts = fixture_accounts(reopen(&root), Arc::new(now), Some(endpoint(lidarr).address));
    let id = accounts.backend;
    runtime().block_on(async {
        let listener = serve::listen(address).unwrap();
        // The tests call it from 127.0.0.1, whichever loopback address it has.
        let shell = Shell::backend(IpAddr::V4(Ipv4Addr::LOCALHOST), &crate::hello(id), accounts,
            Some(TEST_ORIGIN), crate::settings::DATA_BUDGET_DEFAULT);
        serve::serve(listener, shell, false).await;
    });
}

#[test]
fn restart_sees_the_begun_job_through_without_accepting_it_twice() {
    let lidarr = MockLidarr::start();
    let (mut server, [admin_code, member, _]) = TestServer::start_child("restart", lidarr.address);
    server.configure(&server.redeem(admin_code, 1, TEST_PAGE));
    let member = server.redeem(member, 2, "");
    let change = Change::Request { offer: server.offer(&member) };
    lidarr.hold_response(Some(("GET", "/api/v1/artist")));
    let job = begun(server.call(&member, begin(1, change.clone())));
    lidarr.wait_for_call("GET artist");
    server.kill_child();
    lidarr.hold_response(None);
    server.launch(lidarr.address);
    assert_eq!(server.done(&member, job), Completed::Requested { placed: true });
    assert_eq!(begun(server.call(&member, begin(1, change))), job);
    let calls = lidarr.take_calls();
    assert_eq!(calls.iter().filter(|&line| line == "PUT album/monitor").count(), 1);
    assert_eq!(calls.iter().filter(|&line| line == "POST command").count(), 1);
}

#[test]
fn restart_after_lidarr_took_the_search_does_not_send_the_command_again() {
    let lidarr = MockLidarr::start();
    let (mut server, [admin_code, member, _]) = TestServer::start_child("lost-lidarr-reply", lidarr.address);
    server.configure(&server.redeem(admin_code, 1, TEST_PAGE));
    let member = server.redeem(member, 2, "");
    let change = Change::Request { offer: server.offer(&member) };
    lidarr.hold_response(Some(("POST", "/api/v1/command")));
    let job = begun(server.call(&member, begin(1, change.clone())));
    lidarr.wait_for_call("POST command");
    assert!(matches!(server.call(&member, Call::After { job }), Answer::Working));

    server.kill_child();
    lidarr.hold_response(None);
    server.launch(lidarr.address);
    assert_eq!(server.done(&member, job), Completed::Requested { placed: true });
    assert_eq!(begun(server.call(&member, begin(1, change))), job);
    let calls = lidarr.take_calls();
    assert_eq!(calls.iter().filter(|&line| line == "PUT album/monitor").count(), 1);
    assert_eq!(calls.iter().filter(|&line| line == "POST command").count(), 1);
}

#[test]
fn a_late_lidarr_answer_does_not_lose_the_placement_or_the_cancellation() {
    let lidarr = MockLidarr::start();
    let (server, [admin, member, _]) = TestServer::start("late-mutations", Some(endpoint(lidarr.address)));
    server.configure(&server.redeem(admin, 1, TEST_PAGE));
    let member = server.redeem(member, 2, "");
    let change = Change::Request { offer: server.offer(&member) };

    lidarr.hold_response(Some(("POST", "/api/v1/command")));
    let job = begun(server.call(&member, begin(1, change)));
    lidarr.wait_for_call("POST command");
    thread::sleep(UPSTREAM_TIMEOUT + Duration::from_millis(150));
    lidarr.hold_response(None);
    assert_eq!(server.done(&member, job), Completed::Requested { placed: true });
    assert!(matches!(server.call(&member, Call::Pending { after: None }),
        Answer::Pending { albums, .. } if albums.len() == 1 && albums[0].removable));
    let search_calls = lidarr.take_calls();
    assert_eq!(search_calls.iter().filter(|&call| call == "POST command").count(), 1);

    lidarr.hold_response(Some(("PUT", "/api/v1/album/monitor")));
    let job = begun(server.call(&member, begin(2, cancelled())));
    lidarr.wait_for_call("PUT album/monitor");
    thread::sleep(UPSTREAM_TIMEOUT + Duration::from_millis(150));
    lidarr.hold_response(None);
    assert_eq!(server.done(&member, job), Completed::Cancelled);
    assert!(matches!(server.call(&member, Call::AskedHistory { after: None }),
        Answer::AskedHistory { rows, .. } if rows.is_empty()));
    let cancel_calls = lidarr.take_calls();
    assert_eq!(cancel_calls.iter().filter(|&call| call == "PUT album/monitor").count(), 1);
}

#[test]
fn startup_puts_back_a_recorded_artist_setting_for_the_same_lidarr() {
    let lidarr = MockLidarr::start();
    lock(&lidarr.state).new_releases = Some("none".into());
    let binding = binding(&endpoint(lidarr.address));
    let (mut server, [admin_code, _, _]) = TestServer::start_child("way-back", lidarr.address);
    server.configure(&server.redeem(admin_code, 1, TEST_PAGE));
    assert_eq!(lidarr.take_calls(), ["GET system/status"]);
    server.kill_child();
    let mut keeper = reopen(&server.root);
    keeper.write_data(now(), |tx| {
        tx.execute("INSERT INTO requests_way_back (binding, artist, artist_key, setting) VALUES (?1, 17, ?2, 'all')",
            params![binding.as_slice(), ARTIST])?;
        tx.execute("INSERT INTO requests_way_back (binding,artist,artist_key,setting) VALUES (?1,5,?2,'all')",
            params![binding.as_slice(), ARTIST])?;
        Ok(((), true))
    }).unwrap();
    keeper.close();
    server.launch(lidarr.address);
    let db = Connection::open(server.root.join("data/nexus.db")).unwrap();
    // Lidarr is looked at until it has had nothing to do for the artist for ten seconds.
    let until = Instant::now() + Duration::from_secs(16);
    loop {
        let current = db.query_row("SELECT count(*) FROM requests_way_back", [], |row| row.get::<_, i64>(0)).unwrap();
        if current == 0 {
            break;
        }
        assert!(Instant::now() < until, "the way back was still kept");
        thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(lock(&lidarr.state).new_releases.as_deref(), Some("all"));
    let calls = lidarr.take_calls();
    assert!(calls.iter().filter(|&call| call == "GET command").count() >= 3, "{calls:?}");
    assert_eq!(calls.into_iter().filter(|call| call != "GET command").collect::<Vec<_>>(),
        ["GET system/status", "GET artist", "GET artist", "GET artist/5", "GET artist/5", "PUT artist/5"]);
}

#[test]
fn startup_discards_a_gone_artist_and_a_later_request_can_place_an_album() {
    let lidarr = MockLidarr::start();
    let (mut server, [admin, member, _]) = TestServer::start_child("gone-artist", lidarr.address);
    server.configure(&server.redeem(admin, 1, TEST_PAGE));
    assert_eq!(lidarr.take_calls(), ["GET system/status"]);
    server.kill_child();
    let binding = binding(&endpoint(lidarr.address));
    let mut keeper = reopen(&server.root);
    keeper.write_data(now(), |tx| {
        tx.execute(
            "INSERT INTO requests_way_back (binding, artist, artist_key, setting)
             VALUES (?1, 5, '20000000-0000-0000-0000-000000000222', 'new')",
            [binding.as_slice()],
        ).map(|count| ((), count != 0))
    }).unwrap();
    keeper.close();
    server.launch(lidarr.address);

    let db = Connection::open(server.root.join("data/nexus.db")).unwrap();
    let until = Instant::now() + Duration::from_secs(16);
    while db.query_row("SELECT COUNT(*) FROM requests_way_back", [], |row| row.get::<_, i64>(0)).unwrap() != 0 {
        assert!(Instant::now() < until, "the gone artist's recovery row was still kept");
        thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(lidarr.take_calls().into_iter().filter(|call| call != "GET command").collect::<Vec<_>>(), ["GET system/status", "GET artist"]);
    assert_eq!(lock(&lidarr.state).new_releases, None);
    let member = server.redeem(member, 2, "");
    let offer = server.offer(&member);
    let job = begun(server.call(&member, begin(1, Change::Request { offer })));
    assert_eq!(server.done(&member, job), Completed::Requested { placed: true });
}

fn find_artist_call() -> Call {
    Call::FindArtists { search: Search::new("Quillon Vane").unwrap(), after: None }
}

#[test]
fn the_backend_answers_fixed_refusals_for_hostile_lidarr_responses() {
    let (_guard, address) = loopback::closed();
    let assert_refusal = |name, address: SocketAddr, expected| {
        let (server, [admin_code, member, _]) = TestServer::start(name, Some(endpoint(address)));
        server.configure(&server.redeem(admin_code, 1, TEST_PAGE));
        let member = server.redeem(member, 2, "");
        let sent = body(member.restore, find_artist_call());
        let (status, reply) = server.post(wire::REQUESTS, Some(&member.signed_in), "", &sent);
        assert!(!String::from_utf8_lossy(&reply).contains(&address.to_string()));
        assert!(matches!(wire::read_reply(status, &reply).unwrap(),
            account::Reply::Done { result: Answer::Refused { reason }, .. } if reason == expected));
    };
    assert_refusal("down", address, Refusal::LidarrUnavailable);

    let trap = TcpListener::bind("127.0.0.1:0").unwrap();
    trap.set_nonblocking(true).unwrap();
    let trap_address = trap.local_addr().unwrap();
    let (address, reply) = once_after_check(move |socket, _| {
        response(socket, "302 Found", &format!("Location: http://{trap_address}/\r\n"), TEST_KEY.as_bytes()).unwrap();
    });
    assert_refusal("redirect", address, Refusal::LidarrBehindSignIn);
    reply.join().unwrap();
    assert_eq!(trap.accept().unwrap_err().kind(), std::io::ErrorKind::WouldBlock);

    let (address, reply) = once_after_check(|socket, _| {
        let mut too_large = vec![b' '; http::BODY_LIMIT as usize + 1];
        too_large[..2].copy_from_slice(b"[]");
        let _ = response(socket, "200 OK", "", &too_large);
    });
    assert_refusal("large", address, Refusal::LidarrUnavailable);
    reply.join().unwrap();

    let (address, reply) = once_after_check(|socket, _| {
        response(socket, "200 OK", "", format!("<garbage>{TEST_KEY}</garbage>").as_bytes()).unwrap();
    });
    assert_refusal("garbage", address, Refusal::LidarrUnrecognized);
    reply.join().unwrap();
}

#[test]
fn a_slow_lidarr_read_leaves_sign_in_and_the_writer_available() {
    let (arrived, read) = std::sync::mpsc::channel();
    let (address, reply) = once_after_check(move |socket, _| {
        arrived.send(()).unwrap();
        thread::sleep(UPSTREAM_TIMEOUT + Duration::from_millis(150));
        let _ = response(socket, "200 OK", "", b"[]");
    });
    let (server, [admin_code, member, other]) = TestServer::start("slow", Some(endpoint(address)));
    server.configure(&server.redeem(admin_code, 1, TEST_PAGE));
    let member = server.redeem(member, 2, "");
    thread::scope(|scope| {
        let search = scope.spawn(|| server.call(&member, find_artist_call()));
        read.recv_timeout(Duration::from_secs(2)).unwrap();
        let start = Instant::now();
        let _ = server.redeem(other, 3, "");
        assert!(start.elapsed() < Duration::from_secs(3));
        assert!(matches!(search.join().unwrap(), Answer::FoundArtists { artists, .. } if artists.is_empty()));
    });
    reply.join().unwrap();
}

#[test]
fn the_listener_accepts_only_eight_requests_answers_at_once() {
    let lidarr = MockLidarr::start();
    let (server, [admin, members @ ..]) = TestServer::start_with_clock::<10>(
        "answer-cap", Some(endpoint(lidarr.address)), Arc::new(now),
    );
    server.configure(&server.redeem(admin, 1, TEST_PAGE));
    assert_eq!(lidarr.take_calls(), ["GET system/status"]);
    let members: Vec<_> = members.into_iter().enumerate()
        .map(|(index, code)| server.redeem(code, index as u8 + 2, "")).collect();
    let shell = server.shell.as_ref().unwrap().upgrade().unwrap();
    let accounts = server.accounts.as_ref().unwrap().clone();
    let (entered, wait_for_writer) = std::sync::mpsc::channel();
    let (release, hold) = std::sync::mpsc::channel();
    let writer = thread::spawn(move || runtime().block_on(accounts.desk.ask(move |_| {
        entered.send(()).unwrap();
        let _ = hold.recv_timeout(Duration::from_secs(15));
    })));
    wait_for_writer.recv_timeout(Duration::from_secs(4)).unwrap();

    let history = || Call::AskedHistory { after: None };
    let mut held = Vec::new();
    for member in &members[..8] {
        let sent = body(member.restore, history());
        let mut socket = server.socket(wire::REQUESTS, Some(&member.signed_in), "", sent.len());
        socket.write_all(&sent).unwrap();
        held.push(socket);
    }
    let until = Instant::now() + Duration::from_secs(4);
    while shell.available_request_answers() != 0 {
        assert!(Instant::now() < until, "eight signed-in calls did not reserve all the answer places");
        thread::sleep(Duration::from_millis(10));
    }
    let ninth = &members[8];
    let (status, answer) = server.post(wire::REQUESTS, Some(&ninth.signed_in), "", &body(ninth.restore, history()));
    assert_eq!(status, 429);
    assert!(matches!(wire::read_reply(status, &answer).unwrap(),
        account::Reply::Refused(account::Refusal::Busy { retry_after_seconds: None })));

    release.send(()).unwrap();
    writer.join().unwrap().unwrap();
    for socket in held {
        let (status, answer) = read_http(socket);
        assert!(matches!(wire::read_reply(status, &answer).unwrap(),
            account::Reply::Done { result: Answer::AskedHistory { rows, .. }, .. } if rows.is_empty()));
    }
    assert!(matches!(server.call(ninth, history()), Answer::AskedHistory { rows, .. } if rows.is_empty()));
    assert!(lidarr.take_calls().is_empty());
}

#[test]
fn switching_off_a_running_batch_blocks_its_next_lidarr_write() {
    let lidarr = MockLidarr::start();
    lock(&lidarr.state).second_artist = true;
    let (server, [admin, member, _]) = TestServer::start("stop-batch", Some(endpoint(lidarr.address)));
    let page = server.redeem(admin, 1, TEST_PAGE);
    server.configure(&page);
    let member = server.redeem(member, 2, "");
    lidarr.hold_response(Some(("PUT", "/api/v1/album/monitor")));
    let line = BatchLine { artist: "Quillon Vane".into(), album: "Glass Orchard".into(), song: "First Light".into() };
    let other = BatchLine { artist: "Paper Tides".into(), album: "Quiet Coast".into(), song: "Still Water".into() };
    let job = begun(server.call(&member, begin(1, Change::Batch { singles: false, lines: vec![line, other] })));
    lidarr.wait_for_call("PUT album/monitor");
    server.set_switch(&page, &member, false);
    lidarr.hold_response(None);

    let db = Connection::open(server.root.join("data/nexus.db")).unwrap();
    let until = Instant::now() + Duration::from_secs(6);
    loop {
        let (stage, result): (i64, Option<String>) = db.query_row(
            "SELECT stage, result FROM requests_jobs WHERE id = ?1", [row_id(job).unwrap()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        ).unwrap();
        if stage == FINISHED {
            assert!(matches!(read_job_result(&result.unwrap()).unwrap(),
                JobResult::Failed(Refusal::SwitchedOff)));
            break;
        }
        assert!(Instant::now() < until, "the stopped job did not finish");
        thread::sleep(Duration::from_millis(20));
    }
    let line = saved_line(&db, row_id(job).unwrap(), 0).unwrap();
    assert!(matches!(line.progress, Some(BatchLineProgress::Done { .. })));
    assert_eq!(line.confirmed_placement, Some(true));
    let remaining = saved_line(&db, row_id(job).unwrap(), 1).unwrap();
    assert!(matches!(remaining.progress, Some(BatchLineProgress::Failed { reason: Refusal::SwitchedOff, .. })));
    server.set_switch(&page, &member, true);
    assert!(matches!(server.call(&member, Call::AskedHistory { after: None }),
        Answer::AskedHistory { rows, .. } if rows.len() == 1 && rows[0].release.as_str() == ALBUM));
    let calls = lidarr.take_calls();
    assert_eq!(calls.iter().filter(|&call| call == "PUT album/monitor").count(), 1);
    assert!(!calls.iter().any(|call| call == "POST command"));
}

// A loopback test can wait for the Tokio mutex to queue a job while the
// stand-in Lidarr is holding the preceding group. No scheduling sleeps.
type MutationWaits = std::sync::mpsc::Sender<i64>;
type WaitingTests = Mutex<HashMap<nexus_core::nexus::proto::BackendId, MutationWaits>>;
static MUTATION_WAITS: std::sync::LazyLock<WaitingTests> = std::sync::LazyLock::new(Default::default);

pub(super) async fn observe_mutation_wait<F: std::future::Future>(
    future: F, backend: nexus_core::nexus::proto::BackendId, row: i64,
) -> F::Output {
    let sender = lock(&MUTATION_WAITS).get(&backend).cloned();
    tokio::pin!(future);
    std::future::poll_fn(|cx| {
        let polled = future.as_mut().poll(cx);
        if polled.is_pending() && let Some(sender) = &sender {
            let _ = sender.send(row);
        }
        polled
    }).await
}

struct MutationsObserved(nexus_core::nexus::proto::BackendId);

impl Drop for MutationsObserved {
    fn drop(&mut self) {
        lock(&MUTATION_WAITS).remove(&self.0);
    }
}

#[test]
fn a_second_account_completes_its_request_between_two_batch_artist_groups() {
    let lidarr = MockLidarr::start();
    {
        let mut state = lock(&lidarr.state);
        state.second_artist = true;
        state.mutation_delay_ms = 20;
    }
    let (server, [admin, first, other]) = TestServer::start("batch-turns", Some(endpoint(lidarr.address)));
    server.configure(&server.redeem(admin, 1, TEST_PAGE));
    let first = server.redeem(first, 2, "");
    let other = server.redeem(other, 3, "");
    let offer = server.offer(&other);
    let backend = server.accounts.as_ref().unwrap().backend;
    let (waiting, waited) = std::sync::mpsc::channel();
    lock(&MUTATION_WAITS).insert(backend, waiting);
    let _watch = MutationsObserved(backend);

    let glass = BatchLine { artist: "Quillon Vane".into(), album: "Glass Orchard".into(), song: "First Light".into() };
    let coast = BatchLine { artist: "Paper Tides".into(), album: "Quiet Coast".into(), song: "Still Water".into() };
    lidarr.hold_response(Some(("PUT", "/api/v1/album/monitor")));
    let batch = begun(server.call(&first, begin(1, Change::Batch { singles: false, lines: vec![glass, coast] })));
    lidarr.wait_for_call("PUT album/monitor");
    let single = begun(server.call(&other, begin(1, Change::Request { offer })));
    assert_eq!(waited.recv_timeout(Duration::from_secs(4)).unwrap(), row_id(single).unwrap());

    lidarr.hold_response(Some(("GET", "/api/v1/album?artistId=6")));
    lidarr.wait_for_call("GET album?artistId=6");
    assert_eq!(server.done(&other, single), Completed::Requested { placed: false });
    assert!(matches!(server.call(&first, Call::After { job: batch }), Answer::Working));
    assert!(matches!(server.call(&first, Call::AskedHistory { after: None }),
        Answer::AskedHistory { rows, .. } if rows.len() == 1 && rows[0].release.as_str() == ALBUM));
    assert!(matches!(server.call(&other, Call::AskedHistory { after: None }),
        Answer::AskedHistory { rows, .. } if rows.len() == 1 && rows[0].release.as_str() == ALBUM));
    assert!(matches!(server.call(&first, Call::BatchLines { job: batch, after: None }),
        Answer::BatchLines { lines, .. } if lines[0].placed && matches!(lines[0].progress, BatchLineProgress::Done { .. })
            && !lines[1].placed && matches!(lines[1].progress, BatchLineProgress::Found { .. })));

    lidarr.hold_response(None);
    assert_eq!(server.done(&first, batch), Completed::Batch);
    assert!(matches!(server.call(&first, Call::BatchLines { job: batch, after: None }),
        Answer::BatchLines { lines, .. } if lines.len() == 2 && lines.iter().enumerate()
            .all(|(index, line)| usize::from(line.index) == index && line.placed
                && matches!(line.progress, BatchLineProgress::Done { .. }))));
    assert_eq!(lidarr.take_calls().iter().filter(|call| call.as_str() == "POST command").count(), 2);
    assert!(matches!(server.call(&first, begin(2, cancelled())), Answer::Refused { reason: Refusal::AskedByOthers }));
}

#[test]
fn three_batches_leave_a_worker_for_a_fifth_accounts_single_request() {
    let lidarr = MockLidarr::start();
    lock(&lidarr.state).mutation_delay_ms = 20;
    let (server, [admin, members @ ..]) = TestServer::start_with_clock::<6>(
        "batch-worker-reserve", Some(endpoint(lidarr.address)), Arc::new(now),
    );
    server.configure(&server.redeem(admin, 1, TEST_PAGE));
    let members: Vec<_> = members.into_iter().enumerate()
        .map(|(index, code)| server.redeem(code, index as u8 + 2, "")).collect();
    let batch = || Change::Batch { singles: false, lines: vec![BatchLine {
        artist: "Quillon Vane".into(), album: "Glass Orchard".into(), song: "First Light".into(),
    }] };
    let lookup = "/api/v1/album/lookup?term=Glass%20Orchard%20Quillon%20Vane";
    lidarr.hold_response(Some(("GET", lookup)));
    let active: Vec<_> = members[..3].iter().map(|member| begun(server.call(member, begin(1, batch())))).collect();
    lidarr.wait_for_calls("GET album/lookup?term=Glass%20Orchard%20Quillon%20Vane", 3);
    // R8': the 4th server-wide batch waits in queue instead of failing Busy.
    let fourth = begun(server.call(&members[3], begin(1, batch())));
    assert!(matches!(server.call(&members[3], Call::After { job: fourth }), Answer::Working));
    assert_eq!(queue_of(&server, &members[3]).iter().map(|i| (i.job, i.kind, i.state)).collect::<Vec<_>>(),
        vec![(fourth, QueuedKind::Batch, QueueState::BatchQueued { total: 1 })]);

    let single = &members[4];
    let offer = server.offer(single);
    let job = begun(server.call(single, begin(1, Change::Request { offer })));
    assert_eq!(server.done(single, job), Completed::Requested { placed: true });
    for (member, job) in members.iter().zip(&active) {
        assert!(matches!(server.call(member, Call::After { job: *job }), Answer::Working));
    }

    lidarr.hold_response(None);
    for (member, job) in members.iter().zip(active) {
        assert_eq!(server.done(member, job), Completed::Batch);
    }
    // The waiting 4th batch drains automatically once a batch slot opens.
    assert_eq!(server.done(&members[3], fourth), Completed::Batch);
    assert_eq!(lidarr.take_calls().iter().filter(|&call| call == "POST command").count(), 1);
}

#[test]
fn a_batch_that_fails_while_settling_leaves_an_exact_way_back_for_recovery() {
    let lidarr = MockLidarr::start();
    {
        let mut state = lock(&lidarr.state);
        state.single_mode = true;
        state.fail_batch_settle = true;
    }
    let (server, [admin, member, _]) = TestServer::start("singles-batch-settle-failure", Some(endpoint(lidarr.address)));
    server.configure(&server.redeem(admin, 1, TEST_PAGE));
    let member = server.redeem(member, 2, "");
    let line = BatchLine { artist: "Quillon Vane".into(), album: "Glass Orchard".into(), song: "First Light".into() };
    let job = begun(server.call(&member, begin(1, Change::Batch { singles: true, lines: vec![line] })));
    lidarr.wait_for_call("PUT artist/5");
    let until = Instant::now() + Duration::from_secs(19);
    loop {
        match server.call(&member, Call::After { job }) {
            Answer::Working => {}
            Answer::Failed { reason: Refusal::LidarrUnrecognized } => break,
            answer => panic!("unexpected settlement result: {answer:?}"),
        }
        assert!(Instant::now() < until, "the settlement did not fail");
        thread::sleep(Duration::from_millis(40));
    }
    let db = Connection::open(server.root.join("data/nexus.db")).unwrap();
    let remaining: (i64, String, String) = db.query_row(
        "SELECT artist, artist_key, setting FROM requests_way_back", [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    ).unwrap();
    assert_eq!(remaining, (5, ARTIST.to_owned(), "all".to_owned()));
    let before = lidarr.take_calls();
    assert!(before.iter().skip_while(|&call| call != "PUT artist/5").any(|call| call == "GET command"));
    assert_eq!(before.iter().filter(|&call| call == "PUT artist/5").count(), 1);
    {
        let mut state = lock(&lidarr.state);
        assert_eq!(state.new_releases.as_deref(), Some("none"));
        state.fail_batch_settle = false;
    }
    let until = Instant::now() + Duration::from_secs(16);
    while db.query_row("SELECT COUNT(*) FROM requests_way_back", [], |row| row.get::<_, i64>(0)).unwrap() != 0 {
        assert!(Instant::now() < until, "the way back was not recovered");
        thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(lock(&lidarr.state).new_releases.as_deref(), Some("all"));
    assert_eq!(lidarr.take_calls().iter().filter(|&call| call == "PUT artist/5").count(), 1);
}

#[test]
fn a_cut_singles_batch_leaves_recovery_even_when_its_account_is_switched_off() {
    let lidarr = MockLidarr::start();
    lock(&lidarr.state).single_mode = true;
    let (mut server, [admin, member, _]) = TestServer::start_child("singles-batch-cut", lidarr.address);
    let page = server.redeem(admin, 1, TEST_PAGE);
    server.configure(&page);
    let member = server.redeem(member, 2, "");
    lidarr.hold_response(Some(("PUT", "/api/v1/artist/5")));
    let line = BatchLine { artist: "Quillon Vane".into(), album: "Glass Orchard".into(), song: "First Light".into() };
    let job = begun(server.call(&member, begin(1, Change::Batch { singles: true, lines: vec![line] })));
    lidarr.wait_for_call("PUT artist/5");
    assert_eq!(lock(&lidarr.state).new_releases.as_deref(), Some("none"));
    let db = Connection::open(server.root.join("data/nexus.db")).unwrap();
    let saved: (i64, String, String) = db.query_row(
        "SELECT artist, artist_key, setting FROM requests_way_back", [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    ).unwrap();
    assert_eq!(saved, (5, ARTIST.to_owned(), "all".to_owned()));

    server.set_switch(&page, &member, false);
    server.kill_child();
    lidarr.hold_response(None);
    lidarr.take_calls();
    server.launch(lidarr.address);
    let until = Instant::now() + Duration::from_secs(18);
    loop {
        let status: (i64, Option<String>) = db.query_row(
            "SELECT stage, result FROM requests_jobs WHERE id = ?1", [row_id(job).unwrap()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        ).unwrap();
        // The note of it is crossed off just after Lidarr has taken the setting.
        let noted: i64 = db.query_row("SELECT COUNT(*) FROM requests_way_back", [], |row| row.get(0)).unwrap();
        if status.0 == FINISHED && noted == 0 {
            assert!(matches!(read_job_result(&status.1.unwrap()).unwrap(), JobResult::Failed(Refusal::SwitchedOff)));
            break;
        }
        assert!(Instant::now() < until, "startup did not restore the setting and refuse the cut job");
        thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(lock(&lidarr.state).new_releases.as_deref(), Some("all"));
    assert_eq!(lidarr.take_calls().into_iter().filter(|call| call != "GET command").collect::<Vec<_>>(),
        ["GET system/status", "GET artist", "GET artist/5", "GET artist/5", "PUT artist/5"]);
}

#[test]
fn a_batch_waiting_for_its_device_releases_the_account_and_expires() {
    let lidarr = MockLidarr::start();
    let offset = Arc::new(AtomicU64::new(0));
    let clock = {
        let offset = offset.clone();
        Arc::new(move || now() + offset.load(Ordering::Relaxed))
    };
    let (server, [admin, _, _]) =
        TestServer::start_with_clock("fallback-expiry", Some(endpoint(lidarr.address)), clock);
    let page = server.redeem(admin, 1, TEST_PAGE);
    server.configure(&page);
    let admin = server.admin_app(&page);
    let job = begun(server.call(&admin, begin(1, Change::Batch {
        singles: false,
        lines: vec![BatchLine { artist: "Quillon Vane".into(), album: String::new(), song: "First Light".into() }],
    })));
    let until = Instant::now() + Duration::from_secs(6);
    loop {
        if matches!(server.call(&admin, Call::BatchLines { job, after: None }), Answer::BatchLines { lines, .. }
            if lines[0].progress == BatchLineProgress::NeedsResolution)
        {
            break;
        }
        assert!(Instant::now() < until, "the batch did not wait for the submitting device");
        thread::sleep(Duration::from_millis(30));
    }
    let second = loop {
        match server.call(&page, begin(2, cancelled())) {
            Answer::Begun { job } => break job,
            Answer::Refused { reason: Refusal::Busy } if Instant::now() < until => {
                thread::sleep(Duration::from_millis(30));
            }
            _ => panic!("the parked batch held the account's place"),
        }
    };
    assert_eq!(server.outcome(&page, second), Err(Refusal::NoLongerListed));
    // Include the keeper's one-minute clock allowance after opening the store.
    offset.store((wire::RESOLUTION_WAIT_SECONDS + 61) * 1000, Ordering::Relaxed);
    assert!(matches!(server.call(&admin, Call::ResolveBatchLine { job, index: 0, release: MusicBrainzId::new(ALBUM) }),
        Answer::Refused { reason: Refusal::NotAllowed }));
    assert_eq!(server.done(&admin, job), Completed::Batch);
    assert!(matches!(server.call(&admin, Call::BatchLines { job, after: None }), Answer::BatchLines { lines, .. }
        if lines.len() == 1 && lines[0].progress == BatchLineProgress::NotFound));
    assert!(!lidarr.take_calls().iter().any(|call| call.starts_with("PUT ") || call.starts_with("POST ")));
}

/// S19k: a server on a clock the test moves, a list of `lines` songs none of which the server
/// can place (so each waits for the app), and the moment they all wait. The clock starts past
/// the keeper's one-minute allowance after opening the store.
fn s19k_waiting_list(name: &str, lines: usize) -> (MockLidarr, TestServer, Person, JobId, Arc<AtomicU64>) {
    let lidarr = MockLidarr::start();
    let offset = Arc::new(AtomicU64::new(61_000));
    let clock = {
        let offset = offset.clone();
        Arc::new(move || now() + offset.load(Ordering::Relaxed))
    };
    let (server, [admin, _, _]) = TestServer::start_with_clock(name, Some(endpoint(lidarr.address)), clock);
    let page = server.redeem(admin, 1, TEST_PAGE);
    server.configure(&page);
    let admin = server.admin_app(&page);
    let songs = (0..lines)
        .map(|k| BatchLine { artist: "Quillon Vane".into(), album: String::new(), song: format!("Lantern Song {k}") })
        .collect();
    let job = begun(server.call(&admin, begin(1, Change::Batch { singles: false, lines: songs })));
    let until = Instant::now() + Duration::from_secs(20);
    loop {
        let saved = s19k_saved(&server, job);
        if saved.len() == lines && saved.iter().all(|line| line.progress == Some(BatchLineProgress::NeedsResolution)) {
            // All reached by the server at about the same time, as today: the clock has not moved.
            let times: Vec<u64> = saved.iter().map(|line| line.awaiting_ms.unwrap()).collect();
            assert!(times.iter().max().unwrap() - times.iter().min().unwrap() < 20_000);
            break;
        }
        assert!(Instant::now() < until, "the list did not wait for the app");
        thread::sleep(Duration::from_millis(30));
    }
    (lidarr, server, admin, job, offset)
}

fn s19k_saved(server: &TestServer, job: JobId) -> Vec<SavedLine> {
    let db = Connection::open(server.root.join("data/nexus.db")).unwrap();
    let mut read = db.prepare("SELECT progress FROM requests_lines WHERE job = ?1 ORDER BY line").unwrap();
    read.query_map([row_id(job).unwrap()], |row| row.get::<_, String>(0)).unwrap()
        .map(|text| decode::<SavedLine>(text.unwrap().as_bytes()).unwrap())
        .collect()
}

/// Answers line `index` with the album at `at_ms` on the test's clock: whether it was taken.
fn s19k_answer(server: &TestServer, admin: &Person, offset: &AtomicU64, job: JobId, index: u16, at_ms: u64) -> bool {
    offset.store(at_ms, Ordering::Relaxed);
    match server.call(admin, Call::ResolveBatchLine { job, index, release: MusicBrainzId::new(ALBUM) }) {
        Answer::BatchResolutionAccepted => true,
        Answer::Refused { reason: Refusal::NotAllowed } => false,
        _ => panic!("unexpected answer to a resolution"),
    }
}

/// The app looks the lines up one after another, `step_ms` apart: none is "too late" for
/// having waited its turn, and the list then finishes with every song placed.
fn s19k_answered_in_turn(name: &str, lines: u16, step_ms: u64) {
    let (lidarr, server, admin, job, offset) = s19k_waiting_list(name, usize::from(lines));
    let refused: Vec<u16> = (0..lines)
        .filter(|&index| !s19k_answer(&server, &admin, &offset, job, index, 61_000 + (u64::from(index) + 1) * step_ms))
        .collect();
    assert_eq!(refused, Vec::<u16>::new(), "lines refused as too late");
    assert_eq!(done_in_time(&server, &admin, job), Completed::Batch);
    let saved = s19k_saved(&server, job);
    assert_eq!(saved.len(), usize::from(lines));
    assert!(saved.iter().all(|line| matches!(&line.progress, Some(BatchLineProgress::Done { album }) if album.offer.0.as_str() == ALBUM)),
        "not every line was placed: {:?}", saved.iter().map(|line| &line.progress).collect::<Vec<_>>());
    assert!(lidarr.take_calls().iter().any(|call| call == "POST command"));
}

#[test]
fn s19k_eighteen_songs_at_twenty_two_and_a_half_seconds_are_all_taken() {
    // Today line 14 on (315 s and later) is "Looked up too late" (15 Dec, L1).
    s19k_answered_in_turn("s19k-eighteen", 18, 22_500);
}

#[test]
fn s19k_three_hundred_songs_at_one_a_second_are_all_taken() {
    s19k_answered_in_turn("s19k-three-hundred", 300, 1_000);
}

#[test]
fn s19k_with_the_app_silent_from_line_five_the_rest_close_five_minutes_after_its_last_answer() {
    let wait = wire::RESOLUTION_WAIT_SECONDS * 1000;
    let (lidarr, server, admin, job, offset) = s19k_waiting_list("s19k-silent", 12);
    let reached = s19k_saved(&server, job)[11].awaiting_ms.unwrap();
    let mut last = 0;
    for index in 0..5u16 {
        last = 61_000 + (u64::from(index) + 1) * 10_000;
        assert!(s19k_answer(&server, &admin, &offset, job, index, last));
    }
    // Every line still waiting was moved on to the last answer, in that answer's write (the
    // test's real time adds a little); an older server reads that as five minutes from it.
    let saved = s19k_saved(&server, job);
    let moved = saved[5].awaiting_ms.unwrap();
    assert!(moved >= reached + (last - 61_000), "the clock of the waiting lines did not move on");
    assert!(saved[5..].iter().all(|line| line.awaiting_ms == Some(moved) && line.resolution.is_none()));
    assert!(saved[..5].iter().all(|line| line.resolution.is_some()));

    // Ten seconds before five minutes after the last answer: still waiting, nothing sent.
    offset.store(last + wait - 10_000, Ordering::Relaxed);
    thread::sleep(Duration::from_millis(300));
    let saved = s19k_saved(&server, job);
    assert!(saved[5..].iter().all(|line| line.progress == Some(BatchLineProgress::NeedsResolution)));
    assert!(!lidarr.take_calls().iter().any(|call| call.starts_with("POST ")));
    // Five minutes after it: closed with today's words (not found), the rest placed.
    offset.store(last + wait + 1_000, Ordering::Relaxed);
    assert!(!s19k_answer(&server, &admin, &offset, job, 7, last + wait + 1_000), "a line past its limit was taken");
    assert_eq!(server.done(&admin, job), Completed::Batch);
    let saved = s19k_saved(&server, job);
    assert!(saved[..5].iter().all(|line| matches!(&line.progress, Some(BatchLineProgress::Done { .. }))));
    assert!(saved[5..].iter().all(|line| line.progress == Some(BatchLineProgress::NotFound) && line.resolution.is_none()));
}

#[test]
fn sign_out_closes_an_awaiting_line_and_finishes_the_rest_of_the_batch() {
    let lidarr = MockLidarr::start();
    let (server, [admin, member, _]) = TestServer::start("signout-fallback", Some(endpoint(lidarr.address)));
    server.configure(&server.redeem(admin, 1, TEST_PAGE));
    let member = server.redeem(member, 2, "");
    let another_device = server.sign_in(SignInCredential::Password {
        email: member.signed_in.person.email.clone(),
        password: Password::presented(PASSWORD).unwrap(),
    }, 3, "");
    let album = BatchLine { artist: "Quillon Vane".into(), album: "Glass Orchard".into(), song: "First Light".into() };
    let song = BatchLine { album: String::new(), ..album.clone() };
    let job = begun(server.call(&member, begin(1, Change::Batch { singles: false, lines: vec![album, song] })));
    let until = Instant::now() + Duration::from_secs(6);
    loop {
        if matches!(server.call(&member, Call::BatchLines { job, after: None }),
            Answer::BatchLines { lines, .. } if lines[1].progress == BatchLineProgress::NeedsResolution)
        {
            break;
        }
        assert!(Instant::now() < until, "the batch did not wait for the submitting device");
        thread::sleep(Duration::from_millis(30));
    }

    let sign_out = account::encode(&account::SignOut {
        head: RequestHead { speaks: SPEAKS, restore: member.restore },
        request_id: account::RequestId::new(1).unwrap(),
        revoke: None,
    }).unwrap();
    assert_eq!(server.post(account::SIGN_OUT, Some(&member.signed_in), "", sign_out.bytes()).0, 200);
    assert!(matches!(server.call(&another_device, Call::BatchLines { job, after: None }),
        Answer::Refused { reason: Refusal::JobNotFound }));

    let until = Instant::now() + Duration::from_secs(10);
    loop {
        if matches!(server.call(&another_device, Call::AskedHistory { after: None }),
            Answer::AskedHistory { rows, .. } if rows.len() == 1 && rows[0].release.as_str() == ALBUM)
        {
            break;
        }
        assert!(Instant::now() < until, "the accepted line did not finish after sign-out");
        thread::sleep(Duration::from_millis(30));
    }
    let db = Connection::open(server.root.join("data/nexus.db")).unwrap();
    let text: String = db.query_row("SELECT progress FROM requests_lines WHERE job = ?1 AND line = 1",
        [row_id(job).unwrap()], |row| row.get(0)).unwrap();
    assert_eq!(decode::<SavedLine>(text.as_bytes()).unwrap().progress, Some(BatchLineProgress::NotFound));
    assert_eq!(lidarr.take_calls().iter().filter(|&call| call == "POST command").count(), 1);
}

#[test]
fn batch_keeps_its_original_lines_and_exact_device_resolution_across_restart() {
    let lidarr = MockLidarr::start();
    let (mut server, [admin_code, member, other]) = TestServer::start_child("batch", lidarr.address);
    server.configure(&server.redeem(admin_code, 1, TEST_PAGE));
    let member = server.redeem(member, 2, "");
    let other = server.redeem(other, 3, "");
    let source = BatchLine { artist: "Quillon Vane".into(), album: "Glass Orchard".into(), song: "First Light".into() };
    let lines = vec![source.clone(), BatchLine { album: String::new(), ..source }];
    let job = begun(server.call(&member, begin(1, Change::Batch { singles: false, lines })));
    assert!(matches!(server.call(&other, Call::BatchLines { job, after: None }),
        Answer::Refused { reason: Refusal::JobNotFound }));
    let until = Instant::now() + Duration::from_secs(7);
    loop {
        if matches!(server.call(&member, Call::BatchLines { job, after: None }), Answer::BatchLines { lines, .. }
            if lines.iter().any(|line| line.index == 1 && line.progress == BatchLineProgress::NeedsResolution))
        {
            break;
        }
        assert!(Instant::now() < until, "the batch did not ask its device for resolution");
        thread::sleep(Duration::from_millis(30));
    }
    let resolution = || Call::ResolveBatchLine { job, index: 1, release: MusicBrainzId::new(ALBUM) };
    assert!(matches!(server.call(&other, resolution()), Answer::Refused { reason: Refusal::JobNotFound }));
    lidarr.hold_response(Some(("POST", "/api/v1/command")));
    assert!(matches!(server.call(&member, resolution()), Answer::BatchResolutionAccepted));
    lidarr.wait_for_call("POST command");
    server.kill_child();
    lidarr.hold_response(None);
    server.launch(lidarr.address);
    assert_eq!(server.done(&member, job), Completed::Batch);
    assert!(matches!(server.call(&member, resolution()), Answer::BatchResolutionAccepted));
    assert!(matches!(server.call(&member, Call::ResolveBatchLine { job, index: 1, release: None }),
        Answer::Refused { reason: Refusal::NotAllowed }));

    let Answer::BatchLines { lines, next: None } = server.call(&member, Call::BatchLines { job, after: None }) else {
        panic!("the batch did not return its progress");
    };
    assert_eq!(lines.iter().map(|line| line.index).collect::<Vec<_>>(), [0, 1]);
    assert!(lines.iter().all(|line| matches!(&line.progress,
        BatchLineProgress::Done { album } if album.offer.0.as_str() == ALBUM)));
    let calls = lidarr.take_calls();
    assert_eq!(calls.iter().filter(|&call| call == "POST command").count(), 1);
    assert_eq!(calls.iter().filter(|&call| call == &format!("GET album/lookup?term=lidarr%3A{ALBUM}")).count(), 1);
}

#[test]
fn only_an_admin_page_can_remove_another_accounts_placement() {
    let lidarr = MockLidarr::start();
    let (server, [admin, member, _]) = TestServer::start("placement-scope", Some(endpoint(lidarr.address)));
    let page = server.redeem(admin, 1, TEST_PAGE);
    server.configure(&page);
    let admin = server.admin_app(&page);
    let member = server.redeem(member, 2, "");
    let pending = body(page.restore, Call::Pending { after: None });
    assert_eq!(server.post(wire::REQUESTS, Some(&page.signed_in), TEST_PAGE, &pending).0, 403);
    assert_eq!(server.post(wire::ADMIN_REQUESTS, Some(&admin.signed_in), TEST_PAGE, &pending).0, 403);
    assert_eq!(server.post(wire::ADMIN_REQUESTS, Some(&page.signed_in), "", &pending).0, 400);

    let offer = server.offer(&member);
    let job = begun(server.call(&member, begin(1, Change::Request { offer })));
    assert_eq!(server.done(&member, job), Completed::Requested { placed: true });
    assert!(matches!(server.call(&admin, Call::Pending { after: None }),
        Answer::Pending { albums, .. } if albums.is_empty()));
    let offer = server.offer(&admin);
    let job = begun(server.call(&admin, begin(1, Change::Request { offer })));
    assert_eq!(server.done(&admin, job), Completed::Requested { placed: false });
    assert!(matches!(server.call(&admin, Call::Pending { after: None }),
        Answer::Pending { albums, .. } if albums.len() == 1 && !albums[0].removable));
    assert!(matches!(server.call(&admin, begin(2, cancelled())),
        Answer::Refused { reason: Refusal::AskedByOthers }));
    assert!(matches!(server.call(&page, Call::Pending { after: None }),
        Answer::Pending { albums, .. } if albums.len() == 1 && albums[0].removable));
    let job = begun(server.call(&page, begin(1, cancelled())));
    assert_eq!(server.done(&page, job), Completed::Cancelled);

    let offer = server.offer(&admin);
    let job = begun(server.call(&admin, begin(3, Change::Request { offer })));
    assert_eq!(server.done(&admin, job), Completed::Requested { placed: true });
    assert!(matches!(server.call(&admin, Call::Pending { after: None }),
        Answer::Pending { albums, .. } if albums.len() == 1 && albums[0].removable));
    let job = begun(server.call(&admin, begin(4, cancelled())));
    assert_eq!(server.done(&admin, job), Completed::Cancelled);
}

// S27: reads wait their turn at the server, two of an account's reads go to Lidarr
// together, and a write is not shut out by a read that sits at Lidarr.

const HELD_LOOKUP: (&str, &str) = ("GET", "/api/v1/album/lookup?term=Glass%20Orchard");
const LOOKUP_CALL: &str = "GET album/lookup?term=Glass%20Orchard";

fn find_any() -> Call {
    Call::FindAny { search: Search::new("Glass Orchard").unwrap(), after: None }
}

impl TestServer {
    /// Sends a call on a socket of its own and leaves its answer to be read later.
    fn send(&self, who: &Person, call: Call) -> Socket {
        let sent = body(who.restore, call);
        let mut socket = self.socket(wire::REQUESTS, Some(&who.signed_in), "", sent.len());
        socket.write_all(&sent).unwrap();
        socket
    }
}

/// The answer on a socket, or the account-level refusal in words of its own.
fn answered(socket: Socket) -> Result<Answer, String> {
    let (status, reply) = read_http(socket);
    match wire::read_reply(status, &reply).unwrap() {
        account::Reply::Done { result, .. } => Ok(result),
        account::Reply::Refused(why) => Err(format!("{why:?}")),
        account::Reply::RefusedWithReceipt(refused) => Err(format!("{:?}", refused.reason())),
    }
}

fn found_one(answer: Result<Answer, String>) {
    assert!(matches!(answer, Ok(Answer::FoundAny { ref albums, next: None }) if albums.len() == 1), "{answer:?}");
}

#[test]
fn a_search_pair_of_one_account_reaches_lidarr_together() {
    let lidarr = MockLidarr::start();
    let (server, [admin, member, _]) = TestServer::start("s27-together", Some(endpoint(lidarr.address)));
    server.configure(&server.redeem(admin, 1, TEST_PAGE));
    let member = server.redeem(member, 2, "");
    lidarr.take_calls();
    lidarr.hold_response(Some(HELD_LOOKUP));
    let first = server.send(&member, find_any());
    let second = server.send(&member, find_any());
    // Both are at Lidarr at once: the second is not refused while the first is held.
    lidarr.wait_for_calls(LOOKUP_CALL, 2);
    lidarr.hold_response(None);
    found_one(answered(first));
    found_one(answered(second));
}

#[test]
fn a_request_is_accepted_while_a_read_sits_at_lidarr() {
    let lidarr = MockLidarr::start();
    let (server, [admin, member, _]) = TestServer::start("s27-write", Some(endpoint(lidarr.address)));
    server.configure(&server.redeem(admin, 1, TEST_PAGE));
    let member = server.redeem(member, 2, "");
    let offer = server.offer(&member);
    lidarr.take_calls();
    lidarr.hold_response(Some(HELD_LOOKUP));
    let held = server.send(&member, find_any());
    lidarr.wait_for_call(LOOKUP_CALL);
    // The write, its poll and a list that does not go to Lidarr are each answered now.
    let job = begun(server.call(&member, begin(1, Change::Request { offer })));
    assert!(matches!(server.call(&member, Call::After { job }), Answer::Working | Answer::Done { .. }));
    assert!(matches!(server.call(&member, Call::AskedHistory { after: None }), Answer::AskedHistory { .. }));
    lidarr.hold_response(None);
    found_one(answered(held));
    assert_eq!(server.done(&member, job), Completed::Requested { placed: true });
}

fn waiting_for(what: &str, done: impl Fn() -> bool) {
    let until = Instant::now() + Duration::from_secs(8);
    while !done() {
        assert!(Instant::now() < until, "{what} did not happen");
        thread::sleep(Duration::from_millis(10));
    }
}

fn requests_of(server: &TestServer) -> Arc<Requests> {
    server.shell.as_ref().unwrap().upgrade().unwrap().requests().unwrap()
}

#[test]
fn a_third_read_waits_its_turn_and_a_caller_who_hangs_up_leaves_the_line() {
    let lidarr = MockLidarr::start();
    let (server, [admin, member, _]) = TestServer::start("s27-line", Some(endpoint(lidarr.address)));
    server.configure(&server.redeem(admin, 1, TEST_PAGE));
    let member = server.redeem(member, 2, "");
    let requests = requests_of(&server);
    lidarr.take_calls();
    lidarr.hold_response(Some(HELD_LOOKUP));
    let first = server.send(&member, find_any());
    let second = server.send(&member, find_any());
    lidarr.wait_for_calls(LOOKUP_CALL, 2);
    let leaving = server.send(&member, find_any());
    waiting_for("the third read waiting", || requests.reads() == (1, 2));
    let fourth = server.send(&member, find_any());
    waiting_for("the fourth read waiting", || requests.reads() == (2, 2));
    drop(leaving);
    waiting_for("the hung-up read leaving the line", || requests.reads() == (1, 2));
    lidarr.hold_response(None);
    found_one(answered(first));
    found_one(answered(second));
    found_one(answered(fourth));
    // The read whose caller left never went to Lidarr.
    assert_eq!(lidarr.take_calls().iter().filter(|call| *call == LOOKUP_CALL).count(), 3);
    assert_eq!(requests.reads(), (0, 0));
}

#[test]
fn a_read_past_its_wait_is_told_busy_in_todays_words() {
    let lidarr = MockLidarr::start();
    let (server, [admin, member, _]) = TestServer::start("s27-late", Some(endpoint(lidarr.address)));
    server.configure(&server.redeem(admin, 1, TEST_PAGE));
    let member = server.redeem(member, 2, "");
    requests_of(&server).set_read_wait(Duration::from_millis(300));
    lidarr.take_calls();
    lidarr.hold_response(Some(HELD_LOOKUP));
    let first = server.send(&member, find_any());
    let second = server.send(&member, find_any());
    lidarr.wait_for_calls(LOOKUP_CALL, 2);
    let (status, reply) = server.post(wire::REQUESTS, Some(&member.signed_in), "", &body(member.restore, find_any()));
    // The same answer as a read refused at the door today: "busy", with a receipt.
    assert!(matches!(wire::read_reply(status, &reply).unwrap(),
        account::Reply::Done { result: Answer::Refused { reason: Refusal::Busy }, .. }));
    assert_eq!(Refusal::Busy.sentence(None), "Requests are busy. Try again in a moment.");
    lidarr.hold_response(None);
    found_one(answered(first));
    found_one(answered(second));
    assert_eq!(lidarr.take_calls().iter().filter(|call| *call == LOOKUP_CALL).count(), 2);
}

#[test]
fn core_clients_find_every_lookup_of_a_search() {
    use nexus_core::lidarr::RequestLidarr as _;
    let lidarr = MockLidarr::start();
    let (server, [admin, member, _]) = TestServer::start("s27-released", Some(endpoint(lidarr.address)));
    server.configure(&server.redeem(admin, 1, TEST_PAGE));
    let member = server.redeem(member, 2, "");
    let requests = requests_of(&server);
    // This tree's core (Windows 0.41.8: a read told "busy" is asked again every second).
    // None of these meets "busy": the third waits its turn at the server instead. Apps
    // already out (one more try, then nothing found) are walked against the image.
    let app = wire::BackendLidarr::new(
        RequestHead { speaks: SPEAKS, restore: member.restore },
        |path, sent, _| {
            let (status, body) = server.post(path, Some(&member.signed_in), "", sent);
            Ok(wire::TransportReply { status, body })
        },
        |_| Ok(()),
        |wait, _| {
            thread::sleep(wait);
            Ok(())
        },
        || Ok(wire::RequestId::new(1).unwrap()),
    );
    lidarr.take_calls();
    lidarr.hold_response(Some(HELD_LOOKUP));
    thread::scope(|scope| {
        let looks: Vec<_> = (0..3).map(|_| scope.spawn(|| app.find_any("Glass Orchard"))).collect();
        lidarr.wait_for_calls(LOOKUP_CALL, 2);
        waiting_for("the third look waiting", || requests.reads() == (1, 2));
        lidarr.hold_response(None);
        for look in looks {
            assert_eq!(look.join().unwrap().map(|found| found.len()), Ok(1));
        }
    });
    assert_eq!(lidarr.take_calls().iter().filter(|call| *call == LOOKUP_CALL).count(), 3);
}

// The line itself, on virtual time.

fn far() -> tokio::time::Instant {
    tokio::time::Instant::now() + READ_WAIT
}

async fn settle() {
    for _ in 0..16 {
        tokio::task::yield_now().await;
    }
}

fn waiter(rooms: &Arc<Mutex<Rooms>>, account: u64) -> tokio::task::JoinHandle<Result<(Place, Turn), NoPlace>> {
    let rooms = rooms.clone();
    tokio::spawn(async move { read_place(&rooms, account, far(), &mut None).await })
}

fn line_and_reading(rooms: &Arc<Mutex<Rooms>>, account: u64) -> (usize, usize) {
    let held = lock(rooms);
    (held.line.len(), held.reading(account))
}

async fn read(rooms: &Arc<Mutex<Rooms>>, account: u64) -> Place {
    let (place, turn) = read_place(rooms, account, far(), &mut None).await.unwrap();
    assert_eq!(turn, Turn::AtOnce);
    place
}

#[tokio::test(start_paused = true)]
async fn two_reads_of_an_account_start_together_and_the_next_wait_in_arrival_order() {
    let rooms = Arc::<Mutex<Rooms>>::default();
    let first = read(&rooms, 1).await;
    let second = read(&rooms, 1).await;
    let third = waiter(&rooms, 1);
    settle().await;
    let fourth = waiter(&rooms, 1);
    settle().await;
    assert_eq!(line_and_reading(&rooms, 1), (2, 2));
    drop(first);
    settle().await;
    assert!(third.is_finished() && !fourth.is_finished());
    let third = third.await.unwrap().unwrap();
    assert_eq!(third.1, Turn::Waited);
    drop(second);
    settle().await;
    let fourth = fourth.await.unwrap().unwrap();
    assert_eq!(line_and_reading(&rooms, 1), (0, 2));
    drop((third, fourth));
    assert_eq!(lock(&rooms).places(), 0);
}

#[tokio::test(start_paused = true)]
async fn a_waiter_whose_caller_hangs_up_leaves_at_once_and_the_next_goes() {
    let rooms = Arc::<Mutex<Rooms>>::default();
    let held = [read(&rooms, 1).await, read(&rooms, 1).await];
    let (caller_here, hangup) = hangup();
    let leaving = {
        let rooms = rooms.clone();
        tokio::spawn(async move { read_place(&rooms, 1, far(), &mut Some(hangup)).await.err() })
    };
    settle().await;
    let next = waiter(&rooms, 1);
    settle().await;
    assert_eq!(lock(&rooms).line.len(), 2);
    let start = tokio::time::Instant::now();
    drop(caller_here);
    assert_eq!(leaving.await.unwrap(), Some(NoPlace::Gone));
    assert_eq!(start.elapsed(), Duration::ZERO);
    assert_eq!(lock(&rooms).line.len(), 1);
    let [one, _two] = held;
    drop(one);
    settle().await;
    assert!(next.await.unwrap().is_ok());
}

#[tokio::test(start_paused = true)]
async fn a_read_still_waiting_at_its_deadline_is_refused_and_leaves_the_line() {
    let rooms = Arc::<Mutex<Rooms>>::default();
    let _held = [read(&rooms, 1).await, read(&rooms, 1).await];
    let start = tokio::time::Instant::now();
    assert_eq!(read_place(&rooms, 1, start + READ_WAIT, &mut None).await.err(), Some(NoPlace::Late));
    assert_eq!(start.elapsed(), READ_WAIT);
    assert!(lock(&rooms).line.is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_jobs_place_at_lidarr_is_still_its_accounts_alone() {
    let rooms = Arc::<Mutex<Rooms>>::default();
    // While a change job holds the account's place, its reads wait; another account's do not.
    let job = Place::take_upstream(rooms.clone(), 1, Some(7)).unwrap();
    let waiting = waiter(&rooms, 1);
    settle().await;
    assert!(!waiting.is_finished());
    let other = read(&rooms, 2).await;
    drop(job);
    settle().await;
    let reading = waiting.await.unwrap().unwrap();
    // A job does not start while a read of its account is at Lidarr ...
    assert!(Place::take_upstream(rooms.clone(), 1, Some(8)).is_none());
    let job = {
        let rooms = rooms.clone();
        tokio::spawn(async move { job_place(&rooms, 1, 8).await })
    };
    settle().await;
    // ... and the reads that come after it wait for it, though a second read would fit.
    let later = waiter(&rooms, 1);
    settle().await;
    assert!(!job.is_finished() && !later.is_finished());
    drop(reading);
    settle().await;
    assert!(job.is_finished() && !later.is_finished());
    let job = job.await.unwrap();
    assert!(lock(&rooms).working_jobs.contains(&8));
    drop(job);
    settle().await;
    assert!(later.await.unwrap().is_ok());
    assert!(lock(&rooms).working_jobs.is_empty());
    drop(other);
}

#[tokio::test(start_paused = true)]
async fn an_account_at_its_share_does_not_hold_back_another_and_the_bounds_hold() {
    let rooms = Arc::<Mutex<Rooms>>::default();
    // Account 1 takes its share: two at Lidarr, two waiting; a fifth is "busy" at once.
    let first = [read(&rooms, 1).await, read(&rooms, 1).await];
    let third = waiter(&rooms, 1);
    settle().await;
    let fourth = waiter(&rooms, 1);
    settle().await;
    assert_eq!(read_place(&rooms, 1, far(), &mut None).await.err(), Some(NoPlace::Full));
    // Account 2's search goes to Lidarr at once, past account 1's waiting reads.
    let mut second = vec![read(&rooms, 2).await, read(&rooms, 2).await];
    assert_eq!(lock(&rooms).places(), wire::RUNNING_MAX);
    // Six reads in the line in all: a seventh, of any account, is "busy" at once.
    assert_eq!(lock(&rooms).reads_in_line(), READS_IN_LINE);
    assert_eq!(read_place(&rooms, 3, far(), &mut None).await.err(), Some(NoPlace::Full));
    // A place frees: account 1's reads ahead cannot start (it has two at Lidarr), and do
    // not hold back account 3, who starts.
    drop(second.pop());
    settle().await;
    assert!(!third.is_finished() && !fourth.is_finished());
    let _third_account = read(&rooms, 3).await;
    assert_eq!(lock(&rooms).places(), wire::RUNNING_MAX);
    drop((first, second));
    settle().await;
    assert!(third.await.unwrap().is_ok() && fourth.await.unwrap().is_ok());
}

#[tokio::test(start_paused = true)]
async fn places_go_in_arrival_order_across_accounts_and_jobs() {
    let rooms = Arc::<Mutex<Rooms>>::default();
    let mut first = vec![read(&rooms, 1).await, read(&rooms, 1).await];
    let mut second = vec![read(&rooms, 2).await, read(&rooms, 2).await];
    // Lidarr is full. Account 3 waits, then account 1 asks again.
    let third_account = waiter(&rooms, 3);
    settle().await;
    let again = waiter(&rooms, 1);
    settle().await;
    // One of account 1's places frees: either could start; account 3 came first.
    drop(first.pop());
    settle().await;
    assert!(third_account.is_finished() && !again.is_finished());
    let third_account = third_account.await.unwrap().unwrap();
    // A job waiting for a place is not overtaken by a read that came after it.
    let job = {
        let rooms = rooms.clone();
        tokio::spawn(async move { job_place(&rooms, 5, 9).await })
    };
    settle().await;
    let after_job = waiter(&rooms, 2);
    settle().await;
    drop(second.pop());
    settle().await;
    assert!(again.is_finished() && !job.is_finished() && !after_job.is_finished());
    drop(first.pop());
    settle().await;
    assert!(job.is_finished() && !after_job.is_finished());
    assert_eq!(lock(&rooms).places(), wire::RUNNING_MAX);
    drop((job.await.unwrap(), third_account, second));
    settle().await;
    assert!(again.await.unwrap().is_ok() && after_job.await.unwrap().is_ok());
    assert_eq!(line_and_reading(&rooms, 1), (0, 0));
    assert_eq!(lock(&rooms).places(), 0);
}

#[test]
fn an_account_has_six_calls_answered_at_once() {
    let rooms = Arc::<Mutex<Rooms>>::default();
    let calls: Vec<_> = (0..CALLS_PER_ACCOUNT).map(|_| Place::ingress(rooms.clone(), 1).unwrap()).collect();
    assert!(Place::ingress(rooms.clone(), 1).is_none());
    let other = Place::ingress(rooms.clone(), 2).unwrap();
    drop(calls);
    assert!(Place::ingress(rooms.clone(), 1).is_some());
    drop(other);
    assert!(lock(&rooms).ingress.is_empty());
}

#[test]
fn a_waited_read_cut_short_is_told_busy_and_one_that_did_not_wait_keeps_its_failure() {
    let lidarr = MockLidarr::start();
    let (server, [admin, member, _]) = TestServer::start("s27-cut", Some(endpoint(lidarr.address)));
    server.configure(&server.redeem(admin, 1, TEST_PAGE));
    let member = server.redeem(member, 2, "");
    let requests = requests_of(&server);
    // Shorter bounds than the real 12 s and 27 s, the same relation: a read that waits gets
    // its place when the two ahead of it run out, and has less of its time left.
    requests.set_read_answer_within(Duration::from_millis(3_000));
    requests.set_read_wait(Duration::from_millis(2_500));
    lidarr.take_calls();
    lidarr.hold_response(Some(HELD_LOOKUP));
    let first = server.send(&member, find_any());
    let second = server.send(&member, find_any());
    lidarr.wait_for_calls(LOOKUP_CALL, 2);
    thread::sleep(Duration::from_millis(1_000));
    let waited = server.send(&member, find_any());
    waiting_for("the third read waiting", || requests.reads() == (1, 2));
    // The two that had their places at once ran out of their own time: Lidarr's failure.
    for unwaited in [first, second] {
        assert!(matches!(answered(unwaited), Ok(Answer::Refused { reason: Refusal::LidarrUnavailable })));
    }
    // The one that waited went to Lidarr with less time, and that ran out: "busy".
    lidarr.wait_for_calls(LOOKUP_CALL, 3);
    assert!(matches!(answered(waited), Ok(Answer::Refused { reason: Refusal::Busy })));
    lidarr.hold_response(None);
    assert_eq!(requests.reads(), (0, 0));
}

#[test]
fn two_answer_places_stay_free_while_the_reads_line_is_full() {
    let lidarr = MockLidarr::start();
    let (server, [admin, one, two, three, late]) = TestServer::start_with_clock::<5>(
        "s27-answers", Some(endpoint(lidarr.address)), Arc::new(now),
    );
    server.configure(&server.redeem(admin, 1, TEST_PAGE));
    let (one, two, three) = (server.redeem(one, 2, ""), server.redeem(two, 3, ""), server.redeem(three, 4, ""));
    let offer = server.offer(&three);
    let shell = server.shell.as_ref().unwrap().upgrade().unwrap();
    let requests = shell.requests().unwrap();
    lidarr.take_calls();
    lidarr.hold_response(Some(HELD_LOOKUP));
    // Account one: two at Lidarr, two waiting. Account two: two at Lidarr. The line is full.
    let mut held: Vec<_> = (0..4).map(|_| server.send(&one, find_any())).collect();
    waiting_for("account one's four reads in the line", || requests.reads() == (2, 2));
    held.extend((0..2).map(|_| server.send(&two, find_any())));
    waiting_for("the line full", || requests.reads() == (2, 4));
    assert_eq!(shell.available_request_answers(), crate::serve::REQUEST_ANSWERS - READS_IN_LINE);
    // A third account's read is "busy" at once and takes no answer place with it.
    assert!(matches!(server.call(&three, find_any()), Answer::Refused { reason: Refusal::Busy }));
    // Its Request, the Request's poll and a list are answered; a sign-in is not held up.
    let job = begun(server.call(&three, begin(1, Change::Request { offer })));
    assert!(matches!(server.call(&three, Call::After { job }), Answer::Working | Answer::Done { .. }));
    assert!(matches!(server.call(&three, Call::AskedHistory { after: None }), Answer::AskedHistory { .. }));
    let _signed_in = server.redeem(late, 5, "");
    assert_eq!(shell.available_request_answers(), crate::serve::REQUEST_ANSWERS - READS_IN_LINE);
    lidarr.hold_response(None);
    for socket in held {
        found_one(answered(socket));
    }
    assert_eq!(server.done(&three, job), Completed::Requested { placed: true });
}

/// The S27 walk's real pairing, run by hand against a running server: this tree's core client
/// (a read told "busy" is asked again every second, up to 90 s of its own pauses) makes the
/// two lookups core's search makes, side by side, through a front that adds the proxy's mark.
/// `NEXUS_WALK_FRONT` (host:port, plain HTTP), `NEXUS_WALK_EMAIL`, `NEXUS_WALK_PASSWORD`,
/// `NEXUS_WALK_WORDS` (one search's words per device, `|` between devices). Prints one line a
/// lookup: device, call, seconds, tries, outcome.
#[test]
#[ignore = "walk only: needs a running server, its front and stand-in Lidarr (NEXUS_WALK_*)"]
fn walk_core_client_against_a_running_server() {
    use nexus_core::lidarr::RequestLidarr as _;
    let front = std::env::var("NEXUS_WALK_FRONT").unwrap();
    let email = std::env::var("NEXUS_WALK_EMAIL").unwrap();
    let password = std::env::var("NEXUS_WALK_PASSWORD").unwrap();
    let words = std::env::var("NEXUS_WALK_WORDS").unwrap();
    let post = |path: &str, session: Option<&account::Session>, sent: &[u8]| -> (u16, Vec<u8>) {
        let mut socket = Socket::connect(&front).unwrap();
        socket.set_read_timeout(Some(Duration::from_millis(nexus_core::nexus::client::REQUESTS_WITHIN_MS))).unwrap();
        write!(socket, "POST {path} HTTP/1.1\r\nHost: {front}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n", sent.len()).unwrap();
        if let Some(session) = session {
            write!(socket, "Authorization: {}\r\n", session.authorization().as_str()).unwrap();
        }
        write!(socket, "Connection: close\r\n\r\n").unwrap();
        socket.write_all(sent).unwrap();
        read_http(socket)
    };
    let devices: Vec<(SignedIn, u64)> = words.split('|').enumerate().map(|(device, _)| {
        let body = account::encode(&SignIn {
            credential: SignInCredential::Password { email: account::Email::new(&email).unwrap(), password: Password::presented(&password).unwrap() },
            device_secret: DeviceSecret::from_bytes([40 + device as u8; 32]),
            device_name: Name::new("S27 walk").unwrap(),
            device_kind: DeviceKind::Pc,
            app_version: Version::parse("0.41.8").unwrap(),
            speaks: SPEAKS,
            restore: None,
        }).unwrap();
        let (status, reply) = post(account::SIGN_IN, None, body.bytes());
        match account::read_reply::<SignedIn>(status, &reply).unwrap() {
            account::Reply::Done { result, receipt } => (result, receipt.stamp.restore),
            refusal => panic!("sign-in failed: {refusal:?}"),
        }
    }).collect();
    let began = Instant::now();
    thread::scope(|scope| {
        for (device, (terms, (signed, restore))) in words.split('|').zip(&devices).enumerate() {
            let client = Arc::new(wire::BackendLidarr::new(
                RequestHead { speaks: SPEAKS, restore: *restore },
                move |path, sent, _| {
                    let (status, body) = post(path, Some(&signed.session), sent);
                    Ok(wire::TransportReply { status, body })
                },
                |_| Ok(()),
                |wait, _| {
                    thread::sleep(wait);
                    Ok(())
                },
                || Ok(wire::RequestId::new(1).unwrap()),
            ));
            for call in ["find_releases", "find_artists"] {
                let client = client.clone();
                scope.spawn(move || {
                    let outcome = match call {
                        "find_releases" => client.find_releases(terms).map(|(albums, singles)| format!("{} found", albums.len() + singles.len())),
                        _ => client.find_artists(terms).map(|artists| format!("{} found", artists.len())),
                    };
                    println!("S27-WALK device={device} call={call} seconds={:.2} outcome={outcome:?} last_refusal={:?}",
                        began.elapsed().as_secs_f64(), client.last_refusal());
                });
            }
        }
    });
}

fn extra_mbid(n: u32) -> String {
    format!("10000000-0000-0000-0000-00000000{:04}", 200 + n)
}

fn seed_extra(lidarr: &MockLidarr, count: u32) {
    let mut state = lock(&lidarr.state);
    state.extra_albums = (1..=count).map(|n| (100 + n as i64, extra_mbid(n), format!("Album {n}"), false)).collect();
}

fn offers_extra(server: &TestServer, who: &Person) -> Vec<wire::OfferName> {
    let Answer::FoundAny { albums, next: None } = server.call(who, Call::FindAny { search: Search::new("Extra").unwrap(), after: None }) else {
        panic!("extra offer search failed");
    };
    albums.into_iter().map(|album| album.album).collect()
}

fn queue_of(server: &TestServer, who: &Person) -> Vec<QueuedItem> {
    let Answer::Queue { items, next: None } = server.call(who, Call::Queue { after: None }) else {
        panic!("queue read failed");
    };
    items
}

fn probe_now(server: &TestServer) {
    let requests = requests_of(server);
    runtime().block_on(requests.probe_health());
}

#[test]
fn rapid_requests_and_second_device_enqueue_and_drain_fifo() {
    let lidarr = MockLidarr::start();
    lock(&lidarr.state).mutation_delay_ms = 20;
    seed_extra(&lidarr, 5);
    let (server, [admin, member, _]) = TestServer::start("c75-fifo", Some(endpoint(lidarr.address)));
    server.configure(&server.redeem(admin, 1, TEST_PAGE));
    let device1 = server.redeem(member, 2, "");
    let device2 = server.sign_in(SignInCredential::Password {
        email: device1.signed_in.person.email.clone(),
        password: Password::presented(PASSWORD).unwrap(),
    }, 3, "");
    let offers1 = offers_extra(&server, &device1);
    let offers2 = offers_extra(&server, &device2);

    lidarr.hold_response(Some(("PUT", "/api/v1/album/monitor")));
    let j1 = begun(server.call(&device1, begin(1, Change::Request { offer: offers1[0].clone() })));
    lidarr.wait_for_call("PUT album/monitor");
    let j2 = begun(server.call(&device1, begin(2, Change::Request { offer: offers1[1].clone() })));
    let j3 = begun(server.call(&device1, begin(3, Change::Request { offer: offers1[2].clone() })));
    let j4 = begun(server.call(&device2, begin(4, Change::Request { offer: offers2[3].clone() })));
    let j5 = begun(server.call(&device2, begin(5, Change::Request { offer: offers2[4].clone() })));

    let shown = queue_of(&server, &device2);
    assert_eq!(shown.len(), 5);
    assert_eq!(shown[0].job, j1);
    assert_eq!(shown[0].state, QueueState::Working);
    assert_eq!(shown[1..].iter().map(|i| (i.job, i.state)).collect::<Vec<_>>(), [
        (j2, QueueState::Queued), (j3, QueueState::Queued), (j4, QueueState::Queued), (j5, QueueState::Queued),
    ]);

    lidarr.hold_response(None);
    for (who, job) in [(&device1, j1), (&device1, j2), (&device1, j3), (&device2, j4), (&device2, j5)] {
        assert_eq!(server.done(who, job), Completed::Requested { placed: true });
    }
    assert_eq!(lock(&lidarr.state).monitored_order, [101, 102, 103, 104, 105]);
    assert!(queue_of(&server, &device1).is_empty());
}

#[test]
fn second_request_for_same_album_gets_own_row_succeeds_without_second_search_and_keeps_ownership() {
    let lidarr = MockLidarr::start();
    lock(&lidarr.state).mutation_delay_ms = 25;
    seed_extra(&lidarr, 2);
    let (server, [admin, member, _]) = TestServer::start("c75-w2", Some(endpoint(lidarr.address)));
    let page = server.redeem(admin, 1, TEST_PAGE);
    server.configure(&page);
    let dev1 = server.redeem(member, 2, "");
    let dev2 = server.sign_in(SignInCredential::Password {
        email: dev1.signed_in.person.email.clone(),
        password: Password::presented(PASSWORD).unwrap(),
    }, 6, "");
    let offers1 = offers_extra(&server, &dev1);
    let offers2 = offers_extra(&server, &dev2);

    // Every Begin creates its own row under its own request_id (no duplicate collapse).
    lidarr.hold_response(Some(("PUT", "/api/v1/album/monitor")));
    let j1 = begun(server.call(&dev1, begin(1, Change::Request { offer: offers1[0].clone() })));
    lidarr.wait_for_call("PUT album/monitor");
    let j2 = begun(server.call(&dev2, begin(2, Change::Request { offer: offers2[0].clone() })));
    assert_ne!(j1, j2);
    // Call::Queue lists both rows while in flight.
    let q = queue_of(&server, &dev2);
    assert_eq!(q.iter().map(|i| i.job).collect::<Vec<_>>(), vec![j1, j2]);

    // Release: j1 places the album; j2 sees ownership + live monitoring, succeeds cleanly with
    // placed=false, ZERO second monitor/AlbumSearch, and preserves dev1's right to cancel.
    lidarr.hold_response(None);
    assert_eq!(server.done(&dev1, j1), Completed::Requested { placed: true });
    assert_eq!(server.done(&dev2, j2), Completed::Requested { placed: false });
    let calls = lidarr.take_calls();
    assert_eq!(calls.iter().filter(|c| c.as_str() == "PUT album/monitor").count(), 1);
    assert_eq!(calls.iter().filter(|c| c.as_str() == "POST command").count(), 1);
    // Ownership and right to cancel are unchanged: member can cancel their placed album.
    let cancel = begun(server.call(&dev1, begin(3, Change::Cancel {
        album: LidarrNumber::new(101).unwrap(), release: offers1[0].0.clone(),
    })));
    assert_eq!(server.done(&dev1, cancel), Completed::Cancelled);

    // Finding 7: signing out dev1 does NOT break dev2's separate queued row for the same release.
    lock(&lidarr.state).status_down = true;
    probe_now(&server);
    let a_job = begun(server.call(&dev1, begin(10, Change::Request { offer: offers1[1].clone() })));
    let b_job = begun(server.call(&dev2, begin(11, Change::Request { offer: offers2[1].clone() })));
    assert_ne!(a_job, b_job);
    let sign_out = account::encode(&account::SignOut {
        head: RequestHead { speaks: SPEAKS, restore: dev1.restore },
        request_id: account::RequestId::new(1).unwrap(),
        revoke: None,
    }).unwrap();
    assert_eq!(server.post(account::SIGN_OUT, Some(&dev1.signed_in), "", sign_out.bytes()).0, 200);
    lock(&lidarr.state).status_down = false;
    probe_now(&server);
    assert_eq!(server.outcome(&dev2, a_job), Err(Refusal::NotSignedIn));
    assert_eq!(server.done(&dev2, b_job), Completed::Requested { placed: true });
    lidarr.assert_no_write_overlap();
}

#[test]
fn two_accounts_drain_round_robin_without_starvation() {
    let lidarr = MockLidarr::start();
    lock(&lidarr.state).mutation_delay_ms = 20;
    seed_extra(&lidarr, 6);
    let (server, [admin, one, two]) = TestServer::start("c75-rr", Some(endpoint(lidarr.address)));
    server.configure(&server.redeem(admin, 1, TEST_PAGE));
    let one = server.redeem(one, 2, "");
    let two = server.redeem(two, 3, "");
    let offers_one = offers_extra(&server, &one);
    let offers_two = offers_extra(&server, &two);

    // Pause claiming via health so all 6 jobs are queued before any runs.
    lock(&lidarr.state).status_down = true;
    probe_now(&server);
    let jobs_one: Vec<_> = (0..3).map(|i| begun(server.call(&one, begin(i as u64 + 1, Change::Request { offer: offers_one[i].clone() })))).collect();
    let jobs_two: Vec<_> = (3..6).map(|i| begun(server.call(&two, begin(i as u64 + 1, Change::Request { offer: offers_two[i].clone() })))).collect();
    assert_eq!(queue_of(&server, &one).len(), 3);
    assert_eq!(queue_of(&server, &two).len(), 3);

    lock(&lidarr.state).status_down = false;
    probe_now(&server);
    // Use the stand-in's monitor writes as the clock. Each one starts a three-second
    // verification wait. Polling one account first timed two turns as a single job.
    let turns = jobs_one.into_iter().zip(jobs_two).flat_map(|(a, b)| [(&one, a), (&two, b)]);
    for (index, (who, job)) in turns.enumerate() {
        lidarr.wait_for_calls("PUT album/monitor", index + 1);
        assert_eq!(server.done(who, job), Completed::Requested { placed: true });
    }
    // Strict alternation: account one (101,102,103) and account two (104,105,106).
    assert_eq!(lock(&lidarr.state).monitored_order, [101, 104, 102, 105, 103, 106]);
}

#[test]
fn waiting_read_of_account_runs_between_two_queued_jobs_while_held_alone_holds() {
    let lidarr = MockLidarr::start();
    seed_extra(&lidarr, 3);
    let (server, [admin, member, _]) = TestServer::start("c75-r5", Some(endpoint(lidarr.address)));
    server.configure(&server.redeem(admin, 1, TEST_PAGE));
    let member = server.redeem(member, 2, "");
    let requests = requests_of(&server);
    let offers = offers_extra(&server, &member);
    lidarr.take_calls();

    lidarr.hold_response(Some(("PUT", "/api/v1/album/monitor")));
    let j1 = begun(server.call(&member, begin(1, Change::Request { offer: offers[0].clone() })));
    lidarr.wait_for_call("PUT album/monitor");
    let j2 = begun(server.call(&member, begin(2, Change::Request { offer: offers[1].clone() })));
    let j3 = begun(server.call(&member, begin(3, Change::Request { offer: offers[2].clone() })));

    // Read arrives while Job 1 holds Held::Alone: blocked behind Job 1 in rooms.line.
    let waiting_read = server.send(&member, find_any());
    waiting_for("read waiting behind Held::Alone", || requests.reads() == (1, 0));

    // Releasing Job 1 lets the waiting read run BEFORE Job 2 (delayed by 1 job, not 3).
    lidarr.hold_response(None);
    found_one(answered(waiting_read));
    for job in [j1, j2, j3] {
        assert_eq!(server.done(&member, job), Completed::Requested { placed: true });
    }
    let calls = lidarr.take_calls();
    let job1_cmd = calls.iter().position(|c| c == "POST command").unwrap();
    let read_lookup = calls.iter().position(|c| c == LOOKUP_CALL).unwrap();
    let job2_monitor = calls.iter().enumerate().filter(|(_, c)| *c == "PUT album/monitor").nth(1).unwrap().0;
    assert!(job1_cmd < read_lookup && read_lookup < job2_monitor, "calls were: {calls:?}");
}

#[test]
fn lidarr_outage_pauses_single_queue_and_health_ok_failure_caps_at_three_returns() {
    let lidarr = MockLidarr::start();
    seed_extra(&lidarr, 4);
    let (server, [admin, member, _]) = TestServer::start("c75-r6", Some(endpoint(lidarr.address)));
    server.configure(&server.redeem(admin, 1, TEST_PAGE));
    let member = server.redeem(member, 2, "");
    let offers = offers_extra(&server, &member);
    lidarr.take_calls();

    // Part A: Lidarr down pauses single queue; recovery drains all 3 FIFO.
    lock(&lidarr.state).status_down = true;
    probe_now(&server);
    let jobs: Vec<_> = (0..3).map(|i| begun(server.call(&member, begin(i as u64 + 1, Change::Request { offer: offers[i].clone() })))).collect();
    thread::sleep(Duration::from_millis(120));
    assert!(lock(&lidarr.state).monitored_order.is_empty());
    assert!(queue_of(&server, &member).iter().all(|item| item.state == QueueState::Queued));
    lock(&lidarr.state).status_down = false;
    probe_now(&server);
    for job in jobs { assert_eq!(server.done(&member, job), Completed::Requested { placed: true }); }
    assert_eq!(lock(&lidarr.state).monitored_order, [101, 102, 103]);

    // Part B: /system/status stays 200 OK while GET /artist drops -> 3 bounded returns without hot loop, then fails on 4th.
    lidarr.take_calls();
    lock(&lidarr.state).fail_artist_list = true;
    let failing = begun(server.call(&member, begin(4, Change::Request { offer: offers[3].clone() })));
    for attempt in 1..=3usize {
        lidarr.wait_for_calls("GET artist", attempt);
        waiting_for("returned to QUEUED with health false", || {
            let shown = queue_of(&server, &member);
            shown.len() == 1 && shown[0].job == failing && shown[0].state == QueueState::Queued
        });
        thread::sleep(Duration::from_millis(120));
        assert_eq!(lock(&lidarr.state).calls.iter().filter(|c| *c == "GET artist").count(), attempt, "hot loop detected");
        probe_now(&server);
    }
    assert_eq!(server.outcome(&member, failing), Err(Refusal::LidarrUnavailable));
    assert_eq!(lock(&lidarr.state).calls.iter().filter(|c| *c == "GET artist").count(), 4);
    let shown = queue_of(&server, &member);
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0].state, QueueState::Failed { reason: Refusal::LidarrUnavailable });
}

#[test]
fn queue_ceiling_accepts_500_per_account_and_2000_server_wide_then_refuses_busy() {
    let (root, mut keeper, _) = fixture::<6>("c75-ceiling");
    let make_actor = |acct: u64, restore: u64| Actor {
        account: AccountId::new(acct).unwrap(),
        session: SessionId::new(acct).unwrap(),
        admin_page: false,
        restore,
        now: now(),
    };
    let restore = keeper.restore();
    let mut req = 1u64;
    let mut push = |keeper: &mut Keeper, acct: u64, mbid_n: u64| -> Result<JobId, Refusal> {
        let id = MusicBrainzId::new(&format!("10000000-0000-0000-0000-{mbid_n:012}")).unwrap();
        let change = Change::Request { offer: wire::OfferName(id) };
        let plan = Plan { binding: [0; 32], revision: 0, artist: None, offers: Vec::new(), listed: Vec::new(), added_artist: None, placements: Vec::new(), prepared_batch: None, returns: 0 };
        req += 1;
        enqueue(keeper, make_actor(acct, restore), wire::RequestId::new(req).unwrap(), &change, &encode(&change).unwrap(), &plan)
    };
    for i in 1..=wire::QUEUE_PER_ACCOUNT as u64 {
        push(&mut keeper, 1, i).unwrap();
    }
    // 501st job for account 1 answers Refusal::Busy (even for an already-queued target; W2).
    assert_eq!(push(&mut keeper, 1, wire::QUEUE_PER_ACCOUNT as u64), Err(Refusal::Busy));
    assert_eq!(push(&mut keeper, 1, 9999), Err(Refusal::Busy));
    // Fill accounts 2, 3, 4 up to 2,000 server-wide.
    for acct in 2..=4u64 {
        for i in 1..=wire::QUEUE_PER_ACCOUNT as u64 {
            push(&mut keeper, acct, acct * 10_000 + i).unwrap();
        }
    }
    // 2,001st server-wide job (even for a fresh account 5) answers Refusal::Busy.
    assert_eq!(push(&mut keeper, 5, 50_001), Err(Refusal::Busy));
    keeper.close();
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn session_sign_out_and_admin_switch_off_fail_unstarted_jobs_even_during_outage() {
    let lidarr = MockLidarr::start();
    seed_extra(&lidarr, 2);
    let (server, [admin, one, two]) = TestServer::start("c75-revoke", Some(endpoint(lidarr.address)));
    let page = server.redeem(admin, 1, TEST_PAGE);
    server.configure(&page);
    let one = server.redeem(one, 2, "");
    let one_other = server.sign_in(SignInCredential::Password {
        email: one.signed_in.person.email.clone(),
        password: Password::presented(PASSWORD).unwrap(),
    }, 4, "");
    let two = server.redeem(two, 3, "");
    let offers_one = offers_extra(&server, &one);
    let offers_two = offers_extra(&server, &two);

    lock(&lidarr.state).status_down = true;
    probe_now(&server);
    let j_one = [
        begun(server.call(&one, begin(1, Change::Request { offer: offers_one[0].clone() }))),
        begun(server.call(&one, begin(2, Change::Request { offer: offers_one[1].clone() }))),
    ];
    let j_two = [
        begun(server.call(&two, begin(1, Change::Request { offer: offers_two[0].clone() }))),
        begun(server.call(&two, begin(2, Change::Request { offer: offers_two[1].clone() }))),
    ];

    // Sign out session of `one` while Lidarr is down -> both unstarted jobs fail with NotSignedIn.
    let sign_out = account::encode(&account::SignOut {
        head: RequestHead { speaks: SPEAKS, restore: one.restore },
        request_id: account::RequestId::new(1).unwrap(),
        revoke: None,
    }).unwrap();
    assert_eq!(server.post(account::SIGN_OUT, Some(&one.signed_in), "", sign_out.bytes()).0, 200);
    // Switch off `two` while Lidarr is down -> both unstarted jobs fail with SwitchedOff.
    server.set_switch(&page, &two, false);
    requests_of(&server).wake.notify_one();

    for job in j_one {
        assert_eq!(server.outcome(&one_other, job), Err(Refusal::NotSignedIn));
    }
    let db = Connection::open(server.root.join("data/nexus.db")).unwrap();
    waiting_for("switched-off jobs failed during outage", || {
        j_two.iter().all(|job| {
            let row: Option<(i64, Option<String>)> = db.query_row(
                "SELECT stage, result FROM requests_jobs WHERE id = ?1", [row_id(*job).unwrap()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            ).optional().unwrap();
            matches!(row, Some((FINISHED, Some(text))) if matches!(read_job_result(&text), Ok(JobResult::Failed(Refusal::SwitchedOff))))
        })
    });
    assert!(lock(&lidarr.state).monitored_order.is_empty());
}

#[test]
fn restart_mid_queue_resumes_queued_and_recovers_may_have_changed() {
    let lidarr = MockLidarr::start();
    seed_extra(&lidarr, 3);
    let (mut server, [admin, member, _]) = TestServer::start_child("c75-restart", lidarr.address);
    server.configure(&server.redeem(admin, 1, TEST_PAGE));
    let member = server.redeem(member, 2, "");
    let offers = offers_extra(&server, &member);

    lidarr.hold_response(Some(("POST", "/api/v1/command")));
    let j1 = begun(server.call(&member, begin(1, Change::Request { offer: offers[0].clone() })));
    lidarr.wait_for_call("POST command");
    let j2 = begun(server.call(&member, begin(2, Change::Request { offer: offers[1].clone() })));
    let j3 = begun(server.call(&member, begin(3, Change::Request { offer: offers[2].clone() })));

    server.kill_child();
    lidarr.hold_response(None);
    server.launch(lidarr.address);

    for job in [j1, j2, j3] {
        assert_eq!(server.done(&member, job), Completed::Requested { placed: true });
    }
    assert_eq!(lock(&lidarr.state).monitored_order, [101, 102, 103]);
    assert_eq!(lock(&lidarr.state).calls.iter().filter(|c| *c == "POST command").count(), 3);
}

#[test]
fn cancel_queued_races_claim_so_exactly_one_wins() {
    let lidarr = MockLidarr::start();
    seed_extra(&lidarr, 22);
    let (server, [admin, member, _]) = TestServer::start("c75-cancel-race", Some(endpoint(lidarr.address)));
    server.configure(&server.redeem(admin, 1, TEST_PAGE));
    let member = server.redeem(member, 2, "");
    let offers = offers_extra(&server, &member);

    // Deterministic check: queued cancels cleanly (no Lidarr) and answers JobNotFound (F6)
    // for both a cancelled Request and a cancelled Cancel, while vanishing from Queue.
    lidarr.hold_response(Some(("PUT", "/api/v1/album/monitor")));
    let j1 = begun(server.call(&member, begin(1, Change::Request { offer: offers[0].clone() })));
    lidarr.wait_for_call("PUT album/monitor");
    let j2 = begun(server.call(&member, begin(2, Change::Request { offer: offers[1].clone() })));
    assert!(matches!(server.call(&member, Call::CancelQueued { job: j1 }), Answer::Refused { reason: Refusal::NoLongerListed }));
    assert!(matches!(server.call(&member, Call::CancelQueued { job: j2 }), Answer::QueueCancelled));
    assert_eq!(server.outcome(&member, j2), Err(Refusal::JobNotFound));
    assert!(queue_of(&server, &member).iter().all(|item| item.job != j2));
    lidarr.hold_response(None);
    assert_eq!(server.done(&member, j1), Completed::Requested { placed: true });
    assert_eq!(lock(&lidarr.state).monitored_order, [101]);

    // Cancelling a queued Change::Cancel must also return JobNotFound (never Done(Cancelled)).
    lock(&lidarr.state).status_down = true;
    probe_now(&server);
    let q_cancel = begun(server.call(&member, begin(900, Change::Cancel {
        album: LidarrNumber::new(101).unwrap(), release: offers[0].0.clone(),
    })));
    assert!(matches!(server.call(&member, Call::CancelQueued { job: q_cancel }), Answer::QueueCancelled));
    assert_eq!(server.outcome(&member, q_cancel), Err(Refusal::JobNotFound));
    assert!(queue_of(&server, &member).is_empty());
    lock(&lidarr.state).status_down = false;
    probe_now(&server);

    // Race CancelQueued vs claim() 20 times: exactly one of cancelled/started wins each time.
    for i in 2..22usize {
        lock(&lidarr.state).status_down = true;
        probe_now(&server);
        let before = lock(&lidarr.state).monitored_order.len();
        let job = begun(server.call(&member, begin(100 + i as u64, Change::Request { offer: offers[i].clone() })));
        let answer = thread::scope(|scope| {
            let wake = scope.spawn(|| {
                lock(&lidarr.state).status_down = false;
                probe_now(&server);
            });
            let cancel = server.call(&member, Call::CancelQueued { job });
            wake.join().unwrap();
            cancel
        });
        match answer {
            Answer::QueueCancelled => {
                assert_eq!(server.outcome(&member, job), Err(Refusal::JobNotFound));
                assert_eq!(lock(&lidarr.state).monitored_order.len(), before);
            }
            Answer::Refused { reason: Refusal::NoLongerListed } => {
                assert_eq!(server.done(&member, job), Completed::Requested { placed: true });
                assert_eq!(lock(&lidarr.state).monitored_order.len(), before + 1);
            }
            other => panic!("unexpected race answer: {other:?}"),
        }
    }
}

#[test]
fn receipt_survives_reconnect_and_failed_rows_cap_at_50_supersede_and_expire_at_24h() {
    let lidarr = MockLidarr::start();
    seed_extra(&lidarr, 60);
    let offset = Arc::new(AtomicU64::new(0));
    let clock = {
        let offset = offset.clone();
        Arc::new(move || now() + offset.load(Ordering::Relaxed))
    };
    let (server, [admin, member, _]) = TestServer::start_with_clock("c75-failed", Some(endpoint(lidarr.address)), clock);
    server.configure(&server.redeem(admin, 1, TEST_PAGE));
    let member = server.redeem(member, 2, "");
    let offers = offers_extra(&server, &member);

    // Seed 55 failed jobs directly via server's desk (fast, exact schema).
    let accounts = server.accounts.as_ref().unwrap().clone();
    let actor_id = member.signed_in.person.id;
    let restore = member.restore;
    let first_mbid = offers[0].0.clone();
    runtime().block_on(accounts.desk.ask(move |keeper| {
        let at = keeper.clock(now()).effective();
        let text = serde_json::to_string(&FinishedJob { finished_ms: at, result: JobResult::Failed(Refusal::LidarrUnavailable) }).unwrap();
        let plan = encode(&Plan { binding: [0; 32], revision: 0, artist: None, offers: Vec::new(), listed: Vec::new(), added_artist: None, placements: Vec::new(), prepared_batch: None, returns: 3 }).unwrap();
        keeper.write_data(now(), |tx| {
            for i in 0..55u64 {
                let change = encode(&Change::Request { offer: wire::OfferName(MusicBrainzId::new(&extra_mbid(i as u32 + 1)).unwrap()) }).unwrap();
                tx.execute(
                    "INSERT INTO requests_jobs (restore, account, session, request, change, work, stage, result) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    params![sql(restore).unwrap(), sql(actor_id.get()).unwrap(), 1i64, (i + 1000).to_be_bytes().as_slice(), change, plan, FINISHED, text],
                )?;
            }
            Ok(((), true))
        }).unwrap();
    })).unwrap();

    // Capped at 50 newest failed rows (releases 6..=55, newest first).
    let shown = queue_of(&server, &member);
    assert_eq!(shown.len(), wire::QUEUE_FAILED_MAX);
    assert_eq!(shown[0].release.as_ref().map(|r| r.as_str()), Some(extra_mbid(55).as_str()));
    assert!(!shown.iter().any(|item| item.release.as_ref() == Some(&first_mbid)));

    // A newer job for release 55 supersedes its old failed row immediately; receipt stays readable across connections.
    lidarr.hold_response(Some(("PUT", "/api/v1/album/monitor")));
    let newer = begun(server.call(&member, begin(777, Change::Request { offer: offers[54].clone() })));
    lidarr.wait_for_call("PUT album/monitor");
    let shown = queue_of(&server, &member);
    assert_eq!(shown[0].job, newer);
    assert_eq!(shown[0].state, QueueState::Working);
    assert!(!shown.iter().any(|item| item.release.as_ref() == Some(&offers[54].0) && matches!(item.state, QueueState::Failed { .. })));
    lidarr.hold_response(None);
    assert_eq!(server.done(&member, newer), Completed::Requested { placed: true });
    assert!(!queue_of(&server, &member).iter().any(|item| item.release.as_ref() == Some(&offers[54].0)));

    // Advance clock past 24 hours (+ 61 s keeper allowance): all old failed rows expire.
    offset.store(wire::QUEUE_FAILED_RETENTION_MS + 61_000, Ordering::Relaxed);
    assert!(queue_of(&server, &member).is_empty());
}

#[test]
fn two_new_artist_albums_queued_back_to_back_find_artist_added_by_first() {
    let lidarr = MockLidarr::start();
    lock(&lidarr.state).new_artist_albums = Some((false, vec![
        (201, "30000000-0000-0000-0000-000000000201".into(), "Harbor One".into(), false),
        (202, "30000000-0000-0000-0000-000000000202".into(), "Harbor Two".into(), false),
    ]));
    let (server, [admin, member, _]) = TestServer::start("c75-new-artist", Some(endpoint(lidarr.address)));
    server.configure(&server.redeem(admin, 1, TEST_PAGE));
    let member = server.redeem(member, 2, "");
    let Answer::FoundAny { albums, next: None } = server.call(&member, Call::FindAny { search: Search::new("Cinder").unwrap(), after: None }) else {
        panic!("cinder lookup failed");
    };
    assert_eq!(albums.len(), 2);

    lidarr.hold_response(Some(("POST", "/api/v1/artist")));
    let j1 = begun(server.call(&member, begin(1, Change::Request { offer: albums[0].album.clone() })));
    lidarr.wait_for_call("POST artist");
    let j2 = begun(server.call(&member, begin(2, Change::Request { offer: albums[1].album.clone() })));
    lidarr.hold_response(None);

    assert_eq!(server.done(&member, j1), Completed::Requested { placed: true });
    assert_eq!(server.done(&member, j2), Completed::Requested { placed: true });
    assert_eq!(lock(&lidarr.state).calls.iter().filter(|c| *c == "POST artist").count(), 1);
    assert_eq!(lock(&lidarr.state).monitored_order, [201, 202]);
}

#[test]
fn same_account_batch_and_single_run_strictly_fifo_preserving_artist_setting_and_ownership() {
    // Finding 1 & Finding 2 under W1: a single AddArtist or a 2nd batch of the same account
    // waits behind a settling singles batch until it is FINISHED, so monitorNewItems and
    // placement/cancel ownership are never clobbered.
    let lidarr = MockLidarr::start();
    {
        let mut state = lock(&lidarr.state);
        state.single_mode = true;
        state.second_artist = true;
        state.new_releases = Some("new".into());
        state.mutation_delay_ms = 25;
    }
    let (server, [admin, member, _]) = TestServer::start("c75-w1-fifo", Some(endpoint(lidarr.address)));
    server.configure(&server.redeem(admin, 1, TEST_PAGE));
    let dev1 = server.redeem(member, 2, "");
    let dev2 = server.sign_in(SignInCredential::Password {
        email: dev1.signed_in.person.email.clone(),
        password: Password::presented(PASSWORD).unwrap(),
    }, 3, "");
    // Populate dev2's offer book for Quillon Vane (artist) and Glass Orchard (album).
    assert!(matches!(server.call(&dev2, Call::FindArtists { search: Search::new("Quillon Vane").unwrap(), after: None }), Answer::FoundArtists { .. }));
    let offer = server.offer(&dev2);
    let glass = BatchLine { artist: "Quillon Vane".into(), album: "Glass Orchard".into(), song: "First Light".into() };
    let coast = BatchLine { artist: "Paper Tides".into(), album: "Quiet Coast".into(), song: "Still Water".into() };

    // Batch 1 (singles=true) saves "new", sets "none", and enters settle() (~10 s QUIET).
    let b1 = begun(server.call(&dev1, begin(1, Change::Batch { singles: true, lines: vec![glass.clone()] })));
    lidarr.wait_for_call("PUT artist/5");
    assert_eq!(lock(&lidarr.state).new_releases.as_deref(), Some("none"));

    // While Batch 1 is working/settling, submit AddArtist (Finding 1), single Request (Finding 2), and Batch 2!
    let add_artist = begun(server.call(&dev2, begin(1, Change::AddArtist { artist: MusicBrainzId::new(ARTIST).unwrap() })));
    let single_req = begun(server.call(&dev2, begin(2, Change::Request { offer })));
    let b2 = begun(server.call(&dev1, begin(2, Change::Batch { singles: false, lines: vec![coast] })));

    // All three are accepted and MUST wait in Queued/BatchQueued while Batch 1 settles.
    let q = queue_of(&server, &dev2);
    assert_eq!(q.iter().map(|i| (i.job, i.state)).collect::<Vec<_>>(), vec![
        (b1, QueueState::BatchWorking { added: 0, total: 1 }),
        (add_artist, QueueState::Queued),
        (single_req, QueueState::Queued),
        (b2, QueueState::BatchQueued { total: 1 }),
    ]);

    // Wait for Batch 1 to finish settling (restoring "new"), then AddArtist sets "all", then single_req & b2 run FIFO.
    let until = Instant::now() + Duration::from_secs(24);
    loop {
        match server.call(&dev1, Call::After { job: b1 }) {
            Answer::Working => {
                // While Batch 1 is unfinished, AddArtist has NOT overwritten artist/5 to "all".
                assert_ne!(lock(&lidarr.state).new_releases.as_deref(), Some("all"));
            }
            Answer::Done { result: Completed::Batch } => break,
            other => panic!("unexpected b1 outcome: {other:?}"),
        }
        assert!(Instant::now() < until, "batch 1 did not finish settling");
        thread::sleep(Duration::from_millis(50));
    }
    assert!(matches!(server.done(&dev2, add_artist), Completed::ArtistAdded { .. }));
    assert_eq!(lock(&lidarr.state).new_releases.as_deref(), Some("all"));
    assert_eq!(server.done(&dev2, single_req), Completed::Requested { placed: false });
    assert_eq!(server.done(&dev1, b2), Completed::Batch);
    assert!(queue_of(&server, &dev2).is_empty());
    // Placement ownership from Batch 1 is intact: the requester can still cancel Glass Orchard.
    let cancel = begun(server.call(&dev1, begin(9, cancelled())));
    assert_eq!(server.done(&dev1, cancel), Completed::Cancelled);
    lidarr.assert_no_write_overlap();
}

#[test]
fn parked_batch_allows_single_holds_next_batch_and_distinguishes_device_in_queue() {
    let lidarr = MockLidarr::start();
    lock(&lidarr.state).mutation_delay_ms = 20;
    let (server, [admin, member, _]) = TestServer::start("c75-w1-f5-parked", Some(endpoint(lidarr.address)));
    server.configure(&server.redeem(admin, 1, TEST_PAGE));
    let dev1 = server.redeem(member, 2, "");
    let dev2 = server.sign_in(SignInCredential::Password {
        email: dev1.signed_in.person.email.clone(),
        password: Password::presented(PASSWORD).unwrap(),
    }, 3, "");
    let offer = server.offer(&dev2);

    // Batch 1 parks at stage = PARKED.
    let b1 = begun(server.call(&dev1, begin(1, Change::Batch {
        singles: false,
        lines: vec![BatchLine { artist: "Quillon Vane".into(), album: String::new(), song: "First Light".into() }],
    })));
    // F5: dev1 (submitting session) gets can_resolve=true; dev2 (other device) gets can_resolve=false!
    waiting_for("parked batch visible with per-device can_resolve", || {
        queue_of(&server, &dev1).iter().any(|i| {
            i.job == b1 && i.state == QueueState::WaitingForYou { pending: 1, total: 1, can_resolve: true }
        }) && queue_of(&server, &dev2).iter().any(|i| {
            i.job == b1 && i.state == QueueState::WaitingForYou { pending: 1, total: 1, can_resolve: false }
        })
    });

    // W1: While Batch 1 sits PARKED, a 2nd batch WAITS behind it, while a single Request runs!
    let b2 = begun(server.call(&dev1, begin(2, Change::Batch {
        singles: false,
        lines: vec![BatchLine { artist: "Quillon Vane".into(), album: "Glass Orchard".into(), song: "First Light".into() }],
    })));
    let single = begun(server.call(&dev2, begin(1, Change::Request { offer })));
    assert_eq!(server.done(&dev2, single), Completed::Requested { placed: true });
    thread::sleep(Duration::from_millis(120));
    assert!(matches!(server.call(&dev1, Call::After { job: b2 }), Answer::Working));
    assert!(queue_of(&server, &dev2).iter().any(|i| i.job == b2 && i.state == QueueState::BatchQueued { total: 1 }));

    // Resolving Batch 1 lets Batch 1 finish and THEN Batch 2 run and finish.
    assert!(matches!(server.call(&dev1, Call::ResolveBatchLine { job: b1, index: 0, release: None }), Answer::BatchResolutionAccepted));
    assert_eq!(server.done(&dev1, b1), Completed::Batch);
    assert_eq!(server.done(&dev1, b2), Completed::Batch);
    assert!(queue_of(&server, &dev2).is_empty());
    lidarr.assert_no_write_overlap();
}

#[test]
fn batch_outage_while_health_ok_bounds_at_thirty_returns_pre_and_post_write_and_unblocks_next_job() {
    // Oracle 2 (E2 & E3): persistent 504 while /system/status=200 with zero progress ends on
    // attempt 31 (and NOT before), unworked lines carry NotDealtWith (never LidarrUnavailable),
    // and the account's next queued job then starts.
    let lidarr = MockLidarr::start();
    lock(&lidarr.state).fail_album_lookup = true;
    let (server, [admin, member, _]) = TestServer::start("c75-e2-oracle2", Some(endpoint(lidarr.address)));
    server.configure(&server.redeem(admin, 1, TEST_PAGE));
    let member = server.redeem(member, 2, "");
    let line = BatchLine { artist: "Quillon Vane".into(), album: "Glass Orchard".into(), song: "First Light".into() };
    let db = Connection::open(server.root.join("data/nexus.db")).unwrap();

    let b1 = begun(server.call(&member, begin(1, Change::Batch { singles: false, lines: vec![line.clone()] })));
    let b2 = begun(server.call(&member, begin(2, Change::Batch { singles: false, lines: vec![line.clone()] })));
    for attempt in 1..=30usize {
        lidarr.wait_for_calls("GET album/lookup?term=Glass%20Orchard%20Quillon%20Vane", attempt);
        waiting_for("batch returned to QUEUED", || {
            queue_of(&server, &member).iter().any(|i| i.job == b1 && i.state == QueueState::BatchQueued { total: 1 })
        });
        let work: Vec<u8> = db.query_row("SELECT work FROM requests_jobs WHERE id = ?1", [row_id(b1).unwrap()], |r| r.get(0)).unwrap();
        assert_eq!(decode::<Plan>(&work).unwrap().returns as usize, attempt, "returns after attempt {attempt}");
        assert!(matches!(server.call(&member, Call::After { job: b1 }), Answer::Working), "must not end before attempt 31 (at {attempt})");
        probe_now(&server);
    }
    lidarr.wait_for_calls("GET album/lookup?term=Glass%20Orchard%20Quillon%20Vane", 31);
    let pre_outcome = server.outcome(&member, b1);
    let pre_lines = match server.call(&member, Call::BatchLines { job: b1, after: None }) {
        Answer::BatchLines { lines, .. } => lines.into_iter().map(|l| l.progress).collect::<Vec<_>>(),
        other => panic!("unexpected: {other:?}"),
    };
    let pre_sentence = match &pre_lines[0] {
        BatchLineProgress::Failed { reason, .. } => Some(reason.app_sentence()),
        _ => None,
    };
    assert_eq!(pre_outcome, Err(Refusal::NotDealtWith));
    assert_eq!(pre_sentence.as_deref(), Some("The Nexus server couldn't deal with the request."));
    // Lift the 504 fault -> Batch 2 (which waited behind b1) immediately runs and finishes!
    lock(&lidarr.state).fail_album_lookup = false;
    probe_now(&server);
    let b2_outcome = server.done(&member, b2);
    assert_eq!(b2_outcome, Completed::Batch);
    eprintln!("ORACLE2_PREWRITE: ended_on_attempt=31 outcome={pre_outcome:?} line_sentence={pre_sentence:?} next_job={b2_outcome:?}");

    // Part B: post-write MAY_HAVE_CHANGED recovery failure while health is 200 -> 30 recovery returns then NotDealtWith on attempt 31.
    lock(&lidarr.state).second_artist = true;
    lock(&lidarr.state).monitored = false;
    lock(&lidarr.state).other_monitored = false;
    lidarr.take_calls();
    lidarr.hold_response(Some(("PUT", "/api/v1/album/monitor")));
    let coast = BatchLine { artist: "Paper Tides".into(), album: "Quiet Coast".into(), song: "Still Water".into() };
    let b3 = begun(server.call(&member, begin(3, Change::Batch {
        singles: false,
        lines: vec![line.clone(), coast],
    })));
    lidarr.wait_for_call("PUT album/monitor");
    // Group 1 wrote (stage == MAY_HAVE_CHANGED); fail group 2's GET album?artistId=6 with 504 on all 31 attempts while health stays 200.
    lock(&lidarr.state).fail_album_list = true;
    lidarr.hold_response(None);
    for attempt in 1..=30usize {
        waiting_for("post-write return count incremented", || {
            let work: Vec<u8> = db.query_row("SELECT work FROM requests_jobs WHERE id = ?1", [row_id(b3).unwrap()], |r| r.get(0)).unwrap();
            decode::<Plan>(&work).unwrap().returns as usize >= attempt
        });
        assert!(matches!(server.call(&member, Call::After { job: b3 }), Answer::Working), "post-write must not end at {attempt}");
        probe_now(&server);
    }
    let post_outcome = server.outcome(&member, b3);
    assert_eq!(post_outcome, Err(Refusal::NotDealtWith));
    assert!(matches!(server.call(&member, Call::BatchLines { job: b3, after: None }),
        Answer::BatchLines { lines, .. }
            if matches!(lines[0].progress, BatchLineProgress::Done { .. })
            && matches!(lines[1].progress, BatchLineProgress::Failed { reason: Refusal::NotDealtWith, .. })));
    lock(&lidarr.state).fail_album_list = false;
    let b5 = begun(server.call(&member, begin(5, Change::Batch { singles: false, lines: vec![line] })));
    assert_eq!(server.done(&member, b5), Completed::Batch);
    eprintln!("ORACLE2_POSTWRITE: ended_on_attempt=31 outcome={post_outcome:?} line0=Done line1=Failed(NotDealtWith) next_job=Batch");
}

#[test]
fn batch_20_lines_with_one_timeout_per_attempt_completes_all_done_and_returns_never_exceeds_one() {
    // Oracle 1 (E1): 20-line batch across 20 artists where GET /api/v1/artist times out once
    // in every attempt (status=200 throughout) after 1 line completes -> every line ends Done,
    // no line fails for the outage, the batch completes, and Plan.returns never passes 1.
    let lidarr = MockLidarr::start();
    {
        let mut s = lock(&lidarr.state);
        for i in 1..=20i64 {
            let aid = 100 + i;
            let ambid = format!("40000000-0000-4000-8000-{i:012}");
            let aname = format!("BatchArtist{i:02}");
            let id = 200 + i;
            let mbid = format!("50000000-0000-4000-8000-{i:012}");
            let title = format!("BatchAlbum{i:02}");
            s.many_artists.push((aid, ambid, aname, id, mbid, title, false));
        }
        s.fail_artist_after_monitor = true;
    }
    let (server, [admin, member, _]) = TestServer::start("c75-e1-oracle1", Some(endpoint(lidarr.address)));
    server.configure(&server.redeem(admin, 1, TEST_PAGE));
    let member = server.redeem(member, 2, "");
    let lines: Vec<_> = (1..=20).map(|i| BatchLine {
        artist: format!("BatchArtist{i:02}"),
        album: format!("BatchAlbum{i:02}"),
        song: format!("Track {i:02}"),
    }).collect();
    let db = Connection::open(server.root.join("data/nexus.db")).unwrap();

    let b1 = begun(server.call(&member, begin(1, Change::Batch { singles: false, lines })));
    let mut max_returns = 0u8;
    let mut returns_woken = 0usize;
    let until = Instant::now() + Duration::from_secs(60);
    loop {
        let (stage, work): (i64, Vec<u8>) = db.query_row(
            "SELECT stage, work FROM requests_jobs WHERE id = ?1", [row_id(b1).unwrap()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        ).unwrap();
        let ret = decode::<Plan>(&work).unwrap().returns;
        max_returns = max_returns.max(ret);
        if stage == FINISHED {
            break;
        }
        if lock(&server.shell.as_ref().unwrap().upgrade().unwrap().requests().unwrap().rooms).jobs.is_empty() && ret > 0 {
            returns_woken += 1;
            probe_now(&server);
        }
        assert!(Instant::now() < until, "20-line batch did not finish (max_returns={max_returns}, woken={returns_woken})");
        thread::sleep(Duration::from_millis(10));
    }
    let outcome = server.done(&member, b1);
    let line_states = match server.call(&member, Call::BatchLines { job: b1, after: None }) {
        Answer::BatchLines { lines, .. } => lines.into_iter().map(|l| l.progress).collect::<Vec<_>>(),
        other => panic!("unexpected: {other:?}"),
    };
    let done_count = line_states.iter().filter(|p| matches!(p, BatchLineProgress::Done { .. })).count();
    let failed_count = line_states.iter().filter(|p| matches!(p, BatchLineProgress::Failed { .. })).count();
    eprintln!("ORACLE1: outcome={outcome:?} done_lines={done_count}/20 failed_lines={failed_count} max_returns_seen={max_returns} returns_woken={returns_woken}");
    assert_eq!(outcome, Completed::Batch);
    assert_eq!(done_count, 20);
    assert_eq!(failed_count, 0);
    assert!(returns_woken >= 19, "expected one timeout per attempt across 20 lines, got {returns_woken}");
    assert!(max_returns <= 1, "Plan.returns must never exceed 1 when each attempt completes a line, saw {max_returns}");
}

#[test]
fn restart_between_f3_returns_persists_count_and_started_pre_write_resumes() {
    let lidarr = MockLidarr::start();
    let (mut server, [admin, member, _]) = TestServer::start_child("c75-f3-restart", lidarr.address);
    server.configure(&server.redeem(admin, 1, TEST_PAGE));
    let member = server.redeem(member, 2, "");
    lock(&lidarr.state).fail_album_lookup = true;
    let line = BatchLine { artist: "Quillon Vane".into(), album: "Glass Orchard".into(), song: "First Light".into() };

    let b1 = begun(server.call(&member, begin(1, Change::Batch { singles: false, lines: vec![line] })));
    lidarr.wait_for_call("GET album/lookup?term=Glass%20Orchard%20Quillon%20Vane");
    let db = Connection::open(server.root.join("data/nexus.db")).unwrap();
    waiting_for("returns persisted at 1 before restart", || {
        let work: Vec<u8> = db.query_row("SELECT work FROM requests_jobs WHERE id = ?1", [row_id(b1).unwrap()], |r| r.get(0)).unwrap();
        decode::<Plan>(&work).unwrap().returns == 1
    });

    // Restart server between return 1 and return 2: returns MUST increment to 2 (not reset to 1)!
    server.kill_child();
    server.launch(lidarr.address);
    lidarr.wait_for_calls("GET album/lookup?term=Glass%20Orchard%20Quillon%20Vane", 2);
    waiting_for("returns incremented to 2 after restart", || {
        let work: Vec<u8> = db.query_row("SELECT work FROM requests_jobs WHERE id = ?1", [row_id(b1).unwrap()], |r| r.get(0)).unwrap();
        decode::<Plan>(&work).unwrap().returns == 2
    });

    // Lift fault, restart once more -> b1 succeeds cleanly; also verify STARTED pre-write single resumes after cut.
    lock(&lidarr.state).fail_album_lookup = false;
    server.kill_child();
    server.launch(lidarr.address);
    assert_eq!(server.done(&member, b1), Completed::Batch);
    let final_returns: u8 = {
        let work: Vec<u8> = db.query_row("SELECT work FROM requests_jobs WHERE id = ?1", [row_id(b1).unwrap()], |r| r.get(0)).unwrap();
        decode::<Plan>(&work).unwrap().returns
    };
    eprintln!("ORACLE3_RESTART: persisted_before=1 persisted_after_restart=2 final_after_done={final_returns}");
    assert_eq!(final_returns, 0, "completing line must reset Plan.returns back to 0");

    // Cut a single job after claim (STARTED) and BEFORE its first write (held on GET artist).
    let offer = server.offer(&member);
    lidarr.take_calls();
    lidarr.hold_response(Some(("GET", "/api/v1/artist")));
    let s1 = begun(server.call(&member, begin(2, Change::Request { offer })));
    lidarr.wait_for_call("GET artist");
    let stage: i64 = db.query_row("SELECT stage FROM requests_jobs WHERE id = ?1", [row_id(s1).unwrap()], |r| r.get(0)).unwrap();
    assert_eq!(stage, STARTED);
    server.kill_child();
    lidarr.hold_response(None);
    server.launch(lidarr.address);
    assert!(matches!(server.done(&member, s1), Completed::Requested { .. }));
}

#[test]
fn may_have_changed_single_recovers_ownership_when_switched_off_or_signed_out() {
    // F4(i): single wrote PUT album/monitor, server died before commit, then while Lidarr was down
    // admin switched Requests off (case 1) or member signed out (case 2). Recovery MUST still
    // run before access/session checks so ownership is committed.
    let lidarr = MockLidarr::start();
    seed_extra(&lidarr, 2);
    let (mut server, [admin, one, two]) = TestServer::start_child("c75-f4-recover", lidarr.address);
    let page = server.redeem(admin, 1, TEST_PAGE);
    server.configure(&page);
    let one = server.redeem(one, 2, "");
    let two = server.redeem(two, 3, "");
    let offers1 = offers_extra(&server, &one);

    // Case 1: switch Requests off while `one`'s job is MAY_HAVE_CHANGED and Lidarr is down.
    lidarr.hold_response(Some(("PUT", "/api/v1/album/monitor")));
    let j1 = begun(server.call(&one, begin(1, Change::Request { offer: offers1[0].clone() })));
    lidarr.wait_for_call("PUT album/monitor");
    server.kill_child();
    lock(&lidarr.state).status_down = true;
    lidarr.hold_response(None);
    server.launch(lidarr.address);
    server.set_switch(&page, &one, false);
    lock(&lidarr.state).status_down = false;
    server.kill_child();
    server.launch(lidarr.address);
    server.set_switch(&page, &one, true);
    assert_eq!(server.done(&one, j1), Completed::Requested { placed: true });
    assert!(matches!(server.call(&one, Call::AskedHistory { after: None }),
        Answer::AskedHistory { rows, .. } if rows.len() == 1 && rows[0].release == offers1[0].0));
    let c1 = begun(server.call(&one, begin(9, Change::Cancel { album: LidarrNumber::new(101).unwrap(), release: offers1[0].0.clone() })));
    assert_eq!(server.done(&one, c1), Completed::Cancelled);

    // Case 2: sign out `two`'s session while `two`'s job is MAY_HAVE_CHANGED and Lidarr is down.
    let offers2 = offers_extra(&server, &two);
    lidarr.take_calls();
    lidarr.hold_response(Some(("PUT", "/api/v1/album/monitor")));
    let j2 = begun(server.call(&two, begin(1, Change::Request { offer: offers2[1].clone() })));
    lidarr.wait_for_call("PUT album/monitor");
    server.kill_child();
    lock(&lidarr.state).status_down = true;
    lidarr.hold_response(None);
    server.launch(lidarr.address);
    let sign_out = account::encode(&account::SignOut {
        head: RequestHead { speaks: SPEAKS, restore: two.restore },
        request_id: account::RequestId::new(1).unwrap(),
        revoke: None,
    }).unwrap();
    assert_eq!(server.post(account::SIGN_OUT, Some(&two.signed_in), "", sign_out.bytes()).0, 200);
    lock(&lidarr.state).status_down = false;
    server.kill_child();
    server.launch(lidarr.address);
    let two_fresh = server.sign_in(SignInCredential::Password {
        email: two.signed_in.person.email.clone(),
        password: Password::presented(PASSWORD).unwrap(),
    }, 4, "");
    assert_eq!(server.done(&two_fresh, j2), Completed::Requested { placed: true });
    assert!(matches!(server.call(&two_fresh, Call::AskedHistory { after: None }),
        Answer::AskedHistory { rows, .. } if rows.len() == 1 && rows[0].release == offers2[1].0));
}

#[test]
fn claimed_single_rechecks_access_and_session_immediately_before_first_write() {
    // F4(ii): single job is already claimed (STARTED) and waiting for self.mutation behind
    // another account's job. Switching Requests off or signing out before its first write
    // MUST abort before any Lidarr write and fail cleanly with SwitchedOff / NotSignedIn.
    let lidarr = MockLidarr::start();
    seed_extra(&lidarr, 3);
    let (server, [admin, blocker, victim]) = TestServer::start("c75-f4-prewrite", Some(endpoint(lidarr.address)));
    let page = server.redeem(admin, 1, TEST_PAGE);
    server.configure(&page);
    let blocker = server.redeem(blocker, 2, "");
    let victim = server.redeem(victim, 3, "");
    let offers_b = offers_extra(&server, &blocker);
    let offers_v = offers_extra(&server, &victim);
    let backend = server.accounts.as_ref().unwrap().backend;
    let (waiting, waited) = std::sync::mpsc::channel();
    lock(&MUTATION_WAITS).insert(backend, waiting);
    let _watch = MutationsObserved(backend);

    // Hold blocker's monitor write so victim's job gets claimed (STARTED) and blocks on self.mutation.
    lidarr.hold_response(Some(("PUT", "/api/v1/album/monitor")));
    let b_job = begun(server.call(&blocker, begin(1, Change::Request { offer: offers_b[0].clone() })));
    lidarr.wait_for_call("PUT album/monitor");
    let v_job = begun(server.call(&victim, begin(1, Change::Request { offer: offers_v[1].clone() })));
    assert_eq!(waited.recv_timeout(Duration::from_secs(4)).unwrap(), row_id(v_job).unwrap());

    // Switch Requests off for victim while v_job is already STARTED & waiting for mutation!
    server.set_switch(&page, &victim, false);
    lidarr.hold_response(None);
    assert_eq!(server.done(&blocker, b_job), Completed::Requested { placed: true });
    let db = Connection::open(server.root.join("data/nexus.db")).unwrap();
    waiting_for("v_job failed SwitchedOff before first write", || {
        let row: (i64, Option<String>) = db.query_row(
            "SELECT stage, result FROM requests_jobs WHERE id = ?1", [row_id(v_job).unwrap()],
            |r| Ok((r.get(0).unwrap(), r.get(1).unwrap())),
        ).unwrap();
        row.0 == FINISHED && matches!(row.1.as_deref().and_then(|t| read_job_result(t).ok()), Some(JobResult::Failed(Refusal::SwitchedOff)))
    });
    // Victim's album (102) was NEVER written to Lidarr!
    assert_eq!(lock(&lidarr.state).monitored_order, [101]);

    // Same check for sign-out while STARTED & waiting for mutation!
    server.set_switch(&page, &victim, true);
    let victim_other = server.sign_in(SignInCredential::Password {
        email: victim.signed_in.person.email.clone(),
        password: Password::presented(PASSWORD).unwrap(),
    }, 5, "");
    lidarr.hold_response(Some(("PUT", "/api/v1/album/monitor")));
    let b2 = begun(server.call(&blocker, begin(2, Change::Request { offer: offers_b[1].clone() })));
    lidarr.wait_for_calls("PUT album/monitor", 2);
    let v2 = begun(server.call(&victim, begin(2, Change::Request { offer: offers_v[2].clone() })));
    assert_eq!(waited.recv_timeout(Duration::from_secs(4)).unwrap(), row_id(v2).unwrap());
    let sign_out = account::encode(&account::SignOut {
        head: RequestHead { speaks: SPEAKS, restore: victim.restore },
        request_id: account::RequestId::new(1).unwrap(),
        revoke: None,
    }).unwrap();
    assert_eq!(server.post(account::SIGN_OUT, Some(&victim.signed_in), "", sign_out.bytes()).0, 200);
    lidarr.hold_response(None);
    assert_eq!(server.done(&blocker, b2), Completed::Requested { placed: true });
    assert_eq!(server.outcome(&victim_other, v2), Err(Refusal::NotSignedIn));
    assert_eq!(lock(&lidarr.state).monitored_order, [101, 102]);
}

#[test]
fn failed_add_artist_is_not_hidden_by_newer_album_request_of_same_artist() {
    // F8: a failed AddArtist row is keyed by (QueuedKind::Artist, artist_id) and MUST NOT be
    // superseded by a newer album Request for the same artist.
    let lidarr = MockLidarr::start();
    let (server, [admin, member, _]) = TestServer::start("c75-f8", Some(endpoint(lidarr.address)));
    server.configure(&server.redeem(admin, 1, TEST_PAGE));
    let member = server.redeem(member, 2, "");
    let offer = server.offer(&member);
    let accounts = server.accounts.as_ref().unwrap().clone();
    let actor_id = member.signed_in.person.id;
    let restore = member.restore;
    let failed_artist = runtime().block_on(accounts.desk.ask(move |keeper| {
        let at = keeper.clock(now()).effective();
        let text = serde_json::to_string(&FinishedJob { finished_ms: at, result: JobResult::Failed(Refusal::LidarrUnavailable) }).unwrap();
        let change = encode(&Change::AddArtist { artist: MusicBrainzId::new(ARTIST).unwrap() }).unwrap();
        let plan = encode(&Plan { binding: [0; 32], revision: 0, artist: None, offers: Vec::new(), listed: Vec::new(), added_artist: None, placements: Vec::new(), prepared_batch: None, returns: 3 }).unwrap();
        keeper.write_data(now(), |tx| {
            tx.execute(
                "INSERT INTO requests_jobs (restore, account, session, request, change, work, stage, result) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![sql(restore).unwrap(), sql(actor_id.get()).unwrap(), 1i64, 888u64.to_be_bytes().as_slice(), change, plan, FINISHED, text],
            )?;
            Ok((job_id(tx.last_insert_rowid()).unwrap(), true))
        }).unwrap()
    })).unwrap();

    // Newer album Request for an album by the same ARTIST succeeds: failed AddArtist stays visible!
    let album_job = begun(server.call(&member, begin(1, Change::Request { offer })));
    assert_eq!(server.done(&member, album_job), Completed::Requested { placed: true });
    let shown = queue_of(&server, &member);
    assert!(shown.iter().any(|i| i.job == failed_artist && i.kind == QueuedKind::Artist
        && i.state == QueueState::Failed { reason: Refusal::LidarrUnavailable }));

    // A newer AddArtist for the SAME artist DOES supersede the old failed AddArtist row!
    assert!(matches!(server.call(&member, Call::FindArtists { search: Search::new("Quillon Vane").unwrap(), after: None }), Answer::FoundArtists { .. }));
    let retry = begun(server.call(&member, begin(2, Change::AddArtist { artist: MusicBrainzId::new(ARTIST).unwrap() })));
    assert!(matches!(server.done(&member, retry), Completed::ArtistAdded { .. }));
    assert!(!queue_of(&server, &member).iter().any(|i| i.job == failed_artist));
}

#[test]
fn batch_ceilings_are_10_per_account_40_server_wide_independent_of_singles() {
    let (root, mut keeper, _) = fixture::<6>("c75-r8-batch-ceilings");
    let make_actor = |acct: u64, restore: u64| Actor {
        account: AccountId::new(acct).unwrap(),
        session: SessionId::new(acct).unwrap(),
        admin_page: false,
        restore,
        now: now(),
    };
    let restore = keeper.restore();
    let plan = Plan { binding: [0; 32], revision: 0, artist: None, offers: Vec::new(), listed: Vec::new(), added_artist: None, placements: Vec::new(), prepared_batch: None, returns: 0 };
    let batch = Change::Batch {
        singles: false,
        lines: vec![BatchLine { artist: "Quillon Vane".into(), album: "Glass Orchard".into(), song: "First Light".into() }],
    };
    let batch_bytes = encode(&batch).unwrap();
    let mut req = 1u64;
    let mut push_batch = |keeper: &mut Keeper, acct: u64| -> Result<JobId, Refusal> {
        req += 1;
        enqueue(keeper, make_actor(acct, restore), wire::RequestId::new(req).unwrap(), &batch, &batch_bytes, &plan)
    };

    // Account 1: 10 batches accepted, 11th -> Busy; singles remain independent and accepted.
    let mut acct1_jobs = Vec::new();
    for _ in 0..wire::BATCH_QUEUE_PER_ACCOUNT {
        acct1_jobs.push(push_batch(&mut keeper, 1).unwrap());
    }
    assert_eq!(push_batch(&mut keeper, 1), Err(Refusal::Busy));
    let single = Change::Request { offer: wire::OfferName(MusicBrainzId::new(ALBUM).unwrap()) };
    assert!(enqueue(&mut keeper, make_actor(1, restore), wire::RequestId::new(9001).unwrap(), &single, &encode(&single).unwrap(), &plan).is_ok());

    // Cancelling one queued batch frees a slot for account 1.
    assert_eq!(cancel_queued(&mut keeper, make_actor(1, restore), acct1_jobs[0], &Mutex::default()), Ok(()));
    assert!(push_batch(&mut keeper, 1).is_ok());
    assert_eq!(push_batch(&mut keeper, 1), Err(Refusal::Busy));

    // Accounts 2, 3, 4 fill up to 40 server-wide; 41st (account 5) -> Busy; account 5 single still accepted.
    for acct in 2..=4u64 {
        for _ in 0..wire::BATCH_QUEUE_PER_ACCOUNT {
            push_batch(&mut keeper, acct).unwrap();
        }
    }
    assert_eq!(push_batch(&mut keeper, 5), Err(Refusal::Busy));
    assert!(enqueue(&mut keeper, make_actor(5, restore), wire::RequestId::new(9002).unwrap(), &single, &encode(&single).unwrap(), &plan).is_ok());
    keeper.close();
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn parked_batch_expired_after_restart_does_not_overtake_in_work_cancel() {
    // S3 (replay 3): Account owns Glass Orchard; Batch A parks (line 0 found Glass Orchard,
    // line 1 needs resolution); single B cancels Glass Orchard, Lidarr applies unmonitor,
    // server dies before committing B (MAY_HAVE_CHANGED); A's parked choice expires; restart:
    // B (already in work) MUST claim and recover BEFORE A resumes.
    let lidarr = MockLidarr::start();
    let (mut server, [admin, member, _]) = TestServer::start_child("c75-s3-parked-restart", lidarr.address);
    server.configure(&server.redeem(admin, 1, TEST_PAGE));
    let member = server.redeem(member, 2, "");
    let offer = server.offer(&member);
    let initial = begun(server.call(&member, begin(1, Change::Request { offer })));
    assert_eq!(server.done(&member, initial), Completed::Requested { placed: true });
    assert!(lock(&lidarr.state).monitored);

    // Park Batch A with found Glass Orchard + an unresolved second line.
    let batch_a = begun(server.call(&member, begin(2, Change::Batch {
        singles: false,
        lines: vec![
            BatchLine { artist: "Quillon Vane".into(), album: "Glass Orchard".into(), song: "First Light".into() },
            BatchLine { artist: "Quillon Vane".into(), album: String::new(), song: "First Light".into() },
        ],
    })));
    waiting_for("batch A parked", || {
        queue_of(&server, &member).iter().any(|i| i.job == batch_a && matches!(i.state, QueueState::WaitingForYou { pending: 1, total: 2, can_resolve: true }))
    });

    // While A is parked, start single Cancel B of Glass Orchard; cut server right after Lidarr unmonitors.
    lidarr.take_calls();
    lidarr.hold_response(Some(("PUT", "/api/v1/album/monitor")));
    let cancel_b = begun(server.call(&member, begin(3, cancelled())));
    lidarr.wait_for_call("PUT album/monitor");
    assert!(!lock(&lidarr.state).monitored, "Lidarr must have applied unmonitor before crash");
    server.kill_child();
    lidarr.hold_response(None);

    // Expire A's parked choice on disk so A is immediately eligible on restart, while B is MAY_HAVE_CHANGED.
    let db = Connection::open(server.root.join("data/nexus.db")).unwrap();
    let b_stage: i64 = db.query_row("SELECT stage FROM requests_jobs WHERE id = ?1", [row_id(cancel_b).unwrap()], |r| r.get(0)).unwrap();
    assert_eq!(b_stage, MAY_HAVE_CHANGED);
    let raw: String = db.query_row("SELECT progress FROM requests_lines WHERE job = ?1 AND line = 1", [row_id(batch_a).unwrap()], |r| r.get(0)).unwrap();
    let mut saved: SavedLine = serde_json::from_str(&raw).unwrap();
    saved.awaiting_ms = Some(1);
    db.execute("UPDATE requests_lines SET progress = ?1 WHERE job = ?2 AND line = 1",
        params![serde_json::to_string(&saved).unwrap(), row_id(batch_a).unwrap()]).unwrap();
    drop(db);

    lidarr.take_calls();
    server.launch(lidarr.address);
    // B MUST recover FIRST and succeed (Cancelled), before A resumes and re-monitors Glass Orchard!
    assert_eq!(server.done(&member, cancel_b), Completed::Cancelled);
    assert_eq!(server.done(&member, batch_a), Completed::Batch);
    let calls = lidarr.take_calls();
    let b_observe = calls.iter().position(|c| c.starts_with("GET wanted/missing")).expect("B recovery read");
    let a_monitor = calls.iter().position(|c| c == "PUT album/monitor").expect("A monitor write");
    assert!(b_observe < a_monitor, "B recovery ({b_observe}) must run before A monitor ({a_monitor}): {calls:?}");
}

#[test]
fn revoked_fresh_request_and_batch_without_write_add_no_owner_and_keep_first_cancel() {
    // S4 (replay 4): fresh ownership with no applied Lidarr effect (placed=false) must NOT
    // be recorded when access or submitting session is gone by SQLite commit.
    // Part 1: single Request by member 2 signs out while waiting on self.mutation.
    let lidarr = MockLidarr::start();
    seed_extra(&lidarr, 2);
    let (server, [admin, first, second]) = TestServer::start("c75-s4-revoked", Some(endpoint(lidarr.address)));
    let page = server.redeem(admin, 1, TEST_PAGE);
    server.configure(&page);
    let first = server.redeem(first, 2, "");
    let second = server.redeem(second, 3, "");
    let second_other = server.sign_in(SignInCredential::Password {
        email: second.signed_in.person.email.clone(),
        password: Password::presented(PASSWORD).unwrap(),
    }, 4, "");
    let offers1 = offers_extra(&server, &first);
    let offers2 = offers_extra(&server, &second);
    let p1 = begun(server.call(&first, begin(1, Change::Request { offer: offers1[0].clone() })));
    assert_eq!(server.done(&first, p1), Completed::Requested { placed: true });

    // Hold first's write on album 102 so second's Request for already-wanted 101 blocks on self.mutation.
    let backend = server.accounts.as_ref().unwrap().backend;
    let (waiting, waited) = std::sync::mpsc::channel();
    lock(&MUTATION_WAITS).insert(backend, waiting);
    let _watch = MutationsObserved(backend);
    lidarr.hold_response(Some(("PUT", "/api/v1/album/monitor")));
    let hold_job = begun(server.call(&first, begin(2, Change::Request { offer: offers1[1].clone() })));
    lidarr.wait_for_calls("PUT album/monitor", 2);
    let s2_job = begun(server.call(&second, begin(1, Change::Request { offer: offers2[0].clone() })));
    assert_eq!(waited.recv_timeout(Duration::from_secs(4)).unwrap(), row_id(s2_job).unwrap());

    // Sign second's submitting session out while waiting on mutation mutex!
    let sign_out = account::encode(&account::SignOut {
        head: RequestHead { speaks: SPEAKS, restore: second.restore },
        request_id: account::RequestId::new(1).unwrap(),
        revoke: None,
    }).unwrap();
    assert_eq!(server.post(account::SIGN_OUT, Some(&second.signed_in), "", sign_out.bytes()).0, 200);
    lidarr.hold_response(None);
    assert_eq!(server.done(&first, hold_job), Completed::Requested { placed: true });
    assert_eq!(server.outcome(&second_other, s2_job), Err(Refusal::NotSignedIn));
    assert!(matches!(server.call(&second_other, Call::AskedHistory { after: None }),
        Answer::AskedHistory { rows, .. } if rows.is_empty()));
    // First member can STILL cancel album 101 (NOT AskedByOthers)!
    let c1 = begun(server.call(&first, begin(3, Change::Cancel { album: LidarrNumber::new(101).unwrap(), release: offers1[0].0.clone() })));
    assert_eq!(server.done(&first, c1), Completed::Cancelled);

    // Part 2: fresh batch line Done for already-wanted Glass Orchard switched off before checkpoint.
    let offer_glass = server.offer(&first);
    let g1 = begun(server.call(&first, begin(4, Change::Request { offer: offer_glass })));
    assert_eq!(server.done(&first, g1), Completed::Requested { placed: true });
    lidarr.take_calls();
    lidarr.hold_response(Some(("GET", "/api/v1/album?artistId=5")));
    let b2 = begun(server.call(&second_other, begin(2, Change::Batch {
        singles: false,
        lines: vec![BatchLine { artist: "Quillon Vane".into(), album: "Glass Orchard".into(), song: "First Light".into() }],
    })));
    lidarr.wait_for_call("GET album?artistId=5");
    // Group check_access() already passed; now switch Requests OFF for second before checkpoint!
    server.set_switch(&page, &second_other, false);
    lidarr.hold_response(None);
    let db = Connection::open(server.root.join("data/nexus.db")).unwrap();
    waiting_for("batch b2 failed SwitchedOff without recording owner", || {
        let row: (i64, Option<String>) = db.query_row(
            "SELECT stage, result FROM requests_jobs WHERE id = ?1", [row_id(b2).unwrap()],
            |r| Ok((r.get(0).unwrap(), r.get(1).unwrap())),
        ).unwrap();
        row.0 == FINISHED && matches!(row.1.as_deref().and_then(|t| read_job_result(t).ok()), Some(JobResult::Failed(Refusal::SwitchedOff)))
    });
    server.set_switch(&page, &second_other, true);
    assert!(matches!(server.call(&second_other, Call::BatchLines { job: b2, after: None }),
        Answer::BatchLines { lines, .. } if matches!(lines[0].progress, BatchLineProgress::Failed { reason: Refusal::SwitchedOff, .. })));
    assert!(matches!(server.call(&second_other, Call::AskedHistory { after: None }),
        Answer::AskedHistory { rows, .. } if rows.is_empty()));
    let c_glass = begun(server.call(&first, begin(5, cancelled())));
    assert_eq!(server.done(&first, c_glass), Completed::Cancelled);
}

#[test]
fn oversized_artist_queue_row_shrinks_cover_then_text_instead_of_dropping() {
    // S6 (replay 6): 36-byte ID, 40-byte name, 900-byte cover URL fits ArtistView (<=1024)
    // but pushes QueuedItem past 1024 bytes. Queue MUST shrink (drop cover first, then shorten
    // text) and NEVER skip an accepted job.
    let lidarr = MockLidarr::start();
    let long_name = "A".repeat(40);
    let long_cover = format!("https://covers.invalid/{}", "x".repeat(900 - "https://covers.invalid/".len()));
    assert_eq!(ARTIST.len(), 36);
    assert_eq!(long_name.len(), 40);
    assert_eq!(long_cover.len(), 900);
    lock(&lidarr.state).long_artist_cover = Some((long_name.clone(), long_cover.clone()));
    let (server, [admin, member, _]) = TestServer::start("c75-s6-queue-row", Some(endpoint(lidarr.address)));
    server.configure(&server.redeem(admin, 1, TEST_PAGE));
    let member = server.redeem(member, 2, "");

    assert!(matches!(server.call(&member, Call::FindArtists { search: Search::new("Quillon Vane").unwrap(), after: None }),
        Answer::FoundArtists { artists, .. } if artists.len() == 1 && artists[0].cover.len() == 900));
    // Pause Lidarr so AddArtist stays QUEUED and visible in Call::Queue.
    lock(&lidarr.state).status_down = true;
    probe_now(&server);
    let job = begun(server.call(&member, begin(1, Change::AddArtist { artist: MusicBrainzId::new(ARTIST).unwrap() })));
    let items = queue_of(&server, &member);
    assert_eq!(items.len(), 1, "accepted artist job must never be dropped from Queue");
    assert_eq!(items[0].job, job);
    assert_eq!(items[0].kind, QueuedKind::Artist);
    assert_eq!(items[0].artist_id.as_ref().map(|a| a.as_str()), Some(ARTIST));
    assert_eq!(items[0].artist, long_name, "name preserved when dropping cover is enough");
    assert!(items[0].cover.is_empty(), "cover dropped first to fit row limit");
    assert!(serde_json::to_vec(&items[0]).unwrap().len() <= wire::ITEM_MAX_BYTES);

    // Also verify text shortening on valid UTF-8 boundary when title + artist alone exceed 1024 bytes.
    let huge = QueuedItem {
        job,
        kind: QueuedKind::Album,
        release: Some(MusicBrainzId::new(ALBUM).unwrap()),
        artist_id: Some(MusicBrainzId::new(ARTIST).unwrap()),
        title: "é".repeat(500),
        artist: "Ω".repeat(400),
        cover: long_cover,
        state: QueueState::Queued,
    };
    let fitted = fit_queued_item(huge);
    assert!(fitted.cover.is_empty());
    assert!(!fitted.title.is_empty() && !fitted.artist.is_empty());
    assert!(serde_json::to_vec(&fitted).unwrap().len() <= wire::ITEM_MAX_BYTES);
}

#[test]
fn replay1_characterization_real_outage_mid_batch_attempt() {
    // Oracle 4 (E2): 3 isolated 504 returns while status=200, then on 4th attempt
    // Lidarr actually goes down (status_down=true) mid-attempt -> branch stays Working
    // during the outage and finishes Batch once Lidarr returns (matching base 79ef8cde).
    let lidarr = MockLidarr::start();
    lock(&lidarr.state).fail_album_lookup = true;
    let (server, [admin, member, _]) = TestServer::start("c75-b-replay1", Some(endpoint(lidarr.address)));
    server.configure(&server.redeem(admin, 1, TEST_PAGE));
    let member = server.redeem(member, 2, "");
    let line = BatchLine { artist: "Quillon Vane".into(), album: "Glass Orchard".into(), song: "First Light".into() };
    let b1 = begun(server.call(&member, begin(1, Change::Batch { singles: false, lines: vec![line] })));
    for attempt in 1..=3usize {
        lidarr.wait_for_calls("GET album/lookup?term=Glass%20Orchard%20Quillon%20Vane", attempt);
        waiting_for("returned to queued", || {
            queue_of(&server, &member).iter().any(|i| i.job == b1 && i.state == QueueState::BatchQueued { total: 1 })
        });
        probe_now(&server);
    }
    // 4th attempt starts while health was good; Lidarr dies right after claim (status_down=true too).
    lidarr.wait_for_calls("GET album/lookup?term=Glass%20Orchard%20Quillon%20Vane", 4);
    lock(&lidarr.state).status_down = true;
    waiting_for("returned to queued on 4th", || {
        queue_of(&server, &member).iter().any(|i| i.job == b1 && i.state == QueueState::BatchQueued { total: 1 })
    });
    let during_outage = server.call(&member, Call::After { job: b1 });
    let during_label = match &during_outage {
        Answer::Working => "Working",
        Answer::Done { .. } => "Done",
        Answer::Failed { .. } => "Failed",
        _ => "Other",
    };
    lock(&lidarr.state).fail_album_lookup = false;
    lock(&lidarr.state).status_down = false;
    probe_now(&server);
    let final_outcome = server.done(&member, b1);
    eprintln!("ORACLE4_REPLAY1: during_outage_after_4th={during_label} final_after_recovery={final_outcome:?}");
    assert!(matches!(during_outage, Answer::Working));
    assert_eq!(final_outcome, Completed::Batch);
}

#[test]
fn replay2_characterization_single_504_on_album_list_before_mutation() {
    // Part B (replay 2): fresh batch prepares & saves before_effect, then ONE 504 hits
    // GET album?artistId=5 before any mutation. Branch returns row to QUEUED; on retry
    // nothing has been sent that names the album, so it is asked for (it was said to have
    // failed before S19d).
    let lidarr = MockLidarr::start();
    lock(&lidarr.state).fail_album_list_count = 1;
    let (server, [admin, member, _]) = TestServer::start("c75-b-replay2", Some(endpoint(lidarr.address)));
    server.configure(&server.redeem(admin, 1, TEST_PAGE));
    let member = server.redeem(member, 2, "");
    let line = BatchLine { artist: "Quillon Vane".into(), album: "Glass Orchard".into(), song: "First Light".into() };
    let b1 = begun(server.call(&member, begin(1, Change::Batch { singles: false, lines: vec![line] })));
    lidarr.wait_for_call("GET album?artistId=5");
    waiting_for("returned to queued after single 504", || {
        queue_of(&server, &member).iter().any(|i| i.job == b1 && i.state == QueueState::BatchQueued { total: 1 })
    });
    probe_now(&server);
    let outcome = server.done(&member, b1);
    let progress = match server.call(&member, Call::BatchLines { job: b1, after: None }) {
        Answer::BatchLines { lines, .. } => lines.into_iter().map(|l| l.progress).collect::<Vec<_>>(),
        other => panic!("unexpected: {other:?}"),
    };
    let line_sentence = match &progress[0] {
        BatchLineProgress::Failed { reason, .. } => Some(reason.app_sentence()),
        _ => None,
    };
    let monitored_after = lock(&lidarr.state).monitored;
    // Verify the album can simply be requested again afterwards.
    let offer = server.offer(&member);
    let retry_req = begun(server.call(&member, begin(2, Change::Request { offer })));
    let retry_outcome = server.done(&member, retry_req);
    eprintln!("REPLAY2_BRANCH: outcome={outcome:?} monitored_after={monitored_after} lines={progress:?} line_sentence={line_sentence:?} retry_req={retry_outcome:?}");
    assert_eq!(outcome, Completed::Batch);
    assert!(matches!(progress[..], [BatchLineProgress::Done { .. }]), "{progress:?}");
    assert!(monitored_after);
    // The import put it on the list, not this one.
    assert_eq!(retry_outcome, Completed::Requested { placed: false });
}

#[test]
fn replay5_characterization_failed_recovery_read_on_cut_single() {
    // Part B (replay 5): single monitors Glass Orchard, server dies before commit
    // (MAY_HAVE_CHANGED), restarts with status=200, and ONE recovery GET artist fails ->
    // worker finishes row as Failed(LidarrUnavailable) with NO owner recorded.
    let lidarr = MockLidarr::start();
    let (mut server, [admin, member, _]) = TestServer::start_child("c75-b-replay5", lidarr.address);
    server.configure(&server.redeem(admin, 1, TEST_PAGE));
    let member = server.redeem(member, 2, "");
    let offer = server.offer(&member);
    lidarr.hold_response(Some(("PUT", "/api/v1/album/monitor")));
    let job = begun(server.call(&member, begin(1, Change::Request { offer })));
    lidarr.wait_for_call("PUT album/monitor");
    assert!(lock(&lidarr.state).monitored);
    server.kill_child();
    lidarr.hold_response(None);
    lock(&lidarr.state).fail_artist_list_count = 1;
    server.launch(lidarr.address);
    let outcome = server.outcome(&member, job);
    let owner_count = match server.call(&member, Call::AskedHistory { after: None }) {
        Answer::AskedHistory { rows, .. } => rows.len(),
        other => panic!("unexpected: {other:?}"),
    };
    eprintln!("REPLAY5_BRANCH: outcome={outcome:?} app_sentence={:?} monitored={} owner_count={owner_count}",
        outcome.as_ref().err().map(|r| r.app_sentence()), lock(&lidarr.state).monitored);
    assert_eq!(outcome, Err(Refusal::LidarrUnavailable));
    assert!(lock(&lidarr.state).monitored);
    assert_eq!(owner_count, 0);
}

#[test]
fn c91_waiting_for_one_device_does_not_hold_a_different_devices_batch() {
    let lidarr = MockLidarr::start();
    let (server, [admin, member, _]) = TestServer::start("c91-devices", Some(endpoint(lidarr.address)));
    server.configure(&server.redeem(admin, 1, TEST_PAGE));
    let a = server.redeem(member, 2, "");
    let b = server.sign_in(SignInCredential::Password {
        email: a.signed_in.person.email.clone(),
        password: Password::presented(PASSWORD).unwrap(),
    }, 3, "");
    let submit = |device, id| begun(server.call(device, begin(id, Change::Batch {
        singles: false,
        lines: vec![BatchLine { artist: "Quillon Vane".into(), album: String::new(), song: "First Light".into() }],
    })));
    let waiting = |device, job| queue_of(&server, device).iter().any(|i| i.job == job &&
        i.state == QueueState::WaitingForYou { pending: 1, total: 1, can_resolve: true });
    let first = submit(&a, 1);
    waiting_for("first device asked", || waiting(&a, first));
    let next = submit(&a, 2);
    let other = submit(&b, 1);
    waiting_for("other device asked while first still waiting", || waiting(&b, other));
    assert!(waiting(&a, first));
    assert!(queue_of(&server, &a).iter().any(|i| i.job == next && i.state == QueueState::BatchQueued { total: 1 }));
    for (device, job) in [(&b, other), (&a, first), (&a, next)] {
        waiting_for("this device can answer", || waiting(device, job));
        assert!(matches!(server.call(device, Call::ResolveBatchLine { job, index: 0, release: None }), Answer::BatchResolutionAccepted));
        assert_eq!(server.done(device, job), Completed::Batch);
    }
    assert!(queue_of(&server, &b).is_empty());
    lidarr.assert_no_write_overlap();
}

#[test]
fn c91_single_keeps_its_turn_before_a_second_devices_import_while_first_waits() {
    let lidarr = MockLidarr::start();
    let (server, [admin, member, _]) = TestServer::start("c91-priority", Some(endpoint(lidarr.address)));
    server.configure(&server.redeem(admin, 1, TEST_PAGE));
    let a = server.redeem(member, 2, "");
    let b = server.sign_in(SignInCredential::Password {
        email: a.signed_in.person.email.clone(),
        password: Password::presented(PASSWORD).unwrap(),
    }, 3, "");
    let offer = server.offer(&b);
    let glass = BatchLine { artist: "Quillon Vane".into(), album: "Glass Orchard".into(), song: "First Light".into() };
    // Hold preparation until both contenders are queued. No placement until the first list's missing answer.
    lidarr.hold_response(Some(("GET", "/api/v1/album/lookup?term=Glass%20Orchard%20Quillon%20Vane")));
    let first = begun(server.call(&a, begin(1, Change::Batch { singles: false, lines: vec![
        glass.clone(), BatchLine { album: String::new(), song: "Dusk".into(), ..glass.clone() }
    ] })));
    lidarr.wait_for_call("GET album/lookup?term=Glass%20Orchard%20Quillon%20Vane");
    let other = begun(server.call(&b, begin(1, Change::Batch { singles: false, lines: vec![glass] })));
    let single = begun(server.call(&b, begin(2, Change::Request { offer })));
    lidarr.hold_response(None);
    // Both want Glass Orchard. Only the first to run places it.
    assert_eq!(server.done(&b, single), Completed::Requested { placed: true });
    assert_eq!(server.done(&b, other), Completed::Batch);
    assert!(matches!(server.call(&a, Call::ResolveBatchLine { job: first, index: 1, release: None }), Answer::BatchResolutionAccepted));
    assert_eq!(server.done(&a, first), Completed::Batch);
    lidarr.assert_no_write_overlap();
}

// ---- S19: two reads side by side, and what each step took --------------------------------

const MISSING: &str = "/api/v1/wanted/missing?includeArtist=true&page=1&pageSize=500";
const MISSING_CALL: &str = "GET wanted/missing?includeArtist=true&page=1&pageSize=500";
const DOWNLOADS: &str = "/api/v1/queue?page=1&pageSize=500";
const DOWNLOADS_CALL: &str = "GET queue?page=1&pageSize=500";

fn pending() -> Call {
    Call::Pending { after: None }
}

#[test]
fn s19_the_two_reads_of_pending_are_at_lidarr_together() {
    let lidarr = MockLidarr::start();
    let (server, [admin, member, _]) = TestServer::start("s19-pending", Some(endpoint(lidarr.address)));
    server.configure(&server.redeem(admin, 1, TEST_PAGE));
    let member = server.redeem(member, 2, "");
    let offer = server.offer(&member);
    let job = begun(server.call(&member, begin(1, Change::Request { offer })));
    assert_eq!(server.done(&member, job), Completed::Requested { placed: true });
    lidarr.take_calls();
    // Whichever is held, the other comes: neither waits for the other's answer.
    for (held, other) in [(MISSING, DOWNLOADS_CALL), (DOWNLOADS, MISSING_CALL)] {
        lidarr.hold_response(Some(("GET", held)));
        let asked = server.send(&member, pending());
        lidarr.wait_for_call(other);
        lidarr.hold_response(None);
        let Ok(Answer::Pending { albums, next: None }) = answered(asked) else { panic!("pending was not read") };
        assert_eq!(albums.iter().map(|album| (album.album.as_str(), album.progress)).collect::<Vec<_>>(), [(ALBUM, Some(73))]);
        let mut calls = lidarr.take_calls();
        calls.sort();
        assert_eq!(calls, [DOWNLOADS_CALL, MISSING_CALL]);
    }
    let rooms = requests_of(&server).rooms.clone();
    assert_eq!(lock(&rooms).places(), 0);
}

#[test]
fn s19_two_reads_that_would_run_out_in_turn_are_in_time_together() {
    let lidarr = MockLidarr::start();
    let (server, [admin, member, _]) = TestServer::start("s19-in-time", Some(endpoint(lidarr.address)));
    server.configure(&server.redeem(admin, 1, TEST_PAGE));
    let member = server.redeem(member, 2, "");
    // Two of these are longer than the eight seconds a read has.
    lock(&lidarr.state).read_delay_ms = 4_500;
    assert!(matches!(server.call(&member, pending()), Answer::Pending { .. }));
}

#[test]
fn s19_one_failed_read_of_pending_is_the_whole_answer_and_waits_for_no_other() {
    let lidarr = MockLidarr::start();
    let (server, [admin, member, _]) = TestServer::start("s19-fails", Some(endpoint(lidarr.address)));
    server.configure(&server.redeem(admin, 1, TEST_PAGE));
    let member = server.redeem(member, 2, "");
    let rooms = requests_of(&server).rooms.clone();
    let fails = |call: &str| lock(&lidarr.state).failing.push(("GET", call.strip_prefix("GET ").unwrap().into(), "500 Internal Server Error"));
    let refused = |reason| assert!(matches!(server.call(&member, pending()), Answer::Refused { reason: said } if said == reason));

    fails(DOWNLOADS_CALL);
    refused(Refusal::LidarrRefused);
    waiting_for("every place given back", || lock(&rooms).places() == 0);

    // The other is still held at Lidarr when the failure is answered, and keeps its place
    // there until it ends.
    fails(MISSING_CALL);
    lidarr.hold_response(Some(("GET", DOWNLOADS)));
    refused(Refusal::LidarrRefused);
    assert_eq!(lock(&rooms).places(), 1);
    lidarr.hold_response(None);
    waiting_for("the read left behind ending", || lock(&rooms).places() == 0);
}

#[test]
fn s19_a_read_of_pending_past_its_time_ends_both_and_gives_back_their_places() {
    let lidarr = MockLidarr::start();
    let (server, [admin, member, _]) = TestServer::start("s19-slow", Some(endpoint(lidarr.address)));
    server.configure(&server.redeem(admin, 1, TEST_PAGE));
    let member = server.redeem(member, 2, "");
    let rooms = requests_of(&server).rooms.clone();
    for held in [MISSING, DOWNLOADS] {
        lidarr.hold_response(Some(("GET", held)));
        let since = Instant::now();
        assert!(matches!(answered(server.send(&member, pending())), Ok(Answer::Refused { reason: Refusal::LidarrUnavailable })));
        // One time for the two of them.
        assert!(since.elapsed() >= UPSTREAM_TIMEOUT && since.elapsed() < UPSTREAM_TIMEOUT + Duration::from_secs(3), "{:?}", since.elapsed());
        lidarr.hold_response(None);
        waiting_for("every place given back", || lock(&rooms).places() == 0);
    }
    // A caller who hangs up while both are out leaves nothing held either.
    lidarr.take_calls();
    lidarr.hold_response(Some(("GET", MISSING)));
    let leaving = server.send(&member, pending());
    lidarr.wait_for_call(DOWNLOADS_CALL);
    drop(leaving);
    lidarr.hold_response(None);
    waiting_for("every place given back", || lock(&rooms).places() == 0);
    assert!(matches!(server.call(&member, pending()), Answer::Pending { .. }));
}

#[test]
fn s19_with_every_place_taken_the_two_reads_are_made_in_turn() {
    let lidarr = MockLidarr::start();
    let (server, [admin, member, _]) = TestServer::start("s19-full", Some(endpoint(lidarr.address)));
    server.configure(&server.redeem(admin, 1, TEST_PAGE));
    let member = server.redeem(member, 2, "");
    let rooms = requests_of(&server).rooms.clone();
    let _others: Vec<_> = (50..53).map(|account| Place::upstream(rooms.clone(), account).unwrap()).collect();
    lidarr.take_calls();
    lidarr.hold_response(Some(("GET", MISSING)));
    let asked = server.send(&member, pending());
    lidarr.wait_for_call(MISSING_CALL);
    thread::sleep(Duration::from_millis(150));
    assert_eq!(lidarr.take_calls(), [MISSING_CALL], "five calls were at Lidarr");
    lidarr.hold_response(None);
    assert!(matches!(answered(asked), Ok(Answer::Pending { .. })));
    assert_eq!(lidarr.take_calls(), [DOWNLOADS_CALL]);
}

#[tokio::test(start_paused = true)]
async fn s19_a_place_beside_is_only_ever_a_spare_one() {
    let rooms = Arc::<Mutex<Rooms>>::default();
    let beside = |account| Place::beside(rooms.clone(), account);
    let first = read(&rooms, 1).await;
    let second = beside(1).unwrap();
    assert_eq!(lock(&rooms).places(), 2);
    // An account has one; and it does not count against the account's own next read.
    assert!(beside(1).is_none());
    let next = read(&rooms, 1).await;
    assert_eq!(lock(&rooms).places(), 3);
    // The last place is another account's, whatever account one does.
    let other = read(&rooms, 2).await;
    assert!(beside(2).is_none());
    // Someone waiting for a place has it before any second read does.
    let waiting = waiter(&rooms, 3);
    settle().await;
    drop(second);
    assert!(beside(2).is_none());
    settle().await;
    let waited = waiting.await.unwrap().unwrap();
    drop((first, next, other, waited));
    // A job's second look is beside its own place, and one waiting job does not stop it.
    let job = Place::take_upstream(rooms.clone(), 4, Some(7)).unwrap();
    let held = waiter(&rooms, 4);
    settle().await;
    let look = beside(4).unwrap();
    drop((look, job));
    settle().await;
    drop(held.await.unwrap().unwrap());
    assert_eq!(lock(&rooms).places(), 0);
    assert!(lock(&rooms).beside.is_empty());
}

#[test]
fn s19_the_two_looks_after_marking_are_together_and_the_search_waits_for_both() {
    let lidarr = MockLidarr::start();
    seed_extra(&lidarr, 1);
    let (server, [admin, member, _]) = TestServer::start("s19-looks", Some(endpoint(lidarr.address)));
    server.configure(&server.redeem(admin, 1, TEST_PAGE));
    let member = server.redeem(member, 2, "");
    let offer = offers_extra(&server, &member).remove(0);
    lidarr.take_calls();
    lidarr.hold_response(Some(("GET", "/api/v1/album/101")));
    let job = begun(server.call(&member, begin(1, Change::Request { offer })));
    lidarr.wait_for_call("GET album/101");
    // The artist is looked at before the marking, and again beside the album after it.
    lidarr.wait_for_calls("GET artist/5", 2);
    assert!(!lock(&lidarr.state).calls.iter().any(|call| call == "POST command"));
    lidarr.hold_response(None);
    assert_eq!(server.done(&member, job), Completed::Requested { placed: true });
    let calls = lidarr.take_calls();
    let mut looks = calls[calls.len() - 3..calls.len() - 1].to_vec();
    looks.sort();
    assert_eq!(looks, ["GET album/101", "GET artist/5"]);
    assert_eq!(calls[..calls.len() - 3], ["GET artist", "GET album?artistId=5", "GET command", "GET artist/5", "PUT album/monitor"]);
    assert_eq!(calls.last().unwrap(), "POST command");
}

#[test]
fn s19_a_marking_that_is_undone_a_busy_artist_and_a_failed_look_end_as_they_did() {
    let lidarr = MockLidarr::start();
    seed_extra(&lidarr, 4);
    let (server, [admin, member, _]) = TestServer::start("s19-ends", Some(endpoint(lidarr.address)));
    server.configure(&server.redeem(admin, 1, TEST_PAGE));
    let member = server.redeem(member, 2, "");
    let offers = offers_extra(&server, &member);
    let writes = || lidarr.take_calls().into_iter().filter(|call| !call.starts_with("GET")).collect::<Vec<_>>();
    let request = |number: u64, at: usize| {
        lidarr.take_calls();
        let job = begun(server.call(&member, begin(number, Change::Request { offer: offers[at].clone() })));
        let mut ended = None;
        waiting_twice("the request ending", || {
            ended = match server.call(&member, Call::After { job }) {
                Answer::Done { result } => Some(Ok(result)),
                Answer::Failed { reason } => Some(Err(reason)),
                _ => None,
            };
            ended.is_some()
        });
        ended.unwrap()
    };
    // Undone once: marked again, and searched for only after it held.
    lock(&lidarr.state).undone = 1;
    assert_eq!(request(1, 0), Ok(Completed::Requested { placed: true }));
    assert_eq!(writes(), ["PUT album/monitor", "PUT album/monitor", "POST command"]);
    // Lidarr still setting the artist up: nothing is marked before it has finished.
    lock(&lidarr.state).busy_looks = 2;
    assert_eq!(request(2, 1), Ok(Completed::Requested { placed: true }));
    let calls = lidarr.take_calls();
    let at = |name: &str| calls.iter().position(|call| call == name).unwrap();
    assert_eq!(calls.iter().filter(|call| *call == "GET command").count(), 3);
    assert!(calls.iter().rposition(|call| call == "GET command").unwrap() < at("PUT album/monitor"));
    // Either look failing: what is on the list is found to be there, its search is started,
    // and nothing is sent twice.
    for (number, at, look) in [(3, 2, "album/103"), (4, 3, "artist/5")] {
        if look == "artist/5" {
            // The look at the artist before the marking answers; the one after it doesn't.
            lidarr.hold_response(Some(("PUT", "/api/v1/album/monitor")));
        } else {
            lock(&lidarr.state).failing.push(("GET", look.into(), "504 Gateway Timeout"));
        }
        thread::scope(|scope| {
            if look == "artist/5" {
                scope.spawn(|| {
                    lidarr.wait_for_call("PUT album/monitor");
                    lock(&lidarr.state).failing.push(("GET", look.into(), "504 Gateway Timeout"));
                    lidarr.hold_response(None);
                });
            }
            assert_eq!(request(number, at), Ok(Completed::Requested { placed: true }), "{look}");
        });
        assert_eq!(writes(), ["PUT album/monitor", "POST command"], "{look}");
        assert!(lock(&lidarr.state).failing.is_empty());
    }
    let rooms = requests_of(&server).rooms.clone();
    waiting_for("every place given back", || lock(&rooms).places() == 0);
}

/// As `waiting_for`, for a request that checks its marking more than once.
fn waiting_twice(what: &str, mut done: impl FnMut() -> bool) {
    let until = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < until, "{what} did not happen");
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn s19_a_lost_answer_to_any_change_is_never_sent_again() {
    for (name, lost, sent, outcome) in [
        // Marked, and found to be: searched for, without a second marking.
        ("mark", ("PUT", "album/monitor"), vec!["PUT album/monitor", "POST command"], Ok(Completed::Requested { placed: true })),
        ("search", ("POST", "command"), vec!["PUT album/monitor", "POST command"], Ok(Completed::Requested { placed: true })),
        // Nothing shows that the album was marked: said so, and not tried again.
        ("add", ("POST", "artist"), vec!["POST artist"], Err(Refusal::LidarrUnavailable)),
    ] {
        let lidarr = MockLidarr::start();
        seed_extra(&lidarr, 1);
        lock(&lidarr.state).new_artist_albums = Some((false, vec![(201, extra_mbid(1), "Album 1".into(), false)]));
        let (server, [admin, member, _]) = TestServer::start(&format!("s19-lost-{name}"), Some(endpoint(lidarr.address)));
        server.configure(&server.redeem(admin, 1, TEST_PAGE));
        let member = server.redeem(member, 2, "");
        let offer = if name == "add" {
            let Answer::FoundAny { albums, .. } = server.call(&member, Call::FindAny { search: Search::new("Cinder").unwrap(), after: None }) else { panic!("no offer") };
            albums[0].album.clone()
        } else {
            offers_extra(&server, &member).remove(0)
        };
        lidarr.take_calls();
        lock(&lidarr.state).unanswered = Some(lost);
        let job = begun(server.call(&member, begin(1, Change::Request { offer })));
        assert_eq!(server.outcome(&member, job), outcome, "{name}");
        let writes: Vec<_> = lidarr.take_calls().into_iter().filter(|call| !call.starts_with("GET")).collect();
        assert_eq!(writes, sent, "{name}");
    }
}

fn kept_lines(server: &TestServer) -> Arc<Mutex<Vec<String>>> {
    let lines: Arc<Mutex<Vec<String>>> = Arc::default();
    let kept = lines.clone();
    *lock(&requests_of(server).say) = Arc::new(move |line: &str| lock(&kept).push(line.to_owned()));
    lines
}

/// A line without its milliseconds, which must be there.
fn shape(line: &str) -> String {
    let parts: Vec<_> = line.split(", ").collect();
    assert_eq!(parts.iter().filter(|part| part.strip_suffix(" ms").is_some_and(|ms| ms.parse::<u64>().is_ok())).count(), 1, "{line}");
    parts.into_iter().filter(|part| !part.ends_with(" ms")).collect::<Vec<_>>().join(", ")
}

#[test]
fn s19_each_step_of_a_request_and_an_imports_group_is_one_line_that_names_nothing_asked_for() {
    let lidarr = MockLidarr::start();
    {
        let mut state = lock(&lidarr.state);
        state.second_artist = true;
        state.new_artist_albums = Some((false, vec![(731, extra_mbid(1), "Album 1".into(), false)]));
    }
    let (server, [admin, member, _]) = TestServer::start("s19-lines", Some(endpoint(lidarr.address)));
    server.configure(&server.redeem(admin, 1, TEST_PAGE));
    let member = server.redeem(member, 2, "");
    let lines = kept_lines(&server);
    let taken = || std::mem::take(&mut *lock(&lines));
    let Answer::FoundAny { albums, .. } = server.call(&member, Call::FindAny { search: Search::new("Cinder").unwrap(), after: None }) else { panic!("no offer") };
    assert!(lock(&lines).is_empty(), "a search is not in the log");

    // Opening the Requests page, as both apps do. What was quick is one line, and what the
    // server has by it and is asked for all the time is none.
    let open = || {
        assert!(matches!(server.call(&member, Call::Queue { after: None }), Answer::Queue { .. }));
        assert!(matches!(server.call(&member, Call::Status), Answer::Status { .. }));
        assert!(matches!(server.call(&member, Call::AskedHistory { after: None }), Answer::AskedHistory { .. }));
        server.call(&member, pending())
    };
    let page = |lines: &[String]| lines.iter().map(|line| shape(line)).filter(|line| !line.contains("in progress") && !line.contains("state")).collect::<Vec<_>>();
    assert!(matches!(open(), Answer::Pending { .. }));
    let opened = taken();
    assert_eq!(page(&opened), ["Requests: page 3, asked for, ok", "Requests: page 4, still to arrive, ok"]);
    // A slow one within the same minute is told when the minute is over.
    lock(&lidarr.state).read_delay_ms = 1_000;
    assert!(matches!(open(), Answer::Pending { .. }));
    assert_eq!(page(&taken()), [""; 0]);
    let over = || requests_of(&server).pages.over(pages::What::StillToArrive, &lock(&requests_of(&server).say).clone());
    over();
    let rest = taken();
    assert_eq!(page(&rest), ["Requests: page, still to arrive, slowest of 1 more in that minute"]);
    // The first of a minute is told at once, with its parts if it was slow or failed.
    assert!(matches!(open(), Answer::Pending { .. }));
    let slow = taken();
    let mut shapes = page(&slow);
    shapes[..2].sort();
    assert_eq!(shapes, ["read downloads, ok", "read missing, ok", "still to arrive, ok"].map(|step| format!("Requests: page 12, {step}")));
    over();
    lock(&lidarr.state).read_delay_ms = 0;
    lock(&lidarr.state).failing.push(("GET", DOWNLOADS_CALL.strip_prefix("GET ").unwrap().into(), "500 Internal Server Error"));
    assert!(matches!(open(), Answer::Refused { reason: Refusal::LidarrRefused }));
    let failed = taken();
    let mut shapes = page(&failed);
    shapes[..2].sort();
    assert_eq!(shapes, ["read downloads, answered 500", "read missing, ok", "still to arrive, failed lidarr_refused"].map(|step| format!("Requests: page 16, {step}")));

    let job = begun(server.call(&member, begin(1, Change::Request { offer: albums[0].album.clone() })));
    assert_eq!(server.done(&member, job), Completed::Requested { placed: true });
    let single = taken();
    let mut shapes: Vec<_> = single.iter().map(|line| shape(line)).collect();
    shapes[9..11].sort();
    let expected = ["in line, ok", "read artists, ok", "read folder, ok", "add artist, ok", "read albums, ok",
        "wait until idle, ok, 1 look", "read artist, ok", "mark albums, ok", "wait, ok", "read album, ok", "read artist, ok",
        "start search, ok", "own records, ok", "from asking to here, done"];
    assert_eq!(shapes, expected.map(|step| format!("Requests: request 1, {step}")));
    // The deliberate pause is told from Lidarr's own time.
    let paused = single.iter().find(|line| line.contains(" wait, ")).unwrap();
    assert!(paused.split(", ").any(|part| part.strip_suffix(" ms").is_some_and(|ms| (3_000..4_000).contains(&ms.parse().unwrap()))), "{paused}");

    let glass = BatchLine { artist: "Quillon Vane".into(), album: "Glass Orchard".into(), song: "First Light".into() };
    let coast = BatchLine { artist: "Paper Tides".into(), album: "Quiet Coast".into(), song: "Still Water".into() };
    let batch = begun(server.call(&member, begin(2, Change::Batch { singles: false, lines: vec![glass, coast] })));
    assert_eq!(server.done(&member, batch), Completed::Batch);
    let import = taken();
    let shapes: Vec<_> = import.iter().map(|line| shape(line)).collect();
    // S19i: the list of artists says each is watched, so the artist is not read again.
    let group = |n: u32| ["read artists, ok", "read albums, ok", "wait until idle, ok, 1 look", "mark albums, ok", "start search, ok", "all of it, ok"]
        .map(|step| format!("group {n} of 2, {step}"));
    let mut expected = vec!["in line, ok".to_owned()];
    expected.extend(["look up, ok", "look up, ok", "all of it, ok"].map(|step| format!("look-ups, {step}")));
    expected.extend(group(1));
    expected.extend(group(2));
    expected.extend(["settling, all of it, ok", "own records, ok", "from asking to here, done"].map(String::from));
    assert_eq!(shapes, expected.into_iter().map(|step| format!("Requests: import 2, {step}")).collect::<Vec<_>>());

    // Lidarr away before anything was changed: back in line, then through, under one number.
    lock(&lidarr.state).fail_artist_list_count = 1;
    lock(&lidarr.state).monitored = false;
    let offer = server.offer(&member);
    let removal = begun(server.call(&member, begin(3, Change::Request { offer })));
    waiting_for("back in line", || lock(&lines).iter().any(|line| line.ends_with("back in line")));
    probe_now(&server);
    assert!(server.outcome(&member, removal).is_ok());
    let away = taken();
    let shapes: Vec<_> = away.iter().map(|line| shape(line)).collect();
    assert_eq!(shapes[..4], ["in line, ok", "read artists, no answer", "own records, ok", "from asking to here, back in line"]
        .map(|step| format!("Requests: request 3, {step}")));
    assert_eq!(shapes[4], "Requests: request 3, in line, ok");
    assert_eq!(shapes.last().unwrap(), "Requests: request 3, from asking to here, done");

    // Nothing of what was asked for, of who asked, of where Lidarr is or of its own numbers.
    let host = lidarr.address.to_string();
    for line in [&opened, &rest, &slow, &failed, &single, &import, &away].into_iter().flatten() {
        let words = line.split(", ").map(|part| if part.ends_with(" ms") { "" } else { part }).collect::<Vec<_>>().join(" ");
        for secret in ["Quillon", "Vane", "Glass", "Orchard", "Paper", "Tides", "Coast", "Light", "Water", "Cinder", "Harbor", "Album 1",
            "0000", "person", "example", "@", "731", "http", "/", "%", "?", TEST_KEY, &host]
        {
            assert!(!words.contains(secret), "{secret} in {line}");
        }
        assert!(words.bytes().filter(u8::is_ascii_digit).count() <= 5, "{line}");
    }
}

#[test]
fn s19_a_request_waiting_for_lidarr_goes_soon_after_it_is_back() {
    let lidarr = MockLidarr::start();
    seed_extra(&lidarr, 2);
    let (server, [admin, member, _]) = TestServer::start("s19-back", Some(endpoint(lidarr.address)));
    server.configure(&server.redeem(admin, 1, TEST_PAGE));
    let member = server.redeem(member, 2, "");
    let offers = offers_extra(&server, &member);
    lock(&lidarr.state).status_down = true;
    probe_now(&server);
    lidarr.take_calls();
    let looks = || lock(&lidarr.state).calls.iter().filter(|call| *call == "GET system/status").count();
    // Nobody waits: nobody looks before the minute is up.
    thread::sleep(Duration::from_secs(6));
    assert_eq!(looks(), 0);
    let job = begun(server.call(&member, begin(1, Change::Request { offer: offers[0].clone() })));
    let another = begun(server.call(&member, begin(2, Change::Request { offer: offers[1].clone() })));
    lidarr.wait_for_call("GET system/status");
    // Two requests in a row are not two looks in a row.
    thread::sleep(Duration::from_secs(2));
    assert_eq!(looks(), 1);
    assert!(matches!(server.call(&member, Call::After { job }), Answer::Working));
    lock(&lidarr.state).status_down = false;
    let until = Instant::now() + Duration::from_secs(25);
    for job in [job, another] {
        while !matches!(server.call(&member, Call::After { job }), Answer::Done { .. }) {
            assert!(Instant::now() < until, "the request still waits for a look at Lidarr");
            thread::sleep(Duration::from_millis(40));
        }
    }
    assert_eq!(lock(&lidarr.state).monitored_order, [101, 102]);
}

#[test]
fn s19_a_request_lidarr_failed_twice_while_it_looked_well_waits_a_minute_as_before() {
    let lidarr = MockLidarr::start();
    let (server, [admin, member, _]) = TestServer::start("s19-patient", Some(endpoint(lidarr.address)));
    server.configure(&server.redeem(admin, 1, TEST_PAGE));
    let member = server.redeem(member, 2, "");
    let requests = requests_of(&server);
    let offer = server.offer(&member);
    let waits = || runtime().block_on(requests.waits_for_lidarr());
    assert!(!waits(), "nobody waits");
    lidarr.take_calls();
    lock(&lidarr.state).fail_artist_list = true;
    let job = begun(server.call(&member, begin(1, Change::Request { offer })));
    let back = || waiting_for("the request back in line", || lock(&requests.rooms).jobs.is_empty()
        && queue_of(&server, &member).iter().any(|item| item.job == job && item.state == QueueState::Queued));
    lidarr.wait_for_calls("GET artist", 1);
    back();
    assert!(waits(), "its second try comes soon");
    probe_now(&server);
    lidarr.wait_for_calls("GET artist", 2);
    back();
    assert!(!waits(), "its last tries were used up in seconds");
    // Taken back, nobody waits at all.
    assert!(matches!(server.call(&member, Call::CancelQueued { job }), Answer::QueueCancelled));
    assert!(!waits());
}

#[test]
fn s19_a_failed_try_is_followed_by_no_look_for_five_seconds_then_by_one() {
    let lidarr = MockLidarr::start();
    let (server, [admin, member, _]) = TestServer::start("s19-failed-try", Some(endpoint(lidarr.address)));
    server.configure(&server.redeem(admin, 1, TEST_PAGE));
    let member = server.redeem(member, 2, "");
    let offer = server.offer(&member);
    // The last look was long enough ago that another would be due at once.
    thread::sleep(Duration::from_secs(6));
    lidarr.take_calls();
    // Lidarr looks well and fails every request.
    lock(&lidarr.state).fail_artist_list = true;
    let counted = |wanted: &str| lock(&lidarr.state).calls.iter().filter(|call| *call == wanted).count();
    let (looks, tries) = (|| counted("GET system/status"), || counted("GET artist"));
    let job = begun(server.call(&member, begin(1, Change::Request { offer })));
    lidarr.wait_for_calls("GET artist", 1);
    let failed = Instant::now();
    thread::sleep(Duration::from_secs(3));
    assert_eq!((looks(), tries()), (0, 1));
    lidarr.wait_for_calls("GET artist", 2);
    assert!(failed.elapsed() > Duration::from_secs(4), "looked again {:?} after the failure", failed.elapsed());
    assert_eq!(looks(), 1);
    // That was its second: the next look is a minute away.
    thread::sleep(Duration::from_secs(7));
    assert_eq!((looks(), tries()), (1, 2));
    assert!(matches!(server.call(&member, Call::After { job }), Answer::Working));
}

// A request by hand between two artists of a running import.

const MARKED: &str = "PUT album/monitor";
const MARKING: (&str, &str) = ("PUT", "/api/v1/album/monitor");

/// Artists 101 and on, each with one album: "BatchAlbum01" is number 201.
fn seed_many(lidarr: &MockLidarr, count: i64) {
    let mut state = lock(&lidarr.state);
    state.mutation_delay_ms = 20;
    state.many_artists = (1..=count).map(|i| (100 + i, format!("40000000-0000-4000-8000-{i:012}"), format!("BatchArtist{i:02}"),
        200 + i, format!("50000000-0000-4000-8000-{i:012}"), format!("BatchAlbum{i:02}"), false)).collect();
}

fn import_of(numbers: impl IntoIterator<Item = i64>) -> Change {
    Change::Batch { singles: false, lines: numbers.into_iter().map(|i| BatchLine {
        artist: format!("BatchArtist{i:02}"), album: format!("BatchAlbum{i:02}"), song: format!("Track {i:02}"),
    }).collect() }
}

fn request_of(server: &TestServer, who: &Person, i: i64) -> Change {
    let search = Search::new(&format!("BatchAlbum{i:02} BatchArtist{i:02}")).unwrap();
    let Answer::FoundAny { albums, next: None } = server.call(who, Call::FindAny { search, after: None }) else { panic!("no offer") };
    assert_eq!(albums.len(), 1);
    Change::Request { offer: albums[0].album.clone() }
}

fn states(server: &TestServer, who: &Person) -> Vec<(JobId, QueueState)> {
    queue_of(server, who).iter().map(|item| (item.job, item.state)).collect()
}

fn in_batch(server: &TestServer, who: &Person, job: JobId) -> Vec<BatchLineProgress> {
    let Answer::BatchLines { lines, .. } = server.call(who, Call::BatchLines { job, after: None }) else { panic!("no lines") };
    lines.into_iter().map(|line| line.progress).collect()
}

fn all_done(server: &TestServer, who: &Person, job: JobId) -> bool {
    in_batch(server, who, job).iter().all(|line| matches!(line, BatchLineProgress::Done { .. }))
}

/// A job that ends well within a minute: an artist new to Lidarr is watched for half of one.
fn done_in_time(server: &TestServer, who: &Person, job: JobId) -> Completed {
    let until = Instant::now() + Duration::from_secs(60);
    loop {
        match server.call(who, Call::After { job }) {
            Answer::Done { result } => return result,
            Answer::Working => {}
            other => panic!("unexpected answer: {other:?}"),
        }
        assert!(Instant::now() < until, "the job did not end");
        thread::sleep(Duration::from_millis(40));
    }
}

#[test]
fn s19b_an_album_by_hand_goes_between_two_artists_of_its_own_import() {
    let lidarr = MockLidarr::start();
    seed_many(&lidarr, 4);
    let (server, [admin, member, _]) = TestServer::start("s19b-album", Some(endpoint(lidarr.address)));
    server.configure(&server.redeem(admin, 1, TEST_PAGE));
    let member = server.redeem(member, 2, "");
    let wanted = request_of(&server, &member, 4);

    lidarr.hold_response(Some(MARKING));
    let import = begun(server.call(&member, begin(1, import_of(1..=3))));
    lidarr.wait_for_call(MARKED);
    let single = begun(server.call(&member, begin(2, wanted)));
    let working = |added| QueueState::BatchWorking { added, total: 3 };
    waiting_for("the request was taken up", || lock(&requests_of(&server).rooms).jobs.len() == 2);

    // Two rows at work, in the order they were asked for, and one of them done first.
    lidarr.hold_response(Some(("GET", "/api/v1/album?artistId=104")));
    lidarr.wait_for_call("GET album?artistId=104");
    waiting_for("both at work", || states(&server, &member) == [(import, working(1)), (single, QueueState::Working)]);
    lidarr.hold_response(Some(("GET", "/api/v1/album?artistId=103")));
    assert_eq!(server.done(&member, single), Completed::Requested { placed: true });
    lidarr.wait_for_call("GET album?artistId=103");
    assert_eq!(states(&server, &member), [(import, working(2))]);
    lidarr.hold_response(None);
    assert_eq!(server.done(&member, import), Completed::Batch);
    assert!(all_done(&server, &member, import));
    assert_eq!(lock(&lidarr.state).monitored_order, [201, 204, 202, 203]);
    assert_eq!(lidarr.take_calls().iter().filter(|call| *call == "POST command").count(), 4);
}

#[test]
fn s19b_an_artist_and_chosen_releases_by_hand_go_between_two_artists_too() {
    let lidarr = MockLidarr::start();
    seed_many(&lidarr, 4);
    let (server, [admin, member, _]) = TestServer::start("s19b-artist", Some(endpoint(lidarr.address)));
    server.configure(&server.redeem(admin, 1, TEST_PAGE));
    let member = server.redeem(member, 2, "");
    assert!(matches!(server.call(&member, Call::FindArtists { search: Search::new("Quillon Vane").unwrap(), after: None }), Answer::FoundArtists { .. }));
    let id = LidarrNumber::new(104).unwrap();
    let Answer::Listed { releases: albums, .. } = server.call(&member, Call::Listed { artist: id, after: None }) else { panic!("no list") };
    let artist = wire::ArtistTarget { id, artist: MusicBrainzId::new("40000000-0000-4000-8000-000000000004").unwrap() };
    let releases = Change::Want { artist, albums: albums.iter().map(|row| wire::AlbumTarget { id: row.id, release: row.album.clone() }).collect() };
    lidarr.take_calls();

    lidarr.hold_response(Some(MARKING));
    let import = begun(server.call(&member, begin(1, import_of(1..=3))));
    lidarr.wait_for_call(MARKED);
    let all = begun(server.call(&member, begin(2, Change::AddArtist { artist: MusicBrainzId::new(ARTIST).unwrap() })));
    let some = begun(server.call(&member, begin(3, releases)));
    // Long enough for the first to be in line before the import gives its turn back.
    thread::sleep(Duration::from_millis(300));
    lidarr.hold_response(None);
    assert_eq!(server.done(&member, all), Completed::ArtistAdded { count: 0 });
    assert_eq!(server.done(&member, some), Completed::Wanted);
    assert_eq!(server.done(&member, import), Completed::Batch);
    assert!(all_done(&server, &member, import));
    let calls = lidarr.take_calls();
    let changes: Vec<_> = calls.iter().filter(|call| call.starts_with("PUT ")).map(String::as_str).collect();
    assert_eq!(changes, [MARKED, "PUT artist/5", MARKED, MARKED, MARKED]);
    assert_eq!(lock(&lidarr.state).monitored_order, [201, 202, 204, 203]);
}

#[test]
fn s19b_a_request_for_an_artist_still_to_come_in_the_import_goes_only_once_that_one_is_written_down() {
    let lidarr = MockLidarr::start();
    seed_many(&lidarr, 4);
    let (server, [admin, member, _]) = TestServer::start("s19b-later-line", Some(endpoint(lidarr.address)));
    server.configure(&server.redeem(admin, 1, TEST_PAGE));
    let member = server.redeem(member, 2, "");
    let wanted = request_of(&server, &member, 2);

    lidarr.hold_response(Some(MARKING));
    let import = begun(server.call(&member, begin(1, import_of(1..=4))));
    lidarr.wait_for_call(MARKED);
    let single = begun(server.call(&member, begin(2, wanted)));
    thread::sleep(Duration::from_millis(300));
    // The second artist of the import comes next, with the request still in line.
    lidarr.hold_response(Some(("GET", "/api/v1/album?artistId=102")));
    lidarr.wait_for_call("GET album?artistId=102");
    let queued = [(import, QueueState::BatchWorking { added: 1, total: 4 }), (single, QueueState::Queued)];
    assert_eq!(states(&server, &member), queued);
    lidarr.hold_response(Some(MARKING));
    lidarr.wait_for_calls(MARKED, 2);
    assert_eq!(states(&server, &member), queued);
    // Once it is written down the request goes, before the import has ended: at the latest
    // after the next artist, whose turn the import may have asked for first.
    lidarr.hold_response(Some(("GET", "/api/v1/album?artistId=104")));
    assert_eq!(server.done(&member, single), Completed::Requested { placed: false });
    assert!(matches!(server.call(&member, Call::After { job: import }), Answer::Working));
    lidarr.hold_response(None);
    assert_eq!(server.done(&member, import), Completed::Batch);
    assert_eq!(lock(&lidarr.state).monitored_order, [201, 202, 203, 204]);
}

#[test]
fn s19b_while_an_import_settles_another_artists_album_goes_and_its_own_artists_waits() {
    let lidarr = MockLidarr::start();
    {
        let mut state = lock(&lidarr.state);
        state.single_mode = true;
        state.second_artist = true;
        state.new_releases = Some("new".into());
        state.mutation_delay_ms = 20;
    }
    let (server, [admin, member, _]) = TestServer::start("s19b-settling", Some(endpoint(lidarr.address)));
    server.configure(&server.redeem(admin, 1, TEST_PAGE));
    let member = server.redeem(member, 2, "");
    let glass = server.offer(&member);
    let Answer::FoundAny { albums, .. } = server.call(&member, Call::FindAny { search: Search::new("Quiet Coast Paper Tides").unwrap(), after: None }) else { panic!("no offer") };
    let line = BatchLine { artist: "Quillon Vane".into(), album: "Glass Orchard".into(), song: "First Light".into() };
    let import = begun(server.call(&member, begin(1, Change::Batch { singles: true, lines: vec![line] })));
    waiting_for("the import settles", || matches!(in_batch(&server, &member, import)[0], BatchLineProgress::Asked { .. }));
    let own = begun(server.call(&member, begin(2, Change::Request { offer: glass })));
    let other = begun(server.call(&member, begin(3, Change::Request { offer: albums[0].album.clone() })));
    assert_eq!(server.done(&member, other), Completed::Requested { placed: true });
    assert_eq!(states(&server, &member), [(import, QueueState::BatchWorking { added: 0, total: 1 }), (own, QueueState::Queued)]);
    assert_eq!(lock(&lidarr.state).new_releases.as_deref(), Some("none"));
    assert_eq!(done_in_time(&server, &member, import), Completed::Batch);
    assert_eq!(server.done(&member, own), Completed::Requested { placed: false });
    assert_eq!(lock(&lidarr.state).new_releases.as_deref(), Some("new"));
}

#[test]
fn s19b_with_ten_requests_in_line_the_import_still_has_every_second_turn() {
    let lidarr = MockLidarr::start();
    seed_many(&lidarr, 16);
    let (server, [admin, member, _]) = TestServer::start("s19b-ten", Some(endpoint(lidarr.address)));
    server.configure(&server.redeem(admin, 1, TEST_PAGE));
    let member = server.redeem(member, 2, "");
    let wanted: Vec<_> = (7..=16).map(|i| request_of(&server, &member, i)).collect();

    lidarr.hold_response(Some(MARKING));
    let import = begun(server.call(&member, begin(1, import_of(1..=6))));
    lidarr.wait_for_call(MARKED);
    let singles: Vec<_> = (2..).zip(wanted).map(|(number, change)| begun(server.call(&member, begin(number, change)))).collect();
    thread::sleep(Duration::from_millis(300));
    lidarr.hold_response(None);
    for job in singles {
        assert_eq!(done_in_time(&server, &member, job), Completed::Requested { placed: true });
    }
    assert_eq!(server.done(&member, import), Completed::Batch);
    assert!(all_done(&server, &member, import));
    assert_eq!(lock(&lidarr.state).monitored_order,
        [201, 207, 202, 208, 203, 209, 204, 210, 205, 211, 206, 212, 213, 214, 215, 216]);
}

#[test]
fn s19b_a_second_import_and_a_removal_wait_and_no_request_passes_a_removal() {
    let lidarr = MockLidarr::start();
    seed_many(&lidarr, 7);
    let (server, [admin, member, _]) = TestServer::start("s19b-removal", Some(endpoint(lidarr.address)));
    server.configure(&server.redeem(admin, 1, TEST_PAGE));
    let member = server.redeem(member, 2, "");
    let [asked, before, after] = [5, 6, 7].map(|i| request_of(&server, &member, i));
    let asked = begun(server.call(&member, begin(9, asked)));
    assert_eq!(server.done(&member, asked), Completed::Requested { placed: true });
    let release = MusicBrainzId::new("50000000-0000-4000-8000-000000000005").unwrap();
    lidarr.take_calls();

    lidarr.hold_response(Some(MARKING));
    let first = begun(server.call(&member, begin(1, import_of(1..=3))));
    lidarr.wait_for_call(MARKED);
    let second = begun(server.call(&member, begin(2, import_of([4]))));
    let before = begun(server.call(&member, begin(3, before)));
    let removal = begun(server.call(&member, begin(4, Change::Cancel { album: LidarrNumber::new(205).unwrap(), release })));
    let after = begun(server.call(&member, begin(5, after)));
    thread::sleep(Duration::from_millis(300));
    lidarr.hold_response(Some(("GET", "/api/v1/album?artistId=103")));
    lidarr.wait_for_call("GET album?artistId=103");
    waiting_for("only the first request has gone", || states(&server, &member) == [
        (first, QueueState::BatchWorking { added: 2, total: 3 }), (second, QueueState::BatchQueued { total: 1 }),
        (removal, QueueState::Queued), (after, QueueState::Queued),
    ]);
    assert_eq!(server.done(&member, before), Completed::Requested { placed: true });
    lidarr.hold_response(None);
    assert_eq!(server.done(&member, first), Completed::Batch);
    assert_eq!(server.done(&member, second), Completed::Batch);
    assert_eq!(server.outcome(&member, removal), Err(Refusal::NoLongerListed));
    assert_eq!(server.done(&member, after), Completed::Requested { placed: true });
    assert_eq!(lock(&lidarr.state).monitored_order, [205, 201, 206, 202, 203, 204, 207]);
}

#[test]
fn s19b_a_request_beside_its_own_import_is_refused_the_last_worker_while_another_account_waits() {
    let lidarr = MockLidarr::start();
    seed_many(&lidarr, 12);
    let (server, [admin, members @ ..]) = TestServer::start_with_clock::<6>("s19b-fourth", Some(endpoint(lidarr.address)), Arc::new(now));
    server.configure(&server.redeem(admin, 1, TEST_PAGE));
    let members: Vec<_> = members.into_iter().enumerate().map(|(index, code)| server.redeem(code, index as u8 + 2, "")).collect();
    let [first, .., fourth, fifth] = &members[..] else { panic!("five members") };
    let wanted = [(fourth, 10), (first, 11), (fifth, 12)].map(|(who, i)| (who, request_of(&server, who, i)));

    lidarr.hold_response(Some(MARKING));
    let imports: Vec<_> = members[..3].iter().zip([1..=3, 4..=6, 7..=9])
        .map(|(who, lines)| begun(server.call(who, begin(1, import_of(lines))))).collect();
    lidarr.wait_for_call(MARKED);
    let rooms = requests_of(&server).rooms.clone();
    waiting_for("three imports at work", || lock(&rooms).jobs.len() == 3);
    // The fourth worker goes to the fourth account; then the first account asks, and the fifth.
    let mut jobs = Vec::new();
    for (who, change) in wanted {
        jobs.push((who, begun(server.call(who, begin(2, change)))));
        waiting_for("all four workers at work", || lock(&rooms).jobs.len() == 4);
    }
    lidarr.hold_response(None);
    for (who, job) in jobs {
        assert_eq!(done_in_time(&server, who, job), Completed::Requested { placed: true });
    }
    for (who, job) in members.iter().zip(imports) {
        assert_eq!(done_in_time(&server, who, job), Completed::Batch);
        assert!(all_done(&server, who, job));
    }
    let order = lock(&lidarr.state).monitored_order.clone();
    let at = |album| order.iter().position(|&known| known == album).unwrap();
    assert!(at(210) < at(212) && at(212) < at(211), "{order:?}");
    // And not at the very end either: the first account's import is not held to be over first.
    assert!(at(211) < order.len() - 1, "{order:?}");
}

#[test]
fn s19b_a_restart_with_an_import_and_a_request_at_lidarr_loses_and_repeats_nothing_in_either_order() {
    for request_first in [false, true] {
        let lidarr = MockLidarr::start();
        seed_many(&lidarr, 4);
        let (mut server, [admin, member, _]) = TestServer::start_child(&format!("s19b-restart-{request_first}"), lidarr.address);
        server.configure(&server.redeem(admin, 1, TEST_PAGE));
        let member = server.redeem(member, 2, "");
        let wanted = request_of(&server, &member, 4);
        lidarr.hold_response(Some(MARKING));
        let mut import = begun(server.call(&member, begin(1, import_of(1..=3))));
        lidarr.wait_for_call(MARKED);
        let mut single = begun(server.call(&member, begin(2, wanted)));
        thread::sleep(Duration::from_millis(300));
        lidarr.hold_response(Some(("GET", "/api/v1/album?artistId=104")));
        lidarr.wait_for_call("GET album?artistId=104");
        lidarr.hold_response(Some(("POST", "/api/v1/command")));
        lidarr.wait_for_calls("POST command", 2);
        server.kill_child();
        lidarr.hold_response(None);

        {
            let db = Connection::open(server.root.join("data/nexus.db")).unwrap();
            let stage = |job| db.query_row("SELECT stage FROM requests_jobs WHERE id = ?1", [row_id(job).unwrap()], |row| row.get::<_, i64>(0)).unwrap();
            assert_eq!((stage(import), stage(single)), (MAY_HAVE_CHANGED, MAY_HAVE_CHANGED));
            if request_first {
                // Never so by itself: the import is at work before the request may go beside it.
                let (low, high) = (row_id(import).unwrap(), row_id(single).unwrap());
                db.execute_batch(&format!("PRAGMA foreign_keys = OFF; BEGIN;
                    UPDATE requests_jobs SET id = 99999 WHERE id = {low}; UPDATE requests_jobs SET id = {low} WHERE id = {high};
                    UPDATE requests_jobs SET id = {high} WHERE id = 99999; UPDATE requests_lines SET job = {high} WHERE job = {low}; COMMIT;")).unwrap();
                std::mem::swap(&mut import, &mut single);
            }
        }
        server.launch(lidarr.address);
        assert_eq!(server.done(&member, single), Completed::Requested { placed: true });
        assert_eq!(done_in_time(&server, &member, import), Completed::Batch);
        assert!(all_done(&server, &member, import));
        assert_eq!(lock(&lidarr.state).monitored_order, [201, 204, 202, 203]);
        assert_eq!(lidarr.take_calls().iter().filter(|call| *call == "POST command").count(), 4);
        assert!(queue_of(&server, &member).is_empty());
    }
}

#[test]
fn s19b_lidarr_away_between_two_artists_puts_both_back_in_line_and_counts_only_the_import() {
    let lidarr = MockLidarr::start();
    seed_many(&lidarr, 4);
    let (server, [admin, member, _]) = TestServer::start("s19b-away", Some(endpoint(lidarr.address)));
    server.configure(&server.redeem(admin, 1, TEST_PAGE));
    let member = server.redeem(member, 2, "");
    let wanted = request_of(&server, &member, 4);
    let returns = |job| {
        let db = Connection::open(server.root.join("data/nexus.db")).unwrap();
        read_work(&db, row_id(job).unwrap()).unwrap().returns
    };
    lidarr.hold_response(Some(MARKING));
    let import = begun(server.call(&member, begin(1, import_of(1..=3))));
    lidarr.wait_for_call(MARKED);
    let single = begun(server.call(&member, begin(2, wanted)));
    waiting_for("the request was taken up", || lock(&requests_of(&server).rooms).jobs.len() == 2);
    {
        let mut state = lock(&lidarr.state);
        state.fail_artist_list = true;
        state.status_down = true;
    }
    lidarr.hold_response(None);
    waiting_for("both back in line", || lock(&requests_of(&server).rooms).jobs.is_empty());
    // The request could not ask whether it has to wait for Lidarr, so it waits: no try of its own.
    assert_eq!((returns(import), returns(single)), (1, 0));
    {
        let mut state = lock(&lidarr.state);
        state.fail_artist_list = false;
        state.status_down = false;
    }
    probe_now(&server);
    assert_eq!(server.done(&member, single), Completed::Requested { placed: true });
    assert_eq!(server.done(&member, import), Completed::Batch);
    assert!(all_done(&server, &member, import));
    let mut order = lock(&lidarr.state).monitored_order.clone();
    order.sort_unstable();
    assert_eq!(order, [201, 202, 203, 204]);
}

/// "Everything from this artist", asked for by another account while an import has turned the
/// artist's "new releases" setting off for a moment. `first`: asked for just before that.
fn everything_from_an_artist_while_anothers_import_has_its_setting(name: &str, first: bool) {
    let lidarr = MockLidarr::start();
    {
        let mut state = lock(&lidarr.state);
        state.single_mode = true;
        state.second_artist = true;
        state.monitored = true;
        state.new_releases = Some("new".into());
    }
    let (server, [admin, member, other]) = TestServer::start(name, Some(endpoint(lidarr.address)));
    server.configure(&server.redeem(admin, 1, TEST_PAGE));
    let member = server.redeem(member, 2, "");
    let other = server.redeem(other, 3, "");
    assert!(matches!(server.call(&other, Call::FindArtists { search: Search::new("Quillon Vane").unwrap(), after: None }), Answer::FoundArtists { .. }));
    let Answer::FoundAny { albums, .. } = server.call(&other, Call::FindAny { search: Search::new("Quiet Coast Paper Tides").unwrap(), after: None }) else { panic!("no offer") };
    let everything = begin(1, Change::AddArtist { artist: MusicBrainzId::new(ARTIST).unwrap() });
    let lines = kept_lines(&server);
    let line = BatchLine { artist: "Quillon Vane".into(), album: "Glass Orchard".into(), song: "First Light".into() };
    let import = begin(1, Change::Batch { singles: true, lines: vec![line] });

    let (import, everything) = if first {
        lidarr.hold_response(Some(("GET", "/api/v1/album?artistId=5")));
        let import = begun(server.call(&member, import));
        lidarr.wait_for_call("GET album?artistId=5");
        let everything = begun(server.call(&other, everything));
        waiting_for("the other request was taken up", || lock(&requests_of(&server).rooms).jobs.len() == 2);
        lidarr.hold_response(None);
        lidarr.wait_for_call("PUT artist/5");
        (import, everything)
    } else {
        let import = begun(server.call(&member, import));
        lidarr.wait_for_call("PUT artist/5");
        (import, begun(server.call(&other, everything)))
    };
    // What that account asks for next is not held up by it.
    let album = begun(server.call(&other, begin(2, Change::Request { offer: albums[0].album.clone() })));
    assert_eq!(server.done(&other, album), Completed::Requested { placed: true });
    assert!(matches!(server.call(&member, Call::After { job: import }), Answer::Working));
    assert_eq!(done_in_time(&server, &member, import), Completed::Batch);
    assert!(matches!(done_in_time(&server, &other, everything), Completed::ArtistAdded { .. }));
    assert_eq!(lock(&lidarr.state).new_releases.as_deref(), Some("all"), "the artist's later releases would not come");
    // Taken up and put back in line only if it was asked for before the import got there.
    assert_eq!(lock(&lines).iter().any(|line| line.ends_with("waits for an import")), first);
}

#[test]
fn s19b_everything_from_an_artist_is_not_undone_by_another_accounts_import_of_singles() {
    everything_from_an_artist_while_anothers_import_has_its_setting("s19b-everything-during", false);
}

#[test]
fn s19b_everything_from_an_artist_asked_for_just_before_is_not_undone_either() {
    everything_from_an_artist_while_anothers_import_has_its_setting("s19b-everything-before", true);
}

#[test]
fn s19b_everything_from_an_artist_is_not_undone_while_anothers_import_watches_them_being_read_in() {
    let lidarr = MockLidarr::start();
    lock(&lidarr.state).new_artist_albums = Some((false, vec![
        (731, extra_mbid(1), "Cinder One".into(), false), (732, extra_mbid(2), "Cinder Two".into(), false),
    ]));
    lock(&lidarr.state).late_album = Some((733, extra_mbid(3), "Cinder Three".into(), true));
    let (server, [admin, member, other]) = TestServer::start("s19b-everything-new", Some(endpoint(lidarr.address)));
    server.configure(&server.redeem(admin, 1, TEST_PAGE));
    let member = server.redeem(member, 2, "");
    let other = server.redeem(other, 3, "");
    assert!(matches!(server.call(&other, Call::FindArtists { search: Search::new("Cinder Harbor").unwrap(), after: None }), Answer::FoundArtists { .. }));
    let line = BatchLine { artist: "Cinder Harbor".into(), album: "Cinder One".into(), song: "Ash".into() };
    let import = begun(server.call(&member, begin(1, Change::Batch { singles: false, lines: vec![line] })));
    waiting_for("the artist is being read in", || matches!(in_batch(&server, &member, import)[0], BatchLineProgress::Asked { .. }));
    let everything = begun(server.call(&other, begin(1, Change::AddArtist { artist: MusicBrainzId::new("30000000-0000-0000-0000-000000000007").unwrap() })));
    assert_eq!(done_in_time(&server, &member, import), Completed::Batch);
    assert!(matches!(done_in_time(&server, &other, everything), Completed::ArtistAdded { .. }));
    let state = lock(&lidarr.state);
    let (_, albums) = state.new_artist_albums.as_ref().unwrap();
    assert_eq!(albums.iter().map(|(id, .., wanted)| (*id, *wanted)).collect::<Vec<_>>(), [(731, true), (732, true), (733, true)]);
}
