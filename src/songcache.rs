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
        let cache = SongCache { dir, chosen, listed: Arc::default() };
        // Whatever was half-fetched when the app last closed is no use.
        for (_, path) in cache.own_files().filter(|(_, path)| is_arriving(path)) {
            let _ = fs::remove_file(path);
        }
        cache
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
        self.dir.join(format!("{safe}.{form}.{}", if suffix.is_empty() { "bin" } else { suffix }))
    }

    /// Bytes kept.
    pub fn size(&self) -> u64 {
        self.own_files().map(|(meta, _)| meta.len()).sum()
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
        let mut files: Vec<(std::time::SystemTime, u64, PathBuf)> = self
            .own_files()
            .filter(|(_, path)| !is_arriving(path))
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

/// Whether `name` is as [`SongCache::file`] makes them: the song's id, the form and the kind of
/// file.
///
/// In a folder the person chose, only what the app really writes there: an id as Navidrome gives
/// them (22 letters and digits, or 32 digits of a hash), the file as the server has it in a kind
/// the app plays, or an MP3 at one of its bit rates. `song.320.mp3` could be anybody's. (A
/// download has no form: `id.mp3`.)
fn is_own_name(name: &str, chosen: bool) -> bool {
    let mut parts = name.splitn(3, '.');
    let (Some(id), Some(form), Some(kind)) = (parts.next(), parts.next(), parts.next()) else { return false };
    if !chosen {
        let number = !form.is_empty() && form.bytes().all(|byte| byte.is_ascii_digit());
        return !id.is_empty()
            && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
            && (form == "raw" || number)
            && !kind.is_empty();
    }
    let hash = |text: &str, long: usize| text.len() == long && text.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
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
    /// The watcher has walked away: the file is no longer this transfer's to touch.
    dropped: AtomicBool,
}

/// How long a fetch may bring nothing before it's walked away from.
const QUIET: Duration = Duration::from_secs(30);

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
            transfer.dropped.store(true, Ordering::Relaxed);
            let _ = fs::remove_file(want.path.with_extension("fetch"));
            return;
        }
    }
}

fn bring(want: &Wanted, transfer: &Transfer) {
    let arriving = want.path.with_extension("fetch");
    let dropped = || transfer.dropped.load(Ordering::Relaxed);
    let done = (|| -> Result<(), String> {
        let (mut body, length) = want.client.open_stream(&want.url, None).map_err(|e| e.to_string())?;
        let mut file = fs::File::create(&arriving).map_err(|e| e.to_string())?;
        let mut buffer = vec![0u8; 64 * 1024];
        let mut got: u64 = 0;
        loop {
            match body.read(&mut buffer).map_err(|e| e.to_string())? {
                _ if dropped() => return Err("stopped".into()),
                0 => break,
                count => {
                    file.write_all(&buffer[..count]).map_err(|e| e.to_string())?;
                    got += count as u64;
                    transfer.arrived.store(got, Ordering::Relaxed);
                }
            }
        }
        // Short of what was promised, or of what the whole song must come to: the
        // connection closed early.
        if got == 0 || got < want.least || length.is_some_and(|length| got < length) {
            return Err("incomplete".into());
        }
        file.flush().map_err(|e| e.to_string())
    })();
    if dropped() {
        return;
    }
    if done.is_err() || fs::rename(&arriving, &want.path).is_err() {
        let _ = fs::remove_file(&arriving);
    }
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
        assert!(ready(&a) && !ready(&dir.join("missing")));
        // The quick check goes by a list of the folder, not by asking about each file.
        assert!(cache.holds(&a) && cache.holds(&b) && !cache.holds(&dir.join("missing.raw.flac")));

        // Room for two: the oldest goes, unless it's being kept for playing.
        cache.trim(2000, &HashSet::from([a.clone()]));
        assert!(a.exists() && !b.exists() && c.exists());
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
        cache.clear();
        assert_eq!(cache.size(), 0);
        let _ = fs::remove_dir_all(&dir);
    }

    /// A folder the person chose, with files of their own in it and the app's downloads: all of
    /// them older than anything kept.
    struct Chosen {
        dir: PathBuf,
        theirs: Vec<String>,
        cache: SongCache,
    }

    /// Ids as Navidrome gives them: of today, and of before 0.55.
    const SONG: &str = "2Fq7JxkP0aZs9LmWc4Tn8b";
    const OLDER: &str = "0a1b2c3d4e5f60718293a4b5c6d7e8f9";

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
                "20191224.1080.mp4", "HolidayInTasmania2019a.1080.mp4",
                // Downloads: an id, and no form.
                "0a1b2c3d4e5f60718293a4b5c6d7e8f9.flac", "2Fq7JxkP0aZs9LmWc4Tn8b.recovered.mp3", "2Fq7JxkP0aZs9LmWc4Tn8b.mp3.7.part",
                "index.json",
            ].map(String::from).into();
            lay(&dir, &theirs);
            let cache = SongCache::chosen(dir.clone());
            Chosen { dir, theirs, cache }
        }

        /// What a start took is there again: that is a question of its own.
        fn after_the_start(name: &str) -> Chosen {
            let folder = Chosen::new(name);
            lay(&folder.dir, &folder.theirs);
            folder
        }

        /// Keeps a song, `age` seconds old.
        fn keep(&self, song: &str, bitrate: u32, size: usize, age: u64) -> PathBuf {
            let path = self.cache.file(song, bitrate, "mp3");
            fs::write(&path, vec![0u8; size]).unwrap();
            fs::File::options().write(true).open(&path).unwrap().set_modified(std::time::SystemTime::now() - Duration::from_secs(age)).unwrap();
            path
        }

        fn gone(&self) -> Vec<&str> {
            self.theirs.iter().map(String::as_str).chain(["Album/deep.flac"]).filter(|name| !self.dir.join(name).exists()).collect()
        }
    }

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
        let (old, new) = (folder.keep(OLDER, 320, 600, 900), folder.keep(SONG, 0, 600, 10));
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
        let kept = folder.keep(SONG, 0, 600, 900);
        assert_eq!(folder.cache.size(), 600);
        folder.cache.trim(700, &HashSet::new());
        assert!(kept.exists(), "within the limit, and made room for");
    }

    #[test]
    fn clearing_a_chosen_folder_takes_only_kept_songs() {
        let folder = Chosen::after_the_start("nexus-chosen-clear");
        let kept = folder.keep(SONG, 0, 600, 900);
        let arriving = [kept.with_extension("fetch"), kept.with_extension("adopt")];
        for path in &arriving {
            fs::write(path, [0u8; 50]).unwrap();
        }
        folder.cache.clear();
        assert_eq!(folder.gone(), [""; 0]);
        assert_eq!(folder.cache.size(), 0);
        assert!(!kept.exists() && arriving.iter().all(|path| !path.exists()));
    }
}
