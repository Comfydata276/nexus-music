//! Requests against a stand-in for Aurral 3.5.2, which keeps a library, jobs and albums as it
//! does and answers in its words (from the answers recorded of the real one). Made-up names.

use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, Mutex};

use axum::body::{Body, Bytes};
use axum::extract::State as Of;
use axum::http::{HeaderMap, Method, Request, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Router};
use base64::Engine;
use nexus_core::nexus::account::{self, AccountId, SignedIn};
use nexus_core::nexus::admin::{self, asks as listed};
use nexus_core::nexus::asks::{self, Album, Answer, Call, Kinds, Mbid, Message, Refusal, Row, Song, Sound, State, Text, This, What, Which, Why, Words};
use nexus_core::nexus::kept::{Fingerprint, SessionKind};
use serde_json::{Value, json};
use tower::ServiceExt;

use super::Asks;
use super::rows::Pace;
use super::work::Sent;
use crate::accounts::admit::Caller;
use crate::accounts::bench::{self, Bench, Made};
use crate::accounts::music::MusicSide;
use crate::music::MusicClient;
use crate::store::aurral::{Admin, Work, WorkKind, install};

const MINUTE: u64 = 60_000;
const DAY: u64 = 24 * 60 * MINUTE;
const NEXUS_PASSWORD: &str = "a made-up password of the test's";
const ORIGIN: &str = "https://nexus.example.test";
const HOLLOW: &str = "35a1b8b2-8392-4f26-a8bc-f292658865a4";
const ISOBAR: &str = "bc26c623-4555-44ca-ac53-ea8d9851c0d9";
const SALT_LEDGER: &str = "84bd2cef-049f-43a8-ae25-2df8a6ea8a77";

struct Job {
    id: String, status: &'static str, title: String, artist: String, by: String, alone: bool, found: Option<u64>,
    /// What it says of this one when it failed, if not what it says of any.
    error: Option<&'static str>,
    /// A file was found for it and its download begun, in this attempt: Aurral goes on naming it.
    begun: bool,
}

/// What Aurral 3.5.2 says when a download has broken off, and when it has nobody (else) to ask.
const BROKE_OFF: &str = "Soulseek: slskd transfer failed: Completed, Errored";
const NOBODY: &str = "Soulseek: No suitable slskd search results";
const WRONG_ALBUM_FILE: &str = "Album file failed verification: duration mismatch";
const NOT_IN_ALBUM: &str = "Track was not in the album download";
/// What it says of a file that came and was not the song, where that is its last word.
const REFUSED: &str = "Soulseek: downloaded file contradicts the requested recording: title";

struct Record { number: u64, songs: Vec<String>, unreleased: bool, watched: bool }

#[derive(Default)]
struct World {
    /// In the library: (title, artist).
    library: HashSet<(String, String)>,
    jobs: Vec<Job>,
    /// What it says of any job that failed, if not something that means nothing here.
    failing: Option<&'static str>,
    /// What the catalogue knows, by ID: albums that can be asked for.
    albums: BTreeMap<String, Record>,
    /// Every call but the admin's sign-in: who, how and where.
    calls: Vec<(String, Method, String)>,
    /// The next call to a place that starts so gets this instead.
    refuse: Vec<(&'static str, u16, &'static str)>,
    away: bool,
    /// So many more calls to that place are answered, and then no more of any kind.
    fail_after: Option<(&'static str, usize)>,
    /// Ana's name and password are not taken while this is so.
    refuse_ana: bool,
    /// The catalogue has all it says of albums and artists in its lists twice.
    doubled: bool,
    /// Where 30 seconds of any song are.
    clip: Option<&'static str>,
    /// The kinds of file it takes.
    kinds: Vec<&'static str>,
    /// It takes a song and gives no number for it, as the real one does where the song is known
    /// to it on an album and it can fetch nothing now.
    numberless: bool,
    /// Albums whose list of songs it does not have in full, by ID: how many files it has of
    /// them, and how many songs it knows of.
    unlisted: BTreeMap<String, (u32, u32)>,
    /// Hangs on to a question for the album or song asked for until told.
    hold: Option<Arc<tokio::sync::Notify>>,
    /// The same with a file that is kept, before it moves it.
    moving: Option<Arc<tokio::sync::Notify>>,
    /// And with the list of what is held.
    listing: Option<Arc<tokio::sync::Notify>>,
    made: u64,
}

impl Job {
    /// A new attempt knows nothing of the one before.
    fn anew(&mut self) { (self.status, self.error, self.begun) = ("pending", None, false); }
}

impl World {
    fn job(&mut self, title: &str, artist: &str, by: &str, alone: bool) -> String {
        if let Some(job) = self.jobs.iter_mut().find(|job| job.title == title && job.artist == artist) {
            if matches!(job.status, "failed" | "cancelled") { job.anew(); }
            return job.id.clone();
        }
        self.made += 1;
        let id = format!("0000{:04}-job", self.made);
        self.jobs.push(Job { id: id.clone(), status: "pending", title: title.into(), artist: artist.into(), by: by.into(), alone, found: None, error: None, begun: false });
        id
    }

    fn set(&mut self, title: &str, status: &'static str) {
        self.jobs.iter_mut().find(|job| job.title == title).expect("a job of that name").status = status;
    }

    /// It has given up on it, with these words, after a download was `begun` or without.
    fn fail(&mut self, title: &str, error: &'static str, begun: bool) {
        self.set(title, "failed");
        let job = self.jobs.iter_mut().find(|job| job.title == title).unwrap();
        (job.error, job.begun) = (Some(error), begun);
    }

    /// Its download has begun: from now on it names the file.
    fn begin(&mut self, title: &str) {
        self.set(title, "downloading");
        self.jobs.iter_mut().find(|job| job.title == title).unwrap().begun = true;
    }

    /// The album's folder ended without it. It is looked for singly, and names no file any more.
    fn let_go(&mut self, title: &str) { self.jobs.iter_mut().find(|job| job.title == title).expect("a job of that name").anew(); }

    /// The album's folder ended without it, and Aurral says why while looking for it singly.
    fn release(&mut self, title: &str, status: &'static str, error: &'static str) {
        let job = self.jobs.iter_mut().find(|job| job.title == title).expect("a job of that name");
        (job.status, job.error, job.begun) = (status, Some(error), false);
    }

    /// A file was found that may not be the song.
    fn block(&mut self, title: &str, found: u64) {
        self.set(title, "blocked");
        self.jobs.iter_mut().find(|job| job.title == title).unwrap().found = Some(found);
    }

    /// The download has ended and the library has the song.
    fn arrive(&mut self, title: &str) {
        let job = self.jobs.iter_mut().find(|job| job.title == title).expect("a job of that name");
        job.status = "done";
        self.library.insert((job.title.clone(), job.artist.clone()));
    }

    fn status(&self, album: &Record) -> Value {
        let mut counts = json!({"total": album.songs.len(), "available": 0, "missing": 0, "pending": 0, "downloading": 0, "done": 0,
            "cancel_requested": 0, "cancelled": 0, "saved": 0, "blocked": 0, "failed": 0});
        for title in &album.songs {
            let word = if self.library.iter().any(|(known, _)| known == title) { "available" }
                else { self.jobs.iter().find(|job| job.title == *title).map_or("missing", |job| job.status) };
            counts[word] = json!(counts[word].as_u64().unwrap() + 1);
        }
        let some = |word: &str| counts[word].as_u64().unwrap() > 0;
        let (status, code) = if album.unreleased { ("unreleased", None) }
            else if counts["available"] == counts["total"] { ("complete", None) }
            else if some("blocked") { ("blocked", Some("review_required")) }
            else if some("downloading") || some("done") { ("downloading", None) }
            else if some("pending") { (if some("available") { "partial" } else { "queued" }, None) }
            else if some("available") { ("partial", Some("source_failed")) }
            else if some("failed") { ("failed", Some("source_failed")) }
            else if some("cancelled") { ("cancelled", None) }
            else { ("missing", None) };
        json!({"libraryId": album.number.to_string(), "status": status, "counts": counts, "requestGroupId": "0a-group",
            "recovery": code.map(|code| json!({"code": code, "message": "Soulseek: /downloads/secret-path"}))})
    }
}

fn recorded() -> Value { serde_json::from_str(include_str!("../../tests/fixtures/aurral-3.5.2/catalogue.json")).unwrap() }

/// These lists of the answer, with all that is in them once more after it.
fn doubled(mut answer: Value, lists: &[&str]) -> Value {
    for list in lists {
        let all = answer[list].as_array_mut().unwrap();
        all.extend_from_within(..);
    }
    answer
}

fn say(status: u16, body: Value) -> Response { (StatusCode::from_u16(status).unwrap(), body.to_string()).into_response() }

async fn aurral(Of(world): Of<Arc<Mutex<World>>>, method: Method, uri: Uri, headers: HeaderMap, bytes: Bytes) -> Response {
    let asked = method == Method::POST && uri.path() == "/api/library/downloads/track";
    let hold = if asked { world.lock().unwrap().hold.clone() } else { None };
    let before = {
        let world = world.lock().unwrap();
        if uri.path().ends_with("/approve") { world.moving.clone() } else if uri.path() == "/api/playlists/jobs" { world.listing.clone() } else { None }
    };
    if let Some(before) = before { before.notified().await; }
    let answer = answer(&world, method, uri, headers, bytes);
    if let Some(hold) = hold { hold.notified().await; }
    answer
}

fn answer(world: &Mutex<World>, method: Method, uri: Uri, headers: HeaderMap, bytes: Bytes) -> Response {
    let path = uri.path().to_owned();
    let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    if path == "/api/auth/login" {
        if world.lock().unwrap().away { return say(502, Value::Null); }
        return say(200, json!({"token": "0b".repeat(32), "expiresAt": 1_900_000_000_000u64, "user": {"id": 1, "username": "operator", "role": "admin", "permissions": {}}}));
    }
    // How the admin's sign-in is found to be one, and how it ends.
    if path == "/api/users" { return say(200, json!([{"id": 1, "username": "operator", "role": "admin", "permissions": {}, "status": "active"}])); }
    if path == "/api/auth/logout" { return say(200, json!({"success": true})); }
    // Open to anybody, and asked without a sign-in.
    if path == "/api/health/live" {
        return if world.lock().unwrap().away { say(502, Value::Null) } else { say(200, json!({"status": "ok"})) };
    }
    let said = headers["authorization"].to_str().unwrap();
    let who = match said.strip_prefix("Basic ") {
        Some(pair) => String::from_utf8(base64::engine::general_purpose::STANDARD.decode(pair).unwrap()).unwrap().split_once(':').unwrap().0.to_owned(),
        None => "admin".to_owned(),
    };
    let mut world = world.lock().unwrap();
    world.calls.push((who.clone(), method.clone(), path.clone()));
    if let Some((place, left)) = &mut world.fail_after && path == *place {
        if *left == 0 { world.fail_after = None; world.away = true; } else { *left -= 1; }
    }
    if world.away { return (StatusCode::BAD_GATEWAY, "<html>down</html>").into_response(); }
    if who == "ana" && world.refuse_ana { return say(401, json!({"error": "Unauthorized"})); }
    if let Some(at) = world.refuse.iter().position(|(start, _, _)| path.starts_with(start) || format!("{method} {path}").starts_with(start)) {
        let (_, status, text) = world.refuse.remove(at);
        return (StatusCode::from_u16(status).unwrap(), [("retry-after", "7")], text).into_response();
    }
    let asked: BTreeMap<String, String> = url::form_urlencoded::parse(uri.query().unwrap_or("").as_bytes()).into_owned().collect();
    let parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    match (method.as_str(), parts.as_slice()) {
        ("GET", ["api", "library", "downloads", "track"]) => {
            let there = world.library.contains(&(asked["trackName"].clone(), asked["artistName"].clone()));
            say(200, json!({"owned": there.then(|| json!({"id": "1", "title": asked["trackName"], "trackMbid": ISOBAR}))}))
        }
        ("POST", ["api", "library", "downloads", "track"]) => {
            let (title, artist) = (body["trackName"].as_str().unwrap(), body["artistName"].as_str().unwrap());
            if world.library.contains(&(title.into(), artist.into())) { return say(200, json!({"success": true, "alreadyOwned": true, "queued": false})); }
            if world.numberless { return say(202, json!({"success": true, "queued": false, "jobId": null, "monitored": true})); }
            let id = world.job(title, artist, &who, true);
            say(202, json!({"success": true, "queued": true, "jobId": id}))
        }
        ("POST", ["api", "library", "albums", "request"]) => {
            let id = body["albumMbid"].as_str().unwrap().to_owned();
            let Some(mut album) = world.albums.remove(&id) else {
                return say(503, json!({"error": "Album metadata is unavailable; the request can be retried", "code": "metadata_unavailable"}));
            };
            album.watched = true;
            let artist = body["artistName"].as_str().unwrap();
            let wanted: Vec<String> = album.songs.iter().filter(|title| !world.library.iter().any(|(known, _)| known == *title)).cloned().collect();
            let jobs: Vec<String> = if album.unreleased { Vec::new() } else { wanted.iter().map(|title| world.job(title, artist, &who, false)).collect() };
            let status = world.status(&album);
            let answer = json!({"success": true, "artist": {"id": "388"}, "album": {"id": album.number.to_string(), "jobIds": jobs,
                "requestGroupId": "0a-group", "albumStatus": {"status": status["status"], "counts": status["counts"], "recovery": status["recovery"]}}});
            world.albums.insert(id, album);
            say(201, answer)
        }
        ("POST", ["api", "library", "albums", "lookup", "batch"]) => {
            let mut rows = recorded()["lookup"].clone();
            for (id, (files, tracks)) in &world.unlisted {
                rows[id.as_str()] = json!({"inLibrary": true, "status": "partial", "trackListComplete": false, "trackCount": tracks, "trackFileCount": files, "ownedTrackMbids": []});
            }
            rows.as_object_mut().unwrap().retain(|id, _| body["mbids"].as_array().unwrap().iter().any(|asked| asked == id.as_str()));
            say(200, rows)
        }
        ("POST", ["api", "library", "albums", number, "cancel"]) => {
            let titles = world.albums.values().find(|album| album.number.to_string() == *number).unwrap().songs.clone();
            let mut stopped = Vec::new();
            for job in &mut world.jobs {
                // A person's stops their own, and the admin's everybody's.
                if titles.contains(&job.title) && !matches!(job.status, "done" | "failed" | "cancelled") && (who == "admin" || who == job.by) {
                    job.status = "cancelled";
                    stopped.push(job.id.clone());
                }
            }
            if stopped.is_empty() && who != "admin" { return say(403, json!({"error": "You can only cancel your own downloads"})); }
            say(200, json!({"libraryId": number, "cancelledJobIds": stopped, "cleanupFailed": false}))
        }
        ("PUT", ["api", "library", "albums", number]) => {
            assert_eq!((who.as_str(), &body), ("admin", &json!({"monitored": false})));
            let album = world.albums.values_mut().find(|album| album.number.to_string() == *number).unwrap();
            album.watched = false;
            let titles = album.songs.clone();
            // And all that is being fetched of it stops, whoever asked.
            for job in &mut world.jobs {
                if titles.contains(&job.title) && !matches!(job.status, "done" | "failed" | "cancelled") { job.status = "cancelled"; }
            }
            say(200, json!({"id": number, "monitored": false}))
        }
        ("GET", ["api", "search", "link"]) => match recorded()["links"].get(&asked["url"]) {
            Some(link) if link.get("code").is_some() => say(link["status"].as_u64().unwrap() as u16, json!({"error": "Failed to resolve link", "code": link["code"]})),
            Some(link) => say(200, link.clone()),
            None => say(400, json!({"error": "Failed to resolve link", "code": "LINK_UNSUPPORTED"})),
        },
        ("GET", ["api", "library", "downloads", "status"]) => {
            let ids: HashSet<&str> = asked["albumIds"].split(',').collect();
            say(200, Value::Object(world.albums.values().filter(|album| ids.contains(album.number.to_string().as_str()))
                .map(|album| (album.number.to_string(), world.status(album))).collect()))
        }
        ("GET", ["api", "playlists", "jobs"]) => {
            say(200, world.jobs.iter().filter(|job| asked.get("status").is_none_or(|status| job.status == status))
                .map(|job| json!({"downloadClientId": job.begun.then_some("secret-path"), "remoteFilename": job.begun.then_some("secret-path"), "id": job.id, "status": job.status, "trackName": job.title, "artistName": job.artist, "completedAt": job.found, "playlistType": "library",
                    "albumMbid": world.albums.iter().find(|(_, album)| album.songs.contains(&job.title)).map(|(id, _)| id), "error": job.error.or(world.failing).unwrap_or("Soulseek: /downloads/secret-path")})).collect())
        }
        ("GET", ["api", "playlists", "staging-stream", id]) => {
            let Some(job) = world.jobs.iter().find(|job| job.id == *id && job.status == "blocked" && (who == "admin" || job.by == who)) else {
                return say(404, json!({"error": "Staging file not found"}));
            };
            let file = format!("fLaC of {}, found at {}", job.title, job.found.unwrap()).into_bytes();
            let sound = [("content-type", "audio/flac".to_owned()), ("accept-ranges", "bytes".to_owned()), ("x-aurral", "secret-path".to_owned())];
            match headers.get("range").map(|range| range.to_str().unwrap().strip_prefix("bytes=").unwrap().split_once('-').unwrap()) {
                None => (StatusCode::OK, sound, file).into_response(),
                Some((from, _)) if from.parse::<usize>().unwrap() >= file.len() => (StatusCode::RANGE_NOT_SATISFIABLE, sound, "no").into_response(),
                Some((from, to)) => {
                    let (from, to) = (from.parse::<usize>().unwrap(), to.parse::<usize>().unwrap_or(file.len() - 1));
                    let of = format!("bytes {from}-{to}/{}", file.len());
                    (StatusCode::PARTIAL_CONTENT, sound, [("content-range", of)], file[from..=to].to_vec()).into_response()
                }
            }
        }
        ("GET", ["api", "deezer", "preview"]) => match world.clip {
            Some(place) => (StatusCode::FOUND, [("location", place)]).into_response(),
            None => say(404, json!({"error": "Preview not found"})),
        },
        // As the real one, with what is nobody's business.
        ("GET", ["api", "settings"]) if who == "admin" => say(200, json!({
            "qualityProfile": {"order": ["flac-hires", "mp3-320"], "enabled": world.kinds, "cutoff": "flac-standard"},
            "integrations": {"slskd": {"apiKey": "secret-path"}, "ytdlp": {"enabled": true, "cookiesPath": "/secret-path"}},
        })),
        ("GET", ["api", "discover"]) => say(200, recorded()["discover"].clone()),
        ("POST", ["api", "playlists", "jobs", id, "approve"]) => {
            let Some(at) = world.jobs.iter().position(|job| job.id == *id && job.status == "blocked") else { return say(404, json!({"error": "Blocked job not found"})); };
            if who != "admin" && world.jobs[at].by != who { return say(403, json!({"error": "Forbidden"})); }
            let title = world.jobs[at].title.clone();
            world.arrive(&title);
            say(200, json!({"success": true, "path": "/data/downloads/secret-path"}))
        }
        ("POST", ["api", "playlists", "jobs", id, what]) => {
            let Some(job) = world.jobs.iter_mut().find(|job| job.id == *id) else { return say(404, json!({"error": "Track not found"})); };
            if who != "admin" && job.by != who { return say(403, json!({"error": "Forbidden"})); }
            if *what == "deny" {
                if job.status != "blocked" { return say(404, json!({"error": "Blocked job not found"})); }
                job.anew();
                return say(200, json!({"success": true}));
            }
            let ended = matches!(job.status, "done" | "cancelled" | "blocked") || (job.status == "failed" && !job.alone);
            if *what == "cancel" && ended || job.status == "done" { return say(409, json!({"error": "Track download is already finished", "status": job.status})); }
            if *what == "cancel" { job.status = "cancelled"; } else { job.anew(); }
            say(200, json!({"jobId": id, "status": job.status}))
        }
        ("GET", ["api", "search", "unified"]) => {
            assert_eq!(asked["limit"], "30");
            match recorded()["search"].get(asked["q"].to_lowercase()) {
                Some(found) if world.doubled => say(200, doubled(found.clone(), &["albums", "artists"])),
                Some(found) => say(200, found.clone()),
                None => say(200, json!({"query": asked["q"], "status": "unavailable", "top": null, "artists": [], "albums": [], "tracks": [], "labels": []})),
            }
        }
        ("GET", ["api", "artists", "release-group", id, rest @ ..]) => {
            let kind = if rest.is_empty() { "groups" } else { "tracks" };
            recorded()[kind].get(*id).map_or_else(|| say(404, json!({"error": "Release not found"})), |page| say(200, page.clone()))
        }
        ("GET", ["api", "artists", id]) => say(200, match recorded()["artists"].get(*id) {
            Some(page) if world.doubled => doubled(page.clone(), &["release-groups", "similar"]),
            Some(page) => page.clone(),
            None => json!({"id": id, "name": "Unknown Artist", "release-groups": [], "topTracks": []}),
        }),
        _ => say(404, json!({"error": "Not Found"})),
    }
}

struct Rig {
    bench: Bench,
    made: Vec<Made>,
    asks: Arc<Asks>,
    world: Arc<Mutex<World>>,
    router: Router,
    signed: Vec<SignedIn>,
    away: usize,
    last: u64,
    number: u64,
}

impl Rig {
    /// A server with an admin, Ana and Ben, who each have an Aurral login.
    fn new(test: &str) -> Rig { Rig::with(test, true) }

    fn with(test: &str, set_up: bool) -> Rig {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let music = MusicSide::new(MusicClient::trusting(tokio_rustls::rustls::RootCertStore::empty()), address.clone());
        let people = [("operator@example.test", true), ("ana@example.test", false), ("ben@example.test", false)];
        let (bench, made) = Bench::with_music(&format!("asks-{test}"), &people, music);
        let world = Arc::new(Mutex::new(World::default()));
        let app = Router::new().fallback(aurral).with_state(world.clone());
        bench.runtime.spawn(async move {
            let listener = tokio::net::TcpListener::from_std(listener).unwrap();
            while let Ok((socket, _)) = listener.accept().await {
                let app = app.clone();
                tokio::spawn(async move {
                    let service = hyper::service::service_fn(move |request: Request<hyper::body::Incoming>| app.clone().oneshot(request.map(Body::new)));
                    let _ = hyper::server::conn::http1::Builder::new().serve_connection(hyper_util::rt::TokioIo::new(socket), service).await;
                });
            }
        });
        let signed = made.iter().enumerate()
            .map(|(at, made)| bench::signed_in(&bench.sign_in(bench::with_code(&made.code, NEXUS_PASSWORD), at as u8 + 1))).collect();
        if set_up {
            let names: Vec<_> = made.iter().zip(["operator", "ana", "ben"]).map(|(made, name)| (made.number, name)).collect();
            bench.runtime.block_on(bench.accounts.desk.ask(move |keeper| {
                Admin::save(keeper, 1, &address, "operator", "a made-up password", bench::START).unwrap();
                for (account, name) in names {
                    let work = Work {
                        account, restore: keeper.restore(), count: 0, internal: address.clone(), username: name.into(),
                        cutoff: false, retain_user: false, failures: 0, due: 0, cutoff_since: None, last_problem: None,
                        kind: WorkKind::Create { candidate: Vec::new(), user_id: Some(account.to_string()) },
                    };
                    install(keeper, &work, &account.to_string(), "a made-up password", bench::START).unwrap();
                }
            })).unwrap();
        }
        let asks = Asks::new(bench.accounts.clone(), Some(ORIGIN.into()));
        let router = asks.router(Router::new());
        Rig { bench, made, asks, world, router, signed, away: 0, last: 0, number: 0 }
    }

    fn world(&self) -> std::sync::MutexGuard<'_, World> { self.world.lock().unwrap() }

    fn send(&self, path: &str, who: usize, session: &SignedIn, kind: SessionKind, page: bool, body: Vec<u8>) -> (u16, Vec<u8>) {
        let hash = Fingerprint::of(session.session.expose_bytes());
        let number = self.made[who].number;
        let device = self.bench.runtime.block_on(self.bench.accounts.desk.ask(move |keeper| {
            let account = keeper.load(number).unwrap();
            account.rows().devices.iter().find(|(_, row)| row.session.as_ref().is_some_and(|session| session.hash == hash)).map(|(id, _)| *id).unwrap()
        })).unwrap();
        let caller = Caller { account: AccountId::new(number).unwrap(), device, session: session.session_id, kind };
        let mut request = Request::post(path).header("content-type", "application/json").header("authorization", session.session.authorization().as_str());
        if page { request = request.header("origin", ORIGIN).header("x-nexus-admin", "1"); }
        let router = self.router.clone().layer(Extension(caller));
        self.bench.runtime.block_on(async move {
            let answer = router.oneshot(request.body(Body::from(body)).unwrap()).await.unwrap();
            (answer.status().as_u16(), axum::body::to_bytes(answer.into_body(), usize::MAX).await.unwrap().to_vec())
        })
    }

    fn call(&self, who: usize, call: Call) -> Answer {
        let session = &self.signed[who];
        let body = serde_json::to_vec(&Message { head: bench::head(session.restore), call }).unwrap();
        let (status, bytes) = self.send(asks::PATH, who, session, SessionKind::App, false, body);
        assert!(!String::from_utf8_lossy(&bytes).contains("secret-path"), "Aurral's own words are not passed on");
        match account::read_reply::<Answer>(status, &bytes).unwrap() {
            account::Reply::Done { result, .. } => result,
            other => panic!("{other:?}"),
        }
    }

    fn ask(&mut self, who: usize, what: What) -> Row {
        self.number += 1;
        match self.call(who, Call::Ask { request_id: account::RequestId::new(self.number).unwrap(), what }) {
            Answer::Row { row } => row,
            other => panic!("{other:?}"),
        }
    }

    /// As the loop does it: tells Aurral of everything that may be told now.
    fn told(&mut self) -> std::time::Duration {
        for _ in 0..2_100 {
            match self.bench.runtime.block_on(self.asks.send_one(self.last, &mut self.away)) {
                Sent::One(account) => self.last = account,
                Sent::Wait(wait) => return wait,
            }
        }
        panic!("it goes on telling Aurral");
    }

    fn look(&self) -> Pace { self.bench.runtime.block_on(self.asks.look(false)) }

    /// A look, and how long the loop rests after it with nobody's list open.
    fn look_then_rest(&self) -> u64 {
        self.bench.runtime.block_on(async { let pace = self.asks.look(false).await; self.asks.rest(pace).await }).as_millis() as u64
    }

    fn mine(&self, who: usize) -> Vec<Row> {
        match self.call(who, Call::Mine { before: None, which: Which::All }) { Answer::Mine { rows, .. } => rows, other => panic!("{other:?}") }
    }

    fn state(&self, who: usize) -> (State, Option<Why>) { let rows = self.mine(who); (rows[0].state, rows[0].why) }

    fn page(&self) -> SignedIn {
        bench::signed_in(&self.bench.sign_in_at_the_page(bench::with_password(self.made[0].email, NEXUS_PASSWORD), 9))
    }

    /// What the admin's page is answered.
    fn listed(&self, page: &SignedIn, call: listed::Call) -> listed::Answer {
        let body = serde_json::to_vec(&listed::Asks { head: bench::head(page.restore), call }).unwrap();
        let (status, bytes) = self.send(listed::PATH, 0, page, SessionKind::AdminPage, true, body);
        match admin::read_reply::<listed::Answer>(status, &bytes).unwrap() { admin::Reply::Done(answer) => answer, admin::Reply::Refused(why) => panic!("{why:?}") }
    }

    /// What the admin's page is answered, as JSON.
    fn listed_json(&self, page: &SignedIn, call: listed::Call) -> Value {
        let body = serde_json::to_vec(&listed::Asks { head: bench::head(page.restore), call }).unwrap();
        let (status, bytes) = self.send(listed::PATH, 0, page, SessionKind::AdminPage, true, body);
        assert_eq!(status, 200);
        serde_json::from_slice(&bytes).unwrap()
    }

    /// The sound a ticket is for: the status, two of the headers, and what came.
    fn hear(&self, ticket: &str, range: Option<&str>) -> (u16, Option<String>, Option<String>, Vec<u8>) {
        let mut request = Request::get(asks::SOUND_PATH).header(asks::SOUND_HEADER, ticket);
        if let Some(range) = range { request = request.header("range", range); }
        let router = self.router.clone();
        self.bench.runtime.block_on(async move {
            let answer = router.oneshot(request.body(Body::empty()).unwrap()).await.unwrap();
            assert!(answer.headers().get("x-aurral").is_none(), "nothing else of Aurral's answer is passed on");
            let of = |name: &str| answer.headers().get(name).map(|value| value.to_str().unwrap().to_owned());
            let (status, kind, part) = (answer.status().as_u16(), of("content-type"), of("content-range"));
            (status, kind, part, axum::body::to_bytes(answer.into_body(), usize::MAX).await.unwrap().to_vec())
        })
    }

    fn ticket(&self, who: usize, this: &This) -> String {
        match self.call(who, Call::Listen { this: this.clone() }) {
            Answer::Sound { sound: Sound::Held(ticket) } => ticket.as_str().to_owned(),
            other => panic!("{other:?}"),
        }
    }

    /// Who may ask, switched at the admin's page.
    fn switch(&self, who: usize, enabled: bool) {
        let page = self.page();
        let request_id = account::RequestId::new(900).unwrap();
        let account = AccountId::new(self.made[who].number).unwrap();
        let change = admin::RequestsEnabled { account, enabled };
        let request = admin::RequestGrant {
            head: bench::head(page.restore), change: admin::NamedChange { request_id, action: admin::Action::SetRequestsEnabled(change) },
            password: account::Password::presented(NEXUS_PASSWORD).unwrap(),
        };
        let session = account::Session::from_bytes(*page.session.expose_bytes());
        let granted = self.bench.runtime.block_on(self.bench.accounts.admin_grant(session, request));
        let admin::Reply::Done(account::GrantIssued { grant }) = admin::read_reply(granted.status, granted.body.bytes()).unwrap() else { panic!("no grant") };
        let body = admin::encode(&account::GrantedChange { head: bench::head(page.restore), request_id, grant, change: admin::RequestsEnabled { account, enabled } }).unwrap();
        assert_eq!(self.send(admin::SET_REQUESTS_ENABLED, 0, &page, SessionKind::AdminPage, true, body.bytes().to_vec()).0, 200);
    }
}

fn text(text: &str) -> Text { Text::new(text).unwrap() }

fn song(title: &str) -> What {
    What::Song(Song {
        title: text(title), artist: text("Brindle Hollow"), recording_id: None, artist_id: Mbid::new(HOLLOW), album: None, album_id: None,
        length_ms: Some(42_000), track: None, disc: None,
    })
}

fn album(title: &str, id: u8) -> What {
    What::Album(Album { album_id: Mbid::new(&album_id(id)).unwrap(), artist_id: Mbid::new(HOLLOW).unwrap(), title: text(title), artist: text("Brindle Hollow") })
}

fn album_id(id: u8) -> String { format!("a1b00000-0000-4000-8000-0000000000{id:02x}") }

fn known(world: &mut World, id: u8, songs: &[&str]) {
    world.albums.insert(album_id(id), Record { number: 400 + u64::from(id), songs: songs.iter().map(|title| (*title).into()).collect(), unreleased: false, watched: false });
}

#[test]
fn a_song_is_written_down_asked_for_as_the_person_and_here_only_when_the_library_has_it() {
    let mut rig = Rig::new("song");
    let row = rig.ask(1, song("Isobar"));
    assert_eq!((row.state, row.of, row.may_take_back, row.may_try_again), (State::Asked, 1, true, false));
    assert!(rig.world().calls.is_empty(), "nothing is asked of Aurral in the call itself");
    rig.told();
    let calls = rig.world().calls.clone();
    assert!(calls.iter().all(|(who, _, _)| who == "ana"), "asked as the person: {calls:?}");
    assert_eq!(calls.len(), 2, "is it there, and then the request: {calls:?}");
    assert_eq!(rig.state(1).0, State::Waiting);

    rig.world().set("Isobar", "downloading");
    assert_eq!(rig.look(), Pace::Often);
    assert_eq!(rig.state(1).0, State::Coming);
    // The download has ended, and the library does not have it yet: not "here".
    rig.world().set("Isobar", "done");
    rig.look();
    assert_eq!(rig.state(1).0, State::Coming);
    rig.world().arrive("Isobar");
    assert_eq!(rig.look(), Pace::Never);
    let row = rig.mine(1).remove(0);
    assert_eq!((row.state, row.here, row.may_take_back), (State::Here, 1, false));
    let What::Song(found) = &row.what else { panic!() };
    assert_eq!(found.recording_id, Mbid::new(ISOBAR), "asked for by its names, and found in the library by its ID");
    rig.world().calls.clear();
    rig.look();
    assert!(rig.world().calls.is_empty(), "nothing is left to look at");
}

#[test]
fn a_song_that_is_there_already_is_not_asked_for() {
    let mut rig = Rig::new("there");
    rig.world().library.insert(("Halfway Tram".into(), "Brindle Hollow".into()));
    rig.ask(1, song("Halfway Tram"));
    rig.told();
    assert_eq!(rig.state(1).0, State::Here);
    assert!(rig.world().jobs.is_empty());
}

#[test]
fn the_same_press_twice_and_the_same_song_twice_are_one_row() {
    let mut rig = Rig::new("twice");
    let first = rig.ask(1, song("Isobar"));
    let again = Call::Ask { request_id: account::RequestId::new(1).unwrap(), what: song("Isobar") };
    assert_eq!(rig.call(1, again), Answer::Row { row: first.clone() });
    assert_eq!(rig.ask(1, song("Isobar")).row, first.row);
    assert_ne!(rig.ask(2, song("Isobar")).row, first.row, "somebody else's is their own");
    assert_eq!(rig.mine(1).len(), 1);
}

#[test]
fn two_people_share_a_job_and_one_taking_it_back_leaves_it_to_the_other() {
    let mut rig = Rig::new("shared");
    let ana = rig.ask(1, song("Isobar"));
    let ben = rig.ask(2, song("Isobar"));
    rig.told();
    assert_eq!(rig.world().jobs.len(), 1);
    let Answer::Row { row } = rig.call(1, Call::TakeBack { row: ana.row }) else { panic!() };
    assert_eq!((row.state, row.may_try_again), (State::TakenBack, true));
    assert_eq!(rig.world().jobs[0].status, "pending", "Ben still waits for it");
    rig.look();
    assert_eq!((rig.state(1).0, rig.state(2).0), (State::TakenBack, State::Waiting));
    // The job is in Ana's name, so Ben could not stop it: the server does, as the admin.
    rig.world().calls.clear();
    rig.call(2, Call::TakeBack { row: ben.row });
    let who: Vec<_> = rig.world().calls.iter().map(|(who, _, _)| who.clone()).collect();
    assert_eq!(who, ["ben", "admin"]);
    assert_eq!(rig.world().jobs[0].status, "cancelled");
    assert_eq!(rig.call(2, Call::TakeBack { row: ben.row }), Answer::Refused { reason: Refusal::NotNow });
    assert_eq!(rig.call(2, Call::TakeBack { row: ana.row }), Answer::Refused { reason: Refusal::NoSuchRow }, "another's row is not there");
}

#[test]
fn nobody_can_see_or_change_another_persons_row() {
    let mut rig = Rig::new("others");
    let ana = rig.ask(1, song("Isobar"));
    let ben = rig.ask(2, album("Unheard Of", 9));
    rig.told();
    rig.world().set("Isobar", "failed");
    rig.look();
    let before = (rig.mine(1), rig.mine(2));
    assert_eq!((before.0.len(), before.1.len()), (1, 1), "each sees their own");
    rig.world().calls.clear();
    for (who, other) in [(1, ben.row), (2, ana.row), (0, ana.row), (0, ben.row)] {
        for call in [Call::TakeBack { row: other }, Call::Again { row: other }] {
            assert_eq!(rig.call(who, call), Answer::Refused { reason: Refusal::NoSuchRow });
        }
        for which in [Which::Open, Which::All] {
            // Another's number is only a place in the list: what comes is still one's own.
            for at in [other, asks::RowId(std::num::NonZeroU64::new(99).unwrap())] {
                let Answer::Mine { rows, .. } = rig.call(who, Call::Mine { before: Some(at), which }) else { panic!() };
                assert!(rows.iter().all(|row| row.row != other), "{who} {rows:?}");
            }
        }
    }
    assert_eq!((rig.mine(1), rig.mine(2)), before);
    assert!(rig.world().calls.is_empty(), "and nothing is said to Aurral");
}

#[test]
fn the_same_number_from_two_people_is_two_presses() {
    let rig = Rig::new("numbers");
    let press = |title| Call::Ask { request_id: account::RequestId::new(5).unwrap(), what: song(title) };
    let Answer::Row { row: ana } = rig.call(1, press("Isobar")) else { panic!() };
    let Answer::Row { row: ben } = rig.call(2, press("Marsh Bell")) else { panic!() };
    assert_eq!((ana.what.title(), ben.what.title()), ("Isobar", "Marsh Bell"));
}

#[test]
fn a_login_aurral_refuses_is_tried_once_and_the_person_is_told() {
    let mut rig = Rig::new("wrong-login");
    for title in ["Isobar", "Marsh Bell", "Low Water"] { rig.ask(1, song(title)); }
    rig.ask(2, song("Isobar"));
    rig.world().refuse_ana = true;
    rig.told();
    let tries = |rig: &Rig| rig.world().calls.iter().filter(|(who, _, _)| who == "ana").count();
    assert_eq!(tries(&rig), 1, "three songs, one try");
    assert!(rig.mine(1).iter().all(|row| (row.state, row.why) == (State::Failed, Some(Why::NotAllowed))));
    assert_eq!(rig.state(2).0, State::Waiting, "nobody else is held up");
    let find = Call::Find { words: Words::new("isobar").unwrap(), kinds: Kinds::All };
    assert_eq!(rig.call(1, find.clone()), Answer::Refused { reason: Refusal::NotSetUp });
    rig.bench.advance(14 * MINUTE);
    rig.told();
    assert_eq!(tries(&rig), 1, "nor by itself later");
    // Later a person may try, and once more it is one.
    rig.bench.advance(MINUTE);
    rig.world().calls.clear();
    for _ in 0..3 { assert_eq!(rig.call(1, find.clone()), Answer::Refused { reason: Refusal::NotSetUp }); }
    assert_eq!(tries(&rig), 1);
    rig.world().refuse_ana = false;
    rig.bench.advance(15 * MINUTE);
    assert!(matches!(rig.call(1, find), Answer::Found { .. }));
}

#[test]
fn when_aurral_has_had_enough_of_the_looks_they_wait_as_long_as_it_says() {
    let mut rig = Rig::new("quiet");
    rig.ask(1, song("Isobar"));
    rig.told();
    rig.world().refuse.push(("/api/playlists/jobs", 429, "Too many requests"));
    rig.look();
    rig.world().set("Isobar", "downloading");
    rig.world().calls.clear();
    rig.look();
    assert!(rig.world().calls.is_empty());
    rig.bench.advance(7_000);
    rig.look();
    assert_eq!(rig.state(1).0, State::Coming);
}

#[test]
fn a_look_that_fails_is_not_tried_again_at_once_and_keeps_what_it_had_found() {
    let mut rig = Rig::new("look-fails");
    for at in 0..30 { rig.ask(1, song(&format!("Song {at}"))); }
    rig.told();
    for at in 0..30 { rig.world().set(&format!("Song {at}"), "failed"); }
    rig.look();
    rig.bench.advance(DAY / 24);
    // Their hour has come: some at a time, and at the pace of a minute, whoever is watching.
    let asked = |rig: &Rig| rig.world().calls.iter().filter(|(_, _, path)| path == "/api/library/downloads/track").count();
    rig.world().calls.clear();
    rig.mine(1);
    assert_eq!(rig.look(), Pace::Steady);
    assert_eq!(asked(&rig), 20);
    // Aurral stops answering in the middle of the next: the one looked at has had its look.
    rig.world().library.insert(("Song 20".into(), "Brindle Hollow".into()));
    rig.world().fail_after = Some(("/api/library/downloads/track", 1));
    rig.world().calls.clear();
    rig.look();
    assert_eq!(asked(&rig), 2);
    assert_eq!(rig.mine(1).iter().filter(|row| row.state == State::Here).count(), 1);
    // Then it is left alone, for longer each time.
    for wait in [5_000, 15_000, 30_000, 60_000, 60_000] {
        rig.world().away = true;
        rig.world().calls.clear();
        rig.bench.advance(wait - 1);
        rig.look();
        assert!(rig.world().calls.is_empty(), "{wait}");
        rig.bench.advance(1);
        rig.look();
        assert_eq!(rig.world().calls.len(), 1, "{wait}");
    }
    rig.world().away = false;
    rig.bench.advance(MINUTE);
    rig.world().calls.clear();
    assert_eq!(rig.look(), Pace::Seldom);
    assert_eq!(asked(&rig), 9, "all that were left, and none twice");
}

#[test]
fn what_aurral_never_took_up_is_not_looked_for_and_goes_after_30_days() {
    let mut rig = Rig::new("never-taken-up");
    rig.world().refuse.push(("/api/library/downloads/track", 422, "{\"error\":\"Which one?\"}"));
    rig.ask(1, song("Isobar"));
    rig.told();
    assert_eq!(rig.state(1), (State::Failed, Some(Why::Unclear)));
    rig.world().calls.clear();
    rig.bench.advance(DAY);
    assert_eq!(rig.look(), Pace::Never);
    assert!(rig.world().calls.is_empty());
    let again = Call::Ask { request_id: account::RequestId::new(20).unwrap(), what: song("Isobar") };
    assert_eq!(rig.call(1, again), Answer::Refused { reason: Refusal::NotNow });
    assert_eq!(rig.state(1), (State::Failed, Some(Why::Unclear)));
    rig.bench.advance(31 * DAY);
    rig.bench.runtime.block_on(rig.asks.look(true));
    assert!(rig.mine(1).is_empty());
}

#[test]
fn what_was_not_told_yet_is_taken_back_without_a_word_to_aurral() {
    let mut rig = Rig::new("untold");
    let row = rig.ask(1, song("Isobar"));
    rig.call(1, Call::TakeBack { row: row.row });
    rig.told();
    assert!(rig.world().calls.is_empty());
    assert_eq!(rig.state(1).0, State::TakenBack);
}

#[test]
fn a_failed_song_is_looked_for_again_when_asked() {
    let mut rig = Rig::new("again");
    let row = rig.ask(1, song("Isobar"));
    rig.told();
    rig.world().set("Isobar", "failed");
    assert_eq!(rig.look(), Pace::Seldom);
    assert_eq!(rig.state(1), (State::Failed, Some(Why::NotFound)));
    let Answer::Row { row } = rig.call(1, Call::Again { row: row.row }) else { panic!() };
    assert_eq!((row.state, row.why), (State::Asked, None));
    rig.told();
    assert_eq!(rig.state(1).0, State::Waiting);
    let jobs: Vec<_> = rig.world().jobs.iter().map(|job| job.status).collect();
    assert_eq!(jobs, ["pending"], "the same job goes on");
}

#[test]
fn a_song_aurral_has_nowhere_to_download_from_says_so() {
    for (at, says) in ["No download source is configured. Configure slskd in Settings \u{2192} Downloads.",
        "Only requested albums go to Usenet. Add a download source for single tracks in Settings \u{2192} Downloads."].into_iter().enumerate() {
        let mut rig = Rig::new(&format!("no-source-{at}"));
        rig.ask(1, song("Isobar"));
        rig.told();
        rig.world().failing = Some(says);
        rig.world().set("Isobar", "failed");
        rig.look();
        let row = rig.mine(1).remove(0);
        assert_eq!((row.state, row.why, row.may_try_again), (State::Failed, Some(Why::SourceFailed), true));
    }
}

const AGAIN_BY_ITSELF: (State, Option<Why>) = (State::Asked, Some(Why::Interrupted));

/// The service that downloads was restarted, or who was sending it went away: somebody has it, and
/// it is fetched again without a word from the person.
#[test]
fn a_download_that_broke_off_is_said_to_have_and_is_tried_again_by_itself() {
    let mut rig = Rig::new("broke-off");
    rig.ask(1, song("Isobar"));
    rig.told();
    rig.world().fail("Isobar", BROKE_OFF, true);
    rig.look();
    let row = rig.mine(1).remove(0);
    assert_eq!((row.state, row.why, row.may_take_back, row.may_try_again), (State::Asked, Some(Why::Interrupted), true, false));
    // Not at once: whatever went away needs a while to be back.
    rig.world().calls.clear();
    assert!(rig.told() <= std::time::Duration::from_secs(120));
    assert!(rig.world().calls.is_empty());
    assert_eq!(rig.state(1), AGAIN_BY_ITSELF);
    rig.bench.advance(2 * MINUTE);
    rig.told();
    assert_eq!(rig.state(1), (State::Waiting, None));
    let calls: Vec<_> = rig.world().calls.iter().map(|(who, method, path)| format!("{who} {method} {path}")).collect();
    assert_eq!(calls, ["ana GET /api/library/downloads/track", "ana POST /api/playlists/jobs/00000001-job/retry"], "the same job goes on, as the person");
    rig.world().arrive("Isobar");
    rig.look();
    assert_eq!(rig.state(1), (State::Here, None));
}

/// Aurral ends with the words of its last search, whatever it found before: that a download was
/// begun is all that tells one that broke off from a song nobody has. It does not tell it from a
/// file that came and was refused, which ends the same: `a_break_that_is_only_guessed_is_tried_again_once`.
#[test]
fn only_what_was_begun_or_broke_off_is_said_to_have_been_found() {
    let broke = AGAIN_BY_ITSELF;
    let not = (State::Failed, Some(Why::NotFound));
    let mut rig = Rig::new("found");
    rig.ask(1, song("Isobar"));
    rig.told();
    for (says, begun, expected) in [
        // (Only a guess: it is tried again, and once.)
        (NOBODY, true, broke), (NOBODY, false, not),
        ("Soulseek: No suitable slskd search results (closest length 9.4s apart)", false, not),
        ("Soulseek: No selectable Soulseek album folder", true, broke), ("Soulseek: No selectable Soulseek album folder", false, not),
        ("Soulseek: slskd transfer stalled", true, broke),
        ("Soulseek: slskd enqueue failed: user is offline", false, broke),
        ("Soulseek: slskd enqueue busy after retries", false, broke),
        ("Soulseek: slskd is not logged in to Soulseek after waiting 45 minutes", false, broke),
        ("Soulseek: Downloaded file missing: /downloads/secret-path", true, broke),
        // Its downloader is away, for longer than Aurral goes on trying.
        ("Soulseek: fetch failed", true, broke), ("Soulseek: fetch failed", false, broke),
        ("Soulseek: Request to receiver:5030 timed out", true, broke),
        // The same through a proxy: the bare words of the connection, as Node gives them.
        ("Soulseek: getaddrinfo EAI_AGAIN receiver", true, broke), ("Soulseek: getaddrinfo ENOTFOUND receiver", false, broke),
        ("Soulseek: connect ECONNREFUSED 192.0.2.7:5030", true, broke), ("Soulseek: HttpError", true, broke),
        ("Soulseek: read ECONNRESET", true, broke), ("Soulseek: write EPIPE", true, broke),
        ("Soulseek: socket hang up", true, broke), ("Soulseek: aborted", true, broke),
        ("Soulseek: Request closed without a response", true, broke), ("Soulseek: Connection closed prematurely", true, broke),
        ("Soulseek: No suitable slskd search results; YouTube: getaddrinfo EAI_AGAIN youtube.example", false, broke),
        // Both of its sources: one had it.
        ("Soulseek: slskd transfer failed; YouTube: No suitable results", true, broke),
        // It came, and was not the song: the same again would be no better.
        ("Soulseek: downloaded file is 20.0s longer than the requested track", true, not),
        ("Soulseek: downloaded file is not readable audio", true, not),
        (REFUSED, true, not),
        // Nor for what another of its sources says after it, or said before.
        ("Soulseek: downloaded file contradicts the requested recording: title; YouTube: No suitable results", true, not),
        ("YouTube: No suitable results; Soulseek: downloaded file is not readable audio", true, not),
        ("Soulseek: edition-mismatch: downloaded file is from another edition of the requested release group; YouTube: No suitable results", true, not),
        ("Soulseek: downloaded file is not readable audio; YouTube: getaddrinfo EAI_AGAIN youtube.example", true, not),
        // Nor where it came and its quality was refused, which Aurral says in words of its own.
        ("Soulseek: quality-below-floor: mp3-320", true, not),
        ("Soulseek: quality-below-floor: mp3-320; YouTube: No suitable results", true, not),
        ("YouTube: No suitable results; Soulseek: quality-below-floor: mp3-320", true, not),
        ("Soulseek: quality-below-floor: mp3-320; YouTube: getaddrinfo EAI_AGAIN youtube.example", true, not),
        ("Soulseek: quality-unknown: could not classify final file; YouTube: No suitable results", true, not),
        ("Soulseek: quality-not-an-upgrade: current=mp3-320, candidate=mp3-320; YouTube: No suitable results", true, not),
        // What such an error begins with, in the words of a song nobody has.
        ("Soulseek: No Soulseek album files available", false, not),
        ("Soulseek: No suitable slskd search results; YouTube: No suitable results (connect E, socket hang up)", false, not),
        ("No download source is configured. Configure slskd in Settings \u{2192} Downloads.", true, (State::Failed, Some(Why::SourceFailed))),
    ] {
        rig.world().fail("Isobar", says, begun);
        rig.look();
        assert_eq!(rig.state(1), expected, "{says} {begun}");
        // From the start: taken off, and asked for again.
        let row = rig.mine(1)[0].row;
        rig.call(1, Call::TakeBack { row });
        rig.call(1, Call::Again { row });
        rig.told();
        assert_eq!(rig.state(1), (State::Waiting, None));
    }
}

#[test]
fn after_three_more_tries_it_is_left_to_the_person_and_try_now_gives_it_three_again() {
    let mut rig = Rig::new("broke-thrice");
    let row = rig.ask(1, song("Isobar"));
    rig.told();
    for round in 0..2 {
        for wait in [2 * MINUTE, 10 * MINUTE, 60 * MINUTE] {
            rig.world().fail("Isobar", BROKE_OFF, true);
            rig.look();
            assert_eq!(rig.state(1), AGAIN_BY_ITSELF, "{round} {wait}");
            rig.bench.advance(wait - MINUTE);
            rig.told();
            assert_eq!(rig.state(1), AGAIN_BY_ITSELF, "{round} {wait}: not before its time");
            rig.bench.advance(MINUTE);
            rig.told();
            assert_eq!(rig.state(1), (State::Waiting, None), "{round} {wait}");
        }
        rig.world().fail("Isobar", BROKE_OFF, true);
        assert_eq!(rig.look(), Pace::Seldom);
        let failed = rig.mine(1).remove(0);
        assert_eq!((failed.state, failed.why, failed.may_try_again), (State::Failed, Some(Why::Interrupted), true));
        // And stays so: the hourly look asks nobody for it again.
        rig.bench.advance(DAY);
        rig.look();
        rig.told();
        assert_eq!(rig.state(1), (State::Failed, Some(Why::Interrupted)));
        assert_eq!(rig.world().jobs[0].status, "failed");
        rig.call(1, Call::Again { row: row.row });
        rig.told();
    }
    // One that came starts from nothing when it is asked for another time.
    rig.world().arrive("Isobar");
    rig.look();
    assert_eq!(rig.state(1).0, State::Here);
}

/// Who had it is still away at the next try, so that it finds nobody, and names no file.
#[test]
fn finding_nobody_right_after_a_broken_download_does_not_say_that_nobody_has_it() {
    let mut rig = Rig::new("broke-and-away");
    let row = rig.ask(1, song("Isobar"));
    rig.told();
    rig.world().fail("Isobar", BROKE_OFF, true);
    for wait in [2 * MINUTE, 10 * MINUTE, 60 * MINUTE] {
        rig.look();
        assert_eq!(rig.state(1), AGAIN_BY_ITSELF, "{wait}");
        rig.bench.advance(wait);
        rig.told();
        assert_eq!(rig.state(1), (State::Waiting, None), "{wait}");
        rig.world().fail("Isobar", NOBODY, false);
    }
    rig.look();
    assert_eq!(rig.state(1), (State::Failed, Some(Why::Interrupted)));
    rig.bench.advance(DAY);
    rig.look();
    assert_eq!(rig.state(1), (State::Failed, Some(Why::Interrupted)), "an hourly look learns no better");
    // Asked for anew, it goes by what is found then.
    rig.call(1, Call::Again { row: row.row });
    rig.told();
    rig.world().fail("Isobar", NOBODY, false);
    rig.look();
    assert_eq!(rig.state(1), (State::Failed, Some(Why::NotFound)));
}

#[test]
fn an_album_of_which_a_song_broke_off_is_asked_for_again_and_keeps_what_came() {
    let mut rig = Rig::new("broke-album");
    known(&mut rig.world(), 1, &["One", "Two", "Three"]);
    known(&mut rig.world(), 2, &["Four"]);
    let some = rig.ask(1, album("Small Hours", 1));
    let none = rig.ask(1, album("Late Hours", 2));
    rig.told();
    let look = |rig: &Rig| {
        rig.look();
        let rows = rig.mine(1);
        [&some, &none].map(|asked| rows.iter().find(|row| row.row == asked.row).map(|row| (row.state, row.why, row.here, row.of)).unwrap())
    };
    rig.world().arrive("One");
    rig.world().fail("Two", BROKE_OFF, true);
    rig.world().fail("Four", NOBODY, false);
    // Not while the rest of it still comes, and not for another album's song.
    assert_eq!(look(&rig), [(State::Coming, None, 1, 3), (State::Failed, Some(Why::NotFound), 0, 1)]);
    rig.world().fail("Three", NOBODY, false);
    assert_eq!(look(&rig)[0], (State::Asked, Some(Why::Interrupted), 1, 3));
    rig.world().calls.clear();
    rig.bench.advance(2 * MINUTE);
    rig.told();
    assert_eq!(rig.world().calls, [("ana".to_owned(), Method::POST, "/api/library/albums/request".to_owned())]);
    assert_eq!(look(&rig)[0].0, State::Coming);
    for wait in [10 * MINUTE, 60 * MINUTE] {
        for title in ["Two", "Three"] { rig.world().fail(title, BROKE_OFF, true); }
        assert_eq!(look(&rig)[0], (State::Asked, Some(Why::Interrupted), 1, 3));
        rig.bench.advance(wait);
        rig.told();
    }
    for title in ["Two", "Three"] { rig.world().fail(title, BROKE_OFF, true); }
    let left = (State::Part, Some(Why::Interrupted), 1, 3);
    assert_eq!(look(&rig)[0], left);
    rig.bench.advance(DAY / 24);
    assert_eq!(look(&rig)[0], left, "and an hourly look says the same of it");
    for title in ["Two", "Three"] { rig.world().arrive(title); }
    rig.bench.advance(DAY / 24);
    assert_eq!(look(&rig)[0], (State::Here, None, 3, 3));
}

/// One here, one on its way, one never begun, and the only one who sends goes away: Aurral lets
/// both songs go from the album's folder, and then nothing in its lists names a file any more.
#[test]
fn an_album_broken_off_after_its_first_song_is_tried_again_though_no_job_names_its_file_any_more() {
    let mut rig = Rig::new("broke-let-go");
    known(&mut rig.world(), 1, &["One", "Two", "Three"]);
    known(&mut rig.world(), 2, &["Four", "Five"]);
    let some = rig.ask(1, album("Small Hours", 1));
    let none = rig.ask(1, album("Late Hours", 2));
    rig.told();
    let look = |rig: &Rig| {
        rig.look();
        let rows = rig.mine(1);
        [&some, &none].map(|asked| rows.iter().find(|row| row.row == asked.row).map(|row| (row.state, row.why, row.here, row.of)).unwrap())
    };
    for title in ["One", "Two", "Four"] { rig.world().begin(title); }
    assert_eq!(look(&rig), [(State::Coming, None, 0, 3), (State::Coming, None, 0, 2)]);
    for title in ["One", "Four"] { rig.world().arrive(title); }
    for title in ["Two", "Three", "Five"] { rig.world().let_go(title); }
    assert_eq!(look(&rig), [(State::Coming, None, 1, 3), (State::Coming, None, 1, 2)]);
    for title in ["Two", "Three", "Five"] { rig.world().fail(title, NOBODY, false); }
    // Of the other album a song was begun as well, and came: the one that failed never was.
    let nobody = (State::Part, Some(Why::NotFound), 1, 2);
    assert_eq!(look(&rig), [(State::Asked, Some(Why::Interrupted), 1, 3), nobody]);
    rig.world().calls.clear();
    rig.bench.advance(2 * MINUTE);
    rig.told();
    assert_eq!(rig.world().calls, [("ana".to_owned(), Method::POST, "/api/library/albums/request".to_owned())], "as the person, and not for the other album");
    // Two is begun again and let go again. Aurral never said that it broke off, and a file that was
    // refused ends the same: once more was enough.
    rig.world().begin("Two");
    assert_eq!(look(&rig)[0], (State::Coming, None, 1, 3));
    for title in ["Two", "Three"] { rig.world().fail(title, NOBODY, false); }
    assert_eq!(look(&rig), [(State::Part, Some(Why::NotFound), 1, 3), nobody]);
    rig.world().calls.clear();
    rig.bench.advance(DAY / 24);
    rig.told();
    assert!(rig.world().calls.is_empty());
}

/// Aurral fetches the one file there is, refuses it for its tags, finds nobody else, and goes on
/// naming the file: word for word what a download that broke off may end as. Asking again makes it
/// forget what it refused, so that each time more fetches the same file once more.
#[test]
fn a_break_that_is_only_guessed_is_tried_again_once() {
    for (case, says) in [("song", NOBODY), ("folder", "Soulseek: No selectable Soulseek album folder")] {
        let mut rig = Rig::new(&format!("guess-{case}"));
        let row = rig.ask(1, song("Isobar")).row;
        rig.told();
        for round in ["asked", "pressed"] {
            rig.world().fail("Isobar", says, true);
            rig.look();
            assert_eq!(rig.state(1), AGAIN_BY_ITSELF, "{case} {round}");
            rig.bench.advance(2 * MINUTE);
            rig.told();
            assert_eq!(rig.state(1), (State::Waiting, None), "{case} {round}");
            rig.world().fail("Isobar", says, true);
            assert_eq!(rig.look(), Pace::Seldom, "{case} {round}");
            let over = rig.mine(1).remove(0);
            assert_eq!((over.state, over.why, over.may_try_again), (State::Failed, Some(Why::NotFound), true), "{case} {round}");
            assert_eq!(over.line(), "Couldn't get it. It may be looked for again later");
            // And it stays so, in the same words, at the hourly look.
            rig.bench.advance(DAY / 24);
            rig.look();
            rig.told();
            assert_eq!(rig.state(1), (State::Failed, Some(Why::NotFound)), "{case} {round}: an hour later");
            assert_eq!(rig.world().jobs[0].status, "failed");
            // "Try now" starts from nothing.
            rig.call(1, Call::Again { row });
            rig.told();
        }
    }
}

/// A try that names no file fetched nothing: that is who sends it being away, and no file that is
/// refused each time. So it goes on, until a file is named once more and is not here.
#[test]
fn a_guessed_break_keeps_its_three_tries_while_they_name_no_file() {
    for (case, what, titles) in [("song", song("Isobar"), vec!["Isobar"]), ("album", album("Small Hours", 1), vec!["One", "Two"])] {
        let mut rig = Rig::new(&format!("guess-away-{case}"));
        known(&mut rig.world(), 1, &["One", "Two"]);
        rig.ask(1, what);
        rig.told();
        for (wait, begun) in [(2 * MINUTE, true), (10 * MINUTE, false), (60 * MINUTE, false)] {
            for title in &titles { rig.world().fail(title, NOBODY, begun && *title == titles[0]); }
            rig.look();
            assert_eq!(rig.state(1), AGAIN_BY_ITSELF, "{case} {wait}");
            rig.bench.advance(wait);
            rig.told();
            assert!(rig.world().jobs.iter().all(|job| job.status == "pending"), "{case} {wait}");
        }
        for title in &titles { rig.world().fail(title, NOBODY, false); }
        rig.look();
        let over = rig.mine(1).remove(0);
        assert_eq!((over.state, over.why, over.may_try_again), (State::Failed, Some(Why::Interrupted), true), "{case}");
        assert!(over.line().ends_with(". Try now, or it may be looked for again later"), "{case}");
    }

    // Who sends it is back at the second try, with the file that was refused.
    for (case, says) in [("guessed", NOBODY), ("said", REFUSED)] {
        let mut rig = Rig::new(&format!("guess-back-{case}"));
        rig.ask(1, song("Isobar"));
        rig.told();
        for (wait, begun) in [(2 * MINUTE, true), (10 * MINUTE, false)] {
            rig.world().fail("Isobar", NOBODY, begun);
            rig.look();
            assert_eq!(rig.state(1), AGAIN_BY_ITSELF, "{case} {wait}");
            rig.bench.advance(wait);
            rig.told();
        }
        rig.world().fail("Isobar", says, true);
        rig.look();
        assert_eq!(rig.state(1), (State::Failed, Some(Why::NotFound)), "{case}");
        rig.world().calls.clear();
        rig.bench.advance(DAY / 24);
        rig.told();
        assert!(rig.world().calls.is_empty(), "{case}");
    }
}

/// An album whose files all have poor tags: the first song's job goes on naming its file, the
/// others lose theirs and are only remembered to have been begun.
#[test]
fn an_album_of_which_every_file_was_refused_is_asked_for_again_once() {
    let mut rig = Rig::new("guess-album");
    let titles = ["One", "Two", "Three"];
    known(&mut rig.world(), 1, &titles);
    rig.ask(1, album("Small Hours", 1));
    rig.told();
    let requests = |rig: &Rig| rig.world().calls.iter().filter(|(_, _, path)| path == "/api/library/albums/request").count();
    let refused = |rig: &Rig| {
        for title in titles { rig.world().begin(title); }
        rig.look();
        for title in &titles[1..] { rig.world().release(title, "downloading", NOT_IN_ALBUM); }
        rig.look();
        for title in titles { rig.world().fail(title, NOBODY, title == "One"); }
        rig.look();
    };
    refused(&rig);
    assert_eq!(rig.state(1), AGAIN_BY_ITSELF);
    rig.bench.advance(2 * MINUTE);
    rig.told();
    assert_eq!(requests(&rig), 2, "the person's own, and one more");
    refused(&rig);
    let over = rig.mine(1).remove(0);
    assert_eq!((over.state, over.why, over.here, over.of), (State::Failed, Some(Why::NotFound), 0, 3));
    assert_eq!(over.line(), "Couldn't get it. It may be looked for again later");
    for _ in 0..3 {
        rig.bench.advance(DAY / 24);
        rig.look();
        rig.told();
    }
    assert_eq!(requests(&rig), 2);
    assert_eq!(rig.state(1), (State::Failed, Some(Why::NotFound)));
}

/// Aurral says that it broke off, and at the next try the file comes and is refused.
#[test]
fn a_file_that_is_refused_ends_the_tries_of_a_download_that_broke_off() {
    for (case, says) in [
        ("said", REFUSED), ("beside", "Soulseek: downloaded file is not readable audio; YouTube: No suitable results"),
        ("quality", "Soulseek: quality-below-floor: mp3-320"), ("unknown", "Soulseek: quality-unknown: could not classify final file"),
        ("no-better", "Soulseek: quality-not-an-upgrade: current=mp3-320, candidate=mp3-320"),
    ] {
        let mut rig = Rig::new(&format!("broke-refused-{case}"));
        rig.ask(1, song("Isobar"));
        rig.told();
        rig.world().fail("Isobar", BROKE_OFF, true);
        rig.look();
        rig.bench.advance(2 * MINUTE);
        rig.told();
        rig.world().fail("Isobar", says, true);
        rig.look();
        assert_eq!(rig.state(1), (State::Failed, Some(Why::NotFound)), "{case}");
        rig.world().calls.clear();
        rig.bench.advance(DAY / 24);
        rig.told();
        assert!(rig.world().calls.is_empty(), "{case}");
    }
    // Where the refusal is only guessed, the guess has its one try.
    let mut rig = Rig::new("broke-guessed");
    rig.ask(1, song("Isobar"));
    rig.told();
    for (says, wait) in [(BROKE_OFF, 2 * MINUTE), (NOBODY, 10 * MINUTE)] {
        rig.world().fail("Isobar", says, true);
        rig.look();
        assert_eq!(rig.state(1), AGAIN_BY_ITSELF, "{says}");
        rig.bench.advance(wait);
        rig.told();
    }
    rig.world().fail("Isobar", NOBODY, true);
    rig.look();
    assert_eq!(rig.state(1), (State::Failed, Some(Why::NotFound)));
}

/// What Aurral says broke off keeps its three tries, whatever was guessed before or beside it.
#[test]
fn a_break_aurral_names_keeps_its_three_tries_beside_a_guessed_one() {
    let mut rig = Rig::new("named-after-guess");
    rig.ask(1, song("Isobar"));
    rig.told();
    for (says, wait) in [(NOBODY, 2 * MINUTE), (BROKE_OFF, 10 * MINUTE), (BROKE_OFF, 60 * MINUTE)] {
        rig.world().fail("Isobar", says, true);
        rig.look();
        assert_eq!(rig.state(1), AGAIN_BY_ITSELF, "{wait}");
        rig.bench.advance(wait);
        rig.told();
        assert_eq!(rig.state(1), (State::Waiting, None), "{wait}");
    }
    rig.world().fail("Isobar", BROKE_OFF, true);
    rig.look();
    assert_eq!(rig.state(1), (State::Failed, Some(Why::Interrupted)));

    // Of an album one song broke off, and who sends it stays away; another's file is refused.
    let mut rig = Rig::new("named-beside-guess");
    known(&mut rig.world(), 1, &["One", "Two"]);
    rig.ask(1, album("Small Hours", 1));
    rig.told();
    rig.world().fail("One", BROKE_OFF, true);
    for wait in [2 * MINUTE, 10 * MINUTE, 60 * MINUTE] {
        rig.world().fail("Two", NOBODY, true);
        rig.look();
        assert_eq!(rig.state(1), AGAIN_BY_ITSELF, "{wait}");
        rig.bench.advance(wait);
        rig.told();
        rig.world().fail("One", NOBODY, false);
    }
    rig.world().fail("Two", NOBODY, true);
    rig.look();
    assert_eq!(rig.state(1), (State::Failed, Some(Why::Interrupted)));
}

/// Which jobs were begun is asked of Aurral once a look, with or without a song's row to ask for.
#[test]
fn a_look_at_an_album_asks_once_for_what_is_being_downloaded() {
    let mut rig = Rig::new("broke-one-call");
    known(&mut rig.world(), 1, &["One", "Two"]);
    rig.ask(1, album("Small Hours", 1));
    rig.told();
    let lists = |rig: &Rig| {
        rig.world().calls.clear();
        rig.look();
        rig.world().calls.iter().filter(|(_, _, path)| path == "/api/playlists/jobs").count()
    };
    rig.world().begin("Two");
    assert_eq!(lists(&rig), 2, "what is held, and what is being downloaded");
    let isobar = rig.ask(1, song("Isobar"));
    rig.told();
    rig.world().begin("Isobar");
    assert_eq!(lists(&rig), 3, "and what waits, for the song: one list serves both");
    rig.call(1, Call::TakeBack { row: isobar.row });
    rig.world().arrive("One");
    rig.world().fail("Two", NOBODY, false);
    assert_eq!(lists(&rig), 2, "what is held, and what failed: nothing of it goes on");
    assert_eq!(rig.mine(1).last().map(|row| (row.state, row.why)), Some(AGAIN_BY_ITSELF));
}

/// What was begun counts for that request and no longer.
#[test]
fn what_was_begun_is_forgotten_when_the_album_ends_is_taken_off_or_is_asked_for_again() {
    for (case, taken_off, pressed) in [("ends", false, false), ("again", false, true), ("off", true, true)] {
        let mut rig = Rig::new(&format!("begun-{case}"));
        known(&mut rig.world(), 1, &["One", "Two"]);
        let row = rig.ask(1, album("Small Hours", 1)).row;
        rig.told();
        rig.world().begin("Two");
        rig.look();
        rig.world().arrive("One");
        if taken_off {
            rig.call(1, Call::TakeBack { row });
        } else {
            // It came and was not the song: that is no download that broke off.
            rig.world().fail("Two", "Soulseek: downloaded file is not readable audio", false);
            rig.look();
            assert_eq!(rig.state(1), (State::Part, Some(Why::NotFound)), "{case}");
        }
        if pressed { rig.call(1, Call::Again { row }); } else { assert_eq!(rig.ask(1, album("Small Hours", 1)).row, row); }
        rig.told();
        rig.look();
        assert_eq!(rig.state(1).0, State::Coming, "{case}");
        // This time nobody has it, and nothing of it was begun.
        rig.world().fail("Two", NOBODY, false);
        rig.look();
        assert_eq!(rig.state(1), (State::Part, Some(Why::NotFound)), "{case}");
    }
}

/// It came, and somebody was asked about it: that nobody has another is not a broken download.
#[test]
fn an_albums_song_that_was_held_for_a_check_did_not_break_off() {
    let mut rig = Rig::new("begun-held");
    known(&mut rig.world(), 1, &["One", "Two"]);
    rig.ask(1, album("Small Hours", 1));
    rig.told();
    rig.world().begin("Two");
    rig.look();
    rig.world().arrive("One");
    rig.world().block("Two", 77);
    rig.look();
    let row = rig.mine(1).remove(0);
    assert_eq!((row.state, row.held.len()), (State::Check, 1));
    let Answer::Row { .. } = rig.call(1, Call::Another { this: row.held[0].this(row.row) }) else { panic!() };
    rig.world().fail("Two", NOBODY, false);
    rig.look();
    assert_eq!(rig.state(1), (State::Part, Some(Why::NotFound)));
}

/// Only what was taken off starts from nothing: it is still tried where it could not be.
#[test]
fn a_failed_taking_off_does_not_forget_that_the_download_broke_off() {
    let mut rig = Rig::new("broke-not-off");
    let row = rig.ask(1, song("Isobar"));
    rig.told();
    rig.world().fail("Isobar", BROKE_OFF, true);
    rig.look();
    rig.world().away = true;
    assert_eq!(rig.call(1, Call::TakeBack { row: row.row }), Answer::Refused { reason: Refusal::Unreachable });
    rig.world().away = false;
    rig.bench.advance(2 * MINUTE);
    rig.told();
    assert_eq!(rig.state(1), (State::Waiting, None));
    rig.world().fail("Isobar", NOBODY, false);
    rig.look();
    assert_eq!(rig.state(1), AGAIN_BY_ITSELF, "who had it is still away");
    // Taken off and asked for again, it goes by what is found then.
    rig.call(1, Call::TakeBack { row: row.row });
    rig.call(1, Call::Again { row: row.row });
    rig.told();
    rig.world().fail("Isobar", NOBODY, false);
    rig.look();
    assert_eq!(rig.state(1), (State::Failed, Some(Why::NotFound)));
}

/// A wrong file that came by the album's folder failed verification: looking for it singly and
/// finding nobody else is not a broken download and is not tried again by itself.
#[test]
fn an_album_wrong_file_from_its_folder_is_not_tried_again_when_other_songs_are_here() {
    let mut rig = Rig::new("wrong-album-file");
    known(&mut rig.world(), 1, &["One", "Two", "Three"]);
    rig.ask(1, album("Small Hours", 1));
    rig.told();
    for title in ["One", "Two"] { rig.world().begin(title); }
    rig.look();
    rig.world().arrive("One");
    rig.world().release("Two", "downloading", WRONG_ALBUM_FILE);
    rig.world().let_go("Three");
    rig.look();
    assert_eq!(rig.state(1).0, State::Coming);
    for title in ["Two", "Three"] { rig.world().fail(title, NOBODY, false); }
    rig.look();
    assert_eq!(rig.state(1), (State::Part, Some(Why::NotFound)));
    rig.world().calls.clear();
    rig.bench.advance(2 * MINUTE);
    rig.told();
    assert!(rig.world().calls.is_empty(), "a wrong file is not tried again by itself");
}

/// Dropping a wrong file from the noted jobs leaves another broken song of the same album noted.
#[test]
fn an_album_with_one_wrong_file_and_one_broken_song_still_tries_again() {
    let mut rig = Rig::new("wrong-and-broken");
    known(&mut rig.world(), 1, &["One", "Two", "Three"]);
    rig.ask(1, album("Small Hours", 1));
    rig.told();
    for title in ["One", "Two", "Three"] { rig.world().begin(title); }
    rig.look();
    rig.world().arrive("One");
    rig.world().release("Two", "downloading", WRONG_ALBUM_FILE);
    rig.world().release("Three", "downloading", NOT_IN_ALBUM);
    rig.look();
    for title in ["Two", "Three"] { rig.world().fail(title, NOBODY, false); }
    rig.look();
    assert_eq!(rig.state(1), (State::Asked, Some(Why::Interrupted)));
}

/// If the single search after a wrong album file finds another sender and that download breaks off,
/// the retry is not lost.
#[test]
fn an_album_wrong_file_whose_single_search_starts_and_breaks_off_is_still_tried_again() {
    let mut rig = Rig::new("wrong-then-begun");
    known(&mut rig.world(), 1, &["One", "Two"]);
    rig.ask(1, album("Small Hours", 1));
    rig.told();
    for title in ["One", "Two"] { rig.world().begin(title); }
    rig.look();
    rig.world().arrive("One");
    rig.world().release("Two", "downloading", WRONG_ALBUM_FILE);
    rig.look();
    rig.world().begin("Two");
    rig.look();
    rig.world().fail("Two", NOBODY, false);
    rig.look();
    assert_eq!(rig.state(1), (State::Asked, Some(Why::Interrupted)));
}

/// A verification message whose reason begins "No " is not mistaken for a search after a break.
#[test]
fn an_album_wrong_file_whose_reason_starts_with_no_is_not_mistaken_for_a_break() {
    let mut rig = Rig::new("wrong-file-no");
    known(&mut rig.world(), 1, &["One", "Two"]);
    rig.ask(1, album("Small Hours", 1));
    rig.told();
    for title in ["One", "Two"] { rig.world().begin(title); }
    rig.look();
    rig.world().arrive("One");
    rig.world().fail("Two", "Album file failed verification: No audio stream", true);
    rig.look();
    assert_eq!(rig.state(1), (State::Part, Some(Why::NotFound)));
}

/// Where pending jobs were already read for a song's row, a wrong album file seen there is dropped too.
#[test]
fn an_album_wrong_file_seen_while_pending_beside_a_song_is_also_dropped() {
    let mut rig = Rig::new("wrong-file-pending");
    known(&mut rig.world(), 1, &["One", "Two"]);
    rig.ask(1, album("Small Hours", 1));
    rig.ask(1, song("Isobar"));
    rig.told();
    for title in ["One", "Two"] { rig.world().begin(title); }
    rig.look();
    rig.world().arrive("One");
    rig.world().release("Two", "pending", WRONG_ALBUM_FILE);
    rig.look();
    rig.world().fail("Two", NOBODY, false);
    rig.look();
    let row = rig.mine(1).into_iter().find(|row| matches!(row.what, What::Album(_))).unwrap();
    assert_eq!((row.state, row.why), (State::Part, Some(Why::NotFound)));
}

#[test]
fn what_waits_to_be_tried_again_is_not_fetched_when_it_is_taken_off_or_has_come() {
    let mut rig = Rig::new("broke-off-and-off");
    for title in ["Isobar", "Marsh Bell"] { rig.ask(1, song(title)); }
    rig.told();
    for title in ["Isobar", "Marsh Bell"] { rig.world().fail(title, BROKE_OFF, true); }
    rig.look();
    let rows = rig.mine(1);
    assert!(rows.iter().all(|row| (row.state, row.why) == AGAIN_BY_ITSELF), "{rows:?}");
    // Newest first: Isobar is taken off, and Marsh Bell has come another way.
    rig.call(1, Call::TakeBack { row: rows[1].row });
    rig.world().library.insert(("Marsh Bell".into(), "Brindle Hollow".into()));
    rig.bench.advance(2 * MINUTE);
    rig.told();
    assert_eq!(rig.mine(1).iter().map(|row| row.state).collect::<Vec<_>>(), [State::Here, State::TakenBack]);
    assert_eq!(rig.world().jobs.iter().filter(|job| job.status == "pending").count(), 0);
}

#[test]
fn what_waits_to_be_tried_again_is_not_fetched_for_a_person_who_may_no_longer_ask() {
    let mut rig = Rig::new("broke-off-switch");
    known(&mut rig.world(), 1, &["One", "Two"]);
    for what in [song("Isobar"), album("Small Hours", 1)] { rig.ask(1, what); }
    rig.told();
    rig.world().arrive("One");
    for title in ["Isobar", "Two"] { rig.world().fail(title, BROKE_OFF, true); }
    rig.look();
    rig.world().calls.clear();
    rig.switch(1, false);
    rig.bench.advance(2 * MINUTE);
    rig.told();
    assert!(rig.world().calls.is_empty(), "Aurral is not told");
    let states: Vec<_> = rig.mine(1).iter().map(|row| (row.state, row.why, row.here)).collect();
    // What came of the album stays.
    assert_eq!(states, [(State::Part, Some(Why::NotAllowed), 1), (State::Failed, Some(Why::NotAllowed), 0)]);
}

#[test]
fn a_download_two_people_wait_for_is_tried_again_for_both() {
    let mut rig = Rig::new("broke-shared");
    rig.ask(1, song("Isobar"));
    rig.ask(2, song("Isobar"));
    rig.told();
    rig.world().fail("Isobar", BROKE_OFF, true);
    rig.look();
    assert_eq!([rig.state(1), rig.state(2)], [AGAIN_BY_ITSELF; 2]);
    // The one who asked first lets it go: the other's is tried all the same.
    let row = rig.mine(1)[0].row;
    rig.call(1, Call::TakeBack { row });
    rig.bench.advance(2 * MINUTE);
    rig.told();
    assert_eq!([rig.state(1).0, rig.state(2).0], [State::TakenBack, State::Waiting]);
    assert_eq!(rig.world().jobs.iter().map(|job| job.status).collect::<Vec<_>>(), ["pending"]);
}

#[test]
fn what_broke_off_waits_for_an_aurral_that_is_away() {
    let mut rig = Rig::new("broke-away");
    rig.ask(1, song("Isobar"));
    rig.told();
    rig.world().fail("Isobar", BROKE_OFF, true);
    rig.look();
    rig.bench.advance(2 * MINUTE);
    rig.world().away = true;
    rig.told();
    assert_eq!(rig.state(1), (State::Asked, Some(Why::Unreachable)));
    rig.world().away = false;
    rig.told();
    assert_eq!(rig.state(1), (State::Waiting, None));
}

#[test]
fn a_failed_song_is_still_waited_for_and_comes_days_later() {
    let mut rig = Rig::new("still");
    rig.ask(1, song("Isobar"));
    rig.told();
    rig.world().set("Isobar", "failed");
    rig.look();
    let row = rig.mine(1).remove(0);
    assert_eq!((row.state, row.may_take_back, row.may_try_again), (State::Failed, true, true));
    // Not at every look: about once an hour.
    rig.world().calls.clear();
    assert_eq!(rig.look(), Pace::Seldom);
    assert!(rig.world().calls.is_empty());
    rig.bench.advance(40 * DAY);
    rig.bench.runtime.block_on(rig.asks.look(true));
    assert_eq!(rig.state(1), (State::Failed, Some(Why::NotFound)), "neither 30 days nor a look ends it");
    // Aurral's own daily search has found it.
    rig.world().arrive("Isobar");
    assert_eq!(rig.look(), Pace::Seldom);
    assert_eq!(rig.state(1).0, State::Failed);
    rig.bench.advance(DAY / 24);
    assert_eq!(rig.look(), Pace::Never);
    assert_eq!((rig.state(1), rig.mine(1).len()), ((State::Here, None), 1));
    rig.bench.advance(31 * DAY);
    rig.bench.runtime.block_on(rig.asks.look(true));
    assert!(rig.mine(1).is_empty(), "what is here is finished, and goes");
}

/// What was fetched for it by hand is found by the look after its 55 minutes: another look
/// shortly before that must not put it off by another hour.
#[test]
fn a_look_shortly_before_a_failed_ones_time_does_not_put_it_off_by_an_hour() {
    let mut rig = Rig::new("due");
    rig.ask(1, song("Isobar"));
    rig.told();
    rig.world().set("Isobar", "failed");
    assert_eq!(rig.look_then_rest(), 55 * MINUTE);
    rig.world().library.insert(("Isobar".into(), "Brindle Hollow".into()));
    // Something else ended meanwhile, or somebody opened the list.
    rig.bench.advance(50 * MINUTE);
    assert_eq!(rig.look_then_rest(), 5 * MINUTE);
    assert_eq!(rig.state(1).0, State::Failed);
    // Never sooner than a minute, so that some that failed one after another are looked at together.
    rig.bench.advance(5 * MINUTE - 1);
    assert_eq!(rig.look_then_rest(), MINUTE);
    rig.bench.advance(MINUTE);
    rig.look();
    assert_eq!(rig.state(1), (State::Here, None));
    // With none that failed, as before.
    assert_eq!(rig.look_then_rest(), 60 * MINUTE);
}

/// The earliest of several counts, and one that was looked at has its time from then.
#[test]
fn the_look_after_that_is_for_the_next_failed_one() {
    let mut rig = Rig::new("due-next");
    for title in ["Isobar", "Marsh Bell"] {
        rig.ask(1, song(title));
        rig.told();
        rig.world().set(title, "failed");
        rig.look();
        rig.bench.advance(20 * MINUTE);
    }
    assert_eq!(rig.look_then_rest(), 15 * MINUTE);
    rig.bench.advance(15 * MINUTE);
    assert_eq!(rig.look_then_rest(), 20 * MINUTE);
    rig.bench.advance(20 * MINUTE);
    assert_eq!(rig.look_then_rest(), 35 * MINUTE);
}

/// Aurral took it and gave no number, so that nothing there can be asked how it is doing.
#[test]
fn a_song_taken_without_a_number_is_given_up_after_a_day_and_still_found_when_it_comes() {
    let mut rig = Rig::new("numberless");
    rig.world().numberless = true;
    let row = rig.ask(1, song("Isobar"));
    rig.told();
    rig.look();
    assert_eq!(rig.state(1), (State::Waiting, None));
    rig.bench.advance(DAY - MINUTE);
    rig.look();
    assert_eq!(rig.state(1), (State::Waiting, None), "not before the day is over");
    rig.bench.advance(10 * MINUTE);
    assert_eq!(rig.look(), Pace::Seldom);
    let given_up = rig.mine(1).remove(0);
    assert_eq!((given_up.state, given_up.why), (State::Failed, Some(Why::NotFound)));
    assert_eq!((given_up.may_take_back, given_up.may_try_again), (true, true));

    // Asked for again it has another day.
    rig.call(1, Call::Again { row: row.row });
    rig.told();
    rig.bench.advance(DAY - MINUTE);
    rig.look();
    assert_eq!(rig.state(1), (State::Waiting, None));
    rig.bench.advance(10 * MINUTE);
    rig.look();
    assert_eq!(rig.state(1).0, State::Failed);

    // Aurral's own daily search has found it, long after: asked about once an hour, no more.
    rig.bench.advance(40 * DAY);
    rig.bench.runtime.block_on(rig.asks.look(true));
    assert_eq!(rig.state(1), (State::Failed, Some(Why::NotFound)));
    rig.world().calls.clear();
    rig.look();
    assert!(rig.world().calls.is_empty());
    rig.world().library.insert(("Isobar".into(), "Brindle Hollow".into()));
    rig.bench.advance(DAY / 24);
    assert_eq!(rig.look(), Pace::Never);
    assert_eq!(rig.state(1), (State::Here, None));
}

#[test]
fn what_failed_is_asked_for_again_in_its_own_row_and_takes_no_room_meanwhile() {
    let mut rig = Rig::new("same-row");
    let first = rig.ask(1, song("Isobar"));
    rig.told();
    rig.world().set("Isobar", "failed");
    rig.look();
    let many = Call::AskMany { request_id: account::RequestId::new(700).unwrap(), what: (0..500).map(|at| song(&format!("Song {at}"))).collect() };
    assert_eq!(rig.call(1, many), Answer::Taken { count: 500 }, "a failed one does not count");
    let again = Call::Ask { request_id: account::RequestId::new(701).unwrap(), what: song("Isobar") };
    assert_eq!(rig.call(1, again.clone()), Answer::Refused { reason: Refusal::TooManyOpen });
    assert_eq!(rig.call(1, Call::Again { row: first.row }), Answer::Refused { reason: Refusal::TooManyOpen });
    let rows = rig.mine(1);
    rig.call(1, Call::TakeBack { row: rows[0].row });
    let Answer::Row { row } = rig.call(1, again) else { panic!() };
    assert_eq!((row.row, row.state), (first.row, State::Asked));
}

#[test]
fn what_is_held_failed_or_partly_here_can_be_taken_off_and_aurral_stops_looking() {
    let mut rig = Rig::new("off");
    let held = rig.ask(1, song("Rubato Tax"));
    let failed = rig.ask(1, song("Lost Invoice"));
    known(&mut rig.world(), 1, &["One", "Two"]);
    let part = rig.ask(1, album("Small Hours", 1));
    rig.told();
    rig.world().set("Rubato Tax", "blocked");
    rig.world().set("Lost Invoice", "failed");
    rig.world().arrive("One");
    rig.world().set("Two", "failed");
    rig.look();
    let states: Vec<_> = rig.mine(1).iter().map(|row| (row.row, row.state, row.may_take_back)).collect();
    assert_eq!(states, [(part.row, State::Part, true), (failed.row, State::Failed, true), (held.row, State::Check, true)]);
    for row in [held.row, failed.row, part.row] {
        let Answer::Row { row } = rig.call(1, Call::TakeBack { row }) else { panic!() };
        assert_eq!(row.state, State::TakenBack);
    }
    let world = rig.world();
    let left: Vec<_> = world.jobs.iter().map(|job| (job.title.as_str(), job.status)).collect();
    assert_eq!(left, [("Rubato Tax", "cancelled"), ("Lost Invoice", "cancelled"), ("One", "done"), ("Two", "failed")]);
    assert!(!world.albums[&album_id(1)].watched);
    drop(world);
    rig.bench.advance(DAY);
    assert_eq!(rig.look(), Pace::Never);
}

#[test]
fn a_failed_song_somebody_else_still_waits_for_is_left_to_be_looked_for() {
    let mut rig = Rig::new("off-shared");
    let ana = rig.ask(1, song("Isobar"));
    let ben = rig.ask(2, song("Isobar"));
    rig.told();
    rig.world().set("Isobar", "failed");
    rig.look();
    rig.call(1, Call::TakeBack { row: ana.row });
    assert_eq!((rig.world().jobs[0].status, rig.state(2).0), ("failed", State::Failed));
    rig.call(2, Call::TakeBack { row: ben.row });
    assert_eq!(rig.world().jobs[0].status, "cancelled");
}

#[test]
fn a_link_finds_the_one_thing_it_is_of() {
    let rig = Rig::new("link");
    let find = |words: &str| match rig.call(1, Call::Find { words: Words::new(words).unwrap(), kinds: Kinds::Artists }) {
        Answer::Found { looked, songs, albums, artists } => (looked, songs, albums, artists),
        other => panic!("{other:?}"),
    };
    rig.world().library.insert(("Isobar".into(), "Brindle Hollow".into()));
    let (looked, songs, albums, artists) = find("https://music.example.test/track/1");
    assert_eq!((looked, songs.len(), albums.len(), artists.len()), (true, 1, 0, 0), "whichever kind was looked at");
    assert_eq!((songs[0].song.title.as_str(), songs[0].have), ("Isobar", true));
    let (_, _, albums, _) = find("https://music.example.test/album/1");
    assert_eq!((albums[0].album.title.as_str(), albums[0].here, albums[0].of), ("Salt Ledger", Some(6), Some(8)));
    // Without its ID it is looked for by its names.
    let (_, _, _, artists) = find("https://music.example.test/artist/1");
    assert_eq!((artists.len(), artists[0].name.as_str(), artists[0].about.is_some()), (1, "Tin Almanac", true));
    let calls = rig.world().calls.len();
    for (address, reason) in [
        ("https://music.example.test/nothing", Refusal::LinkNotFound),
        ("https://music.example.test/away", Refusal::LinkNotReached),
        ("https://www.youtube.com/watch?v=a1B2c3D4e5F", Refusal::LinkNotKnown),
        ("https://song.link:8443/s/1", Refusal::LinkNotKnown),
    ] {
        assert_eq!(rig.call(1, Call::Find { words: Words::new(address).unwrap(), kinds: Kinds::All }), Answer::Refused { reason }, "{address}");
    }
    assert_eq!(rig.world().calls.len(), calls + 3, "the last could never be one: Aurral is not asked");
    // The service's own 429 is not Aurral's, which a mere search of ours would have to wait out.
    rig.world().refuse.push(("/api/search/link", 429, r#"{"error":"Slow down","code":"LINK_SERVICE_RATE_LIMITED"}"#));
    let link = Call::Find { words: Words::new("https://music.example.test/album/1").unwrap(), kinds: Kinds::All };
    assert_eq!(rig.call(1, link), Answer::Refused { reason: Refusal::LinkNotReached });
}

#[test]
fn a_song_aurral_no_longer_knows_is_said_to_be_gone_only_after_two_looks() {
    let mut rig = Rig::new("gone");
    rig.ask(1, song("Isobar"));
    rig.told();
    rig.world().jobs.clear();
    rig.look();
    assert_eq!(rig.state(1).0, State::Waiting);
    rig.look();
    assert_eq!(rig.state(1), (State::Failed, Some(Why::Gone)));
}

#[test]
fn an_album_counts_its_songs_and_stays_partly_here_when_the_rest_fails() {
    let mut rig = Rig::new("album");
    known(&mut rig.world(), 1, &["One", "Two", "Three"]);
    rig.ask(1, album("Small Hours", 1));
    rig.told();
    rig.look();
    let row = rig.mine(1).remove(0);
    assert_eq!((row.state, row.here, row.of), (State::Waiting, 0, 3));
    rig.world().arrive("One");
    rig.world().set("Two", "downloading");
    rig.look();
    let row = rig.mine(1).remove(0);
    assert_eq!((row.state, row.here, row.of), (State::Coming, 1, 3));
    rig.world().set("Two", "failed");
    rig.world().set("Three", "failed");
    rig.look();
    let row = rig.mine(1).remove(0);
    assert_eq!((row.state, row.why, row.here, row.may_try_again), (State::Part, Some(Why::NotFound), 1, true));
    rig.call(1, Call::Again { row: row.row });
    rig.told();
    rig.world().arrive("Two");
    rig.world().arrive("Three");
    rig.look();
    let row = rig.mine(1).remove(0);
    assert_eq!((row.state, row.here, row.of), (State::Here, 3, 3));
}

/// The download has ended, and the library never gets the song: Aurral goes on calling that
/// "downloading".
#[test]
fn what_is_finished_and_never_put_in_the_library_is_waited_for_an_hour() {
    let mut rig = Rig::new("put-away");
    known(&mut rig.world(), 1, &["One", "Two"]);
    known(&mut rig.world(), 2, &["Four"]);
    let some = rig.ask(1, album("Small Hours", 1));
    let none = rig.ask(1, album("Late Hours", 2));
    let alone = rig.ask(1, song("Isobar"));
    rig.told();
    rig.world().arrive("One");
    for title in ["Two", "Four", "Isobar"] { rig.world().set(title, "done"); }
    let look = |rig: &Rig| {
        rig.look();
        let rows = rig.mine(1);
        [&some, &none, &alone].map(|asked| rows.iter().find(|row| row.row == asked.row).map(|row| (row.state, row.why, row.here, row.of)).unwrap())
    };
    let coming = [(State::Coming, None, 1, 2), (State::Coming, None, 0, 1), (State::Coming, None, 0, 1)];
    assert_eq!(look(&rig), coming);
    rig.bench.advance(59 * MINUTE);
    assert_eq!(look(&rig), coming);
    // One is fetched once more: its hour begins anew when that has ended.
    rig.world().set("Two", "downloading");
    look(&rig);
    rig.world().set("Two", "done");
    assert_eq!(look(&rig), coming);
    rig.bench.advance(MINUTE);
    let nobody = (State::Failed, Some(Why::NotFound), 0, 1);
    assert_eq!(look(&rig), [(State::Coming, None, 1, 2), nobody, nobody]);
    rig.bench.advance(59 * MINUTE);
    let part = (State::Part, Some(Why::NotFound), 1, 2);
    assert_eq!(look(&rig), [part, nobody, nobody]);
    // It stays so for as long as Aurral says the same, and is here once the library has it.
    rig.bench.advance(DAY);
    assert_eq!(look(&rig), [part, nobody, nobody]);
    for title in ["Two", "Four", "Isobar"] { rig.world().arrive(title); }
    rig.bench.advance(DAY / 24);
    assert_eq!(look(&rig), [(State::Here, None, 2, 2), (State::Here, None, 1, 1), (State::Here, None, 1, 1)]);
}

/// Its catalogue did not answer, so Aurral went by the songs it knows of the album, which are
/// those it has: "complete", and no word that the rest was not looked up.
#[test]
fn an_album_is_not_said_to_be_here_by_a_list_that_is_not_whole() {
    let mut rig = Rig::new("unlisted-ask");
    rig.world().library.insert(("One".into(), "Brindle Hollow".into()));
    known(&mut rig.world(), 1, &["One"]);
    known(&mut rig.world(), 2, &["One"]);
    rig.world().unlisted.insert(album_id(1), (1, 1));
    rig.ask(1, album("Small Hours", 1));
    rig.ask(2, album("Late Hours", 2));
    rig.told();
    assert_eq!(rig.state(1), (State::Asked, None), "asked once more, in a minute");
    assert_eq!(rig.state(2), (State::Here, None), "one whose list is whole is here at once");
    assert!(rig.world().calls.iter().all(|(who, _, _)| who != "admin"), "asked as the person");
    // The catalogue answers again, and there is more of it.
    rig.world().unlisted.clear();
    rig.world().albums.get_mut(&album_id(1)).unwrap().songs.push("Two".into());
    rig.bench.advance(MINUTE);
    rig.told();
    rig.look();
    let row = rig.mine(1).remove(0);
    assert_eq!((row.state, row.here, row.of), (State::Coming, 1, 2));
    rig.world().arrive("Two");
    rig.look();
    let row = rig.mine(1).remove(0);
    assert_eq!((row.state, row.here, row.of), (State::Here, 2, 2));
}

/// The same for as long as we ask: it ends, and does not say that anybody goes on looking.
#[test]
fn an_album_whose_list_never_gets_whole_could_not_be_taken() {
    let mut rig = Rig::new("never-listed");
    rig.world().library.insert(("One".into(), "Brindle Hollow".into()));
    known(&mut rig.world(), 1, &["One"]);
    rig.world().unlisted.insert(album_id(1), (1, 1));
    rig.ask(1, album("Small Hours", 1));
    rig.told();
    for wait in [MINUTE, 5 * MINUTE, 30 * MINUTE] {
        assert_eq!(rig.state(1), (State::Asked, None));
        rig.bench.advance(wait);
        rig.told();
    }
    let row = rig.mine(1).remove(0);
    assert_eq!((row.state, row.why, row.may_try_again), (State::Failed, Some(Why::NotTaken), true));
    assert_eq!(rig.look(), Pace::Never);
}

#[test]
fn an_album_taken_back_leaves_the_song_somebody_else_wants() {
    let mut rig = Rig::new("album-shared");
    known(&mut rig.world(), 1, &["One", "Two", "Three"]);
    rig.ask(2, song("Two"));
    rig.told();
    let row = rig.ask(1, album("Small Hours", 1));
    rig.told();
    rig.call(1, Call::TakeBack { row: row.row });
    let left: Vec<_> = rig.world().jobs.iter().map(|job| (job.title.clone(), job.status)).collect();
    assert_eq!(left, [("Two".to_owned(), "pending"), ("One".to_owned(), "cancelled"), ("Three".to_owned(), "cancelled")]);
    // One nobody shares goes in one call.
    known(&mut rig.world(), 2, &["Four", "Five"]);
    let row = rig.ask(1, album("Late Hours", 2));
    rig.told();
    rig.world().calls.clear();
    rig.call(1, Call::TakeBack { row: row.row });
    assert_eq!(rig.world().calls, [("ana".to_owned(), Method::POST, "/api/library/albums/402/cancel".to_owned())]);
}

/// Of one album, the song Ben has asked for and Aurral has yet to be told of, or that has its
/// own job there: an album stopped or no longer watched would take it along.
#[test]
fn an_album_taken_back_leaves_every_song_of_it_that_somebody_else_asked_for() {
    let on = |title: &str, id: u8| {
        let What::Song(song) = song(title) else { unreachable!() };
        What::Song(Song { album: Some(text("Small Hours")), album_id: Mbid::new(&album_id(id)), ..song })
    };
    for (case, told) in [("told", true), ("untold", false)] {
        let mut rig = Rig::new(&format!("album-song-{case}"));
        known(&mut rig.world(), 1, &["One", "Two"]);
        let row = rig.ask(1, album("Small Hours", 1));
        rig.told();
        // Not one of the jobs the album's row knows.
        rig.world().albums.get_mut(&album_id(1)).unwrap().songs.push("Bonus".into());
        rig.ask(2, on("Bonus", 1));
        if told { rig.told(); }
        rig.world().calls.clear();
        assert!(matches!(rig.call(1, Call::TakeBack { row: row.row }), Answer::Row { .. }), "{case}");
        if told { assert_eq!(rig.world().jobs.iter().find(|job| job.title == "Bonus").unwrap().status, "pending", "{case}"); }
        assert!(rig.world().albums[&album_id(1)].watched, "{case}");
        assert!(!rig.world().calls.iter().any(|(_, _, path)| path.contains("/api/library/albums/")), "{case}");
        rig.told();
        rig.look();
        assert_eq!(rig.state(2).0, State::Waiting, "{case}");
        assert!(rig.world().jobs.iter().filter(|job| job.title == "Two").all(|job| job.status == "cancelled"), "{case}");
    }
    // Partly here, and nothing being fetched of it: still watched, for Ben.
    let mut rig = Rig::new("album-song-part");
    known(&mut rig.world(), 1, &["One", "Two"]);
    let row = rig.ask(1, album("Small Hours", 1));
    rig.told();
    rig.ask(2, on("Two", 1));
    rig.told();
    rig.world().arrive("One");
    rig.world().set("Two", "failed");
    rig.look();
    assert_eq!((rig.state(1).0, rig.state(2).0), (State::Part, State::Failed));
    rig.call(1, Call::TakeBack { row: row.row });
    assert_eq!((rig.state(1).0, rig.world().albums[&album_id(1)].watched), (State::TakenBack, true));
    let row = rig.mine(2).remove(0);
    rig.call(2, Call::TakeBack { row: row.row });
    assert_eq!(rig.state(2).0, State::TakenBack);
}

#[test]
fn what_somebody_else_has_just_asked_for_is_not_stopped_before_aurral_is_told() {
    let mut rig = Rig::new("untold-same");
    known(&mut rig.world(), 1, &["One", "Two"]);
    let rows = [rig.ask(1, song("Isobar")), rig.ask(1, album("Small Hours", 1))];
    rig.told();
    rig.ask(2, song("Isobar"));
    rig.ask(2, album("Small Hours", 1));
    rig.world().calls.clear();
    for row in rows { rig.call(1, Call::TakeBack { row: row.row }); }
    assert!(rig.world().calls.is_empty());
    rig.told();
    assert!(rig.world().jobs.iter().all(|job| job.status == "pending"));
}

/// The admin does what Aurral keeps to the one in whose name it is, and never what it does not
/// let a person do.
#[test]
fn a_person_who_may_no_longer_ask_does_not_get_it_done_by_the_admin() {
    let mut rig = Rig::new("no-permission");
    let no = "{\"error\":\"Forbidden\",\"message\":\"Permission required: addAlbum\"}";
    let row = rig.ask(1, song("Isobar"));
    rig.told();
    rig.world().set("Isobar", "failed");
    rig.look();
    rig.call(1, Call::Again { row: row.row });
    rig.world().refuse.push(("/api/playlists/jobs/", 403, no));
    rig.world().calls.clear();
    rig.told();
    assert_eq!(rig.state(1), (State::Failed, Some(Why::NotAllowed)));
    assert!(rig.world().calls.iter().all(|(who, _, _)| who == "ana"));
    assert_eq!(rig.world().jobs[0].status, "failed");
    // Nor a job that is another's, once the person's own login is refused: one try, and a plain no.
    rig.ask(1, song("Marsh Bell"));
    rig.told();
    rig.world().refuse_ana = true;
    rig.world().calls.clear();
    let row = rig.mine(1).remove(0);
    for _ in 0..3 { assert_eq!(rig.call(1, Call::TakeBack { row: row.row }), Answer::Refused { reason: Refusal::NotSetUp }); }
    let calls = rig.world().calls.clone();
    assert_eq!(calls.iter().map(|(who, _, _)| who.as_str()).collect::<Vec<_>>(), ["ana"]);
}

#[test]
fn a_failed_job_in_anothers_name_is_tried_again_by_the_admin() {
    let mut rig = Rig::new("again-shared");
    rig.ask(1, song("Isobar"));
    rig.told();
    let ben = rig.ask(2, song("Isobar"));
    rig.told();
    rig.world().set("Isobar", "failed");
    rig.look();
    rig.call(2, Call::Again { row: ben.row });
    rig.world().calls.clear();
    rig.told();
    let retries: Vec<_> = rig.world().calls.iter().filter(|(_, _, path)| path.ends_with("/retry")).map(|(who, _, _)| who.clone()).collect();
    assert_eq!((retries, rig.state(2).0), (vec!["ben".to_owned(), "admin".to_owned()], State::Waiting));
}

/// An album that partly was in Ben's name before: Ana's own cancel stops only hers.
#[test]
fn an_album_whose_jobs_are_partly_anothers_is_stopped_whole() {
    let mut rig = Rig::new("album-mixed");
    known(&mut rig.world(), 1, &["One", "Two"]);
    let ben = rig.ask(2, song("One"));
    rig.told();
    let ana = rig.ask(1, album("Small Hours", 1));
    rig.told();
    rig.call(2, Call::TakeBack { row: ben.row });
    assert_eq!(rig.world().jobs[0].status, "pending", "Ana's album wants it");
    rig.call(1, Call::TakeBack { row: ana.row });
    assert!(rig.world().jobs.iter().all(|job| job.status == "cancelled"));
}

#[test]
fn an_album_that_is_not_out_is_no_longer_waited_for() {
    let mut rig = Rig::new("not-out");
    known(&mut rig.world(), 1, &["One"]);
    rig.world().albums.get_mut(&album_id(1)).unwrap().unreleased = true;
    let row = rig.ask(1, album("Small Hours", 1));
    rig.told();
    rig.look();
    assert_eq!(rig.state(1).0, State::NotOut);
    rig.call(1, Call::TakeBack { row: row.row });
    assert_eq!(rig.state(1).0, State::TakenBack);
    assert!(!rig.world().albums[&album_id(1)].watched, "or it would come on its day");
}

#[test]
fn an_album_without_details_is_asked_for_again_after_1_5_and_30_minutes_and_then_fails() {
    let mut rig = Rig::new("no-details");
    rig.ask(1, album("Unheard Of", 9));
    let asked = |rig: &Rig| rig.world().calls.iter().filter(|(_, _, path)| path.ends_with("/request")).count();
    rig.told();
    for (tries, wait) in [(1, MINUTE), (2, 5 * MINUTE), (3, 30 * MINUTE)] {
        assert_eq!((asked(&rig), rig.state(1).0), (tries, State::Asked));
        rig.bench.advance(wait - 1);
        rig.told();
        assert_eq!(asked(&rig), tries, "not before its time");
        rig.bench.advance(1);
        rig.told();
    }
    assert_eq!((asked(&rig), rig.state(1)), (4, (State::Failed, Some(Why::NotTaken))));
    assert_eq!(rig.look(), Pace::Never, "nobody looks for it, and it does not say so");
}

#[test]
fn nothing_is_given_up_while_aurral_is_away() {
    let mut rig = Rig::new("away");
    rig.world().away = true;
    rig.ask(1, song("Isobar"));
    let waits: Vec<u64> = (0..5).map(|_| rig.told().as_secs()).collect();
    assert_eq!(waits, [5, 15, 30, 60, 60]);
    assert_eq!(rig.state(1), (State::Asked, Some(Why::Unreachable)));
    rig.world().away = false;
    rig.told();
    assert_eq!(rig.state(1), (State::Waiting, None));
    // Away again: a look changes nothing it had said.
    rig.world().away = true;
    rig.look();
    rig.look();
    assert_eq!(rig.state(1), (State::Waiting, None));
}

#[test]
fn what_goes_wrong_inside_aurral_four_times_is_not_said_to_be_looked_for() {
    let mut rig = Rig::new("inside");
    rig.ask(1, song("Isobar"));
    for wait in [MINUTE, 5 * MINUTE, 30 * MINUTE, 0] {
        rig.world().refuse.push(("/api/library/downloads/track", 500, "{\"error\":\"Failed\"}"));
        rig.told();
        rig.bench.advance(wait);
    }
    let row = rig.mine(1).remove(0);
    assert_eq!((row.state, row.why, row.may_try_again), (State::Failed, Some(Why::NotTaken), true));
    assert_eq!(rig.look(), Pace::Never);
}

#[test]
fn what_aurral_took_up_once_is_still_looked_for_when_asking_again_goes_wrong() {
    let mut rig = Rig::new("inside-again");
    let row = rig.ask(1, song("Isobar"));
    rig.told();
    rig.world().set("Isobar", "failed");
    rig.look();
    rig.call(1, Call::Again { row: row.row });
    for wait in [MINUTE, 5 * MINUTE, 30 * MINUTE, 0] {
        // The old job, and the asking afresh that follows when that does not go.
        for path in ["POST /api/playlists/jobs/", "POST /api/library/downloads/track"] {
            rig.world().refuse.push((path, 500, "{\"error\":\"Failed\"}"));
        }
        rig.told();
        assert!(rig.world().refuse.is_empty(), "both were tried");
        rig.bench.advance(wait);
    }
    assert_eq!(rig.state(1), (State::Failed, Some(Why::NotFound)));
    assert_ne!(rig.look(), Pace::Never);
}

/// Its search ended in Aurral, so nobody looks for it, and it must not say that somebody does.
#[test]
fn what_was_taken_off_or_lost_is_not_said_to_be_looked_for_when_asking_again_goes_wrong() {
    for (lost, by_asking) in [(false, false), (true, false), (true, true)] {
        for what in [song("Isobar"), album("Small Hours", 1)] {
            let mut rig = Rig::new("off-again");
            known(&mut rig.world(), 1, &["One"]);
            let row = rig.ask(1, what.clone());
            rig.told();
            if lost {
                rig.world().jobs.clear();
                let albums = std::mem::take(&mut rig.world().albums);
                rig.look();
                rig.look();
                rig.world().albums = albums;
                assert_eq!(rig.state(1), (State::Failed, Some(Why::Gone)));
            } else {
                rig.call(1, Call::TakeBack { row: row.row });
                assert_eq!(rig.state(1).0, State::TakenBack);
            }
            // From the list, or found once more and asked for: that is the same row.
            if by_asking { assert_eq!(rig.ask(1, what).row, row.row); } else { rig.call(1, Call::Again { row: row.row }); }
            for wait in [MINUTE, 5 * MINUTE, 30 * MINUTE, 0] {
                for path in ["POST /api/library/downloads/track", "POST /api/library/albums/request"] {
                    rig.world().refuse.push((path, 500, "{\"error\":\"Failed\"}"));
                }
                rig.told();
                assert_eq!(rig.world().refuse.len(), 1, "it was asked for");
                rig.world().refuse.clear();
                rig.bench.advance(wait);
            }
            assert_eq!(rig.state(1), (State::Failed, Some(Why::NotTaken)));
            assert_eq!(rig.look(), Pace::Never);
            // And once Aurral is itself again, it is asked for as if it were new.
            rig.call(1, Call::Again { row: row.row });
            rig.told();
            assert_eq!(rig.state(1).0, State::Waiting);
        }
    }
}

#[test]
fn a_row_says_when_it_came_and_that_does_not_move() {
    let mut rig = Rig::new("arrived");
    rig.ask(1, song("Isobar"));
    rig.told();
    assert_eq!(rig.mine(1)[0].arrived_ms, None);
    rig.bench.advance(MINUTE);
    rig.world().arrive("Isobar");
    rig.look();
    let row = rig.mine(1).remove(0);
    let came = row.arrived_ms.unwrap();
    assert!(row.state == State::Here && came >= row.asked_ms + MINUTE);
    rig.bench.advance(DAY);
    rig.look();
    rig.ask(1, song("Isobar"));
    assert_eq!(rig.mine(1).iter().find(|other| other.row == row.row).unwrap().arrived_ms, Some(came));
}

#[test]
fn a_person_aurral_does_not_let_ask_is_told_so_and_one_with_too_many_calls_waits_alone() {
    let mut rig = Rig::new("refused");
    rig.world().refuse.push(("/api/library/downloads/track", 403, "{\"error\":\"Forbidden\"}"));
    rig.ask(1, song("Isobar"));
    rig.told();
    assert_eq!(rig.state(1), (State::Failed, Some(Why::NotAllowed)));
    // Asked again as it is, it could only end the same way.
    let row = rig.mine(1).remove(0);
    assert!(row.may_take_back && !row.may_try_again);
    assert_eq!(rig.call(1, Call::Again { row: row.row }), Answer::Refused { reason: Refusal::NotNow });
    rig.world().refuse.push(("/api/library/downloads/track", 429, "Too many requests"));
    rig.last = 0;
    rig.ask(1, song("Marsh Bell"));
    rig.ask(2, song("Marsh Bell"));
    rig.told();
    assert_eq!((rig.state(1).0, rig.state(2).0), (State::Asked, State::Waiting));
    rig.bench.advance(7_000);
    rig.told();
    assert_eq!(rig.state(1).0, State::Waiting);
}

#[test]
fn our_own_switch_comes_before_everything() {
    let mut rig = Rig::new("switch");
    rig.ask(1, song("Isobar"));
    rig.switch(1, false);
    rig.told();
    assert!(rig.world().calls.is_empty(), "Aurral is not told");
    assert_eq!(rig.state(1), (State::Failed, Some(Why::NotAllowed)));
    let asked = Call::Ask { request_id: account::RequestId::new(99).unwrap(), what: song("Marsh Bell") };
    assert_eq!(rig.call(1, asked), Answer::Refused { reason: Refusal::SwitchedOff });
    assert_eq!(rig.call(1, Call::Find { words: Words::new("isobar").unwrap(), kinds: Kinds::All }), Answer::Refused { reason: Refusal::SwitchedOff });
    assert_eq!(rig.call(1, Call::Status), Answer::Status { on: false, reachable: true });
}

#[test]
fn without_the_admin_sign_in_nobody_can_ask() {
    let rig = Rig::with("not-set-up", false);
    let asked = Call::Ask { request_id: account::RequestId::new(1).unwrap(), what: song("Isobar") };
    assert_eq!(rig.call(1, asked), Answer::Refused { reason: Refusal::NotSetUp });
    assert_eq!(rig.mine(1), []);
    assert_eq!(rig.call(1, Call::Status), Answer::Status { on: true, reachable: false }, "Aurral answers, and it is of no use");
    let none = Call::TakeBack { row: asks::RowId(std::num::NonZeroU64::new(1).unwrap()) };
    assert_eq!(rig.call(1, none), Answer::Refused { reason: Refusal::NoSuchRow });
}

#[test]
fn a_row_taken_back_while_aurral_is_told_leaves_no_job_behind() {
    let mut rig = Rig::new("race");
    let row = rig.ask(1, song("Isobar"));
    let hold = Arc::new(tokio::sync::Notify::new());
    rig.world().hold = Some(hold.clone());
    let asks = rig.asks.clone();
    let sending = rig.bench.runtime.spawn(async move { asks.send_one(0, &mut 0).await; });
    while rig.world().jobs.is_empty() { std::thread::sleep(std::time::Duration::from_millis(5)); }
    let id = row.row;
    rig.bench.runtime.block_on(rig.asks.write(move |tx, now| {
        super::rows::step(tx, id, State::Asked, State::TakenBack, None, now).map(|done| ((), done))
    })).unwrap();
    rig.world().hold = None;
    hold.notify_one();
    rig.bench.runtime.block_on(sending).unwrap();
    assert_eq!(rig.world().jobs[0].status, "cancelled");
    assert_eq!(rig.state(1).0, State::TakenBack);
    rig.told();
}

#[test]
fn songs_that_come_in_one_call_are_one_row_each_and_people_take_turns() {
    let mut rig = Rig::new("many");
    let what: Vec<What> = (0..40).map(|at| song(&format!("Song {at}"))).collect();
    let id = account::RequestId::new(500).unwrap();
    assert_eq!(rig.call(1, Call::AskMany { request_id: id, what: what.clone() }), Answer::Taken { count: 40 });
    assert_eq!(rig.call(1, Call::AskMany { request_id: id, what }), Answer::Taken { count: 40 }, "the same press again");
    assert_eq!(rig.mine(1).len(), 40);
    rig.ask(2, song("Isobar"));
    for _ in 0..2 {
        let Sent::One(account) = rig.bench.runtime.block_on(rig.asks.send_one(rig.last, &mut 0)) else { panic!() };
        rig.last = account;
    }
    assert_eq!(rig.state(2).0, State::Waiting, "Ben is not behind all of Ana's");
}

#[test]
fn a_person_has_room_for_500_and_what_is_finished_is_forgotten_after_30_days() {
    let mut rig = Rig::new("room");
    let many = |from: u64| Call::AskMany { request_id: account::RequestId::new(from).unwrap(), what: (0..400).map(|at| song(&format!("Song {from} {at}"))).collect() };
    assert_eq!(rig.call(1, many(1)), Answer::Taken { count: 400 });
    assert_eq!(rig.call(1, many(2)), Answer::Taken { count: 100 });
    assert_eq!(rig.call(1, many(3)), Answer::Refused { reason: Refusal::TooManyOpen });
    let row = rig.ask(2, song("Isobar"));
    rig.call(2, Call::TakeBack { row: row.row });
    rig.bench.advance(30 * DAY);
    rig.bench.runtime.block_on(rig.asks.look(true));
    let count = |rig: &Rig, who: usize| {
        let number = rig.made[who].number as i64;
        rig.bench.runtime.block_on(rig.asks.read(move |db, _| db.query_row("SELECT count(*) FROM requests WHERE account = ?1", [number], |row| row.get::<_, i64>(0)))).unwrap()
    };
    assert_eq!(count(&rig, 2), 1, "a moment before");
    rig.bench.advance(1);
    rig.bench.runtime.block_on(rig.asks.look(true));
    assert_eq!((count(&rig, 1), count(&rig, 2)), (500, 0), "what is open is never forgotten");
}

/// Its catalogue can list an album or an artist twice, and nothing in it takes the second out. (That
/// one would also be said not to be in the library: what the library says of an ID is read once.)
#[test]
fn what_the_catalogue_lists_twice_is_found_once() {
    let rig = Rig::new("doubled");
    let find = Call::Find { words: Words::new("Tin Almanac").unwrap(), kinds: Kinds::All };
    let artist = Call::Artist { artist_id: Mbid::new(HOLLOW).unwrap() };
    let once = [rig.call(1, find.clone()), rig.call(1, artist.clone())];
    rig.world().doubled = true;
    assert_eq!([rig.call(1, find), rig.call(1, artist)], once);
}

/// An album that came as files has, for Aurral, the songs of those files and no others: "6 of 6"
/// would say that it is all here.
#[test]
fn an_album_whose_songs_aurral_does_not_all_know_is_partly_here_with_no_total() {
    let rig = Rig::new("unlisted");
    let find = Call::Find { words: Words::new("https://music.example.test/album/1").unwrap(), kinds: Kinds::All };
    let found = |rig: &Rig| match rig.call(1, find.clone()) {
        Answer::Found { albums, .. } => (albums[0].have, albums[0].here, albums[0].of),
        other => panic!("{other:?}"),
    };
    assert_eq!(found(&rig), (false, Some(6), Some(8)), "its list is whole");
    for (known, said) in [((6, 6), (false, Some(6), None)), ((0, 6), (false, None, None)),
        // That two are missing is known, and not that no more are.
        ((6, 8), (false, Some(6), None))] {
        rig.world().unlisted.insert(SALT_LEDGER.into(), known);
        assert_eq!(found(&rig), said, "{known:?}");
    }
}

#[test]
fn finding_goes_as_the_person_and_reads_aurrals_own_answers() {
    let rig = Rig::new("find");
    let find = |words: &str, kinds| rig.call(1, Call::Find { words: Words::new(words).unwrap(), kinds });
    let Answer::Found { looked, songs, albums, artists } = find("Tin Almanac", Kinds::All) else { panic!() };
    assert!(looked);
    assert_eq!((songs.len(), albums.len(), artists.len()), (10, 2, 1));
    assert_eq!(artists[0].about.as_ref().unwrap().as_str(), "the folk trio");
    assert_eq!(albums[0].year, Some(2003));
    assert!(albums.iter().all(|album| !album.have), "whether we have an album is the library's to say, not the search's");
    let Answer::Found { songs, albums, .. } = find("isobar", Kinds::Songs) else { panic!() };
    assert!(albums.is_empty());
    let one = &songs[0].song;
    assert_eq!((one.title.as_str(), one.artist.as_str(), one.album.as_ref().unwrap().as_str(), one.length_ms, songs[0].have),
        ("Isobar", "Brindle Hollow", "Cartography of Rain", Some(42_000), false));
    let Answer::Found { looked, songs, .. } = find("nobody knows this", Kinds::All) else { panic!() };
    assert_eq!((looked, songs.len()), (false, 0), "the catalogue was away");

    let Answer::Artist { artist, albums, .. } = rig.call(1, Call::Artist { artist_id: Mbid::new(HOLLOW).unwrap() }) else { panic!() };
    assert_eq!(artist.name.as_str(), "Brindle Hollow");
    let seen: Vec<_> = albums.iter().map(|album| (album.album.title.as_str(), album.single, album.have, album.here, album.of)).collect();
    assert_eq!(seen, [("Lanterns for the Low Tide", false, true, None, None), ("Halfway Tram", true, false, None, None),
        ("Salt Ledger", false, false, Some(6), Some(8)), ("Cartography of Rain", false, false, None, None)]);

    let Answer::Album { album, songs } = rig.call(1, Call::Album { album_id: Mbid::new(SALT_LEDGER).unwrap() }) else { panic!() };
    assert_eq!((album.here, album.of, album.picture), (Some(6), Some(8), None), "a picture that needs Aurral's sign-in is left out");
    assert_eq!((songs.len(), songs.iter().filter(|song| song.have).count()), (8, 6));
    assert_eq!((songs[1].song.track, songs[1].song.disc), (Some(2), Some(1)));
    assert!(rig.world().calls.iter().all(|(who, _, _)| who == "ana"));
    let nobody = rig.call(1, Call::Artist { artist_id: Mbid::new(&album_id(4)).unwrap() });
    assert!(matches!(nobody, Answer::Refused { .. }), "{nobody:?}");
    let gone = rig.call(1, Call::Album { album_id: Mbid::new(&album_id(3)).unwrap() });
    assert!(matches!(gone, Answer::Refused { .. }), "{gone:?}");
}

#[test]
fn the_admins_page_sees_everybodys_and_can_take_back_and_try_again() {
    let mut rig = Rig::new("page");
    let ana = rig.ask(1, song("Isobar"));
    rig.ask(2, song("Marsh Bell"));
    rig.told();
    let page = rig.page();
    let listed::Answer::List { rows, more } = rig.listed(&page, listed::Call::List { before: None, which: Which::All }) else { panic!() };
    let titles: Vec<_> = rows.iter().map(|row| (row.account.get(), row.row.what.title().to_owned())).collect();
    assert_eq!((titles, more), (vec![(rig.made[2].number, "Marsh Bell".to_owned()), (rig.made[1].number, "Isobar".to_owned())], false));
    let listed::Answer::Row(row) = rig.listed(&page, listed::Call::TakeBack(ana.row)) else { panic!() };
    assert_eq!((row.row.state, row.account.get()), (State::TakenBack, rig.made[1].number));
    assert_eq!(rig.world().jobs[0].status, "cancelled");
    let listed::Answer::Row(row) = rig.listed(&page, listed::Call::Again(ana.row)) else { panic!() };
    assert_eq!(row.row.state, State::Asked);
    rig.told();
    assert_eq!(rig.world().jobs[0].status, "pending");
    let listed::Answer::List { rows, .. } = rig.listed(&page, listed::Call::List { before: Some(ana.row), which: Which::Open }) else { panic!() };
    assert!(rows.is_empty());
}

#[test]
fn suggestions_are_asked_for_as_the_person_and_say_whom_they_are_like() {
    let rig = Rig::new("suggest");
    let Answer::Suggested { artists } = rig.call(1, Call::Suggest) else { panic!() };
    let said: Vec<_> = artists.iter().map(|one| (one.artist.name.as_str(), one.line(), one.artist.picture.is_some())).collect();
    assert_eq!(said[0], ("Saffron Pylon", "Like Møkkelby Støv and Vesna Karrow".to_owned(), true));
    assert_eq!(said[1].1, "Like Q/A: \"Quibble\" & <Angles>?");
    assert_eq!(rig.world().calls, [("ana".to_owned(), Method::GET, "/api/discover".to_owned())]);
    rig.world().refuse.push(("/api/discover", 503, "{\"error\":\"Later\"}"));
    assert_eq!(rig.call(1, Call::Suggest), Answer::Refused { reason: Refusal::Unreachable });
}

#[test]
fn an_artists_page_has_what_is_popular_who_is_alike_and_their_story() {
    let rig = Rig::new("beside");
    let Answer::Artist { albums, beside, .. } = rig.call(1, Call::Artist { artist_id: Mbid::new(HOLLOW).unwrap() }) else { panic!() };
    assert_eq!((albums.len(), beside.popular.len()), (4, 3));
    let first = &beside.popular[0];
    assert_eq!((first.song.title.as_str(), first.song.artist.as_str(), first.song.length_ms), ("Marsh Bell", "Brindle Hollow", Some(48_000)));
    assert!(first.song.recording_id.is_some() && first.song.album_id.is_some() && first.picture.is_some());
    assert!(!beside.similar.is_empty() && beside.similar.iter().all(|artist| artist.name.as_str() != "Brindle Hollow"));
    assert!(beside.story.unwrap().as_str().ends_with("an & and a <tag>."), "plain text, as it is");
}

#[test]
fn a_clip_is_an_address_on_the_web_and_nobody_goes_there_from_here() {
    let rig = Rig::new("clip");
    let What::Song(wanted) = song("Isobar") else { panic!() };
    let clip = |rig: &Rig| rig.call(1, Call::Clip { song: wanted.clone() });
    assert_eq!(clip(&rig), Answer::Refused { reason: Refusal::NoClip });
    rig.world().clip = Some("https://audio-ssl.itunes.apple.com/lab/1.m4a");
    let Answer::Sound { sound: Sound::Clip(address) } = clip(&rig) else { panic!() };
    assert_eq!(address.as_str(), "https://audio-ssl.itunes.apple.com/lab/1.m4a");
    // Never one at home, or without its lock.
    for place in ["http://audio-ssl.itunes.apple.com/lab/1.m4a", "https://aurral.lan/1.m4a", "https://127.0.0.1/1.m4a", "/api/previews"] {
        rig.world().clip = Some(place);
        assert_eq!(clip(&rig), Answer::Refused { reason: Refusal::NoClip }, "{place}");
    }
    assert!(rig.world().calls.iter().all(|(who, _, path)| who == "ana" && path == "/api/deezer/preview"));
    rig.world().refuse.push(("/api/deezer", 502, "{\"error\":\"Deezer is unavailable\"}"));
    assert_eq!(clip(&rig), Answer::Refused { reason: Refusal::Unreachable });
}

/// Ana's song, with a file that is held for it.
fn with_a_held_file(test: &str) -> (Rig, This) {
    let mut rig = Rig::new(test);
    rig.ask(1, song("Isobar"));
    rig.told();
    rig.world().failing = Some("downloaded file is 20.0s longer than the requested track: /downloads/secret-path");
    rig.world().block("Isobar", 77);
    rig.look();
    let row = rig.mine(1).remove(0);
    assert_eq!((row.state, row.held.len(), row.may_decide), (State::Check, 1, true));
    assert_eq!((row.held[0].title.as_str(), row.held[0].words().as_str()), ("Isobar", "It's longer than the song"));
    let this = row.held[0].this(row.row);
    (rig, this)
}

#[test]
fn a_held_file_is_heard_with_a_ticket_and_by_nobody_else() {
    let (rig, this) = with_a_held_file("listen");
    assert_eq!(rig.call(2, Call::Listen { this: this.clone() }), Answer::Refused { reason: Refusal::NoSuchRow }, "it is not Ben's");
    let ticket = rig.ticket(1, &this);
    let whole = b"fLaC of Isobar, found at 77".to_vec();
    assert_eq!(rig.hear(&ticket, None), (200, Some("audio/flac".into()), None, whole.clone()));
    assert_eq!(rig.hear(&ticket, Some("bytes=0-3")), (206, Some("audio/flac".into()), Some("bytes 0-3/27".into()), whole[..4].to_vec()));
    assert_eq!(rig.hear(&ticket, Some("bytes=8-")).3, whole[8..]);
    assert_eq!((rig.hear(&ticket, Some("bytes=99-")).0, rig.hear(&ticket, Some("bytes=99-")).3), (416, Vec::new()));
    assert_eq!(rig.hear(&ticket, Some("bytes=0-1,4-5")).0, 200, "a form that is not passed on");
    for wrong in ["", "x", &"0".repeat(64), &ticket[1..]] { assert_eq!(rig.hear(wrong, None).0, 404); }
    // Another file was found for the same song: the ticket is not for that one.
    rig.world().block("Isobar", 88);
    assert_eq!(rig.hear(&ticket, None).0, 404);
    assert_eq!(rig.call(1, Call::Listen { this: this.clone() }), Answer::Refused { reason: Refusal::NotNow });
    let next = This { found_ms: 88, ..this };
    let ticket = rig.ticket(1, &next);
    assert_eq!(rig.hear(&ticket, None).0, 200);
    rig.bench.advance(asks::TICKET_MS);
    assert_eq!(rig.hear(&ticket, None).0, 404, "its quarter of an hour is over");
    let ticket = rig.ticket(1, &next);
    rig.call(1, Call::TakeBack { row: next.row });
    assert_eq!(rig.hear(&ticket, None).0, 404, "and so is the request");
}

/// Good tickets, wrong ones and old ones, in a process of its own: it writes nothing at all.
#[test]
fn hearing_a_held_file_writes_nothing_in_the_log() {
    for test in ["a_held_file_is_heard_with_a_ticket_and_by_nobody_else", "only_the_newest_few_of_a_persons_tickets_are_good"] {
        let name = format!("asks::tests::{test}");
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &name, "--nocapture", "--test-threads", "1", "--color", "never"]).output().unwrap();
        let said = String::from_utf8(output.stdout).unwrap();
        assert!(output.status.success() && said.contains("1 passed"), "{said}");
        let own: Vec<&str> = said.lines().filter(|line| {
            !(line.is_empty() || *line == "running 1 test" || *line == format!("test {name} ... ok") || line.starts_with("test result: ok. 1 passed"))
        }).collect();
        // The bench takes its folder away at the end, before the thread that writes has stopped.
        let errors = String::from_utf8(output.stderr).unwrap();
        let errors: Vec<&str> = errors.lines().filter(|line| {
            !(line.starts_with("As the backend stopped, The store kept apart couldn't be written in ") && line.ends_with("/state (entity not found)."))
        }).collect();
        assert_eq!((own, errors), (Vec::new(), Vec::new()), "{test}");
    }
}

#[test]
fn only_the_newest_few_of_a_persons_tickets_are_good() {
    let (rig, this) = with_a_held_file("tickets");
    let tickets: Vec<String> = (0..6).map(|_| { rig.bench.advance(1); rig.ticket(1, &this) }).collect();
    let good: Vec<bool> = tickets.iter().map(|ticket| rig.hear(ticket, None).0 == 200).collect();
    assert_eq!(good, [false, false, true, true, true, true]);
}

#[test]
fn a_held_file_that_is_kept_is_here_at_once_and_one_that_is_not_is_looked_for_again() {
    let (rig, this) = with_a_held_file("keep");
    assert_eq!(rig.call(2, Call::Keep { this: this.clone() }), Answer::Refused { reason: Refusal::NoSuchRow });
    let other = This { found_ms: 78, ..this.clone() };
    assert_eq!(rig.call(1, Call::Keep { this: other }), Answer::Refused { reason: Refusal::NotNow }, "not the file that was heard");
    assert_eq!(rig.world().jobs[0].status, "blocked");
    let ticket = rig.ticket(1, &this);
    assert_eq!(rig.hear(&ticket, None).0, 200);
    rig.world().calls.clear();
    let Answer::Row { row } = rig.call(1, Call::Keep { this: this.clone() }) else { panic!() };
    assert_eq!(rig.hear(&ticket, None).0, 404, "the ticket was for the file while it was held");
    assert_eq!((row.state, row.held.len(), row.may_decide, row.arrived_ms.is_some()), (State::Here, 0, false, true));
    let who: Vec<_> = rig.world().calls.iter().filter(|(_, _, path)| path.ends_with("/approve")).map(|(who, _, _)| who.clone()).collect();
    assert_eq!(who, ["ana"], "it is hers to say");
    assert_eq!(rig.call(1, Call::Another { this }), Answer::Refused { reason: Refusal::NotNow }, "said once already");

    let (rig, this) = with_a_held_file("another");
    let ticket = rig.ticket(1, &this);
    let Answer::Row { row } = rig.call(1, Call::Another { this }) else { panic!() };
    assert_eq!(rig.hear(&ticket, None).0, 404);
    assert_eq!((row.state, row.why, row.held.len()), (State::Waiting, None, 0));
    assert_eq!(rig.world().jobs[0].status, "pending");
}

#[test]
fn a_file_that_takes_long_to_keep_is_said_to_be_on_its_way_and_not_to_have_failed() {
    for at_the_page in [false, true] {
        let (rig, this) = with_a_held_file(if at_the_page { "slow-page" } else { "slow" });
        let moving = Arc::new(tokio::sync::Notify::new());
        rig.world().moving = Some(moving.clone());
        *rig.asks.shared.held.patience.lock().unwrap() = std::time::Duration::from_secs(2);
        let row = if at_the_page {
            let listed::Answer::Row(row) = rig.listed(&rig.page(), listed::Call::Keep(this.clone())) else { panic!() };
            row.row
        } else {
            let Answer::Row { row } = rig.call(1, Call::Keep { this: this.clone() }) else { panic!() };
            row
        };
        assert_eq!((row.state, row.held.len(), row.may_decide), (State::Coming, 0, false));
        assert_eq!(rig.world().jobs[0].status, "blocked", "it isn't there yet");
        // Nobody waits for it any more, and it is kept all the same.
        moving.notify_one();
        rig.bench.runtime.block_on(async { tokio::time::timeout(std::time::Duration::from_secs(20), async {
            while rig.world().jobs[0].status == "blocked" { tokio::time::sleep(std::time::Duration::from_millis(10)).await; }
            drop(rig.asks.shared.turn.lock().await);
        }).await.expect("it is kept") });
        assert_eq!(rig.state(1).0, State::Here);
    }
}

#[test]
fn a_decision_nobody_waits_for_any_more_is_not_passed_on_if_aurral_was_not_told_yet() {
    let (rig, this) = with_a_held_file("slow-list");
    let listing = Arc::new(tokio::sync::Notify::new());
    rig.world().listing = Some(listing.clone());
    *rig.asks.shared.held.patience.lock().unwrap() = std::time::Duration::from_millis(100);
    assert_eq!(rig.call(1, Call::Keep { this }), Answer::Refused { reason: Refusal::Unreachable });
    listing.notify_one();
    rig.bench.runtime.block_on(async { drop(rig.asks.shared.turn.lock().await); });
    assert!(rig.world().calls.iter().all(|(_, _, path)| !path.ends_with("/approve")), "they were told that nothing came of it");
    assert_eq!(rig.world().jobs[0].status, "blocked");
}

#[test]
fn the_admins_page_shows_what_is_held_and_decides_as_the_admin() {
    let (rig, this) = with_a_held_file("page_held");
    let page = rig.page();
    let listed::Answer::List { rows, .. } = rig.listed(&page, listed::Call::List { before: None, which: Which::Open }) else { panic!() };
    assert_eq!((rows.len(), rows[0].row.state, rows[0].row.held[0].this(rows[0].row.row)), (1, State::Check, this.clone()));
    let other = This { found_ms: 78, ..this.clone() };
    assert_eq!(rig.listed(&page, listed::Call::Keep(other)), listed::Answer::Not(Refusal::NotNow), "not the file the page showed");
    let listed::Answer::Row(row) = rig.listed(&page, listed::Call::Another(this.clone())) else { panic!() };
    assert_eq!((row.row.state, row.row.held.len()), (State::Waiting, 0));
    rig.world().block("Isobar", 90);
    rig.look();
    rig.world().calls.clear();
    let listed::Answer::Row(row) = rig.listed(&page, listed::Call::Keep(This { found_ms: 90, ..this.clone() })) else { panic!() };
    assert_eq!((row.row.state, row.row.held.len()), (State::Here, 0));
    let who: Vec<_> = rig.world().calls.iter().filter(|(_, _, path)| path.ends_with("/approve")).map(|(who, _, _)| who.clone()).collect();
    assert_eq!(who, ["admin"]);
    assert_eq!(rig.listed(&page, listed::Call::Keep(this)), listed::Answer::Not(Refusal::NotNow));
}

#[test]
fn the_admins_page_says_what_aurral_takes_and_nothing_else_of_its_settings() {
    let rig = Rig::new("sources");
    let page = rig.page();
    let read = |kinds: &[&'static str]| {
        rig.world().kinds = kinds.to_vec();
        rig.listed(&page, listed::Call::Sources {})
    };
    assert_eq!(read(&["flac-hires", "flac-standard"]), listed::Answer::Sources(listed::Sources { lossy: false, youtube: true }));
    assert_eq!(read(&["flac-standard", "m4a-256"]), listed::Answer::Sources(listed::Sources { lossy: true, youtube: true }));
    assert!(matches!(read(&[]), listed::Answer::Not(_)), "nothing is claimed that Aurral does not say");
    let body = serde_json::to_vec(&listed::Asks { head: bench::head(page.restore), call: listed::Call::Sources {} }).unwrap();
    rig.world().kinds = vec!["flac-standard"];
    let (_, bytes) = rig.send(listed::PATH, 0, &page, SessionKind::AdminPage, true, body);
    assert!(!String::from_utf8(bytes).unwrap().contains("secret"));
}

#[test]
fn either_of_two_who_asked_may_decide_and_the_first_answer_counts() {
    let mut rig = Rig::new("held-shared");
    let rows = [rig.ask(1, song("Isobar")), rig.ask(2, song("Isobar"))];
    rig.told();
    rig.world().block("Isobar", 77);
    rig.look();
    let this = |who: usize| rig.mine(who)[0].held[0].this(rows[who - 1].row);
    let (anas, bens) = (this(1), this(2));
    // The job is in Ana's name: Ben's word is passed on by the admin.
    let Answer::Row { row } = rig.call(2, Call::Keep { this: bens }) else { panic!() };
    assert_eq!(row.state, State::Here);
    assert_eq!(rig.call(1, Call::Another { this: anas }), Answer::Refused { reason: Refusal::NotNow });
    rig.look();
    assert_eq!(rig.state(1).0, State::Here);
}

#[test]
fn an_album_lists_its_held_songs_and_each_is_decided_by_itself() {
    let mut rig = Rig::new("held-album");
    known(&mut rig.world(), 1, &["One", "Two", "Three"]);
    let row = rig.ask(1, album("Small Hours", 1));
    rig.told();
    rig.world().block("Two", 90);
    rig.world().block("One", 80);
    rig.world().set("Three", "downloading");
    rig.look();
    let held = rig.mine(1).remove(0).held;
    assert_eq!(held.iter().map(|held| held.title.as_str()).collect::<Vec<_>>(), ["One", "Two"], "the longest held first");
    let Answer::Row { row } = rig.call(1, Call::Keep { this: held[0].this(row.row) }) else { panic!() };
    assert_eq!((row.here, row.of, row.held.len()), (1, 3, 1));
    let Answer::Row { row } = rig.call(1, Call::Another { this: held[1].this(row.row) }) else { panic!() };
    assert_eq!((row.state, row.held.len(), row.may_decide), (State::Coming, 0, false));
}

#[test]
fn a_held_file_whose_time_was_up_is_not_decided_any_more() {
    let (rig, this) = with_a_held_file("held-late");
    // Aurral threw it away between our look and the person's word.
    rig.world().refuse.push(("POST /api/playlists/jobs/", 404, "{\"error\":\"Blocked job not found\"}"));
    assert_eq!(rig.call(1, Call::Keep { this: this.clone() }), Answer::Refused { reason: Refusal::NotNow });
    rig.world().away = true;
    assert_eq!(rig.call(1, Call::Keep { this: this.clone() }), Answer::Refused { reason: Refusal::Unreachable });
    assert_eq!(rig.call(1, Call::Listen { this }), Answer::Refused { reason: Refusal::Unreachable });
}

#[test]
fn the_admins_list_shows_the_try_number_and_next_time_while_a_broken_download_is_tried_again() {
    let mut rig = Rig::new("admin-retry");
    let mut page = rig.page();
    let retry_of = |rig: &Rig, page: &SignedIn| {
        rig.listed_json(page, listed::Call::List { before: None, which: Which::All })["done"]["list"]["rows"][0]
            .get("retry").cloned()
    };
    rig.ask(1, song("Isobar"));
    assert_eq!(retry_of(&rig, &page), None, "first ask has no retry");
    rig.told();
    assert_eq!(retry_of(&rig, &page), None, "first run has no retry");
    for (number, wait) in [(1, 2 * MINUTE), (2, 10 * MINUTE), (3, 60 * MINUTE)] {
        rig.world().fail("Isobar", BROKE_OFF, true);
        let at = (rig.asks.accounts.clock)();
        rig.look();
        assert_eq!(retry_of(&rig, &page), Some(json!({"number": number, "of": 3, "next_ms": at + wait})), "waiting for try {number}");
        rig.bench.advance(wait);
        // The admin page's session ends after 30 minutes idle, so the hour wait signs in again.
        if wait >= 30 * MINUTE { page = rig.page(); }
        rig.told();
        assert_eq!(retry_of(&rig, &page), Some(json!({"number": number, "of": 3})), "running try {number}");
    }
    rig.world().fail("Isobar", BROKE_OFF, true);
    rig.look();
    assert_eq!(retry_of(&rig, &page), None, "after the last try");

    // One that is only guessed to have broken off may have all three too: who sends it may be away.
    let mut rig = Rig::new("admin-retry-guessed");
    let page = rig.page();
    rig.ask(1, song("Isobar"));
    rig.told();
    rig.world().fail("Isobar", NOBODY, true);
    let at = (rig.asks.accounts.clock)();
    rig.look();
    assert_eq!(retry_of(&rig, &page), Some(json!({"number": 1, "of": 3, "next_ms": at + 2 * MINUTE})));

    // After a server restart during a wait, next_ms survives in the data without inventing a count.
    let mut rig = Rig::new("admin-retry-restart");
    let page = rig.page();
    rig.ask(1, song("Isobar"));
    rig.told();
    rig.world().fail("Isobar", BROKE_OFF, true);
    let at = (rig.asks.accounts.clock)();
    rig.look();
    rig.asks = Asks::new(rig.bench.accounts.clone(), Some(ORIGIN.into()));
    rig.router = rig.asks.router(Router::new());
    let retry = rig.listed_json(&page, listed::Call::List { before: None, which: Which::All })["done"]["list"]["rows"][0]
        .get("retry").cloned();
    assert_eq!(retry, Some(json!({"next_ms": at + 2 * MINUTE})));
}

#[test]
fn the_admins_list_shows_the_next_time_when_aurral_refuses_or_holds_a_request() {
    let mut rig = Rig::new("admin-retry-refused");
    let page = rig.page();
    let retry_of = |rig: &Rig| {
        rig.listed_json(&page, listed::Call::List { before: None, which: Which::All })["done"]["list"]["rows"][0]
            .get("retry").cloned()
    };
    rig.world().refuse.push(("POST /api/library/downloads/track", 503, "{\"error\":\"busy\"}"));
    rig.ask(1, song("Isobar"));
    let at = (rig.asks.accounts.clock)();
    rig.told();
    assert_eq!(retry_of(&rig), Some(json!({"number": 1, "of": 3, "next_ms": at + MINUTE})));
    rig.bench.advance(MINUTE);
    rig.told();
    assert_eq!(retry_of(&rig), None);

    rig.world().refuse.push(("POST /api/library/downloads/track", 429, "{\"error\":\"slow down\"}"));
    rig.ask(1, song("Marsh Bell"));
    let at = (rig.asks.accounts.clock)();
    rig.told();
    assert_eq!(retry_of(&rig), Some(json!({"next_ms": at + 7_000})));
}

#[test]
fn a_passed_or_unreachable_next_try_time_is_not_shown_on_the_admin_page() {
    let mut rig = Rig::new("admin-retry-past");
    let page = rig.page();
    let retry_of = |rig: &Rig| {
        rig.listed_json(&page, listed::Call::List { before: None, which: Which::All })["done"]["list"]["rows"][0]
            .get("retry").cloned()
    };
    rig.ask(1, song("Isobar"));
    rig.told();
    rig.world().fail("Isobar", BROKE_OFF, true);
    rig.look();
    // Once the wait is over, do not show the passed timestamp while waiting to send.
    rig.bench.advance(2 * MINUTE);
    assert_eq!(retry_of(&rig), Some(json!({"number": 1, "of": 3})));
    // When Aurral is away, rows::unreachable leaves next_ms in place: hide it until Aurral answers.
    rig.world().away = true;
    rig.told();
    assert_eq!(retry_of(&rig), None);
}

#[test]
fn a_waiting_retrys_future_next_time_stays_shown_while_aurral_is_away_for_a_moment() {
    let mut rig = Rig::new("admin-retry-away-future");
    let page = rig.page();
    rig.ask(1, song("Isobar"));
    rig.told();
    rig.world().fail("Isobar", BROKE_OFF, true);
    rig.look();
    rig.bench.advance(2 * MINUTE);
    rig.told();
    // Second break-off schedules try 2 for 10 minutes from now.
    rig.world().fail("Isobar", BROKE_OFF, true);
    let at = (rig.asks.accounts.clock)();
    rig.look();
    // Another row is sent while Aurral is away for a moment: rows::unreachable marks waiting rows
    // unreachable, but Isobar's next try is still 10 minutes in the future and stays shown.
    rig.ask(1, song("Marsh Bell"));
    rig.world().away = true;
    rig.told();
    let rows = rig.listed_json(&page, listed::Call::List { before: None, which: Which::All })["done"]["list"]["rows"]
        .as_array().unwrap().clone();
    let isobar = rows.iter().find(|r| r["row"]["what"]["song"]["title"] == "Isobar").unwrap();
    assert_eq!(isobar.get("retry").cloned(), Some(json!({"number": 2, "of": 3, "next_ms": at + 10 * MINUTE})));
}

#[test]
fn a_broken_download_marked_unreachable_keeps_its_try_number_with_its_next_time() {
    let mut rig = Rig::new("admin-retry-ba3");
    let page = rig.page();
    let retry_for = |rig: &Rig, title: &str| {
        rig.listed_json(&page, listed::Call::List { before: None, which: Which::All })["done"]["list"]["rows"]
            .as_array().unwrap().iter()
            .find(|r| r["row"]["what"]["song"]["title"] == title)
            .and_then(|r| r.get("retry").cloned())
    };
    rig.ask(1, song("Isobar"));
    rig.told();
    rig.world().fail("Isobar", BROKE_OFF, true);
    rig.look();
    rig.bench.advance(2 * MINUTE);
    rig.told();
    // Second break-off schedules try 2 of 3 for 10 minutes from now.
    rig.world().fail("Isobar", BROKE_OFF, true);
    let at = (rig.asks.accounts.clock)();
    rig.look();
    // Another row hits an unreachable Aurral: Isobar is marked Unreachable with tries == 0,
    // but its future next_ms is still shown, so "(2 of 3)" stands with it.
    rig.ask(1, song("Marsh Bell"));
    rig.world().away = true;
    rig.told();
    assert_eq!(retry_for(&rig, "Isobar"), Some(json!({"number": 2, "of": 3, "next_ms": at + 10 * MINUTE})));

    // Guard: once tries > 0 (e.g. Aurral returns 503 when Isobar's retry is sent), tries takes
    // precedence over the in-memory broke count (2) and stays unchanged.
    rig.world().away = false;
    rig.told(); // sends Marsh Bell
    rig.bench.advance(10 * MINUTE);
    rig.world().refuse.push(("POST /api/playlists/jobs/", 503, "{\"error\":\"busy\"}"));
    rig.world().refuse.push(("POST /api/library/downloads/track", 503, "{\"error\":\"busy\"}"));
    let at2 = (rig.asks.accounts.clock)();
    rig.told();
    assert_eq!(retry_for(&rig, "Isobar"), Some(json!({"number": 1, "of": 3, "next_ms": at2 + MINUTE})));
}

#[test]
fn refused_rows_cannot_be_reopened_by_ask_or_ask_many_while_retryable_ones_still_are() {
    let mut rig = Rig::new("server-refused-rows");
    let row_of = |rig: &Rig, title: &str| {
        rig.mine(1).into_iter().find(|row| row.what.title() == title).unwrap()
    };

    // 1. NotAllowed (403) and Unclear (422) rows cannot be asked again.
    rig.world().refuse.push(("/api/library/downloads/track", 403, "{\"error\":\"Forbidden\"}"));
    let isobar = rig.ask(1, song("Isobar"));
    rig.told();
    assert_eq!((row_of(&rig, "Isobar").state, row_of(&rig, "Isobar").why), (State::Failed, Some(Why::NotAllowed)));

    rig.world().refuse.push(("/api/library/downloads/track", 422, "{\"error\":\"Which one?\"}"));
    let marsh = rig.ask(1, song("Marsh Bell"));
    rig.told();
    assert_eq!((row_of(&rig, "Marsh Bell").state, row_of(&rig, "Marsh Bell").why), (State::Failed, Some(Why::Unclear)));

    // 2. A NotFound row CAN still be asked again.
    let low = rig.ask(1, song("Low Water"));
    rig.told();
    rig.world().set("Low Water", "failed");
    rig.look();
    assert_eq!((row_of(&rig, "Low Water").state, row_of(&rig, "Low Water").why), (State::Failed, Some(Why::NotFound)));

    // Single Ask on NotAllowed or Unclear is refused with NotNow and leaves the row untouched.
    rig.world().calls.clear();
    let ask_id = |n: u64| account::RequestId::new(n).unwrap();
    assert_eq!(rig.call(1, Call::Ask { request_id: ask_id(101), what: song("Isobar") }), Answer::Refused { reason: Refusal::NotNow });
    assert_eq!(rig.call(1, Call::Ask { request_id: ask_id(102), what: song("Marsh Bell") }), Answer::Refused { reason: Refusal::NotNow });
    rig.told();
    assert!(rig.world().calls.is_empty());
    assert_eq!((row_of(&rig, "Isobar").row, row_of(&rig, "Isobar").state, row_of(&rig, "Isobar").why), (isobar.row, State::Failed, Some(Why::NotAllowed)));
    assert_eq!((row_of(&rig, "Marsh Bell").row, row_of(&rig, "Marsh Bell").state, row_of(&rig, "Marsh Bell").why), (marsh.row, State::Failed, Some(Why::Unclear)));

    // All-skipped AskMany is refused with NotNow and leaves every row untouched.
    assert_eq!(
        rig.call(1, Call::AskMany { request_id: ask_id(103), what: vec![song("Isobar"), song("Marsh Bell")] }),
        Answer::Refused { reason: Refusal::NotNow },
    );
    rig.told();
    assert!(rig.world().calls.is_empty());

    // Mixed AskMany skips non-retryable rows and counts only the rows really taken (retryable + new).
    assert_eq!(
        rig.call(1, Call::AskMany {
            request_id: ask_id(104),
            what: vec![song("Isobar"), song("Marsh Bell"), song("Low Water"), song("Salt Air")],
        }),
        Answer::Taken { count: 2 },
    );
    assert_eq!((row_of(&rig, "Isobar").state, row_of(&rig, "Isobar").why), (State::Failed, Some(Why::NotAllowed)));
    assert_eq!((row_of(&rig, "Marsh Bell").state, row_of(&rig, "Marsh Bell").why), (State::Failed, Some(Why::Unclear)));
    let low_reopened = row_of(&rig, "Low Water");
    assert_eq!((low_reopened.row, low_reopened.state, low_reopened.why), (low.row, State::Asked, None), "retryable failed row reopened as the same row");
    assert_eq!((row_of(&rig, "Salt Air").state, row_of(&rig, "Salt Air").why), (State::Asked, None));

    // Guard: single Ask on a retryable Failed/NotFound row still reopens the same row.
    rig.told();
    rig.world().set("Salt Air", "failed");
    rig.look();
    let salt_before = row_of(&rig, "Salt Air");
    assert_eq!((salt_before.state, salt_before.why), (State::Failed, Some(Why::NotFound)));
    let salt_again = rig.ask(1, song("Salt Air"));
    assert_eq!(salt_again.row, salt_before.row, "asked for again it is the same row");
    assert_eq!((salt_again.state, salt_again.why), (State::Asked, None));
}

#[test]
fn a_refused_row_taken_off_the_list_can_be_asked_for_anew_as_a_new_row() {
    let mut rig = Rig::new("refused-taken-off-anew");
    let by_id = |rig: &Rig, id: asks::RowId| rig.mine(1).into_iter().find(|row| row.row == id).unwrap();

    for (title, status, body, why) in [
        ("Isobar", 422, "{\"error\":\"Which one?\"}", Why::Unclear),
        ("Marsh Bell", 403, "{\"error\":\"Forbidden\"}", Why::NotAllowed),
    ] {
        rig.world().refuse.push(("/api/library/downloads/track", status, body));
        let first = rig.ask(1, song(title));
        rig.told();
        let failed = by_id(&rig, first.row);
        assert_eq!((failed.state, failed.why, failed.may_take_back), (State::Failed, Some(why), true));

        // Taking it off the list makes no call to Aurral and moves the row to TakenBack.
        rig.world().calls.clear();
        let Answer::Row { row: taken_off } = rig.call(1, Call::TakeBack { row: first.row }) else {
            panic!("expected Row from TakeBack");
        };
        assert_eq!((taken_off.row, taken_off.state, taken_off.why), (first.row, State::TakenBack, None));
        assert!(rig.world().calls.is_empty(), "taking a refused row off the list must not call Aurral");

        // Asking for the same song again makes a NEW row and tells Aurral of it.
        let second = rig.ask(1, song(title));
        assert_ne!(second.row, first.row, "asked after TakeBack it must be a new row");
        assert_eq!((second.state, second.why), (State::Asked, None));
        rig.told();
        assert!(
            rig.world().calls.iter().any(|(_, method, path)| *method == Method::POST && path.as_str() == "/api/library/downloads/track"),
            "the new row must be told to Aurral",
        );
        let told = by_id(&rig, second.row);
        assert_eq!((told.state, told.why), (State::Waiting, None));
        assert_eq!(by_id(&rig, first.row).state, State::TakenBack);
    }
}
