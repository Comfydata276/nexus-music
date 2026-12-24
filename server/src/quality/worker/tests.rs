use std::{collections::BTreeMap, sync::Mutex};

use nexus_core::{library::NEVER_SINCE_MS, nexus::quality::Quality};
use serde_json::{Value, json};
use tokio::time::Instant;

use super::*;
use crate::quality::{facts::quality, header::tests::lossless_m4a, table::tests::Rig};

/// Aurral, with these songs, the newest first.
#[derive(Default)]
struct World {
    songs: Vec<Value>,
    /// The files that can be asked for, by the id that asks for them.
    files: BTreeMap<String, Vec<u8>>,
    changed_ms: u64,
    /// Aurral can't be reached for these files.
    away: Vec<String>,
    /// When to come back, as it is said for those.
    busy: Option<&'static str>,
    /// Pages of more than these songs are too large.
    most: u64,
    /// What was asked for of the list, and of files.
    pages: Vec<(u64, u64)>,
    pieces: Vec<String>,
}

fn flac(name: &str) -> Value { flac_of(name, 44_100, 1) }

fn flac_of(name: &str, hz: u32, time: u64) -> Value {
    json!({"identityKey": format!("recording:{name}"), "files": [{"albumId": 7, "size": 1000, "mtimeMs": time, "format": "flac", "available": true,
        "quality": {"format": "FLAC", "bitrate": 1, "sampleRate": hz, "bitsPerSample": 16}}]})
}

/// As Aurral reads one: what it says of the rate is wrong.
fn m4a(name: &str, size: usize) -> Value {
    json!({"identityKey": format!("recording:{name}"), "files": [{"albumId": 7, "size": size, "mtimeMs": 1, "format": "m4a", "available": true,
        "quality": {"format": "ALAC", "bitrate": 1, "sampleRate": 48000, "bitsPerSample": 24}}]})
}

fn file_id(name: &str) -> String { format!("album-song:7:recording:{name}") }

impl World {
    fn answer(&mut self, path: &str, extra: &str) -> crate::music::Detailed {
        let subsonic = |value: Value| Some((200, Some(json!({"subsonic-response": value}).to_string().into_bytes()), None));
        match path {
            "/rest/getUser" => subsonic(json!({"status": "ok", "user": {"username": "reader", "adminRole": false}})),
            "/rest/getScanStatus" => subsonic(json!({"status": "ok", "scanStatus": {"scanning": false, "count": self.songs.len()}})),
            "/rest/getIndexes" => {
                assert_eq!(extra, format!("&ifModifiedSince={NEVER_SINCE_MS}"));
                subsonic(json!({"status": "ok", "indexes": {"lastModified": self.changed_ms}}))
            }
            "/rest/stream" => {
                let (id, range) = extra.split_once(' ').unwrap();
                self.pieces.push(id.to_owned());
                if self.away.iter().any(|away| away == id) { return Some((429, None, self.busy.map(str::to_owned))); }
                let Some(file) = self.files.get(id) else { return Some((404, None, None)); };
                let (from, last) = range.split_once('-').map(|(from, last)| (from.parse::<usize>().unwrap(), last.parse::<usize>().unwrap())).unwrap();
                if from >= file.len() { return Some((416, None, None)); }
                let last = last.min(file.len() - 1);
                Some((206, Some(file[from..=last].to_vec()), Some(format!("bytes {from}-{last}/{}", file.len()))))
            }
            _ => {
                let of = |name: &str| path.split(['?', '&']).find_map(|part| part.strip_prefix(name)).unwrap().parse::<u64>().unwrap();
                assert!(path.starts_with("/api/library?kind=tracks&"));
                let (size, page) = (of("pageSize="), of("page="));
                self.pages.push((size, page));
                if size > self.most { return Some((200, None, None)); }
                let from = ((page - 1) * size) as usize;
                let songs: Vec<_> = self.songs.iter().skip(from).take(size as usize).collect();
                Some((200, Some(json!({"tracks": songs, "hasMore": from + songs.len() < self.songs.len()}).to_string().into_bytes()), None))
            }
        }
    }
}

struct Run { rig: Rig, world: Arc<Mutex<World>>, shared: Arc<Shared> }

impl Run {
    fn known(&self) -> BTreeMap<String, Quality> {
        self.rig.known().into_iter().map(|(id, _, kind)| (id.strip_prefix("song:recording:").unwrap().to_owned(), kind)).collect()
    }
    fn pages(&self) -> Vec<(u64, u64)> { std::mem::take(&mut self.world.lock().unwrap().pages) }
    fn pieces(&self) -> Vec<String> { std::mem::take(&mut self.world.lock().unwrap().pieces) }
    fn state(&self) -> &'static str { self.shared.status.lock().unwrap().state }
    fn change(&self, how: impl FnOnce(&mut World)) {
        let mut world = self.world.lock().unwrap();
        how(&mut world);
        world.changed_ms += 1;
    }
}

/// Runs the worker, from one in the afternoon, beside what is done with the world meanwhile.
fn beside(world: World, script: impl AsyncFnOnce(&Run)) {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().start_paused(true).build().unwrap();
    runtime.block_on(async {
        let run = Run { rig: Rig::new(), world: Arc::new(Mutex::new(world)), shared: Arc::new(Shared::new("starting")) };
        let start = Instant::now();
        let clock: Clock = Arc::new(move || (DAY * 100 + 3 * 3600) * 1000 + start.elapsed().as_millis() as u64);
        let upstream = run.world.clone();
        let reader = Reader::fake(clock.clone(), Box::new(move |path, extra| upstream.lock().unwrap().answer(path, extra)));
        let worker = Worker { dir: run.rig.0.clone(), reader, clock, shared: run.shared.clone() };
        tokio::select! {
            () = worker.run() => unreachable!("it goes on for as long as the server"),
            () = script(&run) => (),
        }
    });
}

async fn minutes(count: u64) { tokio::time::sleep(Duration::from_secs(count * 60)).await; }

fn songs(count: usize) -> Vec<Value> { (0..count).map(|at| flac(&format!("s{at}"))).collect() }

#[test]
fn all_of_the_list_is_read_once_a_day_and_otherwise_only_what_is_new() {
    beside(World { songs: songs(250), most: 100, ..World::default() }, async |run| {
        minutes(2).await;
        assert_eq!((run.known().len(), run.state()), (250, "current"));
        assert_eq!(run.pages(), [(100, 1), (100, 2), (100, 3)]);
        minutes(30).await;
        assert!(run.pages().is_empty(), "nothing has changed");
        run.change(|world| world.songs.insert(0, flac_of("new", 96_000, 1)));
        minutes(6).await;
        assert_eq!(run.known()["new"].hz, Some(96_000));
        assert_eq!(run.pages(), [(100, 1), (100, 2)], "to the first page with nothing new");
        // One was changed where it stands: that is met with the next whole reading.
        run.change(|world| world.songs[240] = flac_of("s239", 48_000, 2));
        minutes(6).await;
        assert_eq!((run.known()["s239"].hz, run.pages().len()), (Some(44_100), 1));
        minutes(25 * 60).await;
        assert_eq!((run.known()["s239"].hz, run.pages().len()), (Some(48_000), 3));
    });
}

#[test]
fn a_page_that_is_too_large_is_asked_for_in_smaller_ones() {
    beside(World { songs: songs(50), most: 5, ..World::default() }, async |run| {
        minutes(2).await;
        assert_eq!((run.known().len(), run.state()), (50, "current"));
        assert_eq!(run.pages()[..4], [(100, 1), (20, 1), (4, 1), (4, 2)]);
    });
    beside(World { songs: songs(5), most: 0, ..World::default() }, async |run| {
        minutes(2).await;
        assert_eq!((run.known().len(), run.state()), (0, "oversized"));
        run.change(|world| world.most = 100);
        minutes(20).await;
        assert_eq!((run.known().len(), run.state()), (5, "current"));
    });
}

#[test]
fn an_m4a_is_known_by_its_own_header_or_not_at_all() {
    let (good, small) = (lossless_m4a(24, 96_000), lossless_m4a(16, 44_100));
    let world = World {
        // One is not the size that was listed any more, and one is gone.
        songs: vec![m4a("moved", small.len() + 1), m4a("gone", 500), m4a("good", good.len()), flac("cd")],
        files: [(file_id("good"), good), (file_id("moved"), small.clone())].into(), most: 100, ..World::default()
    };
    beside(world, async |run| {
        minutes(2).await;
        let known = run.known();
        assert_eq!(known.keys().collect::<Vec<_>>(), ["cd", "good"]);
        assert_eq!(known["good"], quality("ALAC", Some(96_000), Some(24), Some(true)));
        let asked = |name: &str, pieces: &[String]| pieces.iter().filter(|id| **id == file_id(name)).count();
        let pieces = run.pieces();
        assert_eq!((asked("moved", &pieces), asked("gone", &pieces)), (1, 1));
        minutes(120).await;
        assert!(run.pieces().is_empty(), "not again today, and what is known not again at all");
        run.change(|world| world.songs[0] = m4a("moved", small.len()));
        minutes(6).await;
        assert_eq!(run.known()["moved"], quality("ALAC", Some(44_100), Some(16), Some(true)));
    });
}

#[test]
fn one_file_that_cannot_be_had_now_keeps_none_of_the_others_back() {
    let good = lossless_m4a(24, 48_000);
    let names = ["a", "b", "c"];
    let world = World {
        songs: names.iter().map(|name| m4a(name, good.len())).collect(),
        files: names.iter().map(|name| (file_id(name), good.clone())).collect(),
        away: vec![file_id("a")], most: 100, ..World::default()
    };
    beside(world, async |run| {
        minutes(10).await;
        assert_eq!(run.known().into_keys().collect::<Vec<_>>(), ["b", "c"]);
        let tries = run.pieces().iter().filter(|id| **id == file_id("a")).count();
        assert!((1..=6).contains(&tries), "{tries}");
        run.change(|world| world.away.clear());
        minutes(30).await;
        assert_eq!((run.known().len(), run.state()), (3, "current"));
    });
}

#[test]
fn a_damaged_list_is_put_aside_and_made_again() {
    beside(World { songs: songs(3), most: 100, ..World::default() }, async |run| {
        minutes(2).await;
        let before = run.rig.all();
        std::fs::write(run.rig.0.join("song-quality.db"), [7; 9000]).unwrap();
        run.shared.damage();
        minutes(2).await;
        let after = run.rig.all();
        assert!(after.list != before.list && after.songs.len() == 3 && run.state() == "current");
    });
}

#[test]
fn aurral_is_asked_once_a_second_and_left_alone_for_as_long_as_it_says() {
    let good = lossless_m4a(24, 48_000);
    let world = World {
        songs: vec![m4a("a", good.len())], files: [(file_id("a"), good)].into(),
        away: vec![file_id("a")], busy: Some("840"), most: 100, ..World::default()
    };
    beside(world, async |run| {
        // Who it is, the state of the library, its time, one page, then the file.
        tokio::time::sleep(Duration::from_millis(3_500)).await;
        assert!(run.pieces().is_empty(), "one question a second");
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!((run.pieces().len(), run.state()), (1, "waiting"));
        run.pages();
        run.change(|world| world.away.clear());
        tokio::time::sleep(Duration::from_secs(835)).await;
        assert!(run.pieces().is_empty() && run.pages().is_empty(), "it said when to come back");
        minutes(1).await;
        assert_eq!((run.known().len(), run.state()), (1, "current"));
    });
}
