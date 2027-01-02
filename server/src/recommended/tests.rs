//! Recommended through its own door, against a stand-in for Aurral's `/rest` that gives other
//! songs each time it is asked, as the real one does. Made-up names.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{Request, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use nexus_core::nexus::account::SignedIn;
use nexus_core::nexus::{recommended, wire};
use serde_json::{Value, json};
use tower::ServiceExt;

use super::*;
use crate::accounts::bench::{self, Bench};
use crate::accounts::music::MusicSide;
use crate::music::MusicClient;
use crate::store::aurral::{Work, WorkKind, install};

mod owners;

const PASSWORD: &str = "a made-up password of the test's";
const NAMES: [&str; 3] = ["operator", "ana", "ben"];
const ANA: usize = 1;
const BEN: usize = 2;

struct List { owner: &'static str, shared: bool, songs: Vec<String> }

#[derive(Default)]
struct World {
    lists: BTreeMap<&'static str, List>,
    /// The songs it has beside those of the playlists, by number: `a0`, `a1`...
    library: BTreeSet<usize>,
    /// Who asked for what, and of which id.
    calls: Vec<(String, String, String)>,
    /// How many times it was asked for songs like one: it begins elsewhere each time.
    turns: usize,
    away: bool,
    /// Its answers take so long.
    slow: Duration,
    /// The one call whose answer takes so long.
    slow_at: Option<(&'static str, Duration)>,
    /// The one call it does not answer.
    silent: Option<&'static str>,
    /// Whose sign-in it does not take.
    refuse: Option<&'static str>,
}

fn id(name: &str) -> String { format!("song:recording:{name}") }

fn ids(of: &str, numbers: impl IntoIterator<Item = usize>) -> Vec<String> { numbers.into_iter().map(|n| id(&format!("{of}{n}"))).collect() }

fn song(id: &str) -> Value {
    let name = id.trim_start_matches("song:recording:");
    json!({"id": id, "title": format!("Title {name}"), "artist": format!("Artist {name}"), "genre": "Slowcore", "size": 9})
}

fn songs_of(ids: &[String]) -> Vec<Value> { ids.iter().map(|id| song(id)).collect() }

impl World {
    fn answer(&mut self, path: &str, form: &BTreeMap<String, String>) -> Response {
        let who = form["u"].clone();
        assert!(form.contains_key("t") && form.contains_key("s") && !form.contains_key("p"), "a token, never the password");
        let of = form.get("id").cloned().unwrap_or_default();
        let what = path.strip_prefix("/rest/").unwrap().to_owned();
        self.calls.push((who.clone(), what.clone(), of.clone()));
        if self.away || self.silent == Some(what.as_str()) { return (StatusCode::BAD_GATEWAY, "<html>down</html>").into_response(); }
        let failed = |code: u64| json!({"status": "failed", "version": "1.16.1", "error": {"code": code, "message": "made up"}});
        // (An admin may read everybody's.)
        let sees = |list: &List| list.owner == who || list.shared || who == "operator";
        let ok = |name: &str, value: Value| json!({"status": "ok", "version": "1.16.1", name: value});
        let said = match what.as_str() {
            _ if self.refuse.is_some_and(|refused| refused == who) => failed(40),
            "getPlaylist" => match self.lists.get(of.as_str()).filter(|list| sees(list)) {
                Some(list) => ok("playlist", json!({"id": of, "name": "A list", "owner": list.owner, "entry": songs_of(&list.songs)})),
                None => failed(70),
            },
            "getPlaylists" => ok("playlists", json!({"playlist": self.lists.iter().filter(|(_, list)| sees(list))
                .map(|(id, list)| json!({"id": id, "name": "A list", "owner": list.owner})).collect::<Vec<_>>()})),
            "getSimilarSongs" => {
                self.turns += 1;
                let mut all: Vec<usize> = self.library.iter().copied().collect();
                let from = (self.turns * 17) % all.len().max(1);
                all.rotate_left(from);
                all.truncate(form["count"].parse().unwrap());
                ok("similarSongs", json!({"song": songs_of(&ids("a", all))}))
            }
            "getRandomSongs" => ok("randomSongs", json!({"song": []})),
            "getSong" => {
                let listed = self.lists.values().any(|list| list.songs.contains(&of));
                let there = listed || self.library.iter().any(|n| id(&format!("a{n}")) == of);
                if there { ok("song", song(&of)) } else { failed(70) }
            }
            other => panic!("{other}"),
        };
        json!({"subsonic-response": said}).to_string().into_response()
    }
}

async fn aurral(State(world): State<Arc<Mutex<World>>>, uri: Uri, bytes: Bytes) -> Response {
    let form: BTreeMap<String, String> = url::form_urlencoded::parse(&bytes).into_owned().collect();
    let (answer, slow) = {
        let mut world = world.lock().unwrap();
        let slow = world.slow_at.filter(|(call, _)| uri.path().strip_prefix("/rest/") == Some(*call)).map_or(world.slow, |(_, slow)| slow);
        (world.answer(uri.path(), &form), slow)
    };
    tokio::time::sleep(slow).await;
    answer
}

struct Rig { bench: Bench, people: Vec<(u64, &'static str)>, world: Arc<Mutex<World>>, signed: Vec<SignedIn>, service: Recommended, address: String }

impl Rig {
    /// Three people, of whom each has a login. Ana has a playlist of 20 songs, 41, and a short
    /// one, 42. Ben has 51.
    fn new(test: &str) -> Rig {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let music = MusicSide::new(MusicClient::trusting(tokio_rustls::rustls::RootCertStore::empty()), address.clone());
        let emails = [("operator@example.test", true), ("ana@example.test", false), ("ben@example.test", false)];
        let (bench, made) = Bench::with_music(&format!("recommended-{test}"), &emails, music);
        let lists = BTreeMap::from([
            ("41", List { owner: "ana", shared: false, songs: ids("p", 0..20) }),
            ("42", List { owner: "ana", shared: false, songs: ids("q", 0..4) }),
            ("51", List { owner: "ben", shared: false, songs: ids("r", 0..6) }),
        ]);
        let world = Arc::new(Mutex::new(World { lists, library: (0..100).collect(), ..World::default() }));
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
            .map(|(at, made)| bench::signed_in(&bench.sign_in(bench::with_code(&made.code, PASSWORD), at as u8 + 1))).collect();
        let service = Recommended::at(bench.root().join("data"));
        let rig = Rig { people: made.iter().map(|made| (made.number, made.email)).collect(), bench, world, signed, service, address };
        rig.install();
        rig
    }

    /// A login at Aurral for everybody, and the address the apps have.
    fn install(&self) {
        let (address, people, now) = (self.address.clone(), self.people.clone(), (self.bench.accounts.clock)());
        self.bench.runtime.block_on(self.bench.accounts.desk.ask(move |keeper| {
            for ((account, _), name) in people.into_iter().zip(NAMES) {
                let work = Work {
                    account, restore: keeper.restore(), count: 0, internal: address.clone(), username: name.into(),
                    cutoff: false, retain_user: false, failures: 0, due: 0, cutoff_since: None, last_problem: None,
                    kind: WorkKind::Create { candidate: Vec::new(), user_id: Some(account.to_string()) },
                };
                install(keeper, &work, &account.to_string(), "a made-up password", now).unwrap();
            }
            keeper.data().connection().execute("UPDATE meta SET music_public = 'https://music.example.test' WHERE one = 1", []).unwrap();
        })).unwrap();
    }

    fn world(&self) -> std::sync::MutexGuard<'_, World> { self.world.lock().unwrap() }

    fn dir(&self) -> PathBuf { self.bench.root().join("data") }

    /// Everything that was begun is done.
    fn quiet(&self) {
        let shared = self.service.0.clone().unwrap();
        self.bench.runtime.block_on(async {
            for _ in 0..1_500 {
                if Arc::strong_count(&shared) == 2 { return; }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("it goes on");
        });
    }

    /// The server is stopped and started again. What `meanwhile` does, it does in between.
    fn restart(&mut self, meanwhile: impl FnOnce(&std::path::Path)) {
        self.quiet();
        self.service = Recommended::disabled();
        meanwhile(&self.dir());
        self.service = Recommended::at(self.dir());
    }

    async fn call(&self, session: &SignedIn, playlist: &str, opening: bool) -> (u16, Vec<u8>) {
        let router = crate::accounts::recommended::router(Router::new(), self.bench.accounts.clone(), self.service.clone());
        let body = json!({"head": bench::head(session.restore), "playlist": playlist, "opening": opening}).to_string();
        let request = Request::post(recommended::PATH).header("authorization", session.session.authorization().as_str()).body(Body::from(body)).unwrap();
        let answer = router.oneshot(request).await.unwrap();
        (answer.status().as_u16(), axum::body::to_bytes(answer.into_body(), usize::MAX).await.unwrap().to_vec())
    }

    async fn answered(&self, session: &SignedIn, playlist: &str, opening: bool) -> Answer {
        let (status, body) = self.call(session, playlist, opening).await;
        assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
        wire::read::<Answer>(&body).unwrap()
    }

    /// The answer on opening the page, and how long the app waited for it.
    fn timed(&self, who: usize, playlist: &str) -> (Answer, Duration) {
        let began = Instant::now();
        let answer = self.bench.runtime.block_on(self.answered(&self.signed[who], playlist, true));
        let waited = began.elapsed();
        self.quiet();
        (answer, waited)
    }

    fn ask(&self, who: usize, playlist: &str, opening: bool) -> Answer {
        let answer = self.bench.runtime.block_on(self.answered(&self.signed[who], playlist, opening));
        self.quiet();
        answer
    }

    /// The songs on opening the page.
    fn open(&self, who: usize, playlist: &str) -> Vec<String> {
        match self.ask(who, playlist, true) { Answer::Songs(songs) => songs, other => panic!("{other:?}") }
    }

    /// Whose rows there are, and for which playlists.
    fn rows(&self) -> Vec<(u64, String)> {
        let file = self.dir().join(table::FILE);
        if !file.exists() { return Vec::new(); }
        let db = rusqlite::Connection::open(file).unwrap();
        let mut rows = db.prepare("SELECT account,playlist FROM sets ORDER BY account,playlist").unwrap();
        rows.query_map([], |row| Ok((row.get::<_, i64>(0)? as u64, row.get(1)?))).unwrap().collect::<Result<_, _>>().unwrap()
    }

    fn row(&self, who: usize, playlist: &str) -> (u64, String) { (self.people[who].0, playlist.to_owned()) }

    fn asked(&self, what: &str) -> usize { self.world().calls.iter().filter(|(_, call, _)| call == what).count() }

    fn put(&self, account: u64, playlist: &str, set: Set) {
        self.bench.runtime.block_on(self.service.0.as_ref().unwrap().put(&(account, playlist.to_owned()), &set, bench::START)).unwrap();
    }
}

/// The playlist's songs with the first `count` of them taken out and as many others put in.
fn changed(world: &mut World, playlist: &'static str, count: usize) {
    let songs = &mut world.lists.get_mut(playlist).unwrap().songs;
    songs.drain(..count);
    songs.extend(ids("new", 0..count));
}

#[test]
fn a_set_is_ten_songs_that_stay_for_a_week_whoever_restarts_and_on_every_device() {
    let mut rig = Rig::new("stays");
    let first = rig.open(ANA, "41");
    assert_eq!(first.len(), SHOWN);
    assert!(first.iter().all(|song| song.starts_with("song:recording:a")), "none of the playlist's own: {first:?}");
    assert_eq!(rig.asked("getSimilarSongs"), 3);
    let phone = bench::signed_in(&rig.bench.sign_in(bench::with_password("ana@example.test", PASSWORD), 9));
    for day in 1..7 {
        rig.bench.advance(DAY_MS);
        if day == 3 { rig.restart(|_| ()); }
        assert_eq!(rig.open(ANA, "41"), first, "day {day}");
        let there = rig.bench.runtime.block_on(rig.answered(&phone, "41", true));
        assert_eq!(there, Answer::Songs(first.clone()), "the phone, day {day}");
        rig.quiet();
    }
    assert_eq!(rig.asked("getSimilarSongs"), 3, "it was asked for songs once");
    assert_eq!(rig.rows(), [rig.row(ANA, "41")]);
    // A week old: a new one, but only for somebody who opens the page.
    rig.bench.advance(DAY_MS);
    assert_eq!(rig.ask(ANA, "41", false), Answer::Songs(first.clone()));
    let second = rig.open(ANA, "41");
    assert_ne!(second, first);
    assert_eq!(rig.open(ANA, "41"), second);
}

#[test]
fn a_third_of_the_playlist_brings_a_new_set_and_less_only_fills_the_gap() {
    let rig = Rig::new("third");
    let first = rig.open(ANA, "41");
    // Two recommended songs are put in the playlist, another leaves the library.
    rig.world().lists.get_mut("41").unwrap().songs.extend([first[2].clone(), first[5].clone()]);
    let gone: usize = first[7].trim_start_matches("song:recording:a").parse().unwrap();
    rig.world().library.remove(&gone);
    let now = match rig.ask(ANA, "41", false) { Answer::Songs(songs) => songs, other => panic!("{other:?}") };
    assert_eq!(now.len(), SHOWN);
    for (at, (new, old)) in now.iter().zip(&first).enumerate() {
        if [2, 5, 7].contains(&at) { assert!(!first.contains(new), "{at}"); } else { assert_eq!(new, old, "{at}"); }
    }
    assert_eq!(rig.open(ANA, "41"), now, "and so it stays");
    assert_eq!(rig.asked("getSimilarSongs"), 3, "the spare ones were enough");
    // Eight more are others than there were: over a third.
    changed(&mut rig.world(), "41", 8);
    assert_eq!(rig.ask(ANA, "41", false), Answer::Songs(now.clone()), "not while the page stays open");
    let other = rig.open(ANA, "41");
    assert_ne!(other, now);
    assert_eq!(rig.asked("getSimilarSongs"), 6);
    // Emptied, it has none, and nothing is kept for it.
    rig.world().lists.get_mut("41").unwrap().songs.clear();
    assert_eq!(rig.ask(ANA, "41", true), Answer::None(Why::Nothing));
    assert!(rig.rows().is_empty());
}

#[test]
fn when_the_spare_ones_run_out_more_are_asked_for_and_the_rest_stays() {
    let rig = Rig::new("spare");
    let first = rig.open(ANA, "41");
    // All but the first three of the set, and all its spare ones, leave the library.
    let set = rig.bench.runtime.block_on(rig.service.0.as_ref().unwrap().get(&rig.row(ANA, "41"))).unwrap().unwrap();
    for song in set.songs[3..].iter().chain(&set.spare) {
        rig.world().library.remove(&song.trim_start_matches("song:recording:a").parse::<usize>().unwrap());
    }
    let now = rig.open(ANA, "41");
    assert_eq!((now.len(), &now[..3]), (SHOWN, &first[..3]));
    assert!(now[3..].iter().all(|song| !set.songs.contains(song) && !set.spare.contains(song)));
    let after = rig.bench.runtime.block_on(rig.service.0.as_ref().unwrap().get(&rig.row(ANA, "41"))).unwrap().unwrap();
    assert_eq!((after.spare.len(), after.made_ms), (30, set.made_ms), "what is kept is no more than for a new one");
}

#[test]
fn a_set_that_is_short_because_aurral_did_not_answer_is_shown_and_not_kept() {
    let rig = Rig::new("short");
    let first = rig.open(ANA, "41");
    let kept = || rig.bench.runtime.block_on(rig.service.0.as_ref().unwrap().get(&rig.row(ANA, "41"))).unwrap().unwrap();
    let set = kept();
    let lose = |songs: &[String]| {
        for song in songs { rig.world().library.remove(&song.trim_start_matches("song:recording:a").parse::<usize>().unwrap()); }
    };
    lose(&set.songs[3..]);
    lose(&set.spare);
    rig.world().silent = Some("getSimilarSongs");
    for _ in 0..2 {
        assert_eq!(rig.open(ANA, "41"), first[..3]);
        assert_eq!(kept(), set);
    }
    // With none left at all there is none for now, which is not that nothing suits the playlist.
    lose(&set.songs[..3]);
    assert_eq!(rig.ask(ANA, "41", true), Answer::None(Why::Later));
    assert_eq!(kept(), set);
    rig.world().library.extend(set.songs[..3].iter().map(|song| song.trim_start_matches("song:recording:a").parse::<usize>().unwrap()));
    rig.world().silent = None;
    let now = rig.open(ANA, "41");
    assert_eq!((now.len(), &now[..3]), (SHOWN, &first[..3]), "filled up as soon as it answers");
    assert_eq!(kept().songs, now);
}

#[test]
fn another_persons_playlist_is_refused_and_nothing_is_kept_of_it() {
    let rig = Rig::new("others");
    let hers = rig.open(ANA, "41");
    let kept = rig.rows();
    // Aurral says no to Ben. To an admin it says yes, and to anybody once she shares it.
    for shared in [false, true] {
        rig.world().lists.get_mut("41").unwrap().shared = shared;
        for who in [0, BEN] {
            let before = rig.asked("getSimilarSongs");
            assert_eq!(rig.ask(who, "41", true), Answer::None(Why::NotYours), "{who}, shared: {shared}");
            assert_eq!(rig.asked("getSimilarSongs"), before);
        }
    }
    // None by that id is the same answer. One Aurral fills by itself is not even asked about.
    assert_eq!(rig.ask(BEN, "77", true), Answer::None(Why::NotYours));
    let calls = rig.world().calls.len();
    assert_eq!(rig.ask(BEN, "flow:1", true), Answer::None(Why::NotYours));
    assert_eq!(rig.world().calls.len(), calls);
    assert_eq!(rig.rows(), kept);
    assert_eq!(rig.open(ANA, "41"), hers);
    let world = rig.world();
    assert!(world.calls.iter().all(|(who, what, _)| what != "getSimilarSongs" || who == "ana"), "each is asked for as themselves");
}

#[test]
fn only_an_app_with_a_music_login_is_answered() {
    let rig = Rig::new("door");
    let page = bench::signed_in(&rig.bench.sign_in_at_the_page(bench::with_password("operator@example.test", PASSWORD), 9));
    let send = |session: Option<&SignedIn>, browser: bool, body: Value| {
        let router = crate::accounts::recommended::router(Router::new(), rig.bench.accounts.clone(), rig.service.clone());
        let mut request = Request::post(recommended::PATH);
        if let Some(who) = session { request = request.header("authorization", who.session.authorization().as_str()); }
        if browser { request = request.header("origin", "https://nexus.example.test"); }
        rig.bench.runtime.block_on(router.oneshot(request.body(Body::from(body.to_string())).unwrap())).unwrap().status().as_u16()
    };
    let head = || bench::head(rig.signed[ANA].restore);
    let body = || json!({"head": head(), "playlist": "41", "opening": true});
    let ana = Some(&rig.signed[ANA]);
    assert_eq!(send(None, false, body()), 401);
    assert_eq!(send(ana, true, body()), 400);
    assert!((400..500).contains(&send(Some(&page), false, body())));
    for wrong in [json!({"head": head(), "playlist": "", "opening": true}), json!({"head": head(), "playlist": "41"})] {
        assert_eq!(send(ana, false, wrong), 400);
    }
    let ben = rig.people[BEN].0 as i64;
    rig.bench.runtime.block_on(rig.bench.accounts.desk.ask(move |keeper| {
        keeper.data().connection().execute("DELETE FROM music_logins WHERE account = ?1", [ben]).unwrap();
    })).unwrap();
    assert_eq!(send(Some(&rig.signed[BEN]), false, body()), 403);
    assert!(rig.world().calls.is_empty());
    assert!(rig.rows().is_empty());
    assert_eq!(send(ana, false, body()), 200);
}

#[test]
fn with_aurral_away_or_slow_the_last_set_is_given_or_none_yet() {
    let rig = Rig::new("away");
    rig.world().away = true;
    assert_eq!(rig.ask(ANA, "41", true), Answer::None(Why::Later));
    assert!(rig.rows().is_empty());
    rig.world().away = false;
    let first = rig.open(ANA, "41");
    // Even one a week old: it is better than none.
    rig.bench.advance(8 * DAY_MS);
    rig.world().away = true;
    assert_eq!(rig.open(ANA, "41"), first);
    rig.world().away = false;
    rig.world().slow = Duration::from_secs(60);
    for (playlist, last) in [("41", Answer::Songs(first.clone())), ("42", Answer::None(Why::Later))] {
        let (answer, waited) = rig.timed(ANA, playlist);
        assert_eq!(answer, last);
        assert!(waited < ANSWER_WITHIN + Duration::from_millis(1_400), "{playlist}: {waited:?}");
    }
    rig.world().slow = Duration::ZERO;
    assert_ne!(rig.open(ANA, "41"), first, "the new one that was due");
}

/// Aurral takes about 2.5 seconds to list 10,000 songs, a little more or a little less.
#[test]
fn a_long_playlist_that_aurral_takes_three_seconds_to_list_gets_its_ten() {
    let rig = Rig::new("long-list");
    rig.world().slow_at = Some(("getPlaylist", Duration::from_secs(3)));
    let (answer, waited) = rig.timed(ANA, "41");
    assert!(matches!(&answer, Answer::Songs(songs) if songs.len() == SHOWN), "{answer:?} after {waited:?}");
    assert!((Duration::from_secs(3)..ANSWER_WITHIN).contains(&waited), "{waited:?}");
}

#[test]
fn a_playlist_has_five_seconds_to_be_listed_and_any_other_question_as_long_as_before() {
    let rig = Rig::new("limits");
    let first = rig.open(ANA, "41");
    rig.world().slow_at = Some(("getPlaylist", Duration::from_secs(60)));
    let (answer, waited) = rig.timed(ANA, "41");
    assert_eq!(answer, Answer::Songs(first.clone()), "the last set");
    assert!((Duration::from_secs(5)..ANSWER_WITHIN).contains(&waited), "{waited:?}");
    // Whether the library still has the ten: ten questions at once.
    rig.world().slow_at = Some(("getSong", Duration::from_secs(60)));
    let (answer, waited) = rig.timed(ANA, "41");
    assert_eq!(answer, Answer::Songs(first));
    assert!((Duration::from_millis(2_500)..Duration::from_millis(4_500)).contains(&waited), "{waited:?}");
}

/// The bound holds whatever it is that takes long: here all places are taken.
#[test]
fn an_app_waits_eight_seconds_at_the_longest() {
    let rig = Rig::new("bound");
    let first = rig.open(ANA, "41");
    let shared = rig.service.0.clone().unwrap();
    let taken = rig.bench.runtime.block_on(shared.places.acquire_many(AT_ONCE as u32)).unwrap();
    let began = Instant::now();
    let (had, none) = rig.bench.runtime.block_on(async {
        tokio::join!(rig.answered(&rig.signed[ANA], "41", true), rig.answered(&rig.signed[ANA], "42", true))
    });
    let waited = began.elapsed();
    drop(taken);
    assert_eq!((had, none), (Answer::Songs(first), Answer::None(Why::Later)));
    assert!((ANSWER_WITHIN..ANSWER_WITHIN + Duration::from_millis(1_400)).contains(&waited), "{waited:?}");
}

#[test]
fn a_sign_in_that_was_refused_is_not_tried_again_for_a_while() {
    let rig = Rig::new("refused");
    let first = rig.open(ANA, "41");
    rig.world().refuse = Some("ana");
    let before = rig.world().calls.len();
    for _ in 0..3 { assert_eq!(rig.open(ANA, "41"), first); }
    assert_eq!(rig.world().calls.len(), before + 1);
    assert_eq!(rig.open(BEN, "51").len(), SHOWN, "another's is");
    rig.world().refuse = None;
    rig.bench.advance(TURNED_AWAY_MS);
    let before = rig.world().calls.len();
    assert_eq!(rig.open(ANA, "41"), first);
    assert!(rig.world().calls.len() > before);
}

#[test]
fn two_devices_at_the_same_moment_get_the_same_ten() {
    let rig = Rig::new("moment");
    let phone = bench::signed_in(&rig.bench.sign_in(bench::with_password("ana@example.test", PASSWORD), 9));
    rig.world().slow = Duration::from_millis(100);
    let (pc, phone) = rig.bench.runtime.block_on(async {
        tokio::join!(rig.answered(&rig.signed[ANA], "41", true), rig.answered(&phone, "41", true))
    });
    assert!(matches!(&pc, Answer::Songs(songs) if songs.len() == SHOWN));
    assert_eq!(pc, phone);
    rig.quiet();
    assert_eq!(rig.asked("getSimilarSongs"), 3);
}

#[test]
fn a_deleted_playlists_row_goes_when_it_is_asked_for_or_its_owner_next_asks() {
    let mut rig = Rig::new("deleted");
    rig.open(ANA, "41");
    rig.open(ANA, "42");
    rig.open(BEN, "51");
    assert_eq!(rig.rows(), [rig.row(ANA, "41"), rig.row(ANA, "42"), rig.row(BEN, "51")]);
    rig.world().lists.remove("41");
    assert_eq!(rig.ask(ANA, "41", true), Answer::None(Why::NotYours));
    assert_eq!(rig.rows(), [rig.row(ANA, "42"), rig.row(BEN, "51")]);
    // 42 is deleted too, and she opens another: within the day nothing is gone through again,
    // and after it the row goes.
    rig.world().lists.remove("42");
    rig.world().lists.insert("43", List { owner: "ana", shared: false, songs: ids("s", 0..5) });
    rig.open(ANA, "43");
    assert!(rig.rows().contains(&rig.row(ANA, "42")));
    rig.bench.advance(DAY_MS);
    rig.open(ANA, "43");
    assert_eq!(rig.rows(), [rig.row(ANA, "43"), rig.row(BEN, "51")]);
    // The same the first time after a start, and never while Aurral does not say.
    rig.world().lists.remove("43");
    rig.restart(|_| ());
    rig.world().away = true;
    rig.ask(ANA, "44", true);
    assert!(rig.rows().contains(&rig.row(ANA, "43")));
    rig.world().away = false;
    rig.ask(ANA, "44", true);
    assert_eq!(rig.rows(), [rig.row(BEN, "51")]);
}

#[test]
fn a_deleted_accounts_rows_go_at_the_next_round_and_one_is_made_at_the_start() {
    let rig = Rig::new("account");
    rig.open(ANA, "41");
    rig.open(BEN, "51");
    let ben = rig.people[BEN].0 as i64;
    rig.bench.runtime.block_on(rig.bench.accounts.desk.ask(move |keeper| {
        keeper.data().connection().execute("DELETE FROM accounts WHERE number = ?1", [ben]).unwrap();
    })).unwrap();
    let shared = rig.service.0.clone().unwrap();
    rig.bench.runtime.block_on(shared.sweep(&rig.bench.accounts));
    drop(shared);
    assert_eq!(rig.rows(), [rig.row(ANA, "41")]);
    // One of somebody who went while the server was stopped, or before the data was put back.
    rig.put(99, "61", Set { songs: ids("a", 0..10), made_ms: bench::START, ..Set::default() });
    assert_eq!(rig.rows().len(), 2);
    let started = rig.bench.runtime.block_on(async { Recommended::start(&rig.bench.accounts, rig.dir()) });
    assert!(started.configured());
    for _ in 0..500 {
        if rig.rows().len() == 1 { break; }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(rig.rows(), [rig.row(ANA, "41")]);
}

#[test]
fn without_the_file_or_with_a_damaged_one_every_playlist_has_no_set_yet() {
    let mut rig = Rig::new("damaged");
    let companions = |dir: &std::path::Path| ["", "-wal", "-shm"].map(|end| dir.join(format!("{}{end}", table::FILE)));
    rig.open(ANA, "41");
    for damage in ["gone", "empty", "not a database", "cut off"] {
        let whole = |dir: &std::path::Path| rusqlite::Connection::open(dir.join(table::FILE)).unwrap()
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(())).unwrap();
        rig.restart(|dir| {
            whole(dir);
            let [file, wal, shm] = companions(dir);
            for file in [wal, shm] { let _ = std::fs::remove_file(file); }
            match damage {
                "gone" => std::fs::remove_file(&file).unwrap(),
                "empty" => std::fs::write(&file, b"").unwrap(),
                "not a database" => std::fs::write(&file, [7; 9_000]).unwrap(),
                _ => std::fs::File::options().write(true).open(&file).unwrap().set_len(5_000).unwrap(),
            }
        });
        // Aurral is away: nothing is made up for it, and the server goes on.
        rig.world().away = true;
        assert_eq!(rig.ask(ANA, "41", true), Answer::None(Why::Later), "{damage}");
        rig.world().away = false;
        let made = rig.open(ANA, "41");
        assert_eq!((made.len(), rig.open(ANA, "41")), (SHOWN, made.clone()), "{damage}");
        assert_eq!(rig.rows(), [rig.row(ANA, "41")], "{damage}");
        // A damaged one is not kept beside it: nothing would ever clear the rows in that.
        let others: Vec<String> = std::fs::read_dir(rig.dir()).unwrap().map(|file| file.unwrap().file_name().into_string().unwrap())
            .filter(|name| name.starts_with("recommended") && ![table::FILE, "recommended.db-wal", "recommended.db-shm"].contains(&name.as_str())).collect();
        assert!(others.is_empty(), "{damage}: {others:?}");
    }
}

/// The file is not in the nightly copies: after one is put back it is the newer of the two.
#[test]
fn after_an_older_copy_of_the_data_is_put_back_each_set_is_held_against_what_is_there() {
    let mut rig = Rig::new("put-back");
    let copy = crate::store::copies::nightly(&rig.dir(), bench::START + 1_000).unwrap();
    let kept = rig.open(ANA, "41");
    let other = rig.open(ANA, "42");
    rig.world().lists.insert("43", List { owner: "ana", shared: false, songs: ids("s", 0..5) });
    rig.open(ANA, "43");
    let bens = rig.open(BEN, "51");
    // Somebody the copy does not have yet.
    rig.put(99, "61", Set { songs: ids("a", 0..10), made_ms: bench::START, ..Set::default() });

    rig.quiet();
    rig.service = Recommended::disabled();
    // Aurral's playlists are other than they were: one a little, one by more than a third, one
    // is not there.
    {
        let mut world = rig.world();
        changed(&mut world, "41", 2);
        changed(&mut world, "42", 3);
        world.lists.remove("43");
    }
    rig.bench.put_back_and_reopen(&copy.path, bench::START + 60_000);
    rig.bench.read_anew();
    // A session from before is told so, as after any put-back: the app asks for a new sign-in.
    let (status, said) = rig.bench.runtime.block_on(rig.call(&rig.signed[ANA], "41", true));
    assert_eq!((status, String::from_utf8_lossy(&said).contains("data_put_back")), (401, true));
    // (The logins at Aurral are renewed after it.)
    rig.install();
    rig.signed = rig.people.iter().zip(1..).map(|(&(_, email), device)| bench::signed_in(&rig.bench.sign_in(bench::with_password(email, PASSWORD), device))).collect();
    rig.service = Recommended::at(rig.dir());
    let shared = rig.service.0.clone().unwrap();
    rig.bench.runtime.block_on(shared.sweep(&rig.bench.accounts));
    drop(shared);
    assert!(!rig.rows().iter().any(|(account, _)| *account == 99), "no such account");
    assert_eq!(rig.open(ANA, "41"), kept, "changed little: it stays");
    assert_eq!(rig.rows(), [rig.row(ANA, "41"), rig.row(ANA, "42"), rig.row(BEN, "51")], "no such playlist as 43");
    assert_ne!(rig.open(ANA, "42"), other, "a third changed");
    assert_eq!(rig.open(BEN, "51"), bens);
    rig.bench.advance(7 * DAY_MS);
    assert_ne!(rig.open(BEN, "51"), bens, "a week old");
}
