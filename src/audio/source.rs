//! A seekable byte source for the decoder, backed by an HTTP download.
//!
//! The track downloads sequentially into a temporary file while the decoder reads from the
//! same file. Reads that land far ahead of the download (the tail of the file while probing,
//! or a user seek) are answered with small HTTP range requests instead of waiting for
//! everything in between.
//!
//! Connections go quiet without closing (a laptop changing networks, a router dropping a
//! long transfer), so nothing here waits on one for ever. A download that stops arriving is
//! started again from where it had got to, and whoever is waiting for bytes waits in short
//! steps, so the audio engine can be told to do something else in the meantime.

use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

use symphonia::core::io::MediaSource;

use crate::subsonic::Client;

/// Reads further ahead of the download than this are served by a range request.
const SIDE_THRESHOLD: u64 = 768 * 1024;
const SIDE_CHUNK_MIN: u64 = 64 * 1024;
const SIDE_CHUNK_MAX: u64 = 4 * 1024 * 1024;
/// A download that has brought nothing for this long is taken to be stuck and is asked for
/// again from where it stopped, this many times before giving up.
const STALL_RESTART: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 10 });
const STALL_RESTARTS: u32 = 3;
/// How long a stream that can't be picked up part-way (a conversion, a radio station, a small
/// out-of-order fetch) may bring nothing before it's given up on.
const STALL_GIVE_UP: Duration = Duration::from_secs(if cfg!(test) { 2 } else { 20 });
/// How long a connection may bring nothing before it is let go of by itself (PD1e): bytes
/// arriving, however few, start it again, so it never limits a whole song or station. It is
/// well above the two limits above, so those still decide what a listener hears; this one only
/// ends a try that has already been given up on, whose connection died without closing, so its
/// thread and connection are not held until the far side closes them.
const IDLE: Duration = Duration::from_secs(if cfg!(test) { 4 } else { 60 });
const _: () = assert!(STALL_RESTART.as_secs() < STALL_GIVE_UP.as_secs() && STALL_GIVE_UP.as_secs() < IDLE.as_secs());
/// How often something waiting for bytes looks up to see whether it should stop waiting.
const WAIT_STEP: Duration = Duration::from_millis(50);
/// How much of a live stream is held ahead of the decoder before the download waits, and how
/// much already-played audio is kept behind it.
const LIVE_AHEAD: usize = 2 * 1024 * 1024;
const LIVE_BEHIND: u64 = 256 * 1024;

static NEXT_FILE_ID: AtomicU64 = AtomicU64::new(0);

/// A way to tell the audio engine's thread to stop waiting for a download. It waits for bytes
/// inside the decoder, which can't be paused half-way through a read; raising this makes the
/// read fail instead, so the thread gets back to the command that's waiting for it.
#[derive(Default)]
pub struct Interrupt {
    /// Commands sent to the engine that it hasn't picked up yet.
    waiting: AtomicUsize,
    engine: OnceLock<ThreadId>,
}

impl Interrupt {
    /// Called once, on the thread whose waits may be cut short.
    pub fn claim(&self) {
        let _ = self.engine.set(std::thread::current().id());
    }

    pub fn raise(&self) {
        self.waiting.fetch_add(1, Ordering::Relaxed);
    }

    pub fn lower(&self) {
        let _ = self.waiting.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_sub(1));
    }

    pub fn raised(&self) -> bool {
        self.waiting.load(Ordering::Relaxed) > 0
    }

    /// Whether the thread asking is the engine's and has a command waiting. Tracks are opened
    /// on other threads, and those are left to finish.
    fn stops_this_thread(&self) -> bool {
        self.raised() && self.engine.get() == Some(&std::thread::current().id())
    }
}

fn interrupted() -> io::Error {
    io::Error::other("interrupted by a new command")
}

struct State {
    /// Set once the response headers have arrived (or the request failed).
    opened: bool,
    downloaded: u64,
    total: Option<u64>,
    done: bool,
    error: Option<String>,
    /// Which attempt at the download is the live one. An earlier attempt that wakes up after
    /// being given up on sees a different number and leaves everything alone.
    attempt: u64,
    /// When bytes last arrived, and how many times in a row the download has been started
    /// again without any arriving.
    progressed: Instant,
    restarts: u32,
    /// Whether the connection now open has brought any bytes since it answered. One that
    /// brings none at all ends the try, as a dropped one does (PD1e): a file sent as stored after
    /// `STALL_RESTART`, a conversion after the `STALL_GIVE_UP` it always had for its first bytes.
    brought: bool,
    /// How much had arrived when the try was ended for going quiet. If the same connection
    /// then brings more and closes cleanly, the song arrived after all.
    ended_at: Option<u64>,
    /// What a read that gave up by itself said (a station gone quiet, a far-off part given up
    /// on), which is not the download's own `error`: so a song that could not be opened is said
    /// in those words, not the decoder's (P2).
    said: Option<String>,
    /// For a live stream: the stretch of it currently held in memory, and where in the
    /// stream that stretch begins. (A live stream never ends, so it can't go in a file.)
    held: VecDeque<u8>,
    held_from: u64,
}

struct Shared {
    client: Client,
    url: String,
    /// Raw files can be range-requested; transcoded streams can't. Set as well when a
    /// conversion was asked for and the server sent the file itself (see `size`).
    ranged: AtomicBool,
    /// When a conversion is asked for: the size of the song's file on the server, if known.
    /// An answer exactly that long that takes byte ranges is the file itself, not converted.
    size: u64,
    /// An internet radio stream: endless, kept in memory, and it may announce song titles.
    live: bool,
    title: Arc<Mutex<String>>,
    path: PathBuf,
    /// Where to keep a copy once the whole track has arrived, if it's to be kept, and the
    /// fewest bytes the whole track can be (for a conversion, whose length isn't announced).
    keep: Option<(PathBuf, u64)>,
    state: Mutex<State>,
    progress: Condvar,
    cancel: AtomicBool,
    /// Something went wrong fetching this track, as against decoding it.
    trouble: AtomicBool,
    /// The try ended because its connection went silent: the no-bytes rule in `watch`, or the
    /// idle limit on the connection itself. Its retry is `after_silence` (PD1f).
    silent: AtomicBool,
    /// This is a retry of a try of the same song that ended because its connection went
    /// silent. The server has by then been converting the song for `STALL_GIVE_UP` or more, so
    /// a conversion that still brings nothing at all is given `STALL_RESTART`, as files sent as
    /// stored are (PD1f). A first try keeps `STALL_GIVE_UP`.
    after_silence: bool,
    interrupt: Arc<Interrupt>,
    /// While set, the source claims it can't seek. See `Download::hold_seeking`.
    seek_held: AtomicBool,
}

impl Shared {
    fn ranged(&self) -> bool {
        self.ranged.load(Ordering::Relaxed)
    }

    /// Looks at whether the download has gone quiet, and does something about it: a file
    /// that can be asked for from the middle is asked for again from where it stopped, and
    /// anything else is given up on so that whoever plays it can start it over.
    fn watch(self: &Arc<Self>, state: &mut State) {
        let quiet = state.progressed.elapsed();
        if !state.opened || state.done || state.error.is_some() || self.live || quiet < STALL_RESTART {
            return;
        }
        // A connection that has brought nothing at all since it answered is as good as dropped:
        // the try ends, as a dropped one does, rather than asking again and again (PD1e). A file
        // sent as stored is asked again at STALL_RESTART anyway; a conversion was always given
        // STALL_GIVE_UP for its first bytes, and keeps it on a first try. Asked for again after a
        // try that went silent, it has STALL_RESTART too (PD1f).
        if !state.brought {
            if self.ranged() || self.after_silence || quiet >= STALL_GIVE_UP {
                self.end_try(state);
            }
            return;
        }
        if self.ranged() && state.restarts < STALL_RESTARTS {
            state.attempt += 1;
            state.restarts += 1;
            state.progressed = Instant::now();
            let (worker, attempt) = (self.clone(), state.attempt);
            let spawned = std::thread::Builder::new().name("download".into()).spawn(move || download_loop(&worker, attempt));
            if spawned.is_ok() {
                return;
            }
        }
        if self.ranged() || quiet >= STALL_GIVE_UP {
            self.end_try(state);
        }
    }

    /// Ends the try for going quiet: whoever plays it starts it over.
    fn end_try(&self, state: &mut State) {
        state.error = Some("The connection to the server went quiet.".into());
        state.ended_at = Some(state.downloaded);
        self.trouble.store(true, Ordering::Relaxed);
        self.silent.store(true, Ordering::Relaxed);
        self.progress.notify_all();
    }
}

/// Owns one track's download. Dropping it cancels the transfer and deletes the file.
pub struct Download {
    shared: Arc<Shared>,
}

impl Download {
    pub fn start(
        client: Client,
        url: String,
        ranged: bool,
        size: u64,
        live: bool,
        after_silence: bool,
        dir: &std::path::Path,
        keep: Option<(PathBuf, u64)>,
        interrupt: Arc<Interrupt>,
    ) -> Download {
        let id = NEXT_FILE_ID.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!("stream-{}-{id}.part", std::process::id()));
        let shared = Arc::new(Shared {
            client,
            url,
            ranged: AtomicBool::new(ranged),
            size,
            live,
            title: Arc::new(Mutex::new(String::new())),
            path,
            keep,
            state: Mutex::new(State {
                opened: false,
                downloaded: 0,
                total: None,
                done: false,
                error: None,
                attempt: 0,
                progressed: Instant::now(),
                restarts: 0,
                brought: false,
                ended_at: None,
                said: None,
                held: VecDeque::new(),
                held_from: 0,
            }),
            progress: Condvar::new(),
            cancel: AtomicBool::new(false),
            trouble: AtomicBool::new(false),
            silent: AtomicBool::new(false),
            after_silence,
            interrupt,
            seek_held: AtomicBool::new(false),
        });
        let worker = shared.clone();
        std::thread::Builder::new()
            .name("download".into())
            .spawn(move || if worker.live { live_loop(&worker) } else { download_loop(&worker, 0) })
            .expect("failed to start a download thread");
        Download { shared }
    }

    /// Checks that the download is still arriving, starting it again if it has gone quiet.
    /// The engine calls this now and then, so a stuck download is noticed while there is
    /// still audio in hand, not when it runs out.
    pub fn watch(&self) {
        let mut state = self.shared.state.lock().unwrap();
        self.shared.watch(&mut state);
    }

    /// Whether the file can be asked for by byte range, which is what seeking in it needs.
    /// Known once `reader` has given a reader.
    pub fn ranged(&self) -> bool {
        self.shared.ranged()
    }

    /// Whether what went wrong with this track was fetching it.
    pub fn troubled(&self) -> bool {
        self.shared.trouble.load(Ordering::Relaxed)
    }

    /// Whether the try ended because its connection went silent (see `Shared::silent`).
    pub fn went_silent(&self) -> bool {
        self.shared.silent.load(Ordering::Relaxed)
    }

    /// What went wrong fetching this track, in the words a person is told (P2): what a read
    /// that gave up by itself said, else the download's own error. None if nothing did.
    pub fn failure(&self) -> Option<String> {
        let state = self.shared.state.lock().unwrap();
        state.said.clone().or_else(|| state.error.clone())
    }

    /// Makes the source report itself unseekable until `allow_seeking` is called.
    ///
    /// When a file is first opened the decoder library looks for tags at its very end, if it
    /// can seek there. Over HTTP that is a second request before any audio arrives, for tags
    /// nobody needs: the server already told us the song's details.
    pub fn hold_seeking(&self) {
        self.shared.seek_held.store(true, Ordering::Relaxed);
    }

    pub fn allow_seeking(&self) {
        self.shared.seek_held.store(false, Ordering::Relaxed);
    }

    /// What a radio station says it's playing; empty if it hasn't said.
    pub fn title(&self) -> String {
        self.shared.title.lock().unwrap().clone()
    }

    pub fn reader(&self) -> io::Result<SourceReader> {
        // The file is created by the download thread; wait for that before opening it.
        let mut state = self.shared.state.lock().unwrap();
        while !state.opened {
            state = self.shared.progress.wait(state).unwrap();
        }
        if let Some(err) = &state.error {
            return Err(io::Error::other(err.clone()));
        }
        drop(state);
        Ok(SourceReader {
            file: if self.shared.live { None } else { Some(File::open(&self.shared.path)?) },
            shared: self.shared.clone(),
            pos: 0,
            file_pos: 0,
            side: None,
            side_chunk: SIDE_CHUNK_MIN,
        })
    }
}

impl Drop for Download {
    fn drop(&mut self) {
        self.shared.cancel.store(true, Ordering::Relaxed);
        self.shared.progress.notify_all();
        // The download thread also removes the file on exit; whichever runs last wins.
        let _ = fs::remove_file(&self.shared.path);
    }
}

/// Waits a little before trying again, unless the track is dropped in the meantime.
fn pause_before_retry(shared: &Shared, failures: u64) {
    let until = Instant::now() + Duration::from_millis(600 * failures);
    while Instant::now() < until && !shared.cancel.load(Ordering::Relaxed) {
        std::thread::sleep(WAIT_STEP);
    }
}

/// Brings the file down, from where the last attempt got to. `attempt` is which attempt this
/// is: once the download has been started again by `watch`, an earlier attempt stops.
fn download_loop(shared: &Arc<Shared>, attempt: u64) {
    let opened = if attempt == 0 {
        OpenOptions::new().create(true).write(true).truncate(true).open(&shared.path)
    } else {
        OpenOptions::new().write(true).open(&shared.path)
    };
    let mut file = match opened {
        Ok(f) => f,
        Err(e) => return finish(shared, attempt, Some(format!("Couldn't create a buffer file: {e}"))),
    };
    let mut failures = 0;
    let mut buf = vec![0u8; 64 * 1024];
    'request: loop {
        let offset = {
            let state = shared.state.lock().unwrap();
            if state.attempt != attempt {
                return;
            }
            state.downloaded
        };
        if shared.cancel.load(Ordering::Relaxed) {
            drop(file);
            let _ = fs::remove_file(&shared.path);
            return;
        }
        if let Err(e) = file.seek(SeekFrom::Start(offset)) {
            return finish(shared, attempt, Some(format!("Couldn't buffer the track: {e}")));
        }
        let range = (offset > 0).then_some((offset, None));
        let (mut body, length, ranges) = match shared.client.open_stream_ranges(&shared.url, range, IDLE) {
            Ok(v) => v,
            Err(e) => {
                failures += 1;
                // Before anything has come at all there's no point lingering: whoever asked
                // for the track decides whether to ask again, and tells the listener.
                if failures > 4 || offset == 0 || !shared.ranged() {
                    return finish(shared, attempt, Some(e.to_string()));
                }
                pause_before_retry(shared, failures);
                continue 'request;
            }
        };
        {
            let mut state = shared.state.lock().unwrap();
            if state.attempt != attempt {
                return;
            }
            if !state.opened {
                state.opened = true;
                // Asked for a conversion, the server sent the file as it is, as Navidrome does
                // when it's already within the limit: then it's played like a file asked for
                // as itself, sought in by byte range. Anything less clear, and it isn't.
                if shared.size > 0 && length == Some(shared.size) && ranges {
                    shared.ranged.store(true, Ordering::Relaxed);
                }
                state.total = if shared.ranged() { length } else { None };
            }
            state.progressed = Instant::now();
            state.brought = false;
            shared.progress.notify_all();
        }
        loop {
            if shared.cancel.load(Ordering::Relaxed) {
                drop(file);
                let _ = fs::remove_file(&shared.path);
                return;
            }
            match body.read(&mut buf) {
                Ok(0) => return finish(shared, attempt, None),
                Ok(n) => {
                    // Written with the state held, so an attempt that has been given up on
                    // can never add to the file behind the one that replaced it.
                    let mut state = shared.state.lock().unwrap();
                    if state.attempt != attempt {
                        return;
                    }
                    if let Err(e) = file.write_all(&buf[..n]) {
                        drop(state);
                        return finish(shared, attempt, Some(format!("Couldn't buffer the track: {e}")));
                    }
                    state.downloaded += n as u64;
                    state.progressed = Instant::now();
                    state.brought = true;
                    state.restarts = 0;
                    failures = 0;
                    shared.progress.notify_all();
                }
                Err(e) => {
                    failures += 1;
                    if failures > 4 || !shared.ranged() {
                        // The idle limit ending a connection that went silent is not a drop.
                        return finish_as(shared, attempt, Some(format!("The connection dropped: {e}")), timed_out(&e));
                    }
                    pause_before_retry(shared, failures);
                    continue 'request;
                }
            }
        }
    }
}

/// Feeds a live stream into memory, pausing whenever the decoder falls far enough behind.
fn live_loop(shared: &Shared) {
    let (mut body, _) = match shared.client.open_live(&shared.url, &shared.title, IDLE) {
        Ok(v) => v,
        Err(e) => return finish(shared, 0, Some(e.to_string())),
    };
    {
        let mut state = shared.state.lock().unwrap();
        state.opened = true;
        state.progressed = Instant::now();
        shared.progress.notify_all();
    }
    let mut buf = vec![0u8; 16 * 1024];
    loop {
        match body.read(&mut buf) {
            // A station doesn't end. This one went away, and is rejoined by whoever plays it.
            Ok(0) => return finish(shared, 0, Some("The station's stream ended.".into())),
            Ok(n) => {
                let mut state = shared.state.lock().unwrap();
                while state.held.len() > LIVE_AHEAD && !shared.cancel.load(Ordering::Relaxed) {
                    let (next, _) = shared.progress.wait_timeout(state, Duration::from_millis(250)).unwrap();
                    state = next;
                }
                if shared.cancel.load(Ordering::Relaxed) {
                    return;
                }
                state.held.extend(&buf[..n]);
                state.downloaded += n as u64;
                state.brought = true;
                shared.progress.notify_all();
            }
            Err(e) => return finish(shared, 0, Some(format!("The station's stream dropped: {e}"))),
        }
    }
}

/// Whether a read failed because the connection's idle limit ran out: it went silent.
fn timed_out(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::TimedOut
        || e.get_ref().and_then(|inner| inner.downcast_ref::<ureq::Error>()).is_some_and(|inner| matches!(inner, ureq::Error::Timeout(_)))
}

fn finish(shared: &Shared, attempt: u64, error: Option<String>) {
    finish_as(shared, attempt, error, false)
}

/// Ends the try `attempt`: well if there is no `error`. `silent` says the error was the
/// connection going silent (see `Shared::silent`).
fn finish_as(shared: &Shared, attempt: u64, error: Option<String>, silent: bool) {
    let mut state = shared.state.lock().unwrap();
    if state.attempt != attempt {
        return;
    }
    if state.error.is_some() {
        // A try already ended stays ended: its connection closing late, with nothing more,
        // is no end of the song, and is not to be kept. But if that same connection brought
        // more after the try was ended and then closed cleanly, the song arrived after all:
        // a good end, so the next song follows as it would have (PD1e).
        let grew = state.ended_at.is_some_and(|at| state.downloaded > at);
        if error.is_some() || !grew {
            return;
        }
        state.error = None;
        state.ended_at = None;
        shared.trouble.store(false, Ordering::Relaxed);
        shared.silent.store(false, Ordering::Relaxed);
    }
    state.opened = true;
    match error {
        // A short read on a known-length file is an error; treat clean EOF as completion.
        None => {
            // All of it: not a file that ended short of the length it was said to have, and
            // not a conversion (which has no announced length) that stopped well before the
            // song could have been over.
            let least = shared.keep.as_ref().map_or(0, |(_, least)| *least);
            let whole = state.downloaded > 0
                && state.total.is_none_or(|total| total == state.downloaded)
                && (shared.ranged() || state.downloaded >= least);
            state.done = true;
            state.total = Some(state.downloaded);
            if let (true, false, Some((keep, _))) = (whole, shared.live, &shared.keep) {
                crate::songcache::adopt(&shared.path, keep);
            }
        }
        Some(e) => {
            state.error = Some(e);
            shared.trouble.store(true, Ordering::Relaxed);
            if silent {
                shared.silent.store(true, Ordering::Relaxed);
            }
        }
    }
    shared.progress.notify_all();
}

/// A small stretch of the file fetched out of order, arriving on a thread of its own.
struct Side {
    start: u64,
    len: u64,
    data: Mutex<SideData>,
    arrived: Condvar,
    /// Nobody wants it any more.
    dropped: AtomicBool,
}

#[derive(Default)]
struct SideData {
    bytes: Vec<u8>,
    error: Option<String>,
}

fn fetch_side(shared: &Shared, side: &Side) {
    let end = side.start + side.len - 1;
    let result = (|| -> Result<(), String> {
        let (mut body, _) = shared.client.open_stream_idle(&shared.url, Some((side.start, Some(end))), IDLE).map_err(|e| e.to_string())?;
        let mut buf = vec![0u8; 32 * 1024];
        loop {
            if side.dropped.load(Ordering::Relaxed) || shared.cancel.load(Ordering::Relaxed) {
                return Ok(());
            }
            match body.read(&mut buf).map_err(|e| format!("The connection dropped: {e}"))? {
                0 => break,
                n => {
                    let mut data = side.data.lock().unwrap();
                    let room = (side.len as usize).saturating_sub(data.bytes.len());
                    data.bytes.extend_from_slice(&buf[..n.min(room)]);
                    side.arrived.notify_all();
                    if data.bytes.len() as u64 >= side.len {
                        return Ok(());
                    }
                }
            }
        }
        Err("The server sent less of the file than was asked for.".into())
    })();
    if let Err(reason) = result {
        side.data.lock().unwrap().error = Some(reason);
        side.arrived.notify_all();
    }
}

pub struct SourceReader {
    shared: Arc<Shared>,
    /// `None` for a live stream, which is read from memory.
    file: Option<File>,
    pos: u64,
    /// Where the file handle's cursor currently is, to skip redundant seeks.
    file_pos: u64,
    /// A chunk fetched out of band.
    side: Option<Arc<Side>>,
    side_chunk: u64,
}

impl SourceReader {
    fn read_side(&mut self, buf: &mut [u8], total: u64) -> io::Result<usize> {
        let hit = self.side.as_ref().is_some_and(|side| self.pos >= side.start && self.pos < side.start + side.len);
        if !hit {
            if let Some(old) = self.side.take() {
                old.dropped.store(true, Ordering::Relaxed);
            }
            let len = self.side_chunk.min(total - self.pos);
            let side = Arc::new(Side {
                start: self.pos,
                len,
                data: Mutex::default(),
                arrived: Condvar::new(),
                dropped: AtomicBool::new(false),
            });
            let (shared, fetching) = (self.shared.clone(), side.clone());
            std::thread::Builder::new().name("download-part".into()).spawn(move || fetch_side(&shared, &fetching))?;
            self.side = Some(side);
            // Sequential reads through side chunks mean a seek is playing out: fetch more per trip.
            self.side_chunk = (self.side_chunk * 2).min(SIDE_CHUNK_MAX);
        }
        let Some(side) = self.side.clone() else { return Err(io::Error::other("no fetch under way")) };
        let from = (self.pos - side.start) as usize;
        let mut data = side.data.lock().unwrap();
        let (mut had, mut since) = (data.bytes.len(), Instant::now());
        // What went wrong, in a form that makes the next read ask again from scratch.
        let give_up = |reader: &mut SourceReader, reason: String| {
            side.dropped.store(true, Ordering::Relaxed);
            reader.side = None;
            reader.shared.trouble.store(true, Ordering::Relaxed);
            reader.shared.state.lock().unwrap().said = Some(reason.clone());
            Err(io::Error::other(reason))
        };
        loop {
            if data.bytes.len() > from {
                let n = buf.len().min(data.bytes.len() - from);
                buf[..n].copy_from_slice(&data.bytes[from..from + n]);
                self.pos += n as u64;
                return Ok(n);
            }
            if let Some(reason) = data.error.clone() {
                drop(data);
                return give_up(self, reason);
            }
            if self.shared.interrupt.stops_this_thread() {
                return Err(interrupted());
            }
            if self.shared.cancel.load(Ordering::Relaxed) {
                return Err(io::Error::other("cancelled"));
            }
            data = side.arrived.wait_timeout(data, WAIT_STEP).unwrap().0;
            if data.bytes.len() != had {
                (had, since) = (data.bytes.len(), Instant::now());
            } else if since.elapsed() > STALL_GIVE_UP {
                drop(data);
                return give_up(self, "The connection to the server went quiet.".into());
            }
        }
    }
}

impl Read for SourceReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let mut waited_since: Option<Instant> = None;
        let mut state = self.shared.state.lock().unwrap();
        loop {
            if self.shared.live && self.pos < state.downloaded {
                if self.pos < state.held_from {
                    return Err(io::Error::other("that part of the live stream is gone"));
                }
                let skip = (self.pos - state.held_from) as usize;
                let n = buf.len().min(state.held.len() - skip);
                for (slot, byte) in buf[..n].iter_mut().zip(state.held.iter().skip(skip)) {
                    *slot = *byte;
                }
                self.pos += n as u64;
                // Let go of what has been played, and wake the download if it was waiting.
                let stale = (self.pos - state.held_from).saturating_sub(LIVE_BEHIND) as usize;
                if stale > 0 {
                    state.held.drain(..stale);
                    state.held_from += stale as u64;
                    self.shared.progress.notify_all();
                }
                return Ok(n);
            }
            if self.pos < state.downloaded {
                let Some(file) = self.file.as_mut() else {
                    return Err(io::Error::other("no buffer file"));
                };
                let available = (state.downloaded - self.pos) as usize;
                drop(state);
                if self.file_pos != self.pos {
                    file.seek(SeekFrom::Start(self.pos))?;
                }
                let want = buf.len().min(available);
                let n = file.read(&mut buf[..want])?;
                self.pos += n as u64;
                self.file_pos = self.pos;
                return Ok(n);
            }
            if state.done {
                return Ok(0);
            }
            if let Some(err) = &state.error {
                return Err(io::Error::other(err.clone()));
            }
            if self.shared.cancel.load(Ordering::Relaxed) {
                return Err(io::Error::other("cancelled"));
            }
            if self.shared.interrupt.stops_this_thread() {
                return Err(interrupted());
            }
            if let Some(total) = state.total {
                if self.pos >= total {
                    return Ok(0);
                }
                if self.shared.ranged() && self.pos - state.downloaded > SIDE_THRESHOLD {
                    drop(state);
                    return self.read_side(buf, total);
                }
            }
            let before = state.downloaded;
            state = self.shared.progress.wait_timeout(state, WAIT_STEP).unwrap().0;
            // Out of bytes to hand over: see that the download hasn't gone quiet.
            self.shared.watch(&mut state);
            if state.downloaded != before {
                waited_since = None;
            } else if self.shared.live {
                let since = *waited_since.get_or_insert_with(Instant::now);
                // A station that has sent nothing since it answered: as good as dropped (PD1e).
                if since.elapsed() > if state.brought { STALL_GIVE_UP } else { STALL_RESTART } {
                    self.shared.trouble.store(true, Ordering::Relaxed);
                    let words = "The station's stream went quiet.";
                    state.said = Some(words.into());
                    return Err(io::Error::other(words));
                }
            }
        }
    }
}

impl Seek for SourceReader {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        let target = match from {
            SeekFrom::Start(n) => n as i128,
            SeekFrom::Current(n) => self.pos as i128 + n as i128,
            SeekFrom::End(n) => {
                let total = self.byte_len().ok_or_else(|| {
                    io::Error::new(io::ErrorKind::Unsupported, "stream length unknown")
                })?;
                total as i128 + n as i128
            }
        };
        if target < 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "seek before start"));
        }
        self.pos = target as u64;
        Ok(self.pos)
    }
}

impl MediaSource for SourceReader {
    fn is_seekable(&self) -> bool {
        self.shared.ranged() && !self.shared.seek_held.load(Ordering::Relaxed)
    }

    fn byte_len(&self) -> Option<u64> {
        let state = self.shared.state.lock().unwrap();
        if self.shared.ranged() || state.done { state.total } else { None }
    }
}

/// Deletes buffer files left behind by a previous run that didn't exit cleanly.
pub fn clean_stale(dir: &std::path::Path) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        if entry.file_name().to_string_lossy().ends_with(".part") {
            let _ = fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::net::{TcpListener, TcpStream};

    type Range = Option<(usize, Option<usize>)>;

    /// A web server for one test. `handle` is given each connection in turn: which one it is
    /// (0 for the first), the byte range asked for, and the connection to answer on.
    fn server(handle: impl Fn(usize, Range, &mut TcpStream) + Send + Sync + 'static) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}/song", listener.local_addr().unwrap());
        let handle = Arc::new(handle);
        std::thread::spawn(move || {
            for (index, stream) in listener.incoming().flatten().enumerate() {
                let handle = handle.clone();
                std::thread::spawn(move || {
                    let mut stream = stream;
                    let mut lines = BufReader::new(stream.try_clone().unwrap());
                    let mut range = None;
                    loop {
                        let mut line = String::new();
                        if lines.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                            break;
                        }
                        if let Some(value) = line.to_lowercase().strip_prefix("range: bytes=") {
                            let (from, to) = value.trim().split_once('-').unwrap();
                            range = Some((from.parse().unwrap(), to.parse().ok()));
                        }
                    }
                    handle(index, range, &mut stream);
                });
            }
        });
        address
    }

    fn head(stream: &mut TcpStream, status: &str, length: Option<usize>) {
        let length = length.map(|n| format!("Content-Length: {n}\r\n")).unwrap_or_default();
        let _ = write!(stream, "HTTP/1.1 {status}\r\nContent-Type: audio/flac\r\n{length}Connection: close\r\n\r\n");
    }

    /// Keeps a connection open and silent, the way a dead one looks from this end.
    fn go_quiet(stream: &mut TcpStream) {
        let _ = stream.flush();
        std::thread::sleep(Duration::from_secs(30));
    }

    /// Keeps a connection open and silent until the app lets go of it, then says which
    /// connection it was (and the range it asked for) over `let_go`.
    fn hold(stream: &mut TcpStream, index: usize, range: Range, let_go: &Mutex<std::sync::mpsc::Sender<(usize, Range, Instant)>>) {
        let _ = stream.flush();
        let since = Instant::now();
        let mut nothing = [0u8; 64];
        while matches!(stream.read(&mut nothing), Ok(1..)) {}
        let _ = let_go.lock().unwrap().send((index, range, since));
    }

    fn song(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i * 31 % 251) as u8).collect()
    }

    fn start(url: String, ranged: bool, keep: Option<(PathBuf, u64)>, interrupt: Arc<Interrupt>) -> (Download, PathBuf) {
        let dir = std::env::temp_dir().join(format!("nexus-source-test-{}-{}", std::process::id(), NEXT_FILE_ID.fetch_add(1, Ordering::Relaxed)));
        fs::create_dir_all(&dir).unwrap();
        let client = Client::new("http://127.0.0.1:9", "someone", "secret");
        (Download::start(client, url, ranged, 0, false, false, &dir, keep, interrupt), dir)
    }

    #[test]
    fn a_conversion_is_taken_for_the_file_itself_only_when_the_answer_says_so() {
        // What a server sends when asked for a conversion of a file of 1,000 bytes: how long
        // it says the answer is, whether it takes byte ranges, and the size the app was told.
        let cases = [
            // The file as it is: its own length, and ranges taken.
            (Some(1000), true, 1000, true),
            // A conversion with a length estimated, or one kept by the server: no ranges, or
            // another length.
            (Some(1000), false, 1000, false),
            (Some(900), true, 1000, false),
            // No length said, or no size known: as before, a conversion.
            (None, true, 1000, false),
            (None, false, 1000, false),
            (Some(1000), true, 0, false),
        ];
        for (length, ranges, size, whole) in cases {
            let url = server(move |_, _, stream| {
                let said = length.map(|n| format!("Content-Length: {n}\r\n")).unwrap_or_default();
                let ranges = if ranges { "bytes" } else { "none" };
                let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: audio/mpeg\r\n{said}Accept-Ranges: {ranges}\r\nConnection: close\r\n\r\n");
                let _ = stream.write_all(&song(length.unwrap_or(1000)));
            });
            let dir = std::env::temp_dir().join(format!("nexus-source-test-{}-{}", std::process::id(), NEXT_FILE_ID.fetch_add(1, Ordering::Relaxed)));
            fs::create_dir_all(&dir).unwrap();
            let client = Client::new("http://127.0.0.1:9", "someone", "secret");
            let download = Download::start(client, url, false, size, false, false, &dir, None, Arc::default());
            let mut reader = download.reader().unwrap();
            assert_eq!(download.ranged(), whole, "{length:?}, ranges {ranges}, size {size}");
            let mut all = Vec::new();
            reader.read_to_end(&mut all).unwrap();
            assert_eq!(all.len(), length.unwrap_or(1000));
            drop(download);
            let _ = fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn picks_up_a_download_that_went_quiet() {
        let content = song(300_000);
        let served = content.clone();
        let url = server(move |index, range, stream| match (index, range) {
            // The first connection brings a third of the file, then nothing more.
            (0, None) => {
                head(stream, "200 OK", Some(served.len()));
                let _ = stream.write_all(&served[..100_000]);
                go_quiet(stream);
            }
            // Asked again from where that stopped, the server sends the rest.
            (_, Some((from, None))) => {
                head(stream, "206 Partial Content", Some(served.len() - from));
                let _ = stream.write_all(&served[from..]);
            }
            _ => go_quiet(stream),
        });
        let (download, dir) = start(url, true, None, Arc::default());
        let began = Instant::now();
        let mut got = Vec::new();
        download.reader().unwrap().read_to_end(&mut got).unwrap();
        assert!(got == content, "the file arrived whole and in order");
        assert!(began.elapsed() < Duration::from_secs(8), "took {:?}", began.elapsed());
        assert!(!download.troubled());
        drop(download);
        let _ = fs::remove_dir_all(dir);
    }

    /// PD1e: a try given up on because its connection went silent (asked for again from where
    /// it stopped) lets go of that connection by itself, after IDLE, while the song still
    /// arrives whole from the next try as before.
    #[test]
    fn a_try_given_up_on_lets_go_of_its_silent_connection() {
        let content = song(300_000);
        let served = content.clone();
        let (tx, let_go) = std::sync::mpsc::channel();
        let tx = Mutex::new(tx);
        let url = server(move |index, range, stream| match (index, range) {
            (0, None) => {
                head(stream, "200 OK", Some(served.len()));
                let _ = stream.write_all(&served[..100_000]);
                hold(stream, index, range, &tx);
            }
            (_, Some((from, None))) => {
                head(stream, "206 Partial Content", Some(served.len() - from));
                let _ = stream.write_all(&served[from..]);
            }
            _ => hold(stream, index, range, &tx),
        });
        let (download, dir) = start(url, true, None, Arc::default());
        let mut got = Vec::new();
        download.reader().unwrap().read_to_end(&mut got).unwrap();
        assert!(got == content, "the file arrived whole and in order");
        assert!(!download.troubled());
        let (index, _, since) = let_go.recv_timeout(IDLE + Duration::from_secs(5)).expect("the silent first try never let go of its connection");
        assert_eq!(index, 0);
        assert!(since.elapsed() >= IDLE / 2, "let go after {:?}: sooner than the idle limit", since.elapsed());
        drop(download);
        let _ = fs::remove_dir_all(dir);
    }

    /// PD1e: a part fetched out of order whose connection goes silent is given up on as before
    /// ("went quiet", after STALL_GIVE_UP), and its connection is then let go of by itself.
    #[test]
    fn a_far_off_part_given_up_on_lets_go_of_its_silent_connection() {
        let content = song(2_000_000);
        let (tx, let_go) = std::sync::mpsc::channel();
        let tx = Mutex::new(tx);
        let length = content.len();
        let url = server(move |index, range, stream| {
            head(stream, if range.is_some() { "206 Partial Content" } else { "200 OK" }, Some(length));
            hold(stream, index, range, &tx);
        });
        let (download, dir) = start(url, true, None, Arc::default());
        let mut reader = download.reader().unwrap();
        reader.seek(SeekFrom::Start(1_500_000)).unwrap();
        let mut got = vec![0u8; 1000];
        let error = reader.read(&mut got).unwrap_err();
        assert!(error.to_string().contains("went quiet"), "{error}");
        let side = loop {
            let (_, range, since) = let_go.recv_timeout(IDLE + Duration::from_secs(5)).expect("the far-off part never let go of its connection");
            if matches!(range, Some((_, Some(_)))) {
                break since;
            }
        };
        assert!(side.elapsed() >= IDLE / 2, "let go after {:?}: sooner than the idle limit", side.elapsed());
        drop(reader);
        drop(download);
        let _ = fs::remove_dir_all(dir);
    }

    /// PD1e: a station that goes silent is given up on as before ("went quiet", after
    /// STALL_GIVE_UP), and its connection is then let go of by itself.
    #[test]
    fn a_station_given_up_on_lets_go_of_its_silent_connection() {
        let (tx, let_go) = std::sync::mpsc::channel();
        let tx = Mutex::new(tx);
        let url = server(move |index, range, stream| {
            let _ = write!(stream, "HTTP/1.0 200 OK\r\nContent-Type: audio/mpeg\r\n\r\n");
            let _ = stream.write_all(&song(20_000));
            hold(stream, index, range, &tx);
        });
        let dir = std::env::temp_dir().join(format!("nexus-source-test-{}-{}", std::process::id(), NEXT_FILE_ID.fetch_add(1, Ordering::Relaxed)));
        fs::create_dir_all(&dir).unwrap();
        let client = Client::new("http://127.0.0.1:9", "someone", "secret");
        let download = Download::start(client, url, false, 0, true, false, &dir, None, Arc::default());
        let mut reader = download.reader().unwrap();
        let mut got = vec![0u8; 20_000];
        reader.read_exact(&mut got).unwrap();
        let error = reader.read(&mut got).unwrap_err();
        assert!(error.to_string().contains("went quiet"), "{error}");
        let (_, _, since) = let_go.recv_timeout(IDLE + Duration::from_secs(5)).expect("the station's silent connection was never let go of");
        assert!(since.elapsed() >= IDLE / 2, "let go after {:?}: sooner than the idle limit", since.elapsed());
        drop(reader);
        drop(download);
        let _ = fs::remove_dir_all(dir);
    }

    /// PD1e: a connection that answers and then brings nothing at all ends its try after
    /// STALL_RESTART, as a dropped one ends it, instead of being asked for again and again.
    #[test]
    fn a_connection_that_brings_nothing_ends_its_try() {
        let (tx, _let_go) = std::sync::mpsc::channel();
        let tx = Mutex::new(tx);
        let asked = Arc::new(AtomicUsize::new(0));
        let counted = asked.clone();
        let url = server(move |index, range, stream| {
            counted.fetch_add(1, Ordering::Relaxed);
            head(stream, if range.is_some() { "206 Partial Content" } else { "200 OK" }, Some(50_000));
            hold(stream, index, range, &tx);
        });
        let (download, dir) = start(url, true, None, Arc::default());
        let began = Instant::now();
        let mut got = Vec::new();
        let error = download.reader().unwrap().read_to_end(&mut got).unwrap_err();
        assert!(error.to_string().contains("went quiet"), "{error}");
        assert!(download.troubled());
        assert_eq!(asked.load(Ordering::Relaxed), 1, "asked again for a connection that brought nothing");
        assert!(began.elapsed() < STALL_RESTART * 5 / 2, "took {:?}", began.elapsed());
        drop(download);
        let _ = fs::remove_dir_all(dir);
    }

    /// PD1e: a connection that has brought bytes and goes quiet is asked for again from where
    /// it stopped, as before; if that fresh connection brings nothing at all, the try ends.
    #[test]
    fn a_quiet_connection_is_asked_again_once_and_the_try_ends_if_that_brings_nothing() {
        let content = song(50_000);
        let (tx, _let_go) = std::sync::mpsc::channel();
        let tx = Mutex::new(tx);
        let asked = Arc::new(Mutex::new(Vec::new()));
        let seen = asked.clone();
        let url = server(move |index, range, stream| {
            seen.lock().unwrap().push(range);
            if index == 0 {
                head(stream, "200 OK", Some(content.len()));
                let _ = stream.write_all(&content[..10_000]);
            } else {
                head(stream, "206 Partial Content", Some(content.len() - 10_000));
            }
            hold(stream, index, range, &tx);
        });
        let (download, dir) = start(url, true, None, Arc::default());
        let mut got = Vec::new();
        let error = download.reader().unwrap().read_to_end(&mut got).unwrap_err();
        assert_eq!(got.len(), 10_000);
        assert!(error.to_string().contains("went quiet"), "{error}");
        assert_eq!(*asked.lock().unwrap(), vec![None, Some((10_000, None))], "asked again once, from where it stopped");
        drop(download);
        let _ = fs::remove_dir_all(dir);
    }

    /// PD1e: a download still bringing bytes, however thinly, is never ended: here its first
    /// bytes and every piece after come half STALL_RESTART apart, for twice STALL_GIVE_UP in
    /// all, on one connection.
    #[test]
    fn a_slow_download_still_bringing_bytes_is_never_ended() {
        let pieces = (STALL_GIVE_UP * 2).as_millis() / (STALL_RESTART / 2).as_millis();
        let content = song(pieces as usize * 1_000);
        let served = content.clone();
        let asked = Arc::new(AtomicUsize::new(0));
        let counted = asked.clone();
        let url = server(move |_, _, stream| {
            counted.fetch_add(1, Ordering::Relaxed);
            head(stream, "200 OK", Some(served.len()));
            for piece in served.chunks(1_000) {
                let _ = stream.flush();
                std::thread::sleep(STALL_RESTART / 2);
                let _ = stream.write_all(piece);
            }
        });
        let (download, dir) = start(url, true, None, Arc::default());
        let began = Instant::now();
        let mut got = Vec::new();
        download.reader().unwrap().read_to_end(&mut got).unwrap();
        assert!(got == content, "the file arrived whole and in order");
        assert!(began.elapsed() > STALL_GIVE_UP, "it came too fast to prove anything: {:?}", began.elapsed());
        assert!(!download.troubled());
        assert_eq!(asked.load(Ordering::Relaxed), 1);
        drop(download);
        let _ = fs::remove_dir_all(dir);
    }

    /// PD1e: a station that answers and sends nothing at all is given up on after
    /// STALL_RESTART; one that has been playing and goes quiet keeps STALL_GIVE_UP.
    #[test]
    fn a_station_that_sends_nothing_is_given_up_on_sooner() {
        let (tx, _let_go) = std::sync::mpsc::channel();
        let tx = Mutex::new(tx);
        let url = server(move |index, range, stream| {
            let _ = write!(stream, "HTTP/1.0 200 OK\r\nContent-Type: audio/mpeg\r\n\r\n");
            if index == 1 {
                let _ = stream.write_all(&song(20_000));
            }
            hold(stream, index, range, &tx);
        });
        let dir = std::env::temp_dir().join(format!("nexus-source-test-{}-{}", std::process::id(), NEXT_FILE_ID.fetch_add(1, Ordering::Relaxed)));
        fs::create_dir_all(&dir).unwrap();
        let client = Client::new("http://127.0.0.1:9", "someone", "secret");
        // The first connection: nothing at all.
        let silent = Download::start(client.clone(), url.clone(), false, 0, true, false, &dir, None, Arc::default());
        let mut reader = silent.reader().unwrap();
        let began = Instant::now();
        let mut got = vec![0u8; 1000];
        let error = reader.read(&mut got).unwrap_err();
        assert!(error.to_string().contains("went quiet"), "{error}");
        assert!(began.elapsed() < (STALL_RESTART + STALL_GIVE_UP) / 2, "took {:?}", began.elapsed());
        // The second: it has played, then goes quiet.
        let playing = Download::start(client, url, false, 0, true, false, &dir, None, Arc::default());
        let mut reader = playing.reader().unwrap();
        let mut got = vec![0u8; 20_000];
        reader.read_exact(&mut got).unwrap();
        let began = Instant::now();
        let error = reader.read(&mut got).unwrap_err();
        assert!(error.to_string().contains("went quiet"), "{error}");
        assert!(began.elapsed() >= STALL_GIVE_UP, "took {:?}", began.elapsed());
        drop(reader);
        drop((silent, playing));
        let _ = fs::remove_dir_all(dir);
    }

    /// Starts a conversion (no byte ranges), kept at `keep` once whole (at least `least` bytes).
    fn start_conversion(url: String, keep: Option<(PathBuf, u64)>) -> (Download, PathBuf) {
        start_conversion_as(url, keep, false)
    }

    /// The same, as a retry after a try that went silent if `after_silence`.
    fn start_conversion_as(url: String, keep: Option<(PathBuf, u64)>, after_silence: bool) -> (Download, PathBuf) {
        let dir = std::env::temp_dir().join(format!("nexus-source-test-{}-{}", std::process::id(), NEXT_FILE_ID.fetch_add(1, Ordering::Relaxed)));
        fs::create_dir_all(&dir).unwrap();
        let client = Client::new("http://127.0.0.1:9", "someone", "secret");
        (Download::start(client, url, false, 0, false, after_silence, &dir, keep, Arc::default()), dir)
    }

    /// Waits until the download's own thread has finished with it (only `download` and
    /// `readers` still hold it), with a deadline.
    fn thread_done(download: &Download, readers: usize) {
        let until = Instant::now() + Duration::from_secs(10);
        while Arc::strong_count(&download.shared) > 1 + readers {
            assert!(Instant::now() < until, "the download's thread never finished");
            std::thread::sleep(WAIT_STEP);
        }
    }

    /// PD1e, read: a conversion keeps the STALL_GIVE_UP it always had for its first bytes. One
    /// whose first bytes come between STALL_RESTART and STALL_GIVE_UP after the answer plays,
    /// whole, on one connection; one that sends nothing at all is given up on at STALL_GIVE_UP.
    #[test]
    fn a_conversion_keeps_its_wait_for_first_bytes() {
        let content = song(30_000);
        let served = content.clone();
        let asked = Arc::new(AtomicUsize::new(0));
        let counted = asked.clone();
        let url = server(move |_, _, stream| {
            counted.fetch_add(1, Ordering::Relaxed);
            head(stream, "200 OK", None);
            let _ = stream.flush();
            std::thread::sleep((STALL_RESTART + STALL_GIVE_UP) / 2);
            let _ = stream.write_all(&served);
        });
        let (download, dir) = start_conversion(url, None);
        let mut got = Vec::new();
        download.reader().unwrap().read_to_end(&mut got).unwrap();
        assert!(got == content, "the late conversion arrived whole");
        assert!(!download.troubled());
        assert_eq!(asked.load(Ordering::Relaxed), 1);
        drop(download);
        let _ = fs::remove_dir_all(dir);

        let (tx, _let_go) = std::sync::mpsc::channel();
        let tx = Mutex::new(tx);
        let url = server(move |index, range, stream| {
            head(stream, "200 OK", None);
            hold(stream, index, range, &tx);
        });
        let (download, dir) = start_conversion(url, None);
        let began = Instant::now();
        let mut got = Vec::new();
        let error = download.reader().unwrap().read_to_end(&mut got).unwrap_err();
        assert!(error.to_string().contains("went quiet"), "{error}");
        assert!(began.elapsed() >= STALL_GIVE_UP, "gave up after {:?}", began.elapsed());
        assert!(download.went_silent(), "a try ended for bringing nothing went silent");
        drop(download);
        let _ = fs::remove_dir_all(dir);
    }

    /// PD1f: a conversion asked for again after a try of it went silent is given STALL_RESTART
    /// for its first bytes, not STALL_GIVE_UP: one that brings nothing is given up on sooner (and
    /// is silent again, so the retry after it is quick too); one whose first bytes come within
    /// STALL_RESTART plays whole, on one connection.
    #[test]
    fn a_retry_after_silence_gives_up_on_a_silent_conversion_sooner() {
        let (tx, _let_go) = std::sync::mpsc::channel();
        let tx = Mutex::new(tx);
        let url = server(move |index, range, stream| {
            head(stream, "200 OK", None);
            hold(stream, index, range, &tx);
        });
        let (download, dir) = start_conversion_as(url, None, true);
        let began = Instant::now();
        let mut got = Vec::new();
        let error = download.reader().unwrap().read_to_end(&mut got).unwrap_err();
        assert!(error.to_string().contains("went quiet"), "{error}");
        let took = began.elapsed();
        assert!(took >= STALL_RESTART && took < STALL_GIVE_UP, "gave up after {took:?}");
        assert!(download.went_silent());
        drop(download);
        let _ = fs::remove_dir_all(dir);

        let content = song(30_000);
        let served = content.clone();
        let asked = Arc::new(AtomicUsize::new(0));
        let counted = asked.clone();
        let url = server(move |_, _, stream| {
            counted.fetch_add(1, Ordering::Relaxed);
            head(stream, "200 OK", None);
            let _ = stream.flush();
            std::thread::sleep(STALL_RESTART / 2);
            let _ = stream.write_all(&served);
        });
        let (download, dir) = start_conversion_as(url, None, true);
        let mut got = Vec::new();
        download.reader().unwrap().read_to_end(&mut got).unwrap();
        assert!(got == content, "a retry whose bytes come in time arrived whole");
        assert!(!download.troubled() && !download.went_silent());
        assert_eq!(asked.load(Ordering::Relaxed), 1);
        drop(download);
        let _ = fs::remove_dir_all(dir);
    }

    /// PD1f: a try whose connection the idle limit ends (nobody watching it) went silent; one
    /// whose connection drops did not, and its retry keeps the first try's wait.
    #[test]
    fn only_a_silent_connection_marks_a_try_as_gone_silent() {
        let (tx, _let_go) = std::sync::mpsc::channel();
        let tx = Mutex::new(tx);
        let url = server(move |index, range, stream| {
            head(stream, "200 OK", None);
            let _ = stream.write_all(&song(10_000));
            hold(stream, index, range, &tx);
        });
        let (download, dir) = start_conversion(url, None);
        let until = Instant::now() + IDLE + Duration::from_secs(5);
        while !download.troubled() {
            assert!(Instant::now() < until, "the idle limit never ended the try");
            std::thread::sleep(WAIT_STEP);
        }
        assert!(download.went_silent(), "the idle limit ended it: it went silent");
        drop(download);
        let _ = fs::remove_dir_all(dir);

        let url = server(move |_, _, stream| {
            head(stream, "200 OK", Some(50_000));
            let _ = stream.write_all(&song(10_000));
        });
        let (download, dir) = start_conversion(url, None);
        let mut got = Vec::new();
        // The drop may be seen before the reader is asked for (then `reader()` answers it) or
        // while reading: either way it is a drop, never silence.
        let error = match download.reader() {
            Ok(mut reader) => reader.read_to_end(&mut got).unwrap_err(),
            Err(error) => error,
        };
        assert!(!error.to_string().contains("went quiet"), "{error}");
        assert!(download.troubled() && !download.went_silent(), "a drop is not silence");
        drop(download);
        let _ = fs::remove_dir_all(dir);
    }

    /// PD1e, read: a try ended for going quiet whose same connection then brings the rest and
    /// closes cleanly is a good end of the song (read whole, not troubled, kept); one whose
    /// connection closes with nothing more stays ended, never taken for the end of the song.
    #[test]
    fn a_try_ended_for_going_quiet_ends_well_only_if_the_rest_came() {
        for rest_comes in [true, false] {
            let content = song(50_000);
            let served = content.clone();
            let (go_on_tx, go_on) = std::sync::mpsc::channel::<()>();
            let go_on = Mutex::new(go_on);
            let url = server(move |_, _, stream| {
                head(stream, "200 OK", None);
                let _ = stream.write_all(&served[..10_000]);
                let _ = stream.flush();
                // Quiet until the test has seen the try ended; then the rest, or nothing.
                let _ = go_on.lock().unwrap().recv();
                if rest_comes {
                    let _ = stream.write_all(&served[10_000..]);
                }
            });
            let dir = std::env::temp_dir().join(format!("nexus-source-test-{}-{}", std::process::id(), NEXT_FILE_ID.fetch_add(1, Ordering::Relaxed)));
            fs::create_dir_all(&dir).unwrap();
            let keep = dir.join("kept.320.mp3");
            let client = Client::new("http://127.0.0.1:9", "someone", "secret");
            let download = Download::start(client, url, false, 0, false, false, &dir, Some((keep.clone(), 40_000)), Arc::default());
            let mut reader = download.reader().unwrap();
            // Some audio in hand: the reader is behind what has arrived.
            let mut got = vec![0u8; 5_000];
            reader.read_exact(&mut got).unwrap();
            // The engine's check, standing in for its own every 500 ms, ends the try.
            let until = Instant::now() + STALL_GIVE_UP * 5;
            while !download.troubled() {
                assert!(Instant::now() < until, "the quiet conversion was never given up on");
                download.watch();
                std::thread::sleep(WAIT_STEP);
            }
            go_on_tx.send(()).unwrap();
            thread_done(&download, 1);
            let mut rest = Vec::new();
            let read = reader.read_to_end(&mut rest);
            got.extend(rest);
            if rest_comes {
                read.unwrap();
                assert!(got == content, "the song was read whole");
                assert!(!download.troubled(), "a good end is not a fault");
                assert!(keep.exists(), "the whole song was kept");
            } else {
                let error = read.unwrap_err();
                assert!(error.to_string().contains("went quiet"), "{error}");
                assert_eq!(got.len(), 10_000);
                assert!(!keep.exists(), "a song cut short was kept");
            }
            drop(reader);
            drop(download);
            let _ = fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn gives_up_on_a_download_that_stays_quiet() {
        let content = song(50_000);
        let url = server(move |index, _, stream| {
            if index == 0 {
                head(stream, "200 OK", Some(content.len()));
                let _ = stream.write_all(&content[..10_000]);
            }
            go_quiet(stream);
        });
        let (download, dir) = start(url, true, None, Arc::default());
        let mut got = Vec::new();
        let error = download.reader().unwrap().read_to_end(&mut got).unwrap_err();
        assert_eq!(got.len(), 10_000);
        assert!(error.to_string().contains("went quiet"), "{error}");
        assert!(download.troubled());
        drop(download);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn stops_waiting_when_the_engine_has_a_command() {
        let content = song(50_000);
        let url = server(move |index, _, stream| {
            if index == 0 {
                head(stream, "200 OK", Some(content.len()));
                let _ = stream.write_all(&content[..10_000]);
            }
            go_quiet(stream);
        });
        let interrupt: Arc<Interrupt> = Arc::default();
        // This thread stands in for the engine's.
        interrupt.claim();
        let (download, dir) = start(url, true, None, interrupt.clone());
        let mut reader = download.reader().unwrap();
        let mut got = vec![0u8; 10_000];
        reader.read_exact(&mut got).unwrap();
        let raiser = interrupt.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            raiser.raise();
        });
        let began = Instant::now();
        let error = reader.read(&mut got).unwrap_err();
        assert!(error.to_string().contains("interrupted"), "{error}");
        assert!(began.elapsed() < Duration::from_millis(900), "took {:?}", began.elapsed());
        // The command has been taken: reads wait again.
        interrupt.lower();
        assert!(!interrupt.raised());
        drop(download);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn fetches_a_far_off_part_without_waiting_for_what_comes_before() {
        let content = song(2_000_000);
        let served = content.clone();
        let url = server(move |_, range, stream| match range {
            // The download from the start never gets anywhere.
            None | Some((_, None)) => {
                head(stream, "200 OK", Some(served.len()));
                go_quiet(stream);
            }
            Some((from, Some(to))) => {
                head(stream, "206 Partial Content", Some(to + 1 - from));
                let _ = stream.write_all(&served[from..=to]);
            }
        });
        let (download, dir) = start(url, true, None, Arc::default());
        let mut reader = download.reader().unwrap();
        reader.seek(SeekFrom::Start(1_500_000)).unwrap();
        let mut got = vec![0u8; 100_000];
        reader.read_exact(&mut got).unwrap();
        assert!(got == content[1_500_000..1_600_000]);
        drop(download);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn keeps_a_conversion_only_when_all_of_it_came() {
        // A conversion comes with no length; the connection closing is all that ends it.
        for (sent, kept) in [(20_000, false), (60_000, true)] {
            let content = song(sent);
            let served = content.clone();
            let url = server(move |_, _, stream| {
                head(stream, "200 OK", None);
                let _ = stream.write_all(&served);
            });
            let dir = std::env::temp_dir().join(format!("nexus-source-keep-{}-{sent}", std::process::id()));
            fs::create_dir_all(&dir).unwrap();
            let keep = dir.join("kept.320.mp3");
            let client = Client::new("http://127.0.0.1:9", "someone", "secret");
            // The whole song would come to at least 50,000 bytes.
            let download = Download::start(client, url, false, 0, false, false, &dir, Some((keep.clone(), 50_000)), Arc::default());
            let mut got = Vec::new();
            download.reader().unwrap().read_to_end(&mut got).unwrap();
            assert!(got == content);
            assert_eq!(keep.exists(), kept, "{sent} bytes of a song that is at least 50,000");
            drop(download);
            let _ = fs::remove_dir_all(dir);
        }
    }
}
