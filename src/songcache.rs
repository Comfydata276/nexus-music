//! Songs kept on this PC so they can play without the server.
//!
//! Two things fill it. A song that's streamed is kept once it has all arrived, at no extra
//! cost. And the next few songs in the queue are fetched ahead of time, so that if the
//! connection drops the music carries on for a while. Unlike downloads, nothing here is
//! chosen by hand or promised to stay: when the space allowed runs out, whatever was played
//! longest ago goes first.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::subsonic::{ApiError, Client};

/// A file that's still arriving ends in one of these.
const ARRIVING: [&str; 2] = ["fetch", "adopt"];

#[derive(Clone)]
pub struct SongCache {
    dir: PathBuf,
    /// The names of the files kept, and when the folder was last read for them.
    listed: Arc<Mutex<Option<(Instant, HashSet<std::ffi::OsString>)>>>,
    /// Whose songs these are: the account and the music server (a short hash of them, first
    /// in each file's name), so that a song of one person's library is never played for
    /// another whose library has a song of the same id (the review's MUST 16).
    scope: Arc<Mutex<String>>,
}

impl SongCache {
    pub fn new(dir: PathBuf) -> SongCache {
        // Whatever was half-fetched when the app last closed is no use.
        for (_, path) in own_files(&dir) {
            if is_arriving(&path) {
                let _ = fs::remove_file(path);
            }
        }
        SongCache { dir, listed: Arc::default(), scope: Arc::default() }
    }

    /// Whose songs are kept and looked for from now on (`who`: the person's folder, the music
    /// server and the user). Empty: nobody's in particular (the tests).
    pub fn scope(&self, who: &str) {
        use sha2::{Digest, Sha256};
        let hash: String = Sha256::digest(who.as_bytes()).iter().take(8).map(|byte| format!("{byte:02x}")).collect();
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

    /// Drops the cached folder listing so the next `holds` reads disk immediately.
    #[cfg(test)]
    pub(crate) fn forget_listing(&self) {
        *self.listed.lock().unwrap_or_else(|stuck| stuck.into_inner()) = None;
    }

    /// Where a song is (or would be) kept. `bitrate` is 0 for the file as the server has it,
    /// otherwise the rate it was converted to: the two are different files.
    pub fn file(&self, song: &str, bitrate: u32, suffix: &str) -> PathBuf {
        let form = if bitrate == 0 { "raw".to_string() } else { bitrate.to_string() };
        let scope = self.scope.lock().unwrap_or_else(|stuck| stuck.into_inner()).clone();
        let scope = if scope.is_empty() { String::new() } else { format!("{scope}-") };
        self.dir.join(format!("{scope}{}.{form}.{}", crate::ids::file_key(song), if suffix.is_empty() { "bin" } else { suffix }))
    }

    /// Bytes kept, with what is still arriving.
    pub fn size(&self) -> u64 {
        own_files(&self.dir).map(|(meta, _)| meta.len()).sum()
    }

    /// Bytes in completed copies that a positive limit is allowed to evict.
    pub fn completed_size(&self) -> u64 {
        self.completed_files().map(|(meta, _)| meta.len()).sum()
    }

    fn completed_files(&self) -> impl Iterator<Item = (fs::Metadata, PathBuf)> {
        own_files(&self.dir).filter(|(_, path)| !is_arriving(path))
    }

    pub fn clear(&self) {
        for (_, path) in own_files(&self.dir) {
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

/// The files in `dir` that are this cache's, by their names. The folder may be one the person
/// chose, and hold their own music or the app's downloads: **nothing else in it is ever counted
/// or removed.**
fn own_files(dir: &Path) -> impl Iterator<Item = (fs::Metadata, PathBuf)> + use<> {
    fs::read_dir(dir).into_iter().flatten().flatten().filter_map(|entry| {
        if !entry.file_name().to_str().is_some_and(is_own_name) {
            return None;
        }
        let meta = entry.metadata().ok()?;
        meta.is_file().then(|| (meta, entry.path()))
    })
}

/// Whether `name` is as [`SongCache::file`] makes them: whose it is (16 digits), the song's key
/// (32), the form, the kind. A download is nobody's and has no form (`key.mp3`). Nor is a song
/// that 0.x kept in the same folder one of these: its names begin with 12 digits or with the id
/// (which can have 32 digits too), and 1.x removes nothing of 0.x's.
fn is_own_name(name: &str) -> bool {
    let digits = |text: &str, count: usize| text.len() == count && text.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
    let mut parts = name.split('.');
    let (Some(stem), Some(form), Some(_), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else { return false };
    let Some((whose, key)) = stem.split_once('-') else { return false };
    digits(whose, 16) && digits(key, 32) && (form == "raw" || (!form.is_empty() && form.bytes().all(|byte| byte.is_ascii_digit())))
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
    pub least: Least,
}

/// By what a conversion is known to be the whole song: the server doesn't say how long it will
/// be, so one that ends well short of what its length in time comes to was cut off. The default
/// is for a file as it is, which says its length.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Least {
    pub seconds: u32,
    /// As asked for.
    pub kbps: u32,
}

impl Least {
    /// The fewest bytes the whole song can come to, now that what came of it is in `file`. The
    /// encoder may have gone lower than it was asked to, and the file says so: an MP3 of 24 kHz
    /// or less can't be over 160 kbps, and the server never tells a song's sample rate.
    pub fn bytes(self, file: &Path) -> u64 {
        if self == Self::default() {
            return 0;
        }
        let kbps = fs::File::open(file).ok().and_then(|file| mp3_kbps(file)).map_or(self.kbps, |came| came.min(self.kbps));
        self.seconds as u64 * kbps as u64 * 125 * 4 / 5
    }
}

/// The bit rate of an MP3's music, after a tag if it begins with one: what its second frame
/// gives. (The first can be the encoder's own note of the file, at a rate the music hasn't.)
fn mp3_kbps(mut file: impl Read + std::io::Seek) -> Option<u32> {
    let mut head = [0u8; 10];
    file.read_exact(&mut head).ok()?;
    let mut at = 0;
    if &head[..3] == b"ID3" {
        // (Its length has seven bits to a byte.)
        at = 10 + head[6..].iter().fold(0u64, |length, byte| length << 7 | u64::from(byte & 0x7f));
    }
    file.seek(std::io::SeekFrom::Start(at)).ok()?;
    let mut near = Vec::new();
    // (A tag can be followed by a few empty bytes.)
    file.take(4096).read_to_end(&mut near).ok()?;
    let first = (0..near.len()).find_map(|at| Some((at, mp3_frame(&near[at..])?)));
    let (at, (kbps, length)) = first?;
    Some(near.get(at + length..).and_then(mp3_frame).map_or(kbps, |(kbps, _)| kbps))
}

/// The bit rate of the MP3 frame that begins here, in kbps.
pub(crate) fn mp3_rate(frame: &[u8]) -> Option<u32> {
    mp3_frame(frame).map(|(kbps, _)| kbps)
}

/// The bit rate and the length in bytes of the MP3 frame that begins here, if one does.
fn mp3_frame(frame: &[u8]) -> Option<(u32, usize)> {
    if frame.len() < 3 { return None; }
    let (version, layer, rate) = (frame[1] >> 3 & 3, frame[1] >> 1 & 3, usize::from(frame[2] >> 4));
    let hz = usize::from(frame[2] >> 2 & 3);
    if frame[0] != 0xff || frame[1] >> 5 != 7 || version == 1 || layer != 1 || !(1..15).contains(&rate) || hz == 3 {
        return None;
    }
    const FULL: [u32; 14] = [32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320];
    const LOW: [u32; 14] = [8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160];
    let kbps = if version == 3 { FULL } else { LOW }[rate - 1];
    // (MPEG 1 has two halves to a frame; the others one, at half or a quarter of the sample rate.)
    let hz = [44_100, 48_000, 32_000][hz] >> [2, 0, 1, 0][usize::from(version)];
    let length = (if version == 3 { 144_000 } else { 72_000 }) * kbps / hz + u32::from(frame[2] >> 1 & 1);
    Some((kbps, length as usize))
}

struct Plan {
    wanted: VecDeque<Wanted>,
    /// The one being fetched now.
    busy: Option<PathBuf>,
    #[cfg(test)]
    closed: bool,
}

/// Fetches songs ahead of time, one at a time, in the background.
pub struct Ahead {
    plan: Arc<(Mutex<Plan>, Condvar)>,
    /// Set to abandon the fetch under way.
    stop: Arc<AtomicBool>,
}

impl Ahead {
    pub fn new() -> Ahead {
        let plan = Arc::new((Mutex::new(Plan {
            wanted: VecDeque::new(),
            busy: None,
            #[cfg(test)]
            closed: false,
        }), Condvar::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (shared, halt) = (plan.clone(), stop.clone());
        let _ = std::thread::Builder::new().name("fetch-ahead".into()).spawn(move || {
            let (lock, wake) = &*shared;
            // What the server no longer has, and when it said so.
            let mut gone: HashMap<PathBuf, Instant> = HashMap::new();
            loop {
                let next = {
                    let mut plan = lock.lock().unwrap_or_else(|stuck| stuck.into_inner());
                    plan.busy = None;
                    loop {
                        if let Some(next) = plan.wanted.pop_front() {
                            plan.busy = Some(next.path.clone());
                            break next;
                        }
                        #[cfg(test)]
                        if plan.closed {
                            return;
                        }
                        plan = wake.wait(plan).unwrap_or_else(|stuck| stuck.into_inner());
                    }
                };
                halt.store(false, Ordering::Relaxed);
                // (While the server does nothing more for a while it isn't asked; what is wanted
                // is named again every few seconds.)
                gone.retain(|_, said| said.elapsed() < GONE_FOR);
                if !ready(&next.path) && next.client.busy_for().is_none() && !gone.contains_key(&next.path)
                    && fetch(&next, &halt)
                {
                    gone.insert(next.path, Instant::now());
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

#[cfg(test)]
impl Drop for Ahead {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let (lock, wake) = &*self.plan;
        lock.lock().unwrap_or_else(|stuck| stuck.into_inner()).closed = true;
        wake.notify_all();
    }
}

/// How a fetch is getting on, shared between the thread doing it and the one watching it.
#[derive(Default)]
struct Transfer {
    arrived: AtomicU64,
    over: AtomicBool,
    /// The server no longer has the song.
    gone: AtomicBool,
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

/// How long a song that the server no longer has isn't asked for ahead of its turn. (What is
/// wanted is named every few seconds. When its turn comes it is asked for all the same.)
const GONE_FOR: Duration = Duration::from_secs(5 * 60);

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
/// fails or it goes quiet; it'll be asked for again if it's still wanted. True if the server no
/// longer has it.
///
/// The transfer runs on a thread of its own, because a read from a connection that has died
/// without closing never returns. This thread only watches, and so can always move on.
fn fetch(want: &Wanted, stop: &AtomicBool) -> bool {
    let transfer = Arc::new(Transfer::default());
    let (job, theirs) = (want.clone(), transfer.clone());
    let spawned = std::thread::Builder::new().name("fetch-ahead-transfer".into()).spawn(move || {
        bring(&job, &theirs);
        theirs.over.store(true, Ordering::Relaxed);
    });
    if spawned.is_err() {
        return false;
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
            return false;
        }
    }
    transfer.gone.load(Ordering::Relaxed)
}

fn bring(want: &Wanted, transfer: &Transfer) {
    let (arriving, kept) = (want.path.with_extension("fetch"), want.path.as_path());
    let step = |arrival, bytes: &[u8]| transfer.step(arrival, &arriving, kept, bytes);
    let came = (|| -> Option<bool> {
        // Given up by itself when its connection brings nothing for IDLE (PD1b): by then the
        // watcher has walked away, and a connection that died without closing would otherwise
        // keep this thread and its socket until the app closes.
        let opened = want.client.open_stream(&want.url, None, IDLE);
        transfer.gone.store(matches!(opened, Err(ApiError::NoFile)), Ordering::Relaxed);
        let (mut body, length) = opened.ok()?;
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
        Some(whole(got, length, want.least.bytes(&arriving)))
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
        let ada = "nexus-7-ab\nhttps://music.example.org\nada";
        let cache = SongCache::new(dir.clone());
        cache.scope(ada);
        let arriving = |song: &str| cache.file(song, 0, "fetch");
        fs::write(arriving("half"), b"xx").unwrap();
        SongCache::new(dir.clone());
        assert!(!arriving("half").exists());

        let (a, b, c) = (cache.file("song/a", 0, "flac"), cache.file("song-b", 320, "mp3"), cache.file("c", 0, ""));
        let whose = a.file_name().unwrap().to_str().unwrap().split_once('-').unwrap().0;
        assert_eq!(whose.len(), 16);
        let name = |song: &str, form: &str| format!("{whose}-{}.{form}", crate::ids::file_key(song));
        assert_eq!(a.file_name().unwrap().to_str().unwrap(), name("song/a", "raw.flac"));
        assert_eq!(b.file_name().unwrap().to_str().unwrap(), name("song-b", "320.mp3"));
        assert_eq!(c.file_name().unwrap().to_str().unwrap(), name("c", "raw.bin"));
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        for (path, age) in [(&a, 3), (&b, 2), (&c, 1)] {
            fs::write(path, vec![0u8; 1000]).unwrap();
            fs::File::options().write(true).open(path).unwrap().set_modified(old + std::time::Duration::from_secs(10 - age)).unwrap();
        }
        assert_eq!(cache.size(), 3000);
        fs::write(arriving("another"), vec![0u8; 2000]).unwrap();
        assert_eq!(cache.size(), 5000);
        assert_eq!(cache.completed_size(), 3000);
        assert!(ready(&a) && !ready(&dir.join("missing")));
        // The quick check goes by a list of the folder, not by asking about each file.
        assert!(cache.holds(&a) && cache.holds(&b) && !cache.holds(&dir.join("missing.raw.flac")));

        // Room for two: the oldest goes, unless it's being kept for playing.
        cache.trim(2000, &HashSet::from([a.clone()]));
        assert!(a.exists() && !b.exists() && c.exists());
        assert!(arriving("another").exists());
        // Played just now, it outlasts the other.
        touch(&a);
        cache.trim(1000, &HashSet::new());
        assert!(a.exists() && !c.exists());

        // A finished stream is kept under the song's name.
        let streamed = dir.join("stream-1.part");
        fs::write(&streamed, b"audio").unwrap();
        adopt(&streamed, &b);
        assert_eq!(fs::read(&b).unwrap(), b"audio");
        assert!(!b.with_extension("adopt").exists());
        // Another person's, or another music server's, song of the same id is another file.
        cache.scope("nexus-7-ab\nhttps://music.example.org\nbob");
        let theirs = cache.file("song-b", 320, "mp3");
        assert_ne!(theirs, b);
        assert!(!ready(&theirs));
        cache.scope("nexus-8-cd\nhttps://music.example.org\nbob");
        assert_ne!(cache.file("song-b", 320, "mp3"), theirs);
        cache.clear();
        assert_eq!(cache.size(), 0);
        let _ = fs::remove_dir_all(&dir);
    }

    /// The folder chosen for kept songs may hold a person's own music, or the app's downloads:
    /// none of it is counted, removed to make room, cleared, or tidied away at the start.
    #[test]
    fn nothing_but_kept_songs_is_removed_from_a_chosen_folder() {
        let dir = std::env::temp_dir().join(crate::config::temp_for(Path::new("nexus-songcache-chosen")));
        fs::create_dir_all(dir.join("Album")).unwrap();
        let key = crate::ids::file_key("song-a");
        let theirs = [
            "My song.flac".to_string(), "01 - Track.320.mp3".into(), "holiday.raw.jpg".into(), "notes.fetch".into(), "take.2.adopt".into(),
            // Downloads, as `downloads::fetch` names them.
            format!("{key}.mp3"), format!("{key}.recovered.mp3"), format!("{key}.mp3.7.part"),
            // Songs that 0.x kept in the same folder: before 0.41.6, and since.
            format!("{key}.raw.flac"), "75FIm1bAoAIbdLmsGLMnPD.320.mp3".into(), format!("882c6ecce451-{key}.raw.mp3"), format!("882c6ecce451-{key}.raw.fetch"),
        ];
        for name in &theirs {
            fs::write(dir.join(name), vec![0u8; 1000]).unwrap();
        }
        let all_there = |when: &str| for name in &theirs { assert!(dir.join(name).exists(), "{name} gone: {when}"); };
        let cache = SongCache::new(dir.clone());
        all_there("at the start");
        cache.scope("nexus-7-ab\nhttps://music.example.org\nada");
        let kept = cache.file("song-a", 0, "flac");
        fs::write(&kept, vec![0u8; 500]).unwrap();
        fs::write(kept.with_extension("fetch"), vec![0u8; 50]).unwrap();
        assert_eq!((cache.size(), cache.completed_size()), (550, 500));
        cache.trim(100, &HashSet::new());
        assert!(!kept.exists(), "room was to be made");
        all_there("room made");
        fs::write(&kept, vec![0u8; 500]).unwrap();
        cache.clear();
        assert!(!kept.exists() && !kept.with_extension("fetch").exists());
        all_there("cleared");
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

    /// An MP3 made from a song of 24 kHz or less stops at 160 kbps, whatever was asked for: it is
    /// whole at that, and one that stopped half-way is still told by it.
    #[test]
    fn a_conversion_is_judged_by_the_rate_it_came_at() {
        let file = std::env::temp_dir().join(crate::config::temp_for(Path::new("nexus-least.mp3")));
        let least = |bytes: &[u8], kbps| {
            fs::write(&file, bytes).unwrap();
            Least { seconds: 100, kbps }.bytes(&file)
        };
        let tagged = |frame: &[u8]| [&b"ID3\x04\0\0\0\0\x01\x02"[..], &[0xff; 130], &[0; 7], frame, &[0; 50]].concat();
        // MPEG 1 at 320; MPEG 2 at 160 and at 96; MPEG 2.5 at 64.
        for (frame, asked, wanted) in [([0xff, 0xfb, 0xe0], 320, 320), ([0xff, 0xf3, 0xe0], 320, 160), ([0xff, 0xf3, 0xe0], 96, 96), ([0xff, 0xf3, 0xa0], 96, 96), ([0xff, 0xe3, 0x80], 128, 64)] {
            let mut bytes = tagged(&frame);
            assert_eq!(least(&bytes, asked), 100 * wanted * 100, "{frame:x?} asked for at {asked}");
            bytes.drain(..147);
            assert_eq!(least(&bytes, asked), 100 * wanted * 100, "{frame:x?}, no tag");
        }
        assert_eq!(least(b"nothing of the kind", 320), 100 * 320 * 100);
        assert_eq!(least(include_bytes!("../tests/fixtures/half-second.mp3"), 320), 100 * 32 * 100, "its first frame says 56, and holds no music");
        assert_eq!(Least::default().bytes(&file), 0, "a file as it is says its length itself");
        fs::remove_file(&file).unwrap();
        assert_eq!(Least { seconds: 100, kbps: 128 }.bytes(&file), 100 * 128 * 100);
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

    /// A song further on in the queue that the server no longer has (a flow has filled itself
    /// again) is asked for once, and not again every few seconds until its turn. One that
    /// failed in another way is.
    #[test]
    fn a_song_that_is_gone_is_not_fetched_ahead_again_and_again() {
        let dir = std::env::temp_dir().join(crate::config::temp_for(Path::new("nexus-songcache-gone")));
        fs::create_dir_all(&dir).unwrap();
        let asked = Arc::new(Mutex::new(Vec::new()));
        let heard = asked.clone();
        let address = crate::subsonic::fake::server(move |target, _, stream| {
            let gone = target.contains("id=gone&") || target.ends_with("id=gone");
            heard.lock().unwrap().push(if gone { "gone" } else { "broken" });
            if gone { return crate::subsonic::fake::gone(stream); }
            let _ = stream.write_all(b"HTTP/1.1 500 Oh\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        });
        let client = Client::new(&address, "walker", "fixture");
        let ahead = Ahead::new();
        for _ in 0..3 {
            ahead.want(["gone", "broken"].map(|id| Wanted {
                client: client.clone(), url: client.stream_url(id, 0, 0), path: dir.join(format!("{id}.raw.mp3")), least: Least::default(),
            }).into());
            let until = Instant::now() + Duration::from_secs(10);
            loop {
                let plan = ahead.plan.0.lock().unwrap();
                if plan.wanted.is_empty() && plan.busy.is_none() { break; }
                drop(plan);
                assert!(Instant::now() < until, "the fetch ahead never got to the end");
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        assert_eq!(*asked.lock().unwrap(), ["gone", "broken", "broken", "broken"]);
        let _ = fs::remove_dir_all(&dir);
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
        let wanted = || vec![Wanted { client: client.clone(), url: client.stream_url("b", 0, 0), path: path.clone(), least: Least::default() }];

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
        let wanted = || vec![Wanted { client: client.clone(), url: client.stream_url("c", 0, 0), path: path.clone(), least: Least::default() }];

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
        let wanted = || vec![Wanted { client: client.clone(), url: client.stream_url("d", 0, 0), path: path.clone(), least: Least::default() }];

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
        ahead.want(vec![Wanted { client: client.clone(), url: client.stream_url("e", 0, 0), path: path.clone(), least: Least::default() }]);
        let until = Instant::now() + IDLE * 4 + Duration::from_secs(10);
        while !ready(&path) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(fs::read(&path).unwrap_or_default(), *body, "the slow song was not kept whole");
        assert!(began.elapsed() > IDLE, "the song came faster than IDLE: this proves nothing");
        let _ = fs::remove_dir_all(&dir);
    }
}
