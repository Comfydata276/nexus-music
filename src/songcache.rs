//! Songs kept on this PC so they can play without the server.
//!
//! Two things fill it. A song that's streamed is kept once it has all arrived, at no extra
//! cost. And the next few songs in the queue are fetched ahead of time, so that if the
//! connection drops the music carries on for a while. Unlike downloads, nothing here is
//! chosen by hand or promised to stay: when the space allowed runs out, whatever was played
//! longest ago goes first.

use std::collections::{HashSet, VecDeque};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::subsonic::Client;

/// A file that's still arriving ends in one of these.
const ARRIVING: [&str; 2] = ["fetch", "adopt"];

#[derive(Clone)]
pub struct SongCache {
    dir: PathBuf,
    /// The person chose this folder: only what is this cache's by name is ever counted or
    /// removed (`own_files`).
    chosen: bool,
    /// The names of the files kept, and when the folder was last read for them.
    listed: Arc<Mutex<Option<(Instant, HashSet<std::ffi::OsString>)>>>,
    /// Whose songs these are: the account and the music server (a short hash of them, first
    /// in each file's name), so that a song of one person's library is never played for
    /// another whose library has a song of the same id (the review's MUST 16).
    scope: Arc<Mutex<String>>,
}

impl SongCache {
    /// The cache in the app's own folder.
    pub fn new(dir: PathBuf) -> SongCache {
        SongCache::at(dir, false)
    }

    /// The cache in a folder the person chose, which may hold files of their own.
    pub fn chosen(dir: PathBuf) -> SongCache {
        SongCache::at(dir, true)
    }

    fn at(dir: PathBuf, chosen: bool) -> SongCache {
        let cache = SongCache { dir, chosen, listed: Arc::default(), scope: Arc::default() };
        // Whatever was half-fetched when the app last closed is no use.
        for (_, path) in cache.own_files().filter(|(_, path)| is_arriving(path)) {
            let _ = fs::remove_file(path);
        }
        cache
    }

    /// Whose songs are kept and looked for from now on (`who`: the person's folder, the music
    /// server and the user). Empty: nobody's in particular (the tests).
    pub fn scope(&self, who: &str) {
        use sha2::{Digest, Sha256};
        let hash: String = Sha256::digest(who.as_bytes()).iter().take(6).map(|byte| format!("{byte:02x}")).collect();
        *self.scope.lock().unwrap_or_else(|stuck| stuck.into_inner()) = hash;
    }

    /// Whether a song is kept, going by a list of the folder that's at most two seconds old.
    /// For drawing long lists of songs, where asking the disk about each one adds up.
    pub fn holds(&self, path: &Path) -> bool {
        let mut listed = self.listed.lock().unwrap_or_else(|stuck| stuck.into_inner());
        if !listed.as_ref().is_some_and(|(at, _)| at.elapsed() < Duration::from_secs(2)) {
            let names = fs::read_dir(&self.dir)
                .into_iter()
                .flatten()
                .flatten()
                .filter(|entry| !is_arriving(&entry.path()))
                .map(|entry| entry.file_name())
                .collect();
            *listed = Some((Instant::now(), names));
        }
        let Some((_, names)) = listed.as_ref() else { return false };
        path.file_name().is_some_and(|name| names.contains(name))
    }

    /// Where a song is (or would be) kept. `bitrate` is 0 for the file as the server has it,
    /// otherwise the rate it was converted to: the two are different files.
    pub fn file(&self, song: &str, bitrate: u32, suffix: &str) -> PathBuf {
        let safe: String = song.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).collect();
        let form = if bitrate == 0 { "raw".to_string() } else { bitrate.to_string() };
        let scope = self.scope.lock().unwrap_or_else(|stuck| stuck.into_inner()).clone();
        let scope = if scope.is_empty() { String::new() } else { format!("{scope}-") };
        self.dir.join(format!("{scope}{safe}.{form}.{}", if suffix.is_empty() { "bin" } else { suffix }))
    }

    /// Bytes kept, with what is still arriving.
    pub fn size(&self) -> u64 {
        self.own_files().map(|(meta, _)| meta.len()).sum()
    }

    /// Bytes in completed copies that a positive limit is allowed to evict.
    pub fn completed_size(&self) -> u64 {
        self.completed_files().map(|(meta, _)| meta.len()).sum()
    }

    fn completed_files(&self) -> impl Iterator<Item = (fs::Metadata, PathBuf)> {
        self.own_files().filter(|(_, path)| !is_arriving(path))
    }

    /// The files in the folder that are this cache's, by their names. The folder may hold the
    /// person's own music, or the app's downloads: **nothing else in it is ever counted or
    /// removed.**
    fn own_files(&self) -> impl Iterator<Item = (fs::Metadata, PathBuf)> {
        let chosen = self.chosen;
        fs::read_dir(&self.dir).into_iter().flatten().flatten().filter_map(move |entry| {
            if !entry.file_name().to_str().is_some_and(|name| is_own_name(name, chosen)) {
                return None;
            }
            let meta = entry.metadata().ok()?;
            meta.is_file().then(|| (meta, entry.path()))
        })
    }

    pub fn clear(&self) {
        for (_, path) in self.own_files() {
            let _ = fs::remove_file(path);
        }
    }

    /// Makes room: removes the songs played longest ago until what's kept fits in `limit`
    /// bytes. Those in `keep` (playing now, or about to) are left alone.
    pub fn trim(&self, limit: u64, keep: &HashSet<PathBuf>) {
        let mut files: Vec<_> = self.completed_files()
            .map(|(meta, path)| (meta.modified().unwrap_or(std::time::UNIX_EPOCH), meta.len(), path))
            .collect();
        let mut total: u64 = files.iter().map(|(_, size, _)| size).sum();
        files.sort();
        for (_, size, path) in files {
            if total <= limit {
                break;
            }
            if !keep.contains(&path) && fs::remove_file(&path).is_ok() {
                total -= size;
            }
        }
    }
}

/// Whether `name` is as [`SongCache::file`] makes them: whose it is (12 digits of a hash;
/// not before 0.41.6), the song's id, the form and the kind of file.
///
/// In a folder the person chose, only what the app really writes there: an id as Navidrome gives
/// them (22 letters and digits, or 32 digits of a hash), the file as the server has it in a kind
/// the app plays, or an MP3 at one of its bit rates. `song.320.mp3` or `202412241530-take.1.wav`
/// could be anybody's. (A download has no form: `id.mp3`.)
fn is_own_name(name: &str, chosen: bool) -> bool {
    let mut parts = name.splitn(3, '.');
    let (Some(stem), Some(form), Some(kind)) = (parts.next(), parts.next(), parts.next()) else { return false };
    if !chosen {
        let number = !form.is_empty() && form.bytes().all(|byte| byte.is_ascii_digit());
        return !stem.is_empty()
            && stem.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
            && (form == "raw" || number)
            && !kind.is_empty();
    }
    let hash = |text: &str, long: usize| text.len() == long && text.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
    let id = stem.split_once('-').filter(|(whose, _)| hash(whose, 12)).map_or(stem, |(_, id)| id);
    let song = hash(id, 32) || (id.len() == 22 && id.bytes().all(|byte| byte.is_ascii_alphanumeric()));
    let converted = || crate::config::QUALITIES.iter().any(|quality| quality.2 > 0 && quality.2.to_string() == form);
    song && match form {
        "raw" => crate::playback::NATIVE_SUFFIXES.contains(&kind) || ARRIVING.contains(&kind),
        _ => (kind == "mp3" || ARRIVING.contains(&kind)) && converted(),
    }
}

fn is_arriving(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ARRIVING.iter().any(|arriving| ext == *arriving))
}

/// Whether a kept song is there to be played.
pub fn ready(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.len() > 0)
}

/// Notes that a kept song has just been played, so it's among the last to make room.
pub fn touch(path: &Path) {
    if let Ok(file) = fs::File::options().write(true).open(path) {
        let _ = file.set_modified(std::time::SystemTime::now());
    }
}

/// Keeps a copy of a file that has finished streaming. A second name for the same data where
/// the disk allows it, which costs nothing; a copy otherwise.
pub fn adopt(streamed: &Path, keep: &Path) {
    if ready(keep) {
        return;
    }
    let arriving = keep.with_extension("adopt");
    let _ = fs::remove_file(&arriving);
    if fs::hard_link(streamed, &arriving).is_err() && fs::copy(streamed, &arriving).is_err() {
        let _ = fs::remove_file(&arriving);
        return;
    }
    if fs::rename(&arriving, keep).is_err() {
        let _ = fs::remove_file(&arriving);
    }
}

// ---- fetching ahead ---------------------------------------------------------------------------------

/// A song to fetch: where from, and where to keep it.
#[derive(Clone)]
pub struct Wanted {
    pub client: Client,
    pub url: String,
    pub path: PathBuf,
    /// The fewest bytes the whole song can come to, for a conversion (whose length the
    /// server doesn't announce); 0 for a file as it is.
    pub least: u64,
}

struct Plan {
    wanted: VecDeque<Wanted>,
    /// The one being fetched now.
    busy: Option<PathBuf>,
}

/// Fetches songs ahead of time, one at a time, in the background.
pub struct Ahead {
    plan: Arc<(Mutex<Plan>, Condvar)>,
    /// Set to abandon the fetch under way.
    stop: Arc<AtomicBool>,
}

impl Ahead {
    pub fn new() -> Ahead {
        let plan = Arc::new((Mutex::new(Plan { wanted: VecDeque::new(), busy: None }), Condvar::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (shared, halt) = (plan.clone(), stop.clone());
        let _ = std::thread::Builder::new().name("fetch-ahead".into()).spawn(move || {
            let (lock, wake) = &*shared;
            loop {
                let next = {
                    let mut plan = lock.lock().unwrap_or_else(|stuck| stuck.into_inner());
                    plan.busy = None;
                    loop {
                        if let Some(next) = plan.wanted.pop_front() {
                            plan.busy = Some(next.path.clone());
                            break next;
                        }
                        plan = wake.wait(plan).unwrap_or_else(|stuck| stuck.into_inner());
                    }
                };
                halt.store(false, Ordering::Relaxed);
                if !ready(&next.path) {
                    fetch(&next, &halt);
                }
            }
        });
        Ahead { plan, stop }
    }

    /// Says which songs should be fetched, soonest needed first. Replaces what was asked
    /// for before; a fetch already under way carries on if it's still wanted.
    pub fn want(&self, wanted: Vec<Wanted>) {
        let (lock, wake) = &*self.plan;
        let mut plan = lock.lock().unwrap_or_else(|stuck| stuck.into_inner());
        if plan.busy.as_ref().is_some_and(|busy| !wanted.iter().any(|want| &want.path == busy)) {
            self.stop.store(true, Ordering::Relaxed);
        }
        let busy = plan.busy.clone();
        plan.wanted = wanted.into_iter().filter(|want| Some(&want.path) != busy.as_ref() && !ready(&want.path)).collect();
        wake.notify_one();
    }
}

/// How a fetch is getting on, shared between the thread doing it and the one watching it.
#[derive(Default)]
struct Transfer {
    arrived: AtomicU64,
    over: AtomicBool,
    /// The file arriving, and whether the watcher has walked away. Every step a transfer takes
    /// with the file is taken holding this, and so is the watcher's walking away: once it has
    /// walked away, nothing of this transfer's touches the file again, so a later go at the
    /// same song has it to itself (PD1, the review's item 7).
    held: Mutex<Held>,
}

#[derive(Default)]
struct Held {
    walked_away: bool,
    file: Option<fs::File>,
}

/// What has just happened to a transfer.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Arrival {
    /// The server has answered: the song is on its way.
    Answered,
    /// Some of it has come.
    Bytes,
    /// All of it has come.
    Whole,
    /// It stopped short, or failed.
    Short,
}

/// What a transfer does with the file arriving.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Then {
    /// Makes it, empty.
    Make,
    /// Adds what came.
    Add,
    /// Gives it the song's own name: it is kept.
    Publish,
    /// Takes it away.
    Discard,
    /// Nothing: the file is no longer this transfer's (the watcher walked away from it, and took
    /// it away then). However late its answer or its bytes come, they make, add, publish and
    /// take away nothing: what a later go at the song made is that go's.
    LeaveAlone,
}

/// The rule for every step: only a transfer still watched touches the file.
fn then(walked_away: bool, arrival: Arrival) -> Then {
    match (walked_away, arrival) {
        (true, _) => Then::LeaveAlone,
        (false, Arrival::Answered) => Then::Make,
        (false, Arrival::Bytes) => Then::Add,
        (false, Arrival::Whole) => Then::Publish,
        (false, Arrival::Short) => Then::Discard,
    }
}

/// Whether what came is the whole song: something, at least the fewest bytes it can come to,
/// and all the server said it would send.
fn whole(got: u64, promised: Option<u64>, least: u64) -> bool {
    got > 0 && got >= least && promised.is_none_or(|promised| got >= promised)
}

impl Transfer {
    /// Takes the step `arrival` calls for, holding the file. False when the transfer is to go
    /// no further.
    fn step(&self, arrival: Arrival, arriving: &Path, kept: &Path, bytes: &[u8]) -> bool {
        let mut held = self.held.lock().unwrap_or_else(|stuck| stuck.into_inner());
        match then(held.walked_away, arrival) {
            Then::Make => match fs::File::create(arriving) {
                Ok(file) => {
                    held.file = Some(file);
                    true
                }
                Err(_) => false,
            },
            Then::Add => held.file.as_mut().is_some_and(|file| file.write_all(bytes).is_ok()),
            Then::Publish => {
                let flushed = held.file.take().is_some_and(|mut file| file.flush().is_ok());
                if !flushed || fs::rename(arriving, kept).is_err() {
                    let _ = fs::remove_file(arriving);
                }
                false
            }
            Then::Discard => {
                held.file = None;
                let _ = fs::remove_file(arriving);
                false
            }
            Then::LeaveAlone => false,
        }
    }

    /// The watcher walks away: the transfer's file is closed and taken away, and from now on
    /// it is not the transfer's to touch.
    fn walk_away(&self, arriving: &Path) {
        let mut held = self.held.lock().unwrap_or_else(|stuck| stuck.into_inner());
        held.walked_away = true;
        held.file = None;
        let _ = fs::remove_file(arriving);
    }
}

/// How long a fetch may bring nothing before it's walked away from.
const QUIET: Duration = Duration::from_secs(30);

/// How long a fetch's connection may bring nothing before the transfer gives it up by itself
/// (PD1b). Only a transfer already walked away from is still waiting by then: anything quiet
/// for QUIET was walked away from. Bytes arriving, however slowly, restart it: it is never a
/// limit on the whole song. (The tests' is short: a minute is too long to wait for there.)
#[cfg(not(test))]
const IDLE: Duration = Duration::from_secs(60);
#[cfg(test)]
const IDLE: Duration = Duration::from_secs(2);
// A transfer still watched is never cut by IDLE only while the watcher walks away first.
#[cfg(not(test))]
const _: () = assert!(QUIET.as_secs() < IDLE.as_secs(), "QUIET must stay below IDLE");

/// Downloads one song to where it's kept. Left unfinished if told to stop, the connection
/// fails or it goes quiet; it'll be asked for again if it's still wanted.
///
/// The transfer runs on a thread of its own, because a read from a connection that has died
/// without closing never returns. This thread only watches, and so can always move on.
fn fetch(want: &Wanted, stop: &AtomicBool) {
    let transfer = Arc::new(Transfer::default());
    let (job, theirs) = (want.clone(), transfer.clone());
    let spawned = std::thread::Builder::new().name("fetch-ahead-transfer".into()).spawn(move || {
        bring(&job, &theirs);
        theirs.over.store(true, Ordering::Relaxed);
    });
    if spawned.is_err() {
        return;
    }
    let (mut had, mut since) = (0, Instant::now());
    while !transfer.over.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(100));
        let now = transfer.arrived.load(Ordering::Relaxed);
        if now != had {
            (had, since) = (now, Instant::now());
        }
        if stop.load(Ordering::Relaxed) || since.elapsed() > QUIET {
            transfer.walk_away(&want.path.with_extension("fetch"));
            return;
        }
    }
}

fn bring(want: &Wanted, transfer: &Transfer) {
    let (arriving, kept) = (want.path.with_extension("fetch"), want.path.as_path());
    let step = |arrival, bytes: &[u8]| transfer.step(arrival, &arriving, kept, bytes);
    let came = (|| -> Option<bool> {
        // Given up by itself when its connection brings nothing for IDLE (PD1b): by then the
        // watcher has walked away, and a connection that died without closing would otherwise
        // keep this thread and its socket until the app closes.
        let (mut body, length) = want.client.open_stream_idle(&want.url, None, IDLE).ok()?;
        if !step(Arrival::Answered, &[]) {
            return None;
        }
        let mut buffer = vec![0u8; 64 * 1024];
        let mut got: u64 = 0;
        loop {
            match body.read(&mut buffer).ok()? {
                0 => break,
                count => {
                    if !step(Arrival::Bytes, &buffer[..count]) {
                        return None;
                    }
                    got += count as u64;
                    transfer.arrived.store(got, Ordering::Relaxed);
                }
            }
        }
        // Short of what was promised, or of what the whole song must come to: the
        // connection closed early.
        Some(whole(got, length, want.least))
    })();
    step(if came == Some(true) { Arrival::Whole } else { Arrival::Short }, &[]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn makes_room_oldest_first() {
        let dir = std::env::temp_dir().join(format!("nexus-songcache-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("half.raw.fetch"), b"xx").unwrap();
        let cache = SongCache::new(dir.clone());
        assert!(!dir.join("half.raw.fetch").exists());

        let (a, b, c) = (cache.file("song/a", 0, "flac"), cache.file("song-b", 320, "mp3"), cache.file("c", 0, ""));
        assert_eq!(a.file_name().unwrap(), "song_a.raw.flac");
        assert_eq!(b.file_name().unwrap(), "song-b.320.mp3");
        assert_eq!(c.file_name().unwrap(), "c.raw.bin");
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        for (path, age) in [(&a, 3), (&b, 2), (&c, 1)] {
            fs::write(path, vec![0u8; 1000]).unwrap();
            fs::File::options().write(true).open(path).unwrap().set_modified(old + std::time::Duration::from_secs(10 - age)).unwrap();
        }
        assert_eq!(cache.size(), 3000);
        fs::write(dir.join("another.raw.fetch"), vec![0u8; 2000]).unwrap();
        assert_eq!(cache.size(), 5000);
        assert_eq!(cache.completed_size(), 3000);
        assert!(ready(&a) && !ready(&dir.join("missing")));
        // The quick check goes by a list of the folder, not by asking about each file.
        assert!(cache.holds(&a) && cache.holds(&b) && !cache.holds(&dir.join("missing.raw.flac")));

        // Room for two: the oldest goes, unless it's being kept for playing.
        cache.trim(2000, &HashSet::from([a.clone()]));
        assert!(a.exists() && !b.exists() && c.exists());
        assert!(dir.join("another.raw.fetch").exists());
        // Played just now, it outlasts the other.
        touch(&a);
        cache.trim(1000, &HashSet::new());
        assert!(a.exists() && !c.exists());

        // A finished stream is kept under the song's name.
        let streamed = dir.join("stream-1.part");
        fs::write(&streamed, b"audio").unwrap();
        adopt(&streamed, &b);
        assert_eq!(fs::read(&b).unwrap(), b"audio");
        assert!(!dir.join("song-b.320.adopt").exists());
        // Another person's, or another music server's, song of the same id is another file.
        cache.scope("nexus-7-ab\nhttps://music.example.org\nada");
        let theirs = cache.file("song-b", 320, "mp3");
        assert_ne!(theirs, b);
        assert!(!ready(&theirs));
        cache.scope("nexus-8-cd\nhttps://music.example.org\nbob");
        assert_ne!(cache.file("song-b", 320, "mp3"), theirs);
        cache.clear();
        assert_eq!(cache.size(), 0);
        let _ = fs::remove_dir_all(&dir);
    }

    /// A folder the person chose, with files of theirs, the app's downloads among them; and the
    /// songs kept in it for one account.
    struct Chosen {
        dir: PathBuf,
        theirs: Vec<String>,
        cache: SongCache,
    }

    /// The person's files, older than anything kept.
    fn lay(dir: &Path, theirs: &[String]) {
        let long_ago = std::time::SystemTime::now() - Duration::from_secs(1_000_000);
        for name in theirs {
            fs::write(dir.join(name), [0u8; 1000]).unwrap();
            fs::File::options().write(true).open(dir.join(name)).unwrap().set_modified(long_ago).unwrap();
        }
    }

    impl Chosen {
        fn new(name: &str) -> Chosen {
            let dir = std::env::temp_dir().join(crate::config::temp_for(Path::new(name)));
            fs::create_dir_all(dir.join("Album")).unwrap();
            fs::write(dir.join("Album").join("deep.flac"), [0u8; 1000]).unwrap();
            let theirs: Vec<String> = [
                "My song.flac", "01 - Track.320.mp3",
                "202412241530-interview.raw.wav", "202412241530-take.1.wav", "202412241530-IMG.1080.mp4",
                "holiday.raw.jpg", "notes.fetch", "take.2.adopt", "song.128.mp3", "live-set.raw.wav",
                // Downloads, by the names `downloads::fetch` gives them.
                "0a1b2c3d4e5f60718293a4b5c6d7e8f9.flac", "2Fq7JxkP0aZs9LmWc4Tn8b.recovered.mp3", "2Fq7JxkP0aZs9LmWc4Tn8b.mp3.7.part",
                "index-nexus-7-ab.json",
            ].map(String::from).into();
            lay(&dir, &theirs);
            let cache = SongCache::chosen(dir.clone());
            cache.scope("nexus-7-ab\nhttps://music.example.org\nada");
            Chosen { dir, theirs, cache }
        }

        /// What a start took is there again: that is a question of its own.
        fn after_the_start(name: &str) -> Chosen {
            let folder = Chosen::new(name);
            lay(&folder.dir, &folder.theirs);
            folder
        }

        /// Keeps a song, `age` seconds old.
        fn keep(&self, song: &str, size: usize, age: u64) -> PathBuf {
            let path = self.cache.file(song, 0, "flac");
            fs::write(&path, vec![0u8; size]).unwrap();
            fs::File::options().write(true).open(&path).unwrap().set_modified(std::time::SystemTime::now() - Duration::from_secs(age)).unwrap();
            path
        }

        fn gone(&self) -> Vec<&str> {
            self.theirs.iter().map(String::as_str).chain(["Album/deep.flac"]).filter(|name| !self.dir.join(name).exists()).collect()
        }
    }

    /// Ids as Navidrome gives them: of today, and of older versions.
    const SONG: &str = "2Fq7JxkP0aZs9LmWc4Tn8b";
    const OLDER: &str = "0a1b2c3d4e5f60718293a4b5c6d7e8f9";

    impl Drop for Chosen {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn a_start_in_a_chosen_folder_takes_only_what_the_app_was_fetching() {
        let folder = Chosen::new("nexus-chosen-start");
        assert_eq!(folder.gone(), [""; 0]);
        let arriving = folder.cache.file(SONG, 0, "fetch");
        fs::write(&arriving, [0u8; 50]).unwrap();
        SongCache::chosen(folder.dir.clone());
        assert!(!arriving.exists());
        assert_eq!(folder.gone(), [""; 0]);
    }

    #[test]
    fn making_room_in_a_chosen_folder_takes_only_kept_songs() {
        let folder = Chosen::after_the_start("nexus-chosen-room");
        let (old, new) = (folder.keep(OLDER, 600, 900), folder.keep(SONG, 600, 10));
        folder.cache.trim(1000, &HashSet::new());
        assert_eq!(folder.gone(), [""; 0]);
        assert!(!old.exists() && new.exists(), "the kept song played longest ago makes room, and it alone");
        folder.cache.trim(0, &HashSet::new());
        assert_eq!(folder.gone(), [""; 0]);
        assert!(!new.exists());
    }

    #[test]
    fn a_strangers_file_does_not_count_towards_the_limit() {
        let folder = Chosen::after_the_start("nexus-chosen-count");
        let kept = folder.keep(SONG, 600, 900);
        fs::write(kept.with_extension("fetch"), [0u8; 50]).unwrap();
        assert_eq!((folder.cache.size(), folder.cache.completed_size()), (650, 600));
        folder.cache.trim(700, &HashSet::new());
        assert!(kept.exists(), "within the limit, and made room for");
    }

    #[test]
    fn clearing_a_chosen_folder_takes_only_kept_songs() {
        let folder = Chosen::after_the_start("nexus-chosen-clear");
        let kept = folder.keep(SONG, 600, 900);
        fs::write(kept.with_extension("fetch"), [0u8; 50]).unwrap();
        fs::write(kept.with_extension("adopt"), [0u8; 50]).unwrap();
        folder.cache.clear();
        assert_eq!(folder.gone(), [""; 0]);
        assert_eq!(folder.cache.size(), 0);
        assert!(!kept.exists() && !kept.with_extension("fetch").exists() && !kept.with_extension("adopt").exists());
    }

    /// What versions before 0.41.6 kept in a chosen folder (no account in its name) makes room too,
    /// by the kinds of name the app gives; nothing near them does.
    #[test]
    fn a_chosen_folder_gives_up_what_older_versions_kept_there() {
        let folder = Chosen::after_the_start("nexus-chosen-older");
        let older = [format!("{SONG}.raw.flac"), format!("{OLDER}.320.mp3"), format!("{SONG}.96.mp3"), format!("{OLDER}.160.fetch")];
        let near = [
            format!("{SONG}.raw.jpg"), format!("{SONG}.1080.mp4"), format!("{SONG}.128.mp3"), format!("{SONG}.320.flac"),
            format!("{SONG}a.raw.flac"), format!("My-{SONG}.raw.flac"), format!("{SONG}.raw"),
        ];
        for name in older.iter().chain(&near) {
            fs::write(folder.dir.join(name), [0u8; 100]).unwrap();
        }
        assert_eq!((folder.cache.size(), folder.cache.completed_size()), (400, 300));
        folder.cache.clear();
        let there = |names: &[String]| names.iter().filter(|name| folder.dir.join(name.as_str()).exists()).count();
        assert_eq!((there(&older), there(&near)), (0, near.len()));
        assert_eq!(folder.gone(), [""; 0]);
    }

    /// In the app's own folder what versions before 0.41.6 kept (no account in its name) still makes room.
    #[test]
    fn the_apps_own_folder_still_gives_up_what_older_versions_kept() {
        let dir = std::env::temp_dir().join(crate::config::temp_for(Path::new("nexus-own-older")));
        fs::create_dir_all(&dir).unwrap();
        let cache = SongCache::new(dir.clone());
        cache.scope("nexus-7-ab\nhttps://music.example.org\nada");
        for name in ["song_a.raw.flac", "song-b.320.mp3", "2Fq7JxkP0aZs9LmWc4Tn8b.raw.flac"] {
            fs::write(dir.join(name), [0u8; 100]).unwrap();
        }
        assert_eq!(cache.completed_size(), 300);
        cache.trim(100, &HashSet::new());
        assert_eq!(cache.completed_size(), 100);
        cache.clear();
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_a_transfer_still_watched_touches_the_file_arriving() {
        use Arrival::*;
        for (walked_away, arrival, wanted) in [
            (false, Answered, Then::Make),
            (false, Bytes, Then::Add),
            (false, Whole, Then::Publish),
            (false, Short, Then::Discard),
            // Walked away from: its answer, its bytes, its end, however late, touch nothing.
            (true, Answered, Then::LeaveAlone),
            (true, Bytes, Then::LeaveAlone),
            (true, Whole, Then::LeaveAlone),
            (true, Short, Then::LeaveAlone),
        ] {
            assert_eq!(then(walked_away, arrival), wanted, "{walked_away} {arrival:?}");
        }
    }

    #[test]
    fn a_song_is_whole_with_all_it_promised_and_its_least() {
        for (got, promised, least, wanted) in [
            (0, None, 0, false),
            (0, Some(0), 0, false),
            (100, None, 0, true),
            (100, Some(100), 0, true),
            (99, Some(100), 0, false),
            (100, None, 101, false),
            (101, None, 101, true),
            (150, Some(150), 120, true),
            (110, Some(150), 100, false),
        ] {
            assert_eq!(whole(got, promised, least), wanted, "{got} {promised:?} {least}");
        }
    }

    /// Waits for the fetch ahead to let go of the song it was fetching (walked away from it):
    /// only then is the song, wanted again, fetched again at once (until then `want` takes it
    /// for the go still under way, and the app asks again a few seconds later).
    fn let_go(ahead: &Ahead) {
        let until = Instant::now() + Duration::from_secs(10);
        while ahead.plan.0.lock().unwrap().busy.is_some() {
            assert!(Instant::now() < until, "the fetch ahead never let go of the song");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// The song's bytes, and a stand-in server for it whose first answer comes only once the
    /// second has sent half the song (and the rest after a pause): the first go at the song
    /// answered late, while the second is arriving. `first_asked` hears when the
    /// first go asks.
    fn late_first_answer(body: Arc<Vec<u8>>, first_asked: std::sync::mpsc::Sender<()>) -> (String, Arc<AtomicU64>) {
        let asked = Arc::new(AtomicU64::new(0));
        let half = Arc::new((Mutex::new(false), Condvar::new()));
        let count = asked.clone();
        let address = crate::subsonic::fake::server(move |_, _, stream| {
            let go = count.fetch_add(1, Ordering::SeqCst);
            let head = format!("HTTP/1.1 200 OK\r\nContent-Type: audio/mpeg\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
            let (lock, sent) = &*half;
            if go == 0 {
                let _ = first_asked.send(());
                let guard = lock.lock().unwrap();
                let _ = sent.wait_timeout_while(guard, Duration::from_secs(10), |half| !*half).unwrap();
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&body);
            } else {
                let middle = body.len() / 2;
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&body[..middle]);
                let _ = stream.flush();
                std::thread::sleep(Duration::from_millis(300));
                *lock.lock().unwrap() = true;
                sent.notify_all();
                // Time for the first go's answer to arrive, then the rest of this one.
                std::thread::sleep(Duration::from_millis(700));
                let _ = stream.write_all(&body[middle..]);
            }
        });
        (address, asked)
    }

    /// PD1 (the review's item 7): a fetch ahead stopped while it waited for the server's answer,
    /// then asked for again. When the first go's answer comes late, while the second go's
    /// copy is arriving, the first used to make the file arriving again, empty, under the
    /// second: the second then published a whole-length copy whose first half was zeros, and
    /// it was played. Now the first leaves it alone, and the copy kept is the song.
    #[test]
    fn a_first_go_answered_late_leaves_the_next_go_s_copy_alone() {
        let dir = std::env::temp_dir().join(format!("nexus-songcache-late-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let body: Arc<Vec<u8>> = Arc::new((0..600_000u32).map(|i| (i % 251) as u8 + 1).collect());
        let (first_asked, asking) = std::sync::mpsc::channel();
        let (address, asked) = late_first_answer(body.clone(), first_asked);
        let client = Client::new(&address, "walker", "fixture");
        let path = dir.join("song-b.raw.mp3");
        let wanted = || vec![Wanted { client: client.clone(), url: client.stream_url("b", 0, 0), path: path.clone(), least: 0 }];

        let ahead = Ahead::new();
        ahead.want(wanted());
        asking.recv_timeout(Duration::from_secs(10)).expect("the first go asked");
        // Not wanted for a moment (the person skipped to it and back), then wanted again.
        ahead.want(Vec::new());
        let_go(&ahead);
        ahead.want(wanted());
        let until = Instant::now() + Duration::from_secs(15);
        while !ready(&path) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(50));
        }
        // The first go's answer has come and gone by now.
        std::thread::sleep(Duration::from_millis(800));
        assert_eq!(asked.load(Ordering::SeqCst), 2);
        let kept = fs::read(&path).unwrap_or_default();
        let zeros = kept.iter().take_while(|byte| **byte == 0).count();
        assert!(kept == *body, "the copy kept is not the song: {} bytes, the first {zeros} of them zeros", kept.len());
        let left: Vec<_> = fs::read_dir(&dir).unwrap().flatten().map(|entry| entry.file_name()).collect();
        assert_eq!(left, vec![std::ffi::OsString::from("song-b.raw.mp3")], "nothing else is left");
        let _ = fs::remove_dir_all(&dir);
    }

    /// The same for a go walked away from part-way through the song, whose connection comes
    /// back to life after the next go has kept the song: what it brings then is not written
    /// anywhere, and the copy kept stays the song.
    #[test]
    fn a_go_walked_away_from_part_way_and_freed_last_leaves_the_kept_copy_alone() {
        let dir = std::env::temp_dir().join(format!("nexus-songcache-freed-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let body: Arc<Vec<u8>> = Arc::new((0..400_000u32).map(|i| (i % 241) as u8 + 1).collect());
        let free = Arc::new((Mutex::new(false), Condvar::new()));
        let (first_stalled, stalled) = std::sync::mpsc::channel();
        let (theirs, freed, asked) = (body.clone(), free.clone(), Arc::new(AtomicU64::new(0)));
        let count = asked.clone();
        let address = crate::subsonic::fake::server(move |_, _, stream| {
            let go = count.fetch_add(1, Ordering::SeqCst);
            let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: audio/mpeg\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", theirs.len());
            if go == 0 {
                let _ = stream.write_all(&theirs[..100_000]);
                let _ = stream.flush();
                let _ = first_stalled.send(());
                let (lock, wake) = &*freed;
                let guard = lock.lock().unwrap();
                let _ = wake.wait_timeout_while(guard, Duration::from_secs(10), |free| !*free).unwrap();
                // Something else entirely, so that a write of it would show.
                let _ = stream.write_all(&vec![7u8; theirs.len() - 100_000]);
            } else {
                let _ = stream.write_all(&theirs);
            }
        });
        let client = Client::new(&address, "walker", "fixture");
        let path = dir.join("song-c.raw.mp3");
        let wanted = || vec![Wanted { client: client.clone(), url: client.stream_url("c", 0, 0), path: path.clone(), least: 0 }];

        let ahead = Ahead::new();
        ahead.want(wanted());
        stalled.recv_timeout(Duration::from_secs(10)).expect("the first go stalled");
        std::thread::sleep(Duration::from_millis(200));
        ahead.want(Vec::new());
        let_go(&ahead);
        ahead.want(wanted());
        let until = Instant::now() + Duration::from_secs(15);
        while !ready(&path) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(fs::read(&path).unwrap_or_default(), *body, "the second go kept the song");
        let (lock, wake) = &*free;
        *lock.lock().unwrap() = true;
        wake.notify_all();
        std::thread::sleep(Duration::from_millis(800));
        assert_eq!(asked.load(Ordering::SeqCst), 2);
        assert_eq!(fs::read(&path).unwrap_or_default(), *body, "the first go, freed last, changed nothing");
        let left: Vec<_> = fs::read_dir(&dir).unwrap().flatten().map(|entry| entry.file_name()).collect();
        assert_eq!(left, vec![std::ffi::OsString::from("song-c.raw.mp3")], "nothing else is left");
        let _ = fs::remove_dir_all(&dir);
    }

    /// PD1b: a go walked away from part-way through the song, on a connection that then says
    /// nothing and is never closed (one that died silently), lets go of its connection, and of
    /// its thread, by itself within IDLE; the next go keeps the song, and the first, gone,
    /// touches nothing.
    #[test]
    fn a_go_walked_away_from_on_a_silent_connection_lets_go_of_it_by_itself() {
        let dir = std::env::temp_dir().join(format!("nexus-songcache-silent-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let body: Arc<Vec<u8>> = Arc::new((0..300_000u32).map(|i| (i % 239) as u8 + 1).collect());
        let (first_stalled, stalled) = std::sync::mpsc::channel();
        let (first_let_go, let_go_of) = std::sync::mpsc::channel();
        let (theirs, asked) = (body.clone(), Arc::new(AtomicU64::new(0)));
        let count = asked.clone();
        let address = crate::subsonic::fake::server(move |_, _, stream| {
            let go = count.fetch_add(1, Ordering::SeqCst);
            let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: audio/mpeg\r\nContent-Length: {}\r\n\r\n", theirs.len());
            if go == 0 {
                let _ = stream.write_all(&theirs[..100_000]);
                let _ = stream.flush();
                let _ = first_stalled.send(());
                // Says nothing more and never closes: only the app's letting go ends this.
                let mut nothing = [0u8; 64];
                while matches!(stream.read(&mut nothing), Ok(1..)) {}
                let _ = first_let_go.send(Instant::now());
            } else {
                let _ = stream.write_all(&theirs);
            }
        });
        let client = Client::new(&address, "walker", "fixture");
        let path = dir.join("song-d.raw.mp3");
        let wanted = || vec![Wanted { client: client.clone(), url: client.stream_url("d", 0, 0), path: path.clone(), least: 0 }];

        let ahead = Ahead::new();
        ahead.want(wanted());
        stalled.recv_timeout(Duration::from_secs(10)).expect("the first go stalled");
        // Walked away from only once all it was sent is in its file: nothing more is on its way,
        // so only the idle limit can end it (not PD1's rule meeting a late byte).
        let arriving = path.with_extension("fetch");
        let until = Instant::now() + Duration::from_secs(10);
        while fs::metadata(&arriving).map(|meta| meta.len()).unwrap_or(0) < 100_000 {
            assert!(Instant::now() < until, "the first go never wrote what it was sent");
            std::thread::sleep(Duration::from_millis(5));
        }
        ahead.want(Vec::new());
        let_go(&ahead);
        let walked_away = Instant::now();
        ahead.want(wanted());
        let at = let_go_of.recv_timeout(IDLE + Duration::from_secs(10)).expect("the first go never let go of its connection");
        assert!(at - walked_away < IDLE + Duration::from_secs(5), "let go only after {:?}", at - walked_away);
        // Not at once: that would be something other than the idle limit ending it.
        assert!(at - walked_away >= IDLE / 2, "let go after only {:?}: not the idle limit", at - walked_away);
        let until = Instant::now() + Duration::from_secs(15);
        while !ready(&path) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(asked.load(Ordering::SeqCst), 2);
        assert_eq!(fs::read(&path).unwrap_or_default(), *body, "the second go kept the song");
        let left: Vec<_> = fs::read_dir(&dir).unwrap().flatten().map(|entry| entry.file_name()).collect();
        assert_eq!(left, vec![std::ffi::OsString::from("song-d.raw.mp3")], "nothing else is left");
        let _ = fs::remove_dir_all(&dir);
    }

    /// PD1b: a slow transfer still bringing bytes is never cut, however long the whole song
    /// takes: here it takes about twice IDLE, a little at a time, and is kept whole.
    #[test]
    fn a_slow_transfer_still_bringing_bytes_is_kept_whole() {
        let dir = std::env::temp_dir().join(format!("nexus-songcache-slow-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let body: Arc<Vec<u8>> = Arc::new((0..120_000u32).map(|i| (i % 233) as u8 + 1).collect());
        let pieces = 16;
        let gap = IDLE * 2 / pieces;
        let theirs = body.clone();
        let address = crate::subsonic::fake::server(move |_, _, stream| {
            let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: audio/mpeg\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", theirs.len());
            for piece in theirs.chunks(theirs.len() / pieces as usize) {
                let _ = stream.write_all(piece);
                let _ = stream.flush();
                std::thread::sleep(gap);
            }
        });
        let client = Client::new(&address, "walker", "fixture");
        let path = dir.join("song-e.raw.mp3");
        let ahead = Ahead::new();
        let began = Instant::now();
        ahead.want(vec![Wanted { client: client.clone(), url: client.stream_url("e", 0, 0), path: path.clone(), least: 0 }]);
        let until = Instant::now() + IDLE * 4 + Duration::from_secs(10);
        while !ready(&path) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(fs::read(&path).unwrap_or_default(), *body, "the slow song was not kept whole");
        assert!(began.elapsed() > IDLE, "the song came faster than IDLE: this proves nothing");
        let _ = fs::remove_dir_all(&dir);
    }
}
