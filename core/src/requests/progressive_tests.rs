use super::*;
use crate::http::{Failure, Http, Request, Response};
use std::sync::{Arc, atomic::{AtomicBool, Ordering}, mpsc::{self, Receiver, Sender}};
use std::time::Duration;

const WAIT: Duration = Duration::from_secs(5);
const ARTIST: &str = r#"[{"artistName":"Copper Kites","foreignArtistId":"ck","overview":"a duo"}]"#;
const ALBUM: &str = r#"[{"title":"Marble","foreignAlbumId":"m","albumType":"Album","artist":{"artistName":"Copper Kites","foreignArtistId":"ck"}}]"#;
const RELEASES: &str = r#"{"release-groups":[{"id":"r","title":"Rain","primary-type":"Album","first-release-date":"2021"},{"id":"m","title":"Marble","primary-type":"Album","first-release-date":"2020"}]}"#;
const SONG: &str = r#"{"recordings":[{"id":"one","title":"Low Tide","score":100,"artist-credit":[{"name":"Copper Kites","artist":{"id":"ck","name":"Copper Kites"}}],"releases":[{"status":"Official","date":"2021","release-group":{"id":"r","title":"Rain","primary-type":"Album"}}]}]}"#;

struct Held(Sender<(String, Sender<&'static str>)>);

impl Held {
    fn wait(&self, name: &str) -> &'static str {
        let (reply, read) = mpsc::channel();
        self.0.send((name.into(), reply)).unwrap();
        read.recv_timeout(WAIT).expect("the test did not release this call")
    }
}

impl Http for Held {
    fn send(&self, request: &Request) -> Result<Response, Failure> {
        let path = request.url.split('?').next().unwrap();
        let body = self.wait(path);
        Ok(Response::new(200, vec![], move || Ok(body.into())))
    }
}

struct Run {
    calls: Receiver<(String, Sender<&'static str>)>,
    stages: Receiver<SearchUpdate>,
    wanted: Arc<AtomicBool>,
    watch_coordinator: Arc<AtomicBool>,
    coordinator_checks: Receiver<()>,
    worker: std::thread::JoinHandle<Result<SearchUpdate, Stopped>>,
}

impl Run {
    fn new(query: &'static str) -> Self {
        let (send, calls) = mpsc::channel();
        let (publish, stages) = mpsc::channel();
        let wanted = Arc::new(AtomicBool::new(true));
        let watch_coordinator = Arc::new(AtomicBool::new(false));
        let (checked, coordinator_checks) = mpsc::channel();
        let live = wanted.clone();
        let watch = watch_coordinator.clone();
        let worker = std::thread::spawn(move || {
            let coordinator = std::thread::current().id();
            let http = Arc::new(Held(send));
            let lidarr = crate::lidarr::Lidarr::new("http://lidarr.test", "fixture", None, http.clone());
            let listenbrainz = ListenBrainz::new(http.clone());
            let musicbrainz = MusicBrainz::new(http.clone(), listenbrainz.clone());
            let history = || (http.wait("history") == "ok").then(|| vec![Asked { album: "m".into(), ..Default::default() }]);
            search_progressive(
                Services { lidarr: &lidarr, musicbrainz: &musicbrainz, listenbrainz: &listenbrainz },
                &tests::current, &Offers::new(), &|| true, &history,
                Arc::new(move || {
                    if std::thread::current().id() == coordinator && watch.load(Ordering::Acquire) {
                        let _ = checked.send(());
                    }
                    live.load(Ordering::Acquire)
                }),
                query,
                &mut |stage| publish.send(stage).unwrap(),
            )
        });
        Self { calls, stages, wanted, watch_coordinator, coordinator_checks, worker }
    }

    // None of the calls in a group may wait for another.
    fn group<const N: usize>(&self, names: [&str; N]) -> [Sender<&'static str>; N] {
        let mut calls: Vec<_> = (0..N).map(|_| self.calls.recv_timeout(WAIT).expect("missing concurrent call")).collect();
        names.map(|name| {
            let i = calls.iter().position(|(path, _)| path.ends_with(name)).unwrap_or_else(|| panic!("missing {name}"));
            calls.swap_remove(i).1
        })
    }

    /// Release one call and wait until the coordinator thread pulls its event from
    /// the channel (calling `wanted()` on the coordinator loop). Only call while
    /// every other worker call is still held so no other event can arrive first.
    fn release_and_wait_coordinator(&self, call: Sender<&'static str>, body: &'static str) {
        self.watch_coordinator.store(true, Ordering::Release);
        call.send(body).unwrap();
        self.coordinator_checks.recv_timeout(WAIT).expect("coordinator did not take the event");
        self.watch_coordinator.store(false, Ordering::Release);
    }

    fn stage(&self) -> SearchUpdate {
        self.stages.recv_timeout(WAIT).expect("answer was held back")
    }

    fn finish(self) -> Result<SearchUpdate, Stopped> {
        let result = self.worker.join().unwrap();
        assert_eq!(self.calls.try_recv().ok().map(|(path, _)| path), None, "extra call");
        assert_eq!(self.stages.try_recv().ok(), None, "unexpected snapshot");
        result
    }
}

#[test]
fn progressive_artist_album_first_and_history_last() {
    let run = Run::new("Copper Kites");
    let [artists, albums, history] = run.group(["artist/lookup", "album/lookup", "history"]);
    albums.send(ALBUM).unwrap();
    let first = run.stage();
    assert_eq!(first.outside.albums[0].album, "m");
    assert!(first.outside.artists.is_empty() && !first.marks_ready);
    artists.send(ARTIST).unwrap();
    let second = run.stage();
    assert_eq!(second.outside.artists[0].id, "ck");
    assert_eq!(second.outside.albums, first.outside.albums);
    let [counts] = run.group(["popularity/artist"]);
    counts.send(r#"[{"artist_mbid":"ck","total_listen_count":8000000}]"#).unwrap();
    let [releases, top] = run.group(["release-group", "top-recordings-for-artist/ck"]);
    releases.send(RELEASES).unwrap();
    let third = run.stage();
    assert_eq!(third.outside.albums.iter().map(|a| a.album.as_str()).collect::<Vec<_>>(), ["m", "r"]);
    assert!(third.outside.songs.is_empty());
    top.send(r#"[{"recording_name":"River","release_name":"Marble","total_listen_count":1600}]"#).unwrap();
    let fourth = run.stage();
    assert_eq!(fourth.outside.songs[0].0.title, "River");
    assert!(!fourth.marks_ready && !fourth.outside.albums[0].requested && !fourth.outside.songs[0].1);
    history.send("ok").unwrap();
    let done = run.finish().unwrap();
    assert!(done.marks_ready && done.outside.albums[0].requested && done.outside.songs[0].1);
    assert_eq!(done.outside.artists, second.outside.artists);
    assert_eq!(done.outside.albums[1], third.outside.albums[1]);
    assert_eq!(done.outside.songs[0].0, fourth.outside.songs[0].0);
}

#[test]
fn progressive_artist_first_and_a_stop_during_recording_search() {
    let run = Run::new("Copper Kites");
    let [artists, albums, history] = run.group(["artist/lookup", "album/lookup", "history"]);
    artists.send(ARTIST).unwrap();
    let first = run.stage();
    assert_eq!(first.outside.artists[0].id, "ck");
    assert!(first.outside.albums.is_empty());
    history.send("ok").unwrap();
    assert!(run.stage().marks_ready);
    albums.send(ALBUM).unwrap();
    let next = run.stage();
    assert!(next.outside.albums[0].requested);
    let [counts] = run.group(["popularity/artist"]);
    counts.send("[]").unwrap();
    let [songs] = run.group(["recording"]);
    run.wanted.store(false, Ordering::Release);
    songs.send(SONG).unwrap();
    assert_eq!(run.finish(), Err(Stopped));
}

#[test]
fn progressive_song_is_visible_before_listens_and_a_missing_history_never_enables_requests() {
    let run = Run::new("Low Tide");
    let [artists, albums, history] = run.group(["artist/lookup", "album/lookup", "history"]);
    // Force the failed history event into the coordinator before any data reply can race it.
    run.release_and_wait_coordinator(history, "failed");
    artists.send("[]").unwrap();
    albums.send(ALBUM).unwrap();
    let first = run.stage();
    assert_eq!(first.outside.albums[0].album, "m");
    assert!(!first.marks_ready && !first.outside.failed);
    assert_eq!(first.outside.note, "Looking for more matches…");
    let [songs] = run.group(["recording"]);
    songs.send(SONG).unwrap();
    let early = run.stage();
    assert_eq!(early.outside.songs[0].0.title, "Low Tide");
    assert!(!early.marks_ready && !early.outside.failed);
    assert_eq!(early.outside.note, "Looking for more matches…");
    let [plays] = run.group(["popularity/recording"]);
    plays.send("[]").unwrap();
    let listed = run.stage();
    assert_eq!(listed.outside.albums.iter().map(|a| a.album.as_str()).collect::<Vec<_>>(), ["m", "r"]);
    assert_eq!(listed.outside.artists[0].id, "ck");
    assert!(!listed.marks_ready && listed.outside.failed);
    assert_eq!(listed.outside.note, "Couldn't check your previous requests. Try again to enable requesting.");
    let [picture] = run.group(["artist/lookup"]);
    picture.send(ARTIST).unwrap();
    let done = run.finish().unwrap();
    assert!(!done.marks_ready && done.outside.failed);
    assert_eq!(done.outside.note, listed.outside.note);
    assert_eq!(done.outside.songs, early.outside.songs);
    assert_eq!(done.outside.albums, listed.outside.albums);
    assert_eq!(done.outside.artists[0].id, "ck");
}

#[test]
fn progressive_history_failing_after_list_updates_the_note_without_enabling_requests() {
    let run = Run::new("Low Tide");
    let [artists, albums, history] = run.group(["artist/lookup", "album/lookup", "history"]);
    artists.send("[]").unwrap();
    albums.send(ALBUM).unwrap();
    let first = run.stage();
    assert_eq!(first.outside.albums[0].album, "m");
    assert!(!first.marks_ready && !first.outside.failed);
    assert_eq!(first.outside.note, "Looking for more matches…");
    let [songs] = run.group(["recording"]);
    songs.send(SONG).unwrap();
    let early = run.stage();
    assert_eq!(early.outside.songs[0].0.title, "Low Tide");
    assert!(!early.marks_ready && !early.outside.failed);
    let [plays] = run.group(["popularity/recording"]);
    plays.send("[]").unwrap();
    let listed = run.stage();
    assert_eq!(listed.outside.albums.iter().map(|a| a.album.as_str()).collect::<Vec<_>>(), ["m", "r"]);
    assert_eq!(listed.outside.artists[0].id, "ck");
    assert!(!listed.marks_ready && !listed.outside.failed);
    assert_eq!(listed.outside.note, "Checking previous requests…");
    // Hold the artist picture so the failed history update lands strictly between listed and done.
    let [picture] = run.group(["artist/lookup"]);
    history.send("failed").unwrap();
    let failed_history = run.stage();
    assert!(!failed_history.marks_ready && failed_history.outside.failed);
    assert_eq!(failed_history.outside.note, "Couldn't check your previous requests. Try again to enable requesting.");
    assert_eq!(failed_history.outside.songs, early.outside.songs);
    assert_eq!(failed_history.outside.albums, listed.outside.albums);
    assert_eq!(failed_history.outside.artists[0].id, "ck");
    picture.send(ARTIST).unwrap();
    let done = run.finish().unwrap();
    assert!(!done.marks_ready && done.outside.failed);
    assert_eq!(done.outside.note, failed_history.outside.note);
    assert_eq!(done.outside.songs, early.outside.songs);
    assert_eq!(done.outside.albums, listed.outside.albums);
    assert_eq!(done.outside.artists[0].id, "ck");
}

#[test]
fn progressive_top_miss_waits_for_releases_before_the_single_fallback() {
    let run = Run::new("Copper Kites");
    let [artists, albums, history] = run.group(["artist/lookup", "album/lookup", "history"]);
    artists.send(ARTIST).unwrap();
    assert!(!run.stage().marks_ready);
    history.send("ok").unwrap();
    assert!(run.stage().marks_ready);
    albums.send("[]").unwrap();
    let [counts] = run.group(["popularity/artist"]);
    counts.send(r#"[{"artist_mbid":"ck","total_listen_count":8000000}]"#).unwrap();
    let [releases, top] = run.group(["release-group", "top-recordings-for-artist/ck"]);
    top.send("[]").unwrap();
    releases.send(RELEASES).unwrap();
    let albums = run.stage();
    assert_eq!(albums.outside.albums.len(), 2);
    let [fallback] = run.group(["popularity/release-group"]);
    fallback.send("[]").unwrap();
    let done = run.finish().unwrap();
    assert_eq!(done.outside.albums, albums.outside.albums);
    assert!(done.outside.songs.is_empty() && !done.outside.failed);
}

#[test]
fn progressive_refused_words_do_not_even_start_history() {
    let done = Run::new("lidarr:not-an-id").finish().unwrap();
    assert_eq!(done.outside.note, crate::nexus::requests::SEARCH_WORDS_REFUSED);
    assert!(!done.marks_ready);
}

#[test]
fn progressive_final_instruction_does_not_wait_for_an_artist_picture() {
    let run = Run::new("Low Tide");
    let [artists, albums, history] = run.group(["artist/lookup", "album/lookup", "history"]);
    artists.send("[]").unwrap();
    albums.send(ALBUM).unwrap();
    assert!(!run.stage().marks_ready);
    history.send("ok").unwrap();
    assert!(run.stage().marks_ready);
    let [songs] = run.group(["recording"]);
    songs.send(SONG).unwrap();
    assert_eq!(run.stage().outside.songs[0].0.title, "Low Tide");
    let [plays] = run.group(["popularity/recording"]);
    plays.send("[]").unwrap();
    let listed = run.stage();
    let [picture] = run.group(["artist/lookup"]);
    picture.send(ARTIST).unwrap();
    let done = run.finish().unwrap();
    assert_eq!(listed.outside.note, done.outside.note);
    assert!(listed.outside.note.starts_with("Request any"));
}

#[test]
fn progressive_empty_search_keeps_the_lookup_outcome_when_history_fails() {
    for (body, expected, failed) in [
        (r#"{"recordings":[]}"#, "Nothing else was found beyond your library.", false),
        ("invalid", COULD_NOT_LOOK, true),
    ] {
        let run = Run::new("Low Tide");
        let [artists, albums, history] = run.group(["artist/lookup", "album/lookup", "history"]);
        artists.send("[]").unwrap();
        albums.send("[]").unwrap();
        history.send("failed").unwrap();
        let [songs] = run.group(["recording"]);
        songs.send(body).unwrap();
        let done = run.finish().unwrap();
        assert!(!done.marks_ready);
        assert_eq!(done.outside.note, expected);
        assert_eq!(done.outside.failed, failed);
    }
}
