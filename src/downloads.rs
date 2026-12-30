//! Songs saved on this PC, so they play without the server: the files, their index, and the
//! controller's side of downloading and removing them.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::cell::OnceCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use slint::{ComponentHandle, Model};

use nexus_core::whole::Asked as Taken;
use nexus_core::moving::{self, Asked, Decision, Found, GivingUp, Look, Moving, Record, Setting, Side, Standing, Why};

use crate::diagnostics::{self, FaultPlace, FaultShape, Line, Note};
use crate::controller::{Controller, Route, post};
use crate::pages::{PageData, PlaySource};
use crate::playback::{NATIVE_SUFFIXES, as_stored, least};
use crate::songcache::Least;
use crate::subsonic::{Client, Song};
use crate::ui;

mod flows;
mod new_ids;
#[cfg(test)]
mod new_ids_tests;
mod resting;
mod taken_out;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Entry {
    pub song: Song,
    /// File name within the downloads folder.
    pub file: String,
    pub bytes: u64,
    /// When it was downloaded, in seconds since 1970; 0 for downloads from before this was kept.
    #[serde(default)]
    pub at: i64,
}

/// A song waiting to be fetched, or being fetched now.
struct Job {
    song: Song,
    /// Which go at this song this is. A song can be cancelled and asked for again while
    /// the first go is still winding down; what that one reports mustn't be taken for this.
    attempt: u64,
    /// How much has arrived, in thousandths.
    progress: Arc<AtomicU32>,
    /// Set to abandon the fetch.
    cancel: Arc<AtomicBool>,
    /// The music login's gate it was asked for on (`Client::identity`): held on another one
    /// than the login in use when it reports, it is asked for again at once (W7c item 4, C82).
    asked_on: u64,
}

pub struct Downloads {
    dir: PathBuf,
    /// Oldest first.
    entries: Vec<Entry>,
    files: HashMap<String, String>,
    /// Which download plays for a recording with no server: made when first asked for, and
    /// again after a download came or went.
    stand_ins: OnceCell<HashMap<String, String>>,
    /// Which download it is now, by an id it had before that is no song's any more (`new_ids`).
    /// Until the app is closed.
    former: HashMap<String, String>,
    /// The copy of the library whose ids the downloads have (`search::numbered`).
    followed: u64,
    /// Songs in `held` that may be here already, under the id they had: whether the library has
    /// been read again since they were asked for (`Downloads::set_apart`).
    awaited: HashMap<String, bool>,
    /// Songs that were not fetched ahead of their turn for the same reason: whether the library was
    /// looked at since (`Downloads::may_be_one`).
    left: HashMap<String, bool>,
    /// Playlists downloaded as a whole (their ids, or "liked" for Liked songs), so songs
    /// added to them later are downloaded too.
    collections: Vec<String>,
    /// Songs the person stopped. A kept playlist must not ask for them again.
    cancelled: taken_out::TakenOut,
    /// Which of those each freshly read kept list names, by an id of theirs. A missing
    /// answer (including a failed read) cannot prove that a song has left all lists.
    checked: HashMap<String, HashSet<String>>,
    collection_pass: Arc<()>,
    /// The songs fetched only because a flow has them (`flows`).
    flows: flows::Flows,
    /// In the order they'll be fetched.
    jobs: Vec<Job>,
    /// How far each song in `jobs` has got, by song id, so a row can be asked about without
    /// going through the list.
    under_way: HashMap<String, Arc<AtomicU32>>,
    /// When each downloaded song arrived, by song id.
    arrived: HashMap<String, i64>,
    /// The list of downloads has changed since it was last written to disk.
    unsaved: bool,
    /// The list was there and couldn't be read when this was loaded (and so is taken for
    /// none): a move never writes over it.
    unreadable: bool,
    /// Whose downloads these are (see `account`): each account has its own list, in the same
    /// folder, so signing in as someone else doesn't show the last person's.
    account: String,
    /// A move of them is unsettled or being finished (C57-3): the list and the playlists kept
    /// downloaded are not written, so a shorter list is never saved over the fuller one.
    frozen: bool,
    next_attempt: u64,
    /// Songs whose download the music server's refusal of the login stopped (design 6.3):
    /// not failed, but held, and asked for once more under a renewed login.
    held: Vec<Song>,
    /// Which waiting songs didn't fit, so Downloads offers Retry until they start or are cancelled.
    no_room: HashSet<String>,
    /// Songs that couldn't be downloaded this session, and why, newest last.
    pub failed: Vec<(Song, String)>,
    saved_at: std::time::Instant,
    /// For the progress messages: how many songs the current batch has, and how many of
    /// them are done or failed.
    batch_total: usize,
    batch_done: usize,
    batch_failed: usize,
    /// A login refusal can outlast every active job. These songs still belong to the batch.
    batch_held: HashSet<String>,
}

/// Whether `name` is what a copy across drives (`copy_whole`) left when it was stopped: a
/// listed song's name, then `.<process>.<count>.tmp`.
fn move_leftover(name: &str, entries: &[Entry]) -> bool {
    let Some(rest) = name.strip_suffix(".tmp") else { return false };
    let mut parts = rest.rsplitn(3, '.');
    let (Some(count), Some(process), Some(song)) = (parts.next(), parts.next(), parts.next()) else { return false };
    let digits = |part: &str| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit());
    digits(count) && digits(process) && entries.iter().any(|entry| entry.file == song)
}

/// Whether `name` is a download of the app's that was cut short (see `Downloads::load`).
fn partial_download(name: &str, entries: &[Entry]) -> bool {
    let Some(file) = name.strip_suffix(".part") else { return false };
    if entries.iter().any(|entry| entry.file == file) {
        return true;
    }
    let mut parts = file.rsplitn(3, '.');
    let (Some(attempt), Some(extension), Some(stem)) = (parts.next(), parts.next(), parts.next()) else { return false };
    let word = |part: &str, more: &str| !part.is_empty() && part.chars().all(|c| c.is_ascii_alphanumeric() || more.contains(c));
    attempt.chars().all(|c| c.is_ascii_digit()) && !attempt.is_empty() && word(extension, "") && word(stem, "-_")
}

/// Where an account's downloads are (W7c item 5): the place chosen for that account under
/// Settings (`downloads_dirs`), else the one chosen for this PC (`downloads_dir`), else the
/// app's own; and inside it **always a folder of the account's own**, so that two accounts
/// with the same place never share a file name. With nobody signed in it is that place itself.
pub fn account_dir(settings: &crate::config::Settings, default: &Path, folder: &str) -> PathBuf {
    let base = match settings.downloads_dirs.get(folder) {
        Some(chosen) => PathBuf::from(chosen),
        None if settings.downloads_dir.is_empty() => default.to_path_buf(),
        None => PathBuf::from(&settings.downloads_dir),
    };
    if folder.is_empty() { base } else { base.join(folder) }
}

/// Which songs an account has downloaded here, and which lists it keeps downloaded.
pub fn index_file(dir: &Path, account: &str) -> PathBuf {
    dir.join(format!("index-{account}.json"))
}

pub fn collections_file(dir: &Path, account: &str) -> PathBuf {
    dir.join(format!("collections-{account}.json"))
}

impl Downloads {
    /// Reads the downloads that belong to `account` (empty for nobody: signed out).
    pub fn load(dir: PathBuf, account: &str) -> Downloads {
        let _ = fs::create_dir_all(&dir);
        Self::load_beside(dir, account, None)
    }

    /// The same, while a move of them is unsettled (C57-3): **`dir` is never made** (it may be
    /// a folder that can't be reached now: made again empty, the move would be taken for one
    /// with nothing left to carry, X1); the list is read from `elsewhere` (the move's other
    /// folder) when it isn't in `dir`; and a song the list names that is in `elsewhere`, not in
    /// `dir`, is still downloaded, there. The list is frozen meanwhile (`freeze`).
    pub fn load_beside(dir: PathBuf, account: &str, elsewhere: Option<&Path>) -> Downloads {
        // The list where it is: in `dir`, else (a move unsettled) in the other folder.
        let read_list = |file: fn(&Path, &str) -> PathBuf| match (fs::read(file(&dir, account)), elsewhere) {
            (Err(error), Some(other)) if error.kind() == std::io::ErrorKind::NotFound || !dir.is_dir() => fs::read(file(other, account)),
            (read, _) => read,
        };
        let (mut entries, unreadable): (Vec<Entry>, bool) = match read_list(index_file) {
            _ if account.is_empty() => (Vec::new(), false),
            Ok(bytes) => serde_json::from_slice(&bytes).map_or((Vec::new(), true), |entries| (entries, false)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (Vec::new(), false),
            Err(_) => (Vec::new(), true),
        };
        // On Windows the directory listing already contains file sizes. Use
        // that answer for indexed songs instead of reopening every file.
        let listed: HashSet<_> = entries.iter().map(|e| e.file.as_str()).collect();
        let mut scanned = HashMap::new();
        let mut leftovers = Vec::new();
        for item in fs::read_dir(&dir).into_iter().flatten().flatten() {
            let Ok(name) = item.file_name().into_string() else { continue };
            if name.ends_with(".part") || name.ends_with(".tmp") { leftovers.push(item.path()); }
            if listed.contains(name.as_str()) && let Ok(meta) = item.metadata() && meta.is_file() {
                scanned.insert(name, meta);
            }
        }
        // A listed copy was published whole. Retagging it can change its length.
        // Keep the direct check for links, different spelling or an incomplete scan.
        let mut files = HashMap::new();
        let mut arrived = HashMap::new();
        entries.retain(|entry| {
            let local = scanned.get(&entry.file).cloned().or_else(|| dir.join(&entry.file).metadata().ok());
            let present = |m: &fs::Metadata| m.is_file() && m.len() > 0;
            let (file, meta) = if let Some(meta) = local.filter(present) {
                (entry.file.clone(), meta)
            } else {
                let Some(other) = elsewhere.filter(|_| plain_name(&entry.file)) else { return false };
                let path = other.join(&entry.file);
                let Some(meta) = path.metadata().ok().filter(present) else { return false };
                (path.display().to_string(), meta)
            };
            files.insert(entry.song.id.clone(), file);
            arrived.insert(entry.song.id.clone(), arrived_at(entry, || meta.modified().ok()));
            true
        });
        // Cut-short fetches and moves only, never a browser's unfinished file.
        for path in leftovers {
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else { continue };
            if (partial_download(name, &entries) || move_leftover(name, &entries)) && path.symlink_metadata().is_ok_and(|m| m.is_file()) {
                let _ = fs::remove_file(path);
            }
        }
        let collections = read_list(collections_file)
            .ok()
            .filter(|_| !account.is_empty())
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Downloads {
            dir,
            entries,
            files,
            stand_ins: OnceCell::new(),
            former: HashMap::new(),
            followed: 0,
            awaited: HashMap::new(),
            left: HashMap::new(),
            collections,
            cancelled: Default::default(),
            checked: HashMap::new(),
            collection_pass: Arc::default(),
            flows: flows::Flows::default(),
            jobs: Vec::new(),
            under_way: HashMap::new(),
            arrived,
            unsaved: false,
            unreadable,
            account: account.to_string(),
            frozen: false,
            next_attempt: 0,
            held: Vec::new(),
            no_room: HashSet::new(),
            failed: Vec::new(),
            saved_at: std::time::Instant::now(),
            batch_total: 0,
            batch_done: 0,
            batch_failed: 0,
            batch_held: HashSet::new(),
        }
    }

    /// Writes the list: flushed when a batch is over, or after a removal (`Durable`); in
    /// passing while a batch is arriving.
    fn save(&mut self, durable: crate::config::Durable) {
        if self.account.is_empty() || self.frozen {
            return;
        }
        // Only a list that is on the disk is no longer due (and one that isn't is tried
        // again a couple of seconds later, or at the end of the batch).
        if let Ok(json) = serde_json::to_vec(&self.entries) {
            let written = crate::config::write_whole(&index_file(&self.dir, &self.account), &json, durable, &crate::config::REPLACING);
            if written.is_ok() {
                self.unsaved = false;
                // The list on the disk is whole again: it can be moved.
                self.unreadable = false;
            }
        }
        self.saved_at = std::time::Instant::now();
    }

    /// While a move of them is unsettled or being finished (C57-3), their list is not written
    /// (`Standing::may_write_list`); nor is anything removed from it.
    pub fn freeze(&mut self, frozen: bool) {
        self.frozen = frozen;
    }

    /// Writes the list as it now reads, flushed (a move given up: the songs whose files are in
    /// the folder). False when it couldn't be written.
    pub fn write_list(&mut self) -> bool {
        if self.account.is_empty() || self.frozen {
            return false;
        }
        self.unsaved = true;
        self.save(crate::config::Durable::Flushed);
        !self.unsaved
    }

    /// Whether the downloads can be moved, as their list stands: never one that couldn't be
    /// read (it would be written over, or left behind); and only once what it has that isn't
    /// written yet is (flushed: the person pressed Move). A list with nothing unwritten isn't
    /// written again, as 0.40.10 didn't.
    pub fn ready_to_move(&mut self) -> Result<(), String> {
        if self.unreadable {
            return Err(format!("The list of downloads in {} couldn't be read, so nothing was moved.", self.dir.display()));
        }
        if self.unsaved && !self.account.is_empty() {
            self.save(crate::config::Durable::Flushed);
            if self.unsaved {
                return Err("The list of downloads couldn't be saved first, so nothing was moved.".into());
            }
        }
        Ok(())
    }

    /// Writes the list of downloads if it has changed. While a batch is arriving that would
    /// be the whole list rewritten for every song, so it's done every couple of seconds
    /// instead, and once more when the batch is over (`now`).
    pub fn save_if_due(&mut self, now: bool) {
        // (A download finishing, a batch's end, quitting: in passing. A removal the person
        // asked for is saved, flushed, by `remove_downloads`.)
        if self.unsaved && (now || self.saved_at.elapsed() > std::time::Duration::from_secs(2)) {
            self.save(crate::config::Durable::InPassing);
        }
    }

    /// Remembers (or forgets) that a playlist is kept downloaded.
    /// Removes downloads the person asked to: the list saved once for all of them, flushed
    /// (it is their press).
    pub fn remove_many(&mut self, ids: &[String]) {
        if self.frozen {
            return;
        }
        for id in ids {
            self.remove(id);
        }
        if self.unsaved {
            self.save(crate::config::Durable::Flushed);
        }
    }

    /// Keeps no playlist downloaded any more: saved once (the person's "Remove all").
    fn forget_collections(&mut self) {
        if self.collections.is_empty() || self.frozen {
            return;
        }
        self.collections.clear();
        if let (Ok(json), false) = (serde_json::to_vec(&self.collections), self.account.is_empty()) {
            let _ = crate::config::write_surely(&collections_file(&self.dir, &self.account), &json);
        }
    }

    fn keep_collection(&mut self, id: &str, keep: bool) {
        if self.frozen {
            return;
        }
        self.collections.retain(|c| c != id);
        if keep {
            self.collections.push(id.to_string());
        }
        if let (Ok(json), false) = (serde_json::to_vec(&self.collections), self.account.is_empty()) {
            let _ = crate::config::write_surely(&collections_file(&self.dir, &self.account), &json);
        }
    }

    /// The folder the downloads are in.
    /// At an account's leaving: every download under way is cancelled (its worker stops at
    /// its next read, and its result is not taken).
    pub fn cancel_all(&mut self) {
        for job in self.jobs.drain(..) {
            job.cancel.store(true, Ordering::Relaxed);
        }
        self.under_way.clear();
        self.held.clear();
        self.no_room.clear();
        self.batch_held.clear();
    }

    /// A song whose download a refusal stopped, asked for on the login's gate `asked_on`: kept
    /// to be asked for again once under a renewed login; or, if the login in use (`current`) is
    /// already another one that may send (the download missed the renewal's edge, even a fresh
    /// client for the same login: C82), handed back to be asked for again at once (W7c item 4).
    fn hold(&mut self, song: Song, asked_on: u64, current: Option<&Client>) -> Option<Song> {
        self.held.retain(|held| held.id != song.id);
        if current.is_some_and(|client| client.installed_since(asked_on)) {
            return Some(song);
        }
        self.held.push(song);
        None
    }

    /// Cancelled: no longer asked for again under a renewed login either.
    fn forget_held(&mut self, ids: &[String]) {
        if !self.held.is_empty() {
            let selected: HashSet<_> = ids.iter().collect();
            self.held.retain(|held| !selected.contains(&held.id));
        }
        for id in ids {
            self.awaited.remove(id);
            self.no_room.remove(id);
            if self.batch_held.remove(id) { self.batch_total -= 1; }
        }
    }

    /// What is still to be fetched, kept for the next start (C87): in the order asked for.
    fn waiting(&self) -> Vec<Song> {
        self.jobs.iter().map(|job| &job.song).chain(&self.held).cloned().collect()
    }

    /// These wait for the server: those not had, nor under way.
    fn wait_for(&mut self, mut songs: Vec<Song>) {
        songs.retain(|song| !self.has(&song.id) && !self.queued(&song.id) && !self.cancelled.contains(&song.id));
        self.held = songs;
    }

    /// What a refused login held, to be asked for again (once) under a renewed one.
    pub fn take_held(&mut self) -> Vec<Song> {
        std::mem::take(&mut self.held)
    }

    pub fn has(&self, id: &str) -> bool {
        self.own(id).is_some()
    }

    /// The download that plays for `id`: its own; or, with no server (`offline`), that of the
    /// same recording on another album (the contract, 1.2.2). Only the first makes the song a
    /// downloaded one (`has`).
    pub fn plays_for(&self, id: &str, offline: bool) -> Option<&str> {
        if let Some(own) = self.own(id) {
            return Some(own);
        }
        let stand_ins = offline.then(|| self.stand_ins.get_or_init(|| {
            let mut copies: HashMap<_, Vec<&str>> = HashMap::new();
            for copy in self.files.keys() {
                copies.entry(crate::ids::recording(copy)).or_default().push(copy);
            }
            copies.into_iter().filter_map(|(recording, copies)| {
                let plays = crate::ids::plays_for(&recording, copies)?.to_string();
                Some((recording.into_owned(), plays))
            }).collect()
        }))?;
        stand_ins.get(&*crate::ids::recording(id)).map(String::as_str)
    }

    pub(crate) fn entry(&self, id: &str) -> Option<&Entry> {
        let id = self.own(id)?;
        self.entries.iter().rev().find(|entry| entry.song.id == id)
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Asked for again, or cancelled: no longer among those that failed, nor said so by the batch
    /// under way if it is one of its own (the last `batch_failed` of them).
    fn not_failed(&mut self, id: &str) {
        let Some(at) = self.failed.iter().position(|(song, _)| song.id == id) else { return };
        if at + self.batch_failed >= self.failed.len() {
            self.batch_failed -= 1;
            self.batch_total = self.batch_total.saturating_sub(1);
        }
        self.failed.remove(at);
    }

    /// Still to come: on its way, or waiting for the server.
    pub(crate) fn to_come(&self, id: &str) -> bool {
        self.queued(id) || self.held.iter().any(|held| held.id == id)
    }

    /// Whether a song is waiting to be downloaded or on its way.
    fn queued(&self, id: &str) -> bool {
        self.under_way.contains_key(id)
    }

    /// How far a song's download has got, from 0 to 1; -1 if it isn't being downloaded.
    pub fn progress_of(&self, id: &str) -> f32 {
        self.under_way.get(id).map(|progress| progress.load(Ordering::Relaxed) as f32 / 1000.0).unwrap_or(-1.0)
    }

    /// When a song was downloaded, in seconds since 1970; 0 if it isn't (or isn't yet).
    /// The form a downloaded song was saved in: its file's extension, and its bit rate in
    /// kbps as near as the file's size and the song's length say.
    pub fn saved_as(&self, song: &Song) -> Option<(String, u32)> {
        let file = self.files.get(self.own(&song.id)?)?;
        let suffix = file.rsplit('.').next().unwrap_or_default().to_lowercase();
        let bytes = self.saved_size(song);
        let kbps = if song.duration > 0 { (bytes * 8 / song.duration as u64 / 1000) as u32 } else { 0 };
        Some((suffix, kbps))
    }

    /// The size of a downloaded song's file, in bytes.
    pub fn saved_size(&self, song: &Song) -> u64 {
        self.entry(&song.id).map_or(0, |entry| entry.bytes)
    }

    /// One line about the songs that couldn't be downloaded, or nothing if they all could.
    pub fn trouble(&self) -> String {
        if !self.no_room.is_empty() { return NO_ROOM.into(); }
        self.failure_message(self.failed.len())
    }

    // The toast describes this batch, even if another request is still waiting for space.
    fn failure_message(&self, count: usize) -> String {
        let Some((song, reason)) = self.failed.last() else { return String::new() };
        // The line beside Retry failed can be shorter than a song title.
        if reason.starts_with(CANT_SAVE) { return CANT_SAVE.into(); }
        if reason == NO_ROOM || reason == NAMES_TAKEN { return reason.clone(); }
        let which = match count {
            1 => format!("“{}”", song.title),
            2 => format!("“{}” and 1 other song", song.title),
            n => format!("“{}” and {} other songs", song.title, n - 1),
        };
        format!("{which} couldn't be downloaded. {reason}")
    }

    pub fn added_at(&self, id: &str) -> i64 {
        self.own(id).and_then(|id| self.arrived.get(id)).copied().unwrap_or(0)
    }

    /// Where a downloaded song's audio is, if it has been downloaded.
    pub fn path_of(&self, id: &str) -> Option<PathBuf> {
        self.files.get(self.own(id)?).map(|file| self.dir.join(file))
    }

    /// The songs on their way (in the order they'll arrive), then the downloaded ones, most
    /// recently added first.
    pub fn songs(&self) -> Vec<Song> {
        self.song_refs().cloned().collect()
    }

    pub(crate) fn song_refs(&self) -> impl Iterator<Item = &Song> {
        self.jobs.iter().map(|job| &job.song).chain(self.entries.iter().rev().map(|entry| &entry.song))
    }

    pub fn downloaded_count(&self) -> usize {
        self.entries.len()
    }

    pub(crate) fn keeps_collection(&self, id: &str) -> bool {
        self.collections.iter().any(|kept| kept == id)
    }

    pub fn pending_count(&self) -> usize {
        self.jobs.len() + self.held.len()
    }

    fn total_bytes(&self) -> u64 {
        self.entries.iter().map(|e| e.bytes).sum()
    }

    /// "12 songs, 340 MB"
    pub fn summary(&self) -> String {
        let megabytes = self.total_bytes() as f64 / (1024.0 * 1024.0);
        let size = if megabytes >= 1024.0 {
            format!("{:.1} GB", megabytes / 1024.0)
        } else {
            format!("{megabytes:.0} MB")
        };
        match self.entries.len() {
            0 => "Nothing downloaded".into(),
            1 => format!("1 song, {size}"),
            n => format!("{n} songs, {size}"),
        }
    }

    /// How far the whole batch has got, from 0 to 1, counting songs part-way through.
    fn batch_progress(&self) -> f32 {
        let partial: f32 = self.jobs.iter().map(|job| job.progress.load(Ordering::Relaxed) as f32 / 1000.0).sum();
        ((self.batch_done + self.batch_failed) as f32 + partial) / self.batch_total.max(1) as f32
    }

    pub(crate) fn add(&mut self, entry: Entry) {
        // Only a song downloaded a second time has an earlier entry to take out.
        if self.files.insert(entry.song.id.clone(), entry.file.clone()).is_some() {
            self.entries.retain(|e| e.song.id != entry.song.id);
        }
        self.arrived.insert(entry.song.id.clone(), arrived_at(&entry, || self.dir.join(&entry.file).metadata().ok()?.modified().ok()));
        self.entries.push(entry);
        self.stand_ins.take();
        self.unsaved = true;
    }

    /// Whether a download has this file.
    fn names(&self, file: &str) -> bool {
        self.entries.iter().any(|entry| entry.file == file)
    }

    fn remove(&mut self, id: &str) {
        if let Some(file) = self.files.remove(id) {
            self.entries.retain(|e| e.song.id != id);
            // (A file is the download's that names it, whatever id its name was made of.)
            if !self.names(&file) {
                let _ = fs::remove_file(self.dir.join(file));
            }
            self.arrived.remove(id);
            self.stand_ins.take();
            self.unsaved = true;
        }
    }
}

/// When a download arrived, in seconds since 1970; 0 if that can't be told.
fn arrived_at(entry: &Entry, modified: impl FnOnce() -> Option<std::time::SystemTime>) -> i64 {
    if entry.at > 0 {
        return entry.at;
    }
    // Older downloads: the file's own date says when it arrived.
    modified()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|since| since.as_secs() as i64)
        .unwrap_or(0)
}

// Downloads are in arrival order. Reuse a day's label within this page
// only, using local midnights rather than assuming every day lasts 24 hours.
fn download_dates(times: impl Iterator<Item = i64>) -> Vec<String> {
    use crate::local_time::Here;
    use chrono::TimeZone;
    let bounds = |at| {
        let day = Here.timestamp_opt(at, 0).single()?.date_naive();
        let midnight = |d: chrono::NaiveDate| Some(Here.from_local_datetime(&d.and_hms_opt(0, 0, 0)?).single()?.timestamp());
        Some(midnight(day)?..midnight(day.succ_opt()?)?)
    };
    let (mut day, mut label) = (0..0, String::new());
    times.map(|at| {
        if at <= 0 { return String::new(); }
        if !day.contains(&at) {
            day = bounds(at).unwrap_or(0..0);
            label = crate::added::date_label(at);
        }
        label.clone()
    }).collect()
}

/// Room left on the drive after a batch of downloads, so they never fill it to the brim.
const SPARE: u64 = 500 * 1024 * 1024;
const CANT_SAVE: &str = "Can't save to the downloads folder.";
const NAMES_TAKEN: &str = "No free name in the downloads folder.";
const NO_ROOM: &str = "Free up disk space, then retry.";

/// How much room is free on the drive a folder is on, if that can be told.
fn free_space(folder: &Path) -> Option<u64> {
    fs4::available_space(folder).ok()
}

/// "340 MB", "12.4 GB".
fn size_label(bytes: u64) -> String {
    let megabytes = bytes as f64 / (1024.0 * 1024.0);
    if megabytes >= 1024.0 { format!("{:.1} GB", megabytes / 1024.0) } else { format!("{megabytes:.0} MB") }
}

/// Whether a download keeps the file as the server has it, and how big it's expected to be.
fn expected_bytes(song: &Song, quality: u32) -> u64 {
    let suffix = song.suffix.to_lowercase();
    let playable = NATIVE_SUFFIXES.contains(&suffix.as_str());
    let original = as_stored(playable, quality, song.bit_rate);
    let lasts = |kbps: u32| u64::from(song.duration) * u64::from(kbps) * 125;
    match (original, song.size) {
        (false, _) => lasts(if quality == 0 { 320 } else { quality }),
        // (The size of a song Aurral picked for a playlist of its own is never given.)
        (true, 0) => lasts(if song.bit_rate > 0 { song.bit_rate } else if LOSSLESS.contains(&suffix.as_str()) { 1000 } else { 320 }),
        (true, size) => size,
    }
}

/// Endings of files at about 1000 kbps, for a guess where neither size nor bit rate is known.
const LOSSLESS: [&str; 4] = ["flac", "wav", "aiff", "aif"];

/// What moving the downloads moves: **decided once, before anything moves**. The lists that
/// read as the app's (`index-<account>.json`, a list of downloads; and beside each, the same
/// account's `collections-…json` if it reads as a list of playlists), and the songs the lists of downloads name: each only if
/// its name is a plain file name (no folder in it, not `.` or `..`) and it is a file in the
/// folder. Nothing else there is the app's: the folder may be one of the person's own.
pub struct Plan {
    pub names: Vec<std::ffi::OsString>,
    /// Each file's length as planned, in the order of `names` (the move's record keeps them:
    /// only a file of that length in the new folder is the app's own, C57-3).
    pub lengths: Vec<u64>,
    /// How much the files come to, for the room check.
    pub bytes: u64,
}

/// `plan`, for the downloads of `account`: refused if their own list is there and can't be
/// read as the move is planned (it would be left out, and the move said to be done with the
/// songs still where they were). Another account's that can't be read is left out, as `plan`
/// leaves it.
pub fn plan_for(dir: &Path, account: &str) -> Result<Plan, String> {
    let list = index_file(dir, account);
    match fs::read(&list) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Ok(bytes) if serde_json::from_slice::<Vec<Entry>>(&bytes).is_ok() => {}
        _ => return Err(format!("The list of downloads in {} couldn't be read, so nothing was moved.", dir.display())),
    }
    Ok(plan_of(dir, Some(account)))
}

/// Everything of the app's in `dir`, every account's (the move's own tests).
#[cfg(test)]
pub fn plan(dir: &Path) -> Plan {
    plan_of(dir, None)
}

/// `plan`, of `only` that account's list, its playlists kept downloaded and the files its
/// list names, when given (W7c item 5: a move acts on the signed-in account's alone).
fn plan_of(dir: &Path, only: Option<&str>) -> Plan {
    let mut names: Vec<std::ffi::OsString> = Vec::new();
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(account) = name.strip_prefix("index-").and_then(|rest| rest.strip_suffix(".json")) else { continue };
        if only.is_some_and(|only| only != account) {
            continue;
        }
        let Ok(entries) = fs::read(entry.path()).map(|bytes| serde_json::from_slice::<Vec<Entry>>(&bytes)) else { continue };
        let Ok(entries) = entries else { continue };
        names.push(entry.file_name());
        names.extend(entries.into_iter().map(|entry| entry.file).filter(|file| plain_name(file) && dir.join(file).is_file()).map(Into::into));
        let collections = format!("collections-{account}.json");
        if fs::read(dir.join(&collections)).is_ok_and(|bytes| serde_json::from_slice::<Vec<String>>(&bytes).is_ok()) {
            names.push(collections.into());
        }
    }
    names.sort();
    names.dedup();
    // The lists last (C57-3): until they arrive, the old folder's list names every song.
    names.sort_by_key(|name| moving::is_list(&name.to_string_lossy()));
    let lengths: Vec<u64> = names.iter().map(|name| fs::metadata(dir.join(name)).map_or(0, |meta| meta.len())).collect();
    let bytes = lengths.iter().sum();
    Plan { names, lengths, bytes }
}

/// A plain file name: no folder in it, not `.` or `..`.
fn plain_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\\']) && Path::new(name).file_name().is_some_and(|only| only == name)
}

/// Where the record of a move of `account`'s downloads is kept while it is under way (C57-3):
/// beside the settings.
pub fn move_record_file(settings: &Path, account: &str) -> PathBuf {
    settings.with_file_name(format!("downloads-move-{account}.json"))
}

/// What `account` still has to download is kept for the next start (C87): beside the settings.
pub fn waiting_file(settings: &Path, account: &str) -> PathBuf {
    settings.with_file_name(format!("downloads-waiting-{account}.json"))
}

fn cancelled_file(settings: &Path, account: &str) -> PathBuf {
    settings.with_file_name(format!("downloads-cancelled-{account}.json"))
}

/// What the person was last told of `account`'s unsettled move (`Why::key`), kept beside its
/// record, apart from it: a record that can't be read is never written over (C57-3 X3, X4).
pub fn move_told_file(settings: &Path, account: &str) -> PathBuf {
    settings.with_file_name(format!("downloads-move-told-{account}.json"))
}

fn told_of(settings: &Path, account: &str) -> Option<String> {
    fs::read(move_told_file(settings, account)).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok())
}

/// The record and what was told of it go: the move is settled (or given up, or set aside).
fn forget_told(settings: &Path, account: &str) {
    let _ = crate::config::remove_surely(&move_told_file(settings, account));
}

/// Where one of a stopped move's files is now (C57-3), `recorded` its length as the move
/// began. Only a file counts: a folder or a link of the name is someone else's, and the move
/// to that name is refused when tried.
fn found_at(from: &Path, to: &Path, name: &str, recorded: u64) -> Found {
    let length = |dir: &Path| fs::symlink_metadata(dir.join(name)).ok().filter(|meta| meta.is_file()).map(|meta| meta.len());
    moving::found(length(from), length(to), recorded)
}

/// The folder an account's downloads are in with its setting for them `setting` (none: the
/// PC's or the app's own place).
fn dir_with(settings: &crate::config::Settings, default: &Path, account: &str, setting: Option<&String>) -> PathBuf {
    let mut settings = settings.clone();
    match setting {
        Some(chosen) => settings.downloads_dirs.insert(account.to_string(), chosen.clone()),
        None => settings.downloads_dirs.remove(account),
    };
    account_dir(&settings, default, account)
}

/// What a start knows of a move's record it finds (C57-3), by the settings as they are now:
/// which of its folders the setting names; whether its folders are the ones its settings make
/// (`to` the chosen folder's, `from` the one before's); which can't be read; and where each
/// of its files is now.
fn look_at(record: &Record, settings: &crate::config::Settings, default: &Path) -> Look {
    let now = account_dir(settings, default, &record.account);
    let made = (
        dir_with(settings, default, &record.account, Some(&record.chosen)),
        dir_with(settings, default, &record.account, record.previous.as_ref()),
    );
    look_in(record, &now, &made)
}

/// The same, the setting naming `now`, and `made` the folders the record's settings make (to,
/// from).
fn look_in(record: &Record, now: &Path, made: &(PathBuf, PathBuf)) -> Look {
    let (from, to) = (Path::new(&record.from), Path::new(&record.to));
    let setting = if now == to { Setting::To } else if now == from { Setting::From } else { Setting::Other };
    let agrees = to == made.0 && from == made.1;
    let unreadable = [(Side::From, from), (Side::To, to)].into_iter().filter(|(_, dir)| fs::read_dir(dir).is_err()).map(|(side, _)| side).collect();
    let found = record.files.iter().filter(|file| plain_name(&file.name)).map(|file| (file.name.clone(), found_at(from, to, &file.name, file.length))).collect();
    Look { setting, agrees, unreadable, found }
}

/// Moves `names` from one folder into the other in their order, as a move does each file,
/// stopping at the first that can't be (`moving::carry`): how many didn't move (that one and
/// those after it). For finishing, or putting back, a move a start found stopped (C57-3).
fn carry(from: &Path, to: &Path, names: &[String], steps: &MoveSteps) -> usize {
    match moving::carry(names, |name| move_one(&from.join(name), &to.join(name), steps)) {
        Some(stuck) => names.len() - stuck,
        None => 0,
    }
}

/// A give-up asked for (C57-3 X2): of a record that was read, with what giving it up was
/// said to leave; or of one that can't be read.
pub(crate) enum GiveUp {
    Record { record: Record, left: GivingUp },
    Unread { account: String },
}

impl GiveUp {
    fn account(&self) -> &str {
        match self {
            GiveUp::Record { record, .. } => &record.account,
            GiveUp::Unread { account } => account,
        }
    }
}

/// How a move of the downloads went.
#[derive(Debug, PartialEq, Eq)]
pub enum Moved {
    /// All of them are in the new folder.
    All(usize),
    /// So many of their names are had in the new folder already: nothing was moved.
    Taken(usize),
    /// So many of the `of` couldn't be moved, and every one that had moved came back.
    Back { stuck: usize, of: usize },
    /// Some couldn't be moved, and `left` of those that had couldn't be brought back: those
    /// are in the new folder, the rest in the old.
    Split { left: usize },
}

/// The steps a move takes for each file, given so that a test can have one fail, or have the
/// app stopped at one.
#[derive(Clone, Copy)]
pub struct MoveSteps {
    /// Renames a file, on the same drive.
    pub rename: fn(&Path, &Path) -> std::io::Result<()>,
    /// Makes sure what was copied is on the disk.
    pub flush: fn(&fs::File) -> std::io::Result<()>,
    /// The temporary name a copy is made under, beside where it goes.
    pub temp: fn(&Path) -> PathBuf,
}

pub const MOVING: MoveSteps = MoveSteps { rename: |from, to| fs::rename(from, to), flush: fs::File::sync_all, temp: crate::config::temp_for };

/// Moves the app's downloads (`plan`) from one folder into another. **A name of the plan had
/// in the new folder already stops the move before anything moves.** A file that can't be
/// moved has what this move moved put back, by the list this move kept: never by looking at
/// a folder. Each file is whole in one folder or the other throughout; a kill part-way leaves
/// them so, split, and is not resumed (see `docs/FILES.md`).
#[cfg(test)]
pub fn move_folder(from: &Path, to: &Path) -> Moved {
    move_folder_by(from, to, &plan(from), &MOVING)
}

pub fn move_folder_by(from: &Path, to: &Path, plan: &Plan, steps: &MoveSteps) -> Moved {
    let taken = plan.names.iter().filter(|name| fs::symlink_metadata(to.join(name)).is_ok()).count();
    if taken > 0 {
        return Moved::Taken(taken);
    }
    // Stopping at the first that can't be moved (C57-3, NOTE-3): the lists are last, and
    // nothing after a stuck file is moved only to be brought back.
    let names: Vec<String> = plan.names.iter().map(|name| name.to_string_lossy().into_owned()).collect();
    let Some(stuck) = moving::carry(&names, |name| move_one(&from.join(name), &to.join(name), steps)) else {
        return Moved::All(names.len());
    };
    let left = names[..stuck].iter().filter(|name| !move_one(&to.join(name), &from.join(name), steps)).count();
    if left == 0 { Moved::Back { stuck: 1, of: names.len() } } else { Moved::Split { left } }
}

/// Moves one file to a name nothing has: by renaming, or else (another drive) by copying.
fn move_one(from: &Path, to: &Path, steps: &MoveSteps) -> bool {
    // Looked for just before: the standard library's rename replaces what has the name, and
    // a file given that name in the few microseconds between is the one case this doesn't
    // guard against.
    if fs::symlink_metadata(to).is_ok() {
        return false;
    }
    (steps.rename)(from, to).is_ok() || copy_whole(from, to, steps)
}

/// Across drives a file arrives under its name whole or not at all: copied under a name of
/// the app's own beside it (`config::temp_for`), flushed, then given its name, and only then
/// the first removed. A copy that can't be finished goes; if the first can't be removed, the
/// copy goes too, and the file is where it was.
fn copy_whole(from: &Path, to: &Path, steps: &MoveSteps) -> bool {
    // A temporary name of its own: one that is taken (a file there, of whoever's) is passed
    // over for the next, and left as it is. Only what this copy made is ever removed.
    let made = (0..8).find_map(|_| {
        let temp = (steps.temp)(to);
        match fs::OpenOptions::new().write(true).create_new(true).open(&temp) {
            Ok(file) => Some(Ok((temp, file))),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => None,
            Err(error) => Some(Err(error)),
        }
    });
    let Some(Ok((temp, mut target))) = made else { return false };
    let copied = (|| {
        let mut source = fs::File::open(from)?;
        let length = std::io::copy(&mut source, &mut target)?;
        (steps.flush)(&target)?;
        if fs::metadata(from)?.len() != length {
            return Err(std::io::Error::other("the copy came out a different length"));
        }
        Ok(())
    })();
    if copied.is_err() || fs::symlink_metadata(to).is_ok() || fs::rename(&temp, to).is_err() {
        let _ = fs::remove_file(&temp);
        return false;
    }
    if fs::remove_file(from).is_err() {
        let _ = fs::remove_file(to);
        return false;
    }
    true
}

/// Whether two folders are on one drive (a rename between them works), tried with a scrap of
/// a file under a name nothing has (`create_new`); only the file it made is removed.
pub fn same_drive(from: &Path, to: &Path) -> bool {
    let probe = crate::config::temp_for(&from.join("move-test"));
    let Some(name) = probe.file_name() else { return false };
    let there = to.join(name);
    if fs::OpenOptions::new().write(true).create_new(true).open(&probe).is_err() {
        return false;
    }
    let same = fs::symlink_metadata(&there).is_err() && fs::rename(&probe, &there).is_ok();
    let _ = fs::remove_file(if same { &there } else { &probe });
    same
}

/// Fetches one song's audio into the downloads folder. Runs on a worker thread. `quality`
/// is a bitrate cap in kbps, or 0 to keep the file as it is on the server.
#[derive(Debug)]
enum FetchFailure {
    Cancelled,
    /// The music server refused the login (or it was set aside): held, not failed.
    Held,
    /// The server does no more for now (429): waited for, and asked again (`fetch_in_turn`).
    Busy,
    Failed { shape: FaultShape, reason: String },
}

impl FetchFailure {
    fn write(error: std::io::Error) -> Self {
        if matches!(error.kind(), std::io::ErrorKind::StorageFull | std::io::ErrorKind::QuotaExceeded) {
            return Self::failed(FaultShape::Write, NO_ROOM);
        }
        Self::failed(FaultShape::Write, format!("{CANT_SAVE} {error}"))
    }

    fn failed(shape: FaultShape, reason: impl ToString) -> Self {
        Self::Failed { shape, reason: reason.to_string() }
    }
}

/// How long a download's connection may bring nothing before the download ends as one whose
/// connection was dropped (PD1c): failed, with the words and Retry a dropped one has. Bytes
/// arriving, however slowly, start it again: never a limit on the whole song. (The tests' is
/// short: a minute is too long to wait for there.)
#[cfg(not(test))]
const IDLE: std::time::Duration = std::time::Duration::from_secs(60);
#[cfg(test)]
const IDLE: std::time::Duration = std::time::Duration::from_secs(2);

/// The reason a connection dropped part-way through a song gives (the HTTP library's own
/// words), so a silent one ends with the same words and Retry.
const DROPPED: &str = "Peer disconnected";

/// Whether a read failed because nothing came for IDLE.
fn went_silent(error: &std::io::Error) -> bool {
    matches!(error.kind(), std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock)
        || error.get_ref().and_then(|inner| inner.downcast_ref::<ureq::Error>()).is_some_and(|inner| matches!(inner, ureq::Error::Timeout(_)))
}

/// `fetch`, waiting whenever the server says it does no more for this person for now: nothing
/// has failed, and it goes on by itself. It rests before that is so, too (`downloads_wait`). `told`
/// runs as a wait begins and ends.
fn fetch_in_turn(
    client: &Client, folder: &Folder, song: &Song, quality: u32, progress: &AtomicU32, cancel: &AtomicBool, told: &dyn Fn(),
) -> Result<Fetched, FetchFailure> {
    loop {
        if client.downloads_wait().is_some() {
            told();
            // (A login let go of waits for nothing: `fetch` says what becomes of it.)
            while client.downloads_wait().is_some() && !client.retired() && !client.refused() && !cancel.load(Ordering::Relaxed) {
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
            told();
        }
        if cancel.load(Ordering::Relaxed) {
            return Err(FetchFailure::Cancelled);
        }
        match fetch(client, folder, song, quality, progress, cancel) {
            Err(FetchFailure::Busy) => {}
            result => return result,
        }
    }
}

fn whole(bytes: u64, known: u64) -> bool {
    bytes > 0 && (known == 0 || bytes == known)
}

/// Where fetched songs go.
struct Folder {
    dir: PathBuf,
    /// The files the downloads named as these were asked for: none of them is ever another's, also
    /// if it has gone from the folder. (What arrives later is there, and no file is replaced.)
    named: HashSet<String>,
}

impl Folder {
    /// A name for a song's file that nothing has. `stem`: made of its id.
    fn free_name(&self, stem: &str, ending: &str) -> Result<String, FetchFailure> {
        let unread = std::cell::Cell::new(None);
        let taken = |name: &str| self.named.contains(name) || match fs::metadata(self.dir.join(name)) {
            Ok(_) => true,
            Err(error) => {
                if error.kind() != std::io::ErrorKind::NotFound { unread.set(Some(error)); }
                false
            }
        };
        let name = nexus_core::renamed::file_name(stem, ending, taken);
        match unread.take() {
            Some(error) => Err(FetchFailure::write(error)),
            None => name.ok_or_else(|| FetchFailure::failed(FaultShape::Write, NAMES_TAKEN)),
        }
    }
}

fn fetch(
    client: &Client,
    folder: &Folder,
    song: &Song,
    quality: u32,
    progress: &AtomicU32,
    cancel: &AtomicBool,
) -> Result<Fetched, FetchFailure> {
    let dir = &folder.dir;
    let suffix = song.suffix.to_lowercase();
    let playable = NATIVE_SUFFIXES.contains(&suffix.as_str());
    // The original is kept when lossless is asked for, or when it's already within the
    // limit. Otherwise the server converts it, as it would for streaming. (Formats the app
    // can't decode itself are always converted.)
    let original = as_stored(playable, quality, song.bit_rate);
    let rate = if quality == 0 { 320 } else { quality };
    let (url, extension, expected) = if original {
        (client.stream_url(&song.id, 0, 0), suffix, song.size)
    } else {
        (client.stream_url(&song.id, rate, 0), "mp3".to_string(), song.duration as u64 * rate as u64 * 125)
    };
    if song.id.is_empty() {
        return Err(FetchFailure::failed(FaultShape::UnexpectedAnswer, "unexpected song id"));
    }
    let stem = crate::ids::file_key(&song.id);
    // What a song is saved as: with the size and the kind of the file that came (the contract,
    // 1.2.1), which may be another than the list said. A conversion says nothing of that.
    let taken = if original { Taken::AsItIs { size: song.size } } else { Taken::Converted { seconds: song.duration, kbps: rate } };
    // Only an original has a known size. Never replace a file of the person's, nor of another
    // download. If the usual name holds a short file, a whole copy can land beside it and
    // survive a restart.
    let known = if original { song.size } else { 0 };
    // A conversion has none, and the server can cut one short without saying so: one far too
    // short for its length in time isn't the song.
    let least = if original { Least::default() } else { least(song, rate) };
    // A copy may have arrived just before closing, also beside a short file that has gone since:
    // look for a usable one at the first two names before starting a stream.
    for file in [format!("{stem}.{extension}"), format!("{stem}.2.{extension}")] {
        if folder.named.contains(&file) { continue; }
        let Ok(meta) = fs::metadata(dir.join(&file)) else { continue };
        if meta.is_file() && whole(meta.len(), known) && meta.len() >= least.bytes(&dir.join(&file)) {
            let song = taken.to_save(song, meta.len(), "");
            return Ok(Fetched { entry: Entry { song, file, bytes: meta.len(), at: chrono::Utc::now().timestamp() }, created: false });
        }
    }
    let mut file = folder.free_name(&stem, &extension)?;
    // Each go has its own name to arrive in, in the same shape the next start clears.
    static STAGED: AtomicU64 = AtomicU64::new(1);
    let temp = dir.join(format!("{stem}.{extension}.{}.part", STAGED.fetch_add(1, Ordering::Relaxed)));
    // Check the destination before asking for audio. An unplugged drive can affect a whole album.
    let mut out = fs::File::create(&temp).map_err(FetchFailure::write)?;
    let (mut body, length, kind) = match client.open_stream_of(&url, None, IDLE) {
        Ok(stream) => stream,
        Err(e) => {
            drop(out);
            let _ = fs::remove_file(&temp);
            return Err(match e {
                _ if client.refused() || client.retired() => FetchFailure::Held,
                crate::subsonic::ApiError::Busy(_) => FetchFailure::Busy,
                e => FetchFailure::failed(diagnostics::connection_shape(&e), e),
            });
        }
    };
    let expected = length.filter(|n| *n > 0).unwrap_or(expected).max(1);
    let mut buf = vec![0u8; 128 * 1024];
    let mut bytes = 0u64;
    let copied = loop {
        if cancel.load(Ordering::Relaxed) {
            break Err(FetchFailure::Cancelled);
        }
        match body.read(&mut buf) {
            Ok(0) => break Ok(()),
            Ok(n) => {
                if let Err(e) = out.write_all(&buf[..n]) {
                    break Err(FetchFailure::write(e));
                }
                bytes += n as u64;
                // Held just short of full until the file is in place.
                progress.store((bytes * 1000 / expected).min(990) as u32, Ordering::Relaxed);
            }
            // Silent for IDLE: ended as a dropped connection is, never taken as the end.
            Err(e) if went_silent(&e) => break Err(FetchFailure::failed(FaultShape::Read, DROPPED)),
            Err(e) => break Err(FetchFailure::failed(FaultShape::Read, e)),
        }
    };
    drop(out);
    let copied = copied.and_then(|()| match bytes {
        0 => Err(FetchFailure::failed(FaultShape::UnexpectedAnswer, "The server sent nothing.")),
        // A song can be retagged on the server while it waits. Prefer this response's length.
        _ if !whole(bytes, length.unwrap_or(known)) => Err(FetchFailure::failed(FaultShape::Read, "The song didn't match the size reported by the server.")),
        _ if bytes < least.bytes(&temp) => Err(FetchFailure::failed(FaultShape::Read, DROPPED)),
        // Cancelled as the last of it arrived: it isn't wanted, whole or not.
        _ if cancel.load(Ordering::Relaxed) => Err(FetchFailure::Cancelled),
        _ => Ok(()),
    });
    let song = taken.to_save(song, bytes, &kind);
    let copied = copied.and_then(|()| {
        // The file goes by the kind that came.
        let ending = song.suffix.to_lowercase();
        if original && ending != extension { file = folder.free_name(&stem, &ending)?; }
        Ok(())
    });
    if let Err(reason) = copied {
        let _ = fs::remove_file(&temp);
        return Err(reason);
    }
    let name = dir.join(&file);
    let created = publish(&temp, &name).map_err(FetchFailure::write)?;
    if !created && !name.metadata().is_ok_and(|meta| meta.is_file() && meta.len() == bytes) {
        return Err(FetchFailure::failed(FaultShape::Write, "Another file has that name in the downloads folder."));
    }
    Ok(Fetched { entry: Entry { song, file, bytes, at: chrono::Utc::now().timestamp() }, created })
}

/// What a fetch left in the account's folder: the entry, and whether this go made its file
/// (`false`: a file of that name was there already, and was left as it was).
struct Fetched {
    entry: Entry,
    created: bool,
}

/// Gives the staged file its name, **never over a file that has it** (W7c item 5). Says
/// whether it did; if the name was taken, the staged file goes and the one there stays.
fn publish(staged: &Path, name: &Path) -> std::io::Result<bool> {
    match crate::config::place_new(staged, name) {
        Ok(()) => Ok(true),
        Err(_) if name.exists() => {
            let _ = fs::remove_file(staged);
            Ok(false)
        }
        // A drive that can't make a second name for a file: moved, unless the name is taken.
        Err(error) if error.kind() == std::io::ErrorKind::Unsupported => {
            fs::rename(staged, name)?;
            Ok(true)
        }
        Err(error) => {
            let _ = fs::remove_file(staged);
            Err(error)
        }
    }
}

impl Controller {
    /// Songs asked for by themselves (`download_list`).
    #[cfg(test)]
    pub fn download_songs(self: &Rc<Self>, songs: Vec<Song>) {
        self.download_list(songs, None);
    }

    /// Saves these songs on this PC, as the person asked: ones already saved or on their way are
    /// skipped. `list`: the playlist (or Liked songs) they are the whole of, if they are.
    pub fn download_list(self: &Rc<Self>, songs: Vec<Song>, list: Option<&str>) {
        self.download_songs_with(songs, false, list.map_or(flows::For::Themselves, flows::For::List));
    }

    /// The id under which the page on screen is kept downloaded, if it's a playlist.
    fn page_collection(&self) -> Option<String> {
        let page = self.page.borrow();
        match &page.playlist {
            Some(playlist) => Some(playlist.id.clone()),
            None if page.liked_songs => Some("liked".into()),
            None => None,
        }
    }

    /// Marks a playlist as kept downloaded (or no longer).
    pub fn keep_downloaded(&self, id: &str, keep: bool) {
        // Said by the download or removal it goes with, which waits too.
        if self.downloads_held(Asked::Keep, true) {
            return;
        }
        let mut downloads = self.downloads.borrow_mut();
        downloads.keep_collection(id, keep);
        if !keep {
            downloads.checked.remove(id);
            self.retire_cancellations(&mut downloads);
        }
    }

    /// Whether `asked` waits (said unless `quiet`): while the downloads are being moved, or a
    /// move of them that a start found stopped is being finished or can't be settled yet
    /// (C57-3). Their list is not written meanwhile: a song the move has in its other folder
    /// would lose its entry, or be downloaded again.
    pub(crate) fn downloads_held(&self, asked: Asked, quiet: bool) -> bool {
        let said = self.move_standing.borrow().refuses(asked).or_else(|| {
            self.moving_downloads.get().then(|| "The downloads are being moved to another folder. Try again when that's done.".to_string())
        });
        let Some(said) = said else { return false };
        if !quiet {
            self.toast(said);
        }
        true
    }

    /// A new like or playlist addition here supersedes a previous cancellation.
    /// Release it at the press so a later cancellation still wins over a late reply.
    pub(crate) fn adding_to_kept(&self, list: &str, songs: &[Song]) -> bool {
        let mut downloads = self.downloads.borrow_mut();
        if !downloads.collections.iter().any(|id| id == list) { return false; }
        self.no_longer_out(&mut downloads, songs);
        // (One that is here for a flow is the person's own from now on.)
        self.asked_for_themselves(&mut downloads, songs, crate::config::Durable::InPassing);
        true
    }

    pub(crate) fn added_to_kept(self: &Rc<Self>, list: &str, songs: Vec<Song>) {
        if !self.is_offline() && self.downloads.borrow().collections.iter().any(|id| id == list) {
            self.download_songs_with(songs, true, flows::For::List(list));
        }
    }

    /// Downloads whatever has been added to the playlists that are kept downloaded.
    pub fn sync_collections(self: &Rc<Self>) {
        self.read_collections(true);
    }

    // After a cancellation check membership only. Stopping a download must not start others.
    // What has left a kept flow goes, whatever the look was for.
    fn read_collections(self: &Rc<Self>, top_up: bool) {
        if self.is_offline() {
            return;
        }
        let (collections, pass) = {
            let mut downloads = self.downloads.borrow_mut();
            downloads.checked.clear();
            downloads.collection_pass = Arc::default();
            downloads.flows.look_begins();
            (downloads.collections.clone(), downloads.collection_pass.clone())
        };
        if collections.is_empty() {
            self.let_go();
        }
        let asked = std::time::Instant::now();
        let mark = self.list_mark();
        for id in collections {
            let (list, pass) = (id.clone(), pass.clone());
            self.request(
                move |client| {
                    if id == "liked" {
                        client.starred().map(|found| (None, found.songs))
                    } else {
                        client.playlist(&id).map(|p| {
                            let songs = p.songs.clone();
                            (Some(p), songs)
                        })
                    }
                },
                move |ctl, result| {
                    if !ctl.downloads.borrow().collections.contains(&list) { return; }
                    if let Ok((Some(playlist), _)) = &result {
                        ctl.keep_downloaded_playlist(playlist.clone(), asked, mark);
                    }
                    let result = result.map(|(_, songs)| songs);
                    // An older reply may still supply new songs, but cannot retire a later cancellation.
                    let current = Arc::ptr_eq(&pass, &ctl.downloads.borrow().collection_pass);
                    if current {
                        match &result {
                            Ok(songs) => ctl.checked_collection(&list, songs),
                            Err(crate::subsonic::ApiError::Server { code: 70, .. }) if list != "liked" => ctl.checked_collection(&list, &[]),
                            _ => {}
                        }
                    }
                    let heard = (current && ctl.downloads.borrow().flows.any()).then(|| match &result {
                        Ok(songs) => Some(songs.iter().map(|song| song.id.clone()).collect()),
                        // (A playlist that was deleted wants nothing. A flow switched off is no
                        // reason to take its songs away.)
                        Err(crate::subsonic::ApiError::Server { code: 70, .. }) if list != "liked" && !nexus_core::playlists::read_only(&list) => Some(HashSet::new()),
                        Err(_) => None,
                    });
                    if top_up && let Ok(songs) = result { ctl.download_songs_with(songs, true, flows::For::List(&list)); }
                    if let Some(songs) = heard { ctl.list_heard(list, songs); }
                },
            );
        }
    }

    /// Keeps what is still to be downloaded, off the window's thread.
    fn keep_waiting(&self) {
        let (file, waiting) = (waiting_file(&self.paths.settings, &self.account()), self.downloads.borrow().waiting());
        if waiting.is_empty() {
            self.saver.remove(file);
        } else if !self.account().is_empty() {
            self.saver.write_durable(file, move || serde_json::to_vec(&waiting).ok());
        }
    }

    /// What was still to come, as the account's downloads have just been read.
    pub(crate) fn restore_waiting(&self) {
        let kept: Vec<Song> = fs::read(waiting_file(&self.paths.settings, &self.account())).ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default();
        let before = kept.len();
        let mut downloads = self.downloads.borrow_mut();
        downloads.cancelled = taken_out::TakenOut::of(&cancelled_file(&self.paths.settings, &downloads.account));
        downloads.flows = flows::Flows::of(&self.paths.settings, &downloads.account);
        downloads.checked.clear();
        let Downloads { files, cancelled, .. } = &mut *downloads;
        // A missing drive also looks like an empty list of kept playlists.
        if cancelled.downloads_first(|id| files.contains_key(id)) { self.save_cancellations(&downloads); }
        downloads.wait_for(kept);
        drop(downloads);
        // A previous run may have saved arrivals before it could finish the batch.
        if self.downloads.borrow().held.len() < before { self.keep_waiting(); }
    }

    /// The server answers: what waits is asked for, quietly, once (no room, or a move: it waits on).
    pub(crate) fn ask_waiting(self: &Rc<Self>) {
        let waiting = if self.is_offline() { Vec::new() } else { self.downloads.borrow_mut().take_held() };
        if !waiting.is_empty() {
            self.download_songs_with(waiting.clone(), true, flows::For::Again);
            self.downloads.borrow_mut().wait_for(waiting);
        }
    }

    /// `quiet` skips the messages: used when topping up in the background.
    fn download_songs_with(self: &Rc<Self>, songs: Vec<Song>, quiet: bool, why: flows::For) {
        let Some(client) = self.client() else { return };
        if self.downloads_held(Asked::Download, quiet) {
            return;
        }
        let quality = self.settings.borrow().download_quality;
        let mut kept = false;
        // Whether some may be here already, and wait for the library to be read again.
        let apart;
        let started: Vec<(Song, u64, Arc<AtomicU32>, Arc<AtomicBool>)> = {
            let mut downloads = self.downloads.borrow_mut();
            if !quiet {
                self.no_longer_out(&mut downloads, &songs);
            }
            match why {
                flows::For::Themselves => kept = self.asked_for_themselves(&mut downloads, &songs, crate::config::Durable::Flushed),
                flows::For::List(list) => self.in_it_again(&mut downloads, list, &songs),
                flows::For::Again => {}
            }
            let mut seen = HashSet::new();
            let wanted: Vec<Song> = songs
                .into_iter()
                .filter(|s| {
                    !crate::ids::not_in_library(s) && !downloads.has(&s.id) && !downloads.queued(&s.id)
                        && !downloads.cancelled.contains(&s.id) && seen.insert(s.id.clone())
                })
                .collect();
            if let flows::For::List(list) = why {
                self.fetched_for(&mut downloads, list, &wanted);
            }
            let wanted = {
                let (wanted, some) = downloads.set_apart(wanted);
                apart = some;
                wanted
            };
            // Is there room? Going by what the server says each file is, or for a smaller
            // copy what its length works out at, with something left over for the drive.
            let needed = wanted.iter().map(|song| expected_bytes(song, quality)).fold(SPARE, u64::saturating_add);
            if !wanted.is_empty() && let Some(free) = free_space(&downloads.dir).filter(|free| needed > *free) {
                let first = downloads.no_room.is_empty();
                let mut waiting: HashSet<_> = downloads.held.iter().map(|song| song.id.clone()).collect();
                for song in wanted {
                    downloads.no_room.insert(song.id.clone());
                    if waiting.insert(song.id.clone()) { downloads.held.push(song); }
                }
                drop(downloads);
                diagnostics::fault(FaultPlace::Downloads, FaultShape::Write);
                if first || !quiet {
                    let mb = (needed - free).div_ceil(1024 * 1024);
                    self.toast_note(format!("Free up about {mb} MB on the downloads drive, then retry in Downloads."));
                }
                self.keep_waiting();
                self.sync_downloads();
                if apart { self.load_library(); }
                return;
            }
            if downloads.jobs.is_empty() && downloads.batch_held.is_empty() {
                downloads.batch_total = 0;
                downloads.batch_done = 0;
                downloads.batch_failed = 0;
            }
            wanted
                .into_iter()
                .map(|song| {
                    if !downloads.batch_held.remove(&song.id) { downloads.batch_total += 1; }
                    downloads.next_attempt += 1;
                    let job = Job {
                        song: song.clone(),
                        attempt: downloads.next_attempt,
                        progress: Arc::new(AtomicU32::new(0)),
                        cancel: Arc::new(AtomicBool::new(false)),
                        asked_on: client.identity(),
                    };
                    downloads.not_failed(&song.id);
                    downloads.no_room.remove(&song.id);
                    downloads.held.retain(|held| held.id != song.id);
                    let handles = (song, job.attempt, job.progress.clone(), job.cancel.clone());
                    downloads.under_way.insert(job.song.id.clone(), job.progress.clone());
                    downloads.jobs.push(job);
                    handles
                })
                .collect()
        };
        if apart {
            if started.is_empty() {
                self.keep_waiting();
                self.sync_downloads();
            }
            self.load_library();
        }
        if started.is_empty() {
            if !quiet {
                self.toast(match (apart, kept) {
                    (true, _) => "Checking your library first",
                    (_, true) => "Kept in your downloads",
                    _ => "Already downloaded",
                });
                self.sync_download_button();
            }
            return;
        }
        if !quiet {
            let rest = self.downloads_rest(&self.downloads.borrow());
            self.toast(match (rest, started.len()) {
                (Some(minutes), _) => resting::reason(minutes),
                (None, 1) => format!("Downloading “{}”", started[0].0.title),
                (None, n) => format!("Downloading {n} songs"),
            });
        }
        self.keep_waiting();
        let covers = self.paths.covers.clone();
        let folder = {
            let downloads = self.downloads.borrow();
            Arc::new(Folder { dir: downloads.dir.clone(), named: downloads.entries.iter().map(|entry| entry.file.clone()).collect() })
        };
        // Whose these are: a result that comes back after the account has changed is not
        // taken for the next one's.
        let turn = self.turn.get();
        for (song, attempt, progress, cancel) in started {
            // Show it as on its way straight off.
            self.mark_download(&song.id);
            let (client, folder, covers) = (client.clone(), folder.clone(), covers.clone());
            self.download_pool.spawn(move || {
                let result = fetch_in_turn(&client, &folder, &song, quality, &progress, &cancel, &|| post(|ctl| ctl.sync_downloads()));
                if result.is_ok() && !song.cover_art.is_empty() {
                    // Have the artwork on disk too, for when the server can't be reached.
                    let _ = crate::covers::ensure_file(&client, &covers, &song.cover_art);
                }
                let id = song.id.clone();
                post(move |ctl| {
                    if ctl.turn.get() == turn {
                        ctl.download_finished(&id, attempt, result);
                    } else if let Ok(fetched) = result {
                        // Arrived for an account's turn that is over: the file goes, if this go
                        // made it and no list of that folder's has or wants it now.
                        ctl.drop_unwanted(&folder.dir, fetched);
                    }
                });
            });
        }
        self.sync_downloads();
    }

    fn download_finished(self: &Rc<Self>, id: &str, attempt: u64, result: Result<Fetched, FetchFailure>) {
        let mut again = None;
        let mut unwanted = None;
        {
            let mut downloads = self.downloads.borrow_mut();
            // No longer listed means this go was cancelled while it was fetching. (The song
            // may have been asked for again since: that go is listed, and left alone.)
            let wanted = downloads.jobs.iter().position(|job| job.song.id == id && job.attempt == attempt).map(|at| downloads.jobs.remove(at));
            if wanted.is_some() {
                downloads.under_way.remove(id);
            }
            match (result, wanted) {
                (Ok(fetched), Some(job)) => {
                    // Audio could finish on a retired connection but the next call, for its cover, couldn't.
                    if !job.song.cover_art.is_empty() && !self.is_offline()
                        && let Some(client) = self.client().filter(|client| client.installed_since(job.asked_on))
                    {
                        let covers = self.paths.covers.clone();
                        self.art_pool.spawn(move || { let _ = crate::covers::ensure_file(&client, &covers, &job.song.cover_art); });
                    }
                    let first = !downloads.has(id);
                    if !fetched.created {
                        // The file was here before: it may be the person's, on a list that was lost.
                        self.asked_for_themselves(&mut downloads, std::slice::from_ref(&fetched.entry.song), crate::config::Durable::InPassing);
                    }
                    downloads.batch_done += 1;
                    downloads.add(fetched.entry);
                    // Under an id that the library in use doesn't have: it may have another for this very
                    // file, and the downloads have had theirs. They are given them once more.
                    if crate::search::current().is_some_and(|index| !index.library.songs.iter().any(|song| song.id == id)) {
                        downloads.followed = 0;
                    }
                    if downloads.cancelled.contains(id) && downloads.cancelled.downloads_first(|had| had == id) { self.save_cancellations(&downloads); }
                    if first && let Some(observed) = crate::journal::ActionTime::now() {
                        observed.download(true, id);
                    }
                }
                // A go that was cancelled finished anyway. Its file goes, if this go made it
                // and the song has not been asked for again or downloaded since.
                (Ok(fetched), None) => unwanted = Some(fetched),
                (Err(FetchFailure::Held), Some(job)) => {
                    // Not failed: asked for again, once, when the login is renewed; at once if
                    // it already has been. Either way, it keeps its place in this batch.
                    downloads.batch_held.insert(job.song.id.clone());
                    let ready = !self.is_offline() && !self.downloads_held(Asked::Download, true);
                    again = downloads.hold(job.song, job.asked_on, self.client().as_ref().filter(|_| ready));
                }
                (Err(failure), Some(job)) => {
                    let reason = match failure {
                        FetchFailure::Cancelled => "cancelled".into(),
                        FetchFailure::Held | FetchFailure::Busy => unreachable!(),
                        FetchFailure::Failed { shape, reason } => {
                            diagnostics::fault(FaultPlace::Downloads, shape);
                            if reason == NO_ROOM { downloads.no_room.insert(job.song.id.clone()); }
                            // A disk failure waits for the same retry or next start as a broken connection.
                            if matches!(shape, FaultShape::Connection | FaultShape::Read | FaultShape::Write) { downloads.held.push(job.song.clone()); }
                            reason
                        }
                    };
                    downloads.batch_failed += 1;
                    downloads.failed.retain(|(failed, _)| failed.id != job.song.id);
                    downloads.failed.push((job.song, reason));
                }
                (Err(_), None) => {}
            }
            // The last of a batch: the list of downloads goes to disk now.
            let over = downloads.jobs.is_empty();
            downloads.save_if_due(over);
        }
        if let Some(fetched) = unwanted {
            let dir = self.downloads.borrow().dir.clone();
            self.drop_unwanted(&dir, fetched);
        }
        self.mark_download(id);
        if let Some(song) = again {
            self.download_songs_with(vec![song], true, flows::For::Again);
        }
        let finished = {
            let downloads = self.downloads.borrow();
            let idle = downloads.jobs.is_empty() && downloads.batch_total > 0;
            if idle { self.keep_waiting(); }
            (idle && downloads.batch_held.is_empty()).then_some((downloads.batch_done, downloads.batch_failed))
        };
        if let Some((done, failed)) = finished {
            self.downloads.borrow_mut().batch_total = 0;
            if failed > 0 { self.check_server(); } // Gone? Then its return is looked for, and the rest goes.
            match (done, failed) {
                (0, 0) => {}
                (1, 0) => self.toast("Download finished"),
                (_, 0) => self.toast(format!("{done} songs downloaded")),
                (0, _) => self.toast(self.downloads.borrow().failure_message(failed)),
                (1, _) => self.toast(format!("1 song downloaded. {failed} failed. See Downloads.")),
                _ => self.toast(format!("{done} songs downloaded; {failed} couldn't be. See Downloads.")),
            }
        }
        self.sync_downloads();
    }

    /// A download that came back and is not taken: its file goes **only if this go made it**
    /// and the list of that folder in use now neither has the file nor is fetching the song (W7c
    /// item 5). Removed off the window's thread.
    fn drop_unwanted(&self, dir: &Path, fetched: Fetched) {
        if !fetched.created {
            return;
        }
        let id = &fetched.entry.song.id;
        let theirs = {
            let downloads = self.downloads.borrow();
            downloads.dir == dir && (downloads.names(&fetched.entry.file) || downloads.queued(id))
        };
        if !theirs {
            let path = dir.join(&fetched.entry.file);
            self.download_pool.spawn(move || {
                let _ = fs::remove_file(path);
            });
        }
    }

    /// Stops these songs' downloads, whether waiting or part-way through.
    pub fn cancel_downloads(self: &Rc<Self>, ids: &[String]) {
        let check = {
            let mut downloads = self.downloads.borrow_mut();
            // The question can have been open for several arrivals. Only stop what still waits.
            let selected: HashSet<_> = ids.iter().collect();
            let stopped: Vec<Song> = downloads.jobs.iter().map(|job| &job.song).chain(&downloads.held)
                .filter(|song| selected.contains(&song.id)).cloned().collect();
            self.take_out(&mut downloads, stopped)
        };
        self.stop_downloads(ids);
        if check { self.read_collections(false); }
    }

    /// These are not to be fetched: those on their way stop, and none waits any more.
    fn stop_downloads(self: &Rc<Self>, ids: &[String]) {
        {
            let mut downloads = self.downloads.borrow_mut();
            let selected: HashSet<_> = ids.iter().collect();
            let before = downloads.jobs.len();
            downloads.jobs.retain(|job| {
                let cancelled = selected.contains(&job.song.id);
                if cancelled {
                    job.cancel.store(true, Ordering::Relaxed);
                }
                !cancelled
            });
            for id in ids {
                downloads.under_way.remove(id);
                downloads.not_failed(id);
            }
            downloads.forget_held(ids);
            let over = downloads.jobs.is_empty();
            downloads.save_if_due(over);
            let cancelled = before - downloads.jobs.len();
            downloads.batch_total = downloads.batch_total.saturating_sub(cancelled);
            if downloads.jobs.is_empty() && downloads.batch_held.is_empty() {
                downloads.batch_total = 0;
            }
        }
        self.keep_waiting();
        for id in ids {
            self.mark_download(id);
        }
        self.sync_downloads();
    }

    /// Deletes these songs' saved copies, and stops any that are still on their way. False
    /// (and said) when removals wait (`downloads_held`).
    pub fn remove_downloads(self: &Rc<Self>, ids: &[String]) -> bool {
        if self.downloads_held(Asked::Removal, false) {
            return false;
        }
        // (A row can still have the id its download had before.)
        let asked = ids;
        let ids: &[String] = &ids.iter().map(|id| self.downloads.borrow().own(id).unwrap_or(id).to_owned()).collect::<Vec<_>>();
        let observed = crate::journal::ActionTime::now();
        let kept: Vec<_> = if observed.is_some() {
            let downloads = self.downloads.borrow();
            let mut seen = HashSet::new();
            ids.iter().filter(|id| downloads.has(id) && seen.insert(id.as_str())).collect()
        } else {
            Vec::new()
        };
        let removed = match ids {
            [id] => self.downloads.borrow().entry(id).map(|entry| entry.song.clone()),
            _ => None,
        };
        self.downloads.borrow_mut().remove_many(ids);
        if let Some(song) = removed {
            let mut downloads = self.downloads.borrow_mut();
            let out = !downloads.has(&song.id) && self.take_out(&mut downloads, vec![song]);
            drop(downloads);
            if out { self.read_collections(false); }
        }
        if let Some(observed) = observed {
            for id in kept {
                if !self.downloads.borrow().has(id) {
                    observed.download(false, id);
                }
            }
        }
        self.cancel_downloads(ids);
        for (id, _) in asked.iter().zip(ids).filter(|(asked, id)| asked != id) {
            self.mark_download(id);
        }
        true
    }

    /// Moves the signed-in person's downloads into `chosen` (a folder of their own inside it:
    /// `account_dir`) and keeps them there from now on. **Only theirs** (W7c item 5): their
    /// list, their playlists kept downloaded and the files their list names; every other
    /// account's stay where they are. What it comes to is kept for the account it was begun
    /// for, whoever is signed in when it ends; it is shown only if that account is still in.
    pub fn move_downloads(self: &Rc<Self>, chosen: PathBuf) {
        let owner = self.account();
        if owner.is_empty() {
            return;
        }
        // Never over an earlier move's record (C57-3, W1a): it would be lost, and with it the
        // songs it has in its other folder.
        if self.move_held() {
            return;
        }
        let record_file = move_record_file(&self.paths.settings, &owner);
        if fs::symlink_metadata(&record_file).is_ok() {
            return self.toast("An earlier move of your downloads isn't finished yet, so nothing was moved. It is tried again when the app next starts.");
        }
        let from = self.downloads.borrow().dir.clone();
        let folder = {
            let mut settings = self.settings.borrow().clone();
            settings.downloads_dirs.insert(owner.clone(), chosen.display().to_string());
            account_dir(&settings, &self.paths.downloads, &owner)
        };
        if folder == from || chosen == from {
            return;
        }
        if !self.downloads.borrow().jobs.is_empty() || self.moving_downloads.get() {
            return self.toast("Wait for the downloads under way to finish, then choose the folder again.");
        }
        if fs::create_dir_all(&folder).is_err() || !folder.is_dir() {
            diagnostics::fault(FaultPlace::Downloads, FaultShape::Write);
            return self.toast(format!("{} can't be used as a folder.", chosen.display()));
        }
        // The list as it stands, on the disk, before anything is decided from it.
        if let Err(said) = self.downloads.borrow_mut().ready_to_move() {
            diagnostics::fault(FaultPlace::Downloads, FaultShape::Write);
            return self.toast(said);
        }
        let plan = match plan_for(&from, &owner) {
            Ok(plan) => plan,
            Err(said) => {
                diagnostics::fault(FaultPlace::Downloads, FaultShape::Read);
                return self.toast(said);
            }
        };
        // Room for what moves, unless it's the same drive (when nothing is copied).
        if let Some(free) = free_space(&folder).filter(|free| !same_drive(&from, &folder) && plan.bytes + SPARE > *free) {
            diagnostics::fault(FaultPlace::Downloads, FaultShape::Write);
            return self.toast(format!(
                "Not enough room there: the downloads come to {}, and that drive has {} free. (Half a gigabyte is always left spare.)",
                size_label(plan.bytes),
                size_label(free)
            ));
        }
        // On the disk before the first file moves (C57-3): what a start finds stopped part-way
        // by a close, a kill or a power cut, it finishes (`settle_stopped_move`).
        let (previous, previous_shown) = {
            let settings = self.settings.borrow();
            let previous = settings.downloads_dirs.get(&owner).cloned();
            let shown = previous.clone().or_else(|| Some(settings.downloads_dir.clone()).filter(|dir| !dir.is_empty()));
            (previous, shown.unwrap_or_else(|| self.paths.downloads.display().to_string()))
        };
        let record = Record {
            account: owner.clone(),
            from: from.display().to_string(),
            to: folder.display().to_string(),
            chosen: chosen.display().to_string(),
            previous,
            previous_shown,
            files: plan
                .names
                .iter()
                .zip(&plan.lengths)
                .map(|(name, length)| Moving { name: name.to_string_lossy().into_owned(), length: *length })
                .collect(),
        };
        forget_told(&self.paths.settings, &owner);
        if serde_json::to_vec(&record).map_err(std::io::Error::other).and_then(|bytes| crate::config::write_surely(&record_file, &bytes)).is_err() {
            diagnostics::fault(FaultPlace::Downloads, FaultShape::Write);
            return self.toast("Nothing was moved: the note the app keeps of a move, to finish it if the app is stopped part-way, couldn't be saved first.");
        }
        self.moving_downloads.set(true);
        self.toast(format!("Moving your downloads to {}…", folder.display()));
        std::thread::spawn(move || {
            let moved = move_folder_by(&from, &folder, &plan, &MOVING);
            // Settled here unless all moved: all in the old folder again (nothing moved, or put
            // back), or split as the person is told, the app staying on the old folder. All
            // moved, the record goes once the setting naming the new folder is on the disk.
            if !matches!(moved, Moved::All(_)) {
                let _ = crate::config::remove_surely(&record_file);
            }
            post(move |ctl| {
                ctl.moving_downloads.set(false);
                if ctl.account() == owner {
                    // (A start that found its record meanwhile, signed out and in again, took
                    // it for one being finished.)
                    *ctl.move_standing.borrow_mut() = Standing::Settled;
                    ctl.downloads.borrow_mut().freeze(false);
                }
                // Still that account's downloads in hand (signed out and in again meanwhile,
                // too: NOTE-2): what it comes to is shown, and the list read from where it is.
                let shown = ctl.account() == owner;
                match moved {
                    Moved::All(_) => {
                        diagnostics::observe(Line::Note(Note::DownloadsFolderChanged));
                        // For the account it was begun for alone, whoever is in now.
                        ctl.settings.borrow_mut().downloads_dirs.insert(owner.clone(), chosen.display().to_string());
                        let saved = ctl.settings.borrow().save_surely(&ctl.paths.settings);
                        if saved {
                            let _ = crate::config::remove_surely(&record_file);
                        }
                        if !shown {
                            return;
                        }
                        *ctl.downloads.borrow_mut() = Downloads::load(folder.clone(), &owner);
                        if saved {
                            ctl.toast(format!("Your downloads are now in {}", folder.display()));
                        } else {
                            // The record stays, and the next start finishes it; the list in
                            // the new folder is not written meanwhile.
                            diagnostics::fault(FaultPlace::Downloads, FaultShape::Write);
                            ctl.unsettled(&owner, record.chosen.clone(), Why::Unsaved);
                        }
                    }
                    _ if !shown => return,
                    Moved::Taken(taken) => {
                        diagnostics::fault(FaultPlace::Downloads, FaultShape::Write);
                        ctl.toast(if taken == 1 {
                            format!("A file with the same name as one of your downloads is already in {}, so nothing was moved. Choose an empty folder, or move it out of that one first.", folder.display())
                        } else {
                            format!("{taken} files with the same names as your downloads are already in {}, so nothing was moved. Choose an empty folder, or move those out of it first.", folder.display())
                        });
                    }
                    Moved::Back { stuck, of } => {
                        diagnostics::fault(FaultPlace::Downloads, FaultShape::Write);
                        *ctl.downloads.borrow_mut() = Downloads::load(from, &owner);
                        ctl.toast(format!("{stuck} of {of} files couldn't be moved, so the downloads are staying where they were."));
                    }
                    Moved::Split { left } => {
                        diagnostics::fault(FaultPlace::Downloads, FaultShape::Write);
                        *ctl.downloads.borrow_mut() = Downloads::load(from.clone(), &owner);
                        ctl.toast(format!(
                            "Some files couldn't be moved, and {left} of those that had been couldn't be brought back: they are in {}. The rest are still in {}, where the app goes on keeping your downloads.",
                            folder.display(),
                            from.display()
                        ));
                    }
                }
                ctl.restore_waiting();
                ctl.sync_downloads();
                ctl.redraw_keeping_view();
                ctl.ask_waiting();
            });
        });
    }

    /// A move of `account`'s downloads that a close, a kill or a power cut stopped part-way
    /// (its record is still there) is settled, before the account's downloads are read
    /// (C57-3): finished, or put back if a file not of the app's has its name in the new
    /// folder, or forgotten if nothing had moved. **Finished only when the list it carries is
    /// found** (X1). A record whose folders aren't the ones its settings make (or that the
    /// setting names neither of) moves nothing and is set aside (said once). Files still to
    /// move are moved on a thread, downloads and removals waiting meanwhile as during a move.
    /// One that can't be settled now (a folder can't be reached, its list is in neither, a
    /// file is stuck, the record can't be read) keeps its record for the next start (**not**
    /// tried before then, unless the person gives it up: `offer_give_up`), the person is told
    /// once for each reason, and nothing writes the list meanwhile (`move_standing`). The
    /// move's other folder is given back while songs of the list may be in it, for the list to
    /// be read with (`Downloads::load_beside`).
    pub(crate) fn settle_stopped_move(&self, account: &str) -> Option<PathBuf> {
        *self.move_standing.borrow_mut() = Standing::Settled;
        let record_file = move_record_file(&self.paths.settings, account);
        let record = match fs::read(&record_file) {
            Ok(bytes) => serde_json::from_slice::<Record>(&bytes).ok().filter(|record| record.account == account),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
            // There, and can't be read now (another program holding it): as one cut short.
            Err(_) => None,
        };
        let Some(record) = record else {
            // Held as a folder that can't be reached is (X4): which move it is isn't known,
            // so nothing writes the list; tried again at the next start, or given up.
            diagnostics::fault(FaultPlace::Downloads, FaultShape::Read);
            self.unsettled(account, String::new(), Why::RecordUnread);
            return None;
        };
        let (from, to) = (PathBuf::from(&record.from), PathBuf::from(&record.to));
        let look = look_at(&record, &self.settings.borrow(), &self.paths.downloads);
        // The folder the list isn't read from: the songs of it already moved are there.
        let elsewhere = if look.setting == Setting::To { from.clone() } else { to.clone() };
        if self.moving_downloads.get() {
            // Being finished already (signed out and in again meanwhile): that goes on.
            *self.move_standing.borrow_mut() = Standing::Finishing { chosen: record.chosen.clone() };
            return Some(elsewhere);
        }
        let (forward, moves, drop_from, because) = match moving::decide(&look) {
            Decision::Forget => {
                let _ = crate::config::remove_surely(&record_file);
                forget_told(&self.paths.settings, account);
                return None;
            }
            Decision::Disagrees => {
                diagnostics::fault(FaultPlace::Downloads, FaultShape::Read);
                let _ = crate::config::set_aside(&record_file);
                forget_told(&self.paths.settings, account);
                self.toast_note(format!(
                    "A note of an earlier move of your downloads to {} doesn't match your settings, so nothing was moved by it. Any songs it had moved are still in {}, and the rest in {}.",
                    record.chosen, record.chosen, record.previous_shown
                ));
                return None;
            }
            Decision::Wait(side) => {
                diagnostics::fault(FaultPlace::Downloads, FaultShape::Read);
                // Named as the person chose it: the new folder's place, the one before, or both.
                let why = Why::waiting(&look, side, &record.previous_shown, &record.chosen);
                self.unsettled(account, record.chosen.clone(), why);
                return Some(elsewhere);
            }
            Decision::Finish { moves, drop_from } => (true, moves, drop_from, None),
            Decision::PutBack { moves, because } => (false, moves, Vec::new(), Some(because)),
        };
        if moves.is_empty() {
            for name in &drop_from {
                let _ = fs::remove_file(from.join(name));
            }
            if !self.stopped_move_settled(&record, forward) {
                self.unsettled(account, record.chosen.clone(), Why::Unsaved);
                return Some(elsewhere);
            }
            return None;
        }
        *self.move_standing.borrow_mut() = Standing::Finishing { chosen: record.chosen.clone() };
        self.moving_downloads.set(true);
        // Not said again at each start that meets the same stuck file (X3).
        if moving::says_finishing(told_of(&self.paths.settings, account).as_deref()) {
            self.toast(if forward {
                format!("Finishing the move of your downloads to {}, stopped part-way when the app last ended…", record.chosen)
            } else {
                format!("Putting your downloads back in {}: their move was stopped part-way when the app last ended…", record.previous_shown)
            });
        }
        std::thread::spawn(move || {
            let stuck = if forward { carry(&from, &to, &moves, &MOVING) } else { carry(&to, &from, &moves, &MOVING) };
            if stuck == 0 {
                for name in &drop_from {
                    let _ = fs::remove_file(from.join(name));
                }
            }
            post(move |ctl| {
                ctl.moving_downloads.set(false);
                let owner = record.account.clone();
                // Still that account's downloads in hand: how they stand is theirs.
                let ours = ctl.account() == owner;
                if stuck > 0 {
                    // The record stays: tried again at the next start.
                    diagnostics::fault(FaultPlace::Downloads, FaultShape::Write);
                    if ours {
                        let back = (!forward).then(|| record.previous_shown.clone());
                        ctl.unsettled(&owner, record.chosen.clone(), Why::Stuck { back, count: stuck });
                    }
                    return;
                }
                let settled = ctl.stopped_move_settled(&record, forward);
                if !ours {
                    return;
                }
                if !settled {
                    return ctl.unsettled(&owner, record.chosen.clone(), Why::Unsaved);
                }
                *ctl.move_standing.borrow_mut() = Standing::Settled;
                *ctl.downloads.borrow_mut() = Downloads::load(ctl.downloads_dir_for(&owner), &owner);
                ctl.toast(match because {
                    None => format!("Your downloads are now in {}: their move, stopped part-way when the app last ended, is finished.", record.chosen),
                    Some(because) => because.said(&record.chosen, &record.previous_shown),
                });
                ctl.restore_waiting();
                ctl.sync_downloads();
                ctl.redraw_keeping_view();
                ctl.ask_waiting();
            });
        });
        Some(elsewhere)
    }

    /// A move that can't be settled now: its record stays for the next start, nothing writes
    /// the list meanwhile, and the person is told why: once for each reason (X3), what was
    /// told kept beside the record (`move_told_file`).
    fn unsettled(&self, account: &str, chosen: String, why: Why) {
        let told = told_of(&self.paths.settings, account);
        let key = why.key();
        let tell = why.to_tell(told.as_deref());
        let standing = Standing::Unsettled { chosen, why };
        if tell {
            if let Some(said) = standing.told() {
                self.toast_note(said);
                let kept = serde_json::to_vec(&key).map_err(std::io::Error::other).and_then(|bytes| crate::config::write_surely(&move_told_file(&self.paths.settings, account), &bytes));
                if kept.is_err() {
                    diagnostics::fault(FaultPlace::Downloads, FaultShape::Write);
                }
            }
        }
        *self.move_standing.borrow_mut() = standing;
        self.downloads.borrow_mut().freeze(true);
    }

    /// Every file of a stopped move is where it ends: forward, the setting names the new
    /// folder and is saved surely; then the record goes. False when the setting couldn't be
    /// saved: the record is kept, for the next start.
    fn stopped_move_settled(&self, record: &Record, forward: bool) -> bool {
        let record_file = move_record_file(&self.paths.settings, &record.account);
        if forward && self.settings.borrow().downloads_dirs.get(&record.account) != Some(&record.chosen) {
            self.settings.borrow_mut().downloads_dirs.insert(record.account.clone(), record.chosen.clone());
            if !self.settings.borrow().save_surely(&self.paths.settings) {
                diagnostics::fault(FaultPlace::Downloads, FaultShape::Write);
                return false;
            }
            diagnostics::observe(Line::Note(Note::DownloadsFolderChanged));
        }
        let _ = crate::config::remove_surely(&record_file);
        forget_told(&self.paths.settings, &record.account);
        true
    }

    /// Another move asked for (Settings, Storage: Change) while one is unsettled or being
    /// finished: the way out is offered (X2), or what waits is said. True: nothing more is
    /// done for the press.
    pub(crate) fn move_held(self: &Rc<Self>) -> bool {
        let standing = self.move_standing.borrow().clone();
        match standing {
            Standing::Settled => false,
            Standing::Finishing { .. } => {
                if let Some(said) = standing.refuses(Asked::Move) {
                    self.toast(said);
                }
                true
            }
            Standing::Unsettled { .. } => {
                self.offer_give_up();
                true
            }
        }
    }

    /// What giving up the signed-in account's unsettled move would leave, and the words
    /// saying it; `None` (and said) when it can't be given up now: neither of its folders can
    /// be read.
    fn give_up_plan(&self) -> Option<(GiveUp, String)> {
        let account = self.account();
        let record_file = move_record_file(&self.paths.settings, &account);
        let record = fs::read(&record_file).ok().and_then(|bytes| serde_json::from_slice::<Record>(&bytes).ok()).filter(|record| record.account == account);
        let Some(record) = record else {
            let kept = self.downloads.borrow().dir.clone();
            // Never made here: a folder that can't be reached is no place to keep them.
            if !kept.is_dir() {
                self.toast(format!("The note of an unfinished move of your downloads can't be read, and {} can't be reached now, so the move can't be given up yet. It is tried again when the app next starts.", kept.display()));
                return None;
            }
            let listed = self.downloads.borrow().downloaded_count();
            let said = format!(
                "The note of an unfinished move of your downloads can't be read.\n\nIf it is given up: {}",
                moving::give_up_unread(listed, &kept.display().to_string())
            );
            return Some((GiveUp::Unread { account }, said));
        };
        let look = look_at(&record, &self.settings.borrow(), &self.paths.downloads);
        let Some(left) = moving::give_up(&look) else {
            self.toast(format!(
                "Your downloads' move to {} isn't finished, and neither {} nor {} can be reached now, so it can't be given up either. It is tried again when the app next starts.",
                record.chosen, record.previous_shown, record.chosen
            ));
            return None;
        };
        // Y2: the folders back meanwhile, a start settles it whole; said first.
        let restart = match &*self.move_standing.borrow() {
            Standing::Unsettled { why, .. } => moving::on_restart(why, &look, &record.previous_shown, &record.chosen),
            _ => None,
        };
        let said = format!(
            "Your downloads' move to {} isn't finished.{}\n\nIf it is given up: {}",
            record.chosen,
            restart.map(|said| format!(" {said}")).unwrap_or_default(),
            left.said(&record.previous_shown, &record.chosen)
        );
        Some((GiveUp::Record { record, left }, said))
    }

    /// The way out of a move that may never be finished (C57-3 X2): a confirmation that says
    /// what will then be true; "Keep waiting" first.
    pub(crate) fn offer_give_up(self: &Rc<Self>) {
        let Some((plan, said)) = self.give_up_plan() else { return };
        self.confirm_action("Give up the unfinished move?", &said, "Give up the move", move |ctl| ctl.give_up_move(plan));
        self.ui.global::<ui::Prompt>().set_cancel_label("Keep waiting".into());
    }

    /// Gives up the unfinished move, whole or not at all, deleting no file: the setting names
    /// the folder kept (saved surely), then the record is set aside (kept, beside the
    /// settings), the hold lifts, and the list in the kept folder is written as it now reads:
    /// the songs whose files are there. If anything has changed since it was asked, or a step
    /// can't be done, nothing is given up (the setting put back as it was).
    fn give_up_move(self: &Rc<Self>, plan: GiveUp) {
        let account = self.account();
        if !matches!(*self.move_standing.borrow(), Standing::Unsettled { .. }) || plan.account() != account {
            return;
        }
        let record_file = move_record_file(&self.paths.settings, &account);
        let before = self.settings.borrow().downloads_dirs.get(&account).cloned();
        let put_back_setting = |ctl: &Rc<Self>| {
            match &before {
                Some(dir) => ctl.settings.borrow_mut().downloads_dirs.insert(account.clone(), dir.clone()),
                None => ctl.settings.borrow_mut().downloads_dirs.remove(&account),
            };
            ctl.settings.borrow().save_surely(&ctl.paths.settings)
        };
        if let GiveUp::Record { record, left } = &plan {
            let look = look_at(record, &self.settings.borrow(), &self.paths.downloads);
            if moving::give_up(&look) != Some(*left) {
                return self.toast("Your downloads' folders have changed since, so nothing was given up. Press Change again to see what giving up would do now.");
            }
            let setting = match left.keep {
                Side::From => record.previous.clone(),
                Side::To => Some(record.chosen.clone()),
            };
            if setting != before {
                match &setting {
                    Some(dir) => self.settings.borrow_mut().downloads_dirs.insert(account.clone(), dir.clone()),
                    None => self.settings.borrow_mut().downloads_dirs.remove(&account),
                };
                if !self.settings.borrow().save_surely(&self.paths.settings) {
                    put_back_setting(self);
                    diagnostics::fault(FaultPlace::Downloads, FaultShape::Write);
                    return self.toast("The setting for where your downloads are couldn't be saved, so the move wasn't given up.");
                }
            }
        }
        if matches!(plan, GiveUp::Unread { .. }) && !self.downloads.borrow().dir.is_dir() {
            return self.toast("Your downloads folder can't be reached now, so the move wasn't given up.");
        }
        if crate::config::set_aside(&record_file).is_none() {
            if !put_back_setting(self) {
                diagnostics::fault(FaultPlace::Downloads, FaultShape::Write);
            }
            diagnostics::fault(FaultPlace::Downloads, FaultShape::Write);
            return self.toast("The app's note of the move couldn't be put aside, so the move wasn't given up.");
        }
        forget_told(&self.paths.settings, &account);
        if self.settings.borrow().downloads_dirs.get(&account) != before.as_ref() {
            diagnostics::observe(Line::Note(Note::DownloadsFolderChanged));
        }
        *self.move_standing.borrow_mut() = Standing::Settled;
        let kept = self.downloads_dir_for(&account);
        // Named as the person chose it (NOTE-4), the account's own folder if the record isn't known.
        let kept_shown = match &plan {
            GiveUp::Record { record, left } if left.keep == Side::From => record.previous_shown.clone(),
            GiveUp::Record { record, .. } => record.chosen.clone(),
            GiveUp::Unread { .. } => kept.display().to_string(),
        };
        let mut downloads = Downloads::load(kept.clone(), &account);
        if !downloads.write_list() {
            diagnostics::fault(FaultPlace::Downloads, FaultShape::Write);
        }
        *self.downloads.borrow_mut() = downloads;
        self.restore_waiting();
        self.sync_downloads();
        self.redraw_keeping_view();
        self.ask_waiting();
        self.toast(format!("The unfinished move was given up. Your downloads are kept in {kept_shown}."));
    }

    /// Has another go at the songs that couldn't be downloaded.
    pub fn retry_downloads(self: &Rc<Self>) {
        let downloads = self.downloads.borrow();
        // An oversized request must not hold up a retry of an unrelated failure.
        // A write that ran out of space is in both lists. Try it only with the blocked songs.
        let failed: Vec<_> = downloads.failed.iter().filter(|(song, _)| !downloads.no_room.contains(&song.id))
            .map(|(song, _)| song.clone()).collect();
        let blocked: Vec<_> = downloads.held.iter().filter(|song| downloads.no_room.contains(&song.id)).cloned().collect();
        drop(downloads);
        for songs in [failed, blocked] {
            if !songs.is_empty() { self.download_songs_with(songs, false, flows::For::Again); }
        }
    }

    pub fn confirm_remove_all_downloads(&self) {
        if self.downloads_held(Asked::Removal, false) {
            return;
        }
        let downloads = self.downloads.borrow();
        let Some(message) = crate::confirmation::download_removal_text(
            true, downloads.downloaded_count(), downloads.total_bytes(), downloads.pending_count(), !downloads.collections.is_empty(),
        ) else { return self.toast("Nothing downloaded"); };
        self.confirm_action(
            "Remove all downloads?",
            &message,
            "Remove all",
            |ctl| ctl.remove_all_downloads(),
        );
    }

    fn remove_all_downloads(self: &Rc<Self>) {
        if self.downloads_held(Asked::Removal, false) {
            return;
        }
        let ids: Vec<String> = {
            let downloads = self.downloads.borrow();
            downloads.song_refs().chain(downloads.held.iter()).map(|song| song.id.clone()).collect()
        };
        {
            let mut downloads = self.downloads.borrow_mut();
            downloads.forget_collections();
            downloads.checked.clear();
            self.retire_cancellations(&mut downloads);
        }
        if self.remove_downloads(&ids) {
            self.toast("Downloads removed");
        }
    }

    pub fn confirm_remove_downloads(&self, mut ids: Vec<String>, collection: Option<String>) {
        if self.downloads_held(Asked::Removal, false) {
            return;
        }
        ids.sort_unstable();
        ids.dedup();
        let downloads = self.downloads.borrow();
        let mut count = 0;
        let mut bytes = 0;
        for entry in &downloads.entries {
            if ids.binary_search(&entry.song.id).is_ok() {
                count += 1;
                bytes += entry.bytes;
            }
        }
        let pending = downloads.jobs.iter().map(|job| &job.song).chain(downloads.held.iter())
            .filter(|song| ids.binary_search(&song.id).is_ok()).count();
        let keeps_playlist = collection.as_ref().is_some_and(|id| downloads.collections.contains(id));
        let Some(message) = crate::confirmation::download_removal_text(false, count, bytes, pending, keeps_playlist)
            else { return self.toast("Nothing downloaded"); };
        self.confirm_action(
            "Remove these downloads?",
            &message,
            "Remove downloads",
            move |ctl| {
                // (Asked again: a move may have begun to be finished meanwhile.)
                if ctl.downloads_held(Asked::Removal, false) {
                    return;
                }
                if let Some(id) = &collection {
                    ctl.keep_downloaded(id, false);
                    ctl.flow_given_up(id);
                }
                if ctl.remove_downloads(&ids) {
                    if keeps_playlist {
                        ctl.ids_no_longer_out(&mut ctl.downloads.borrow_mut(), &ids);
                    }
                    ctl.toast("Removed from downloads");
                }
            },
        );
    }

    fn cancel_page_downloads(self: &Rc<Self>, mut ids: Vec<String>, collection: Option<String>) {
        ids.sort_unstable();
        ids.dedup();
        let keep_playlist = collection.as_ref().is_some_and(|id| self.downloads.borrow().collections.contains(id));
        let cancel = move |ctl: &Rc<Self>, ids: &[String]| {
            if let Some(id) = &collection {
                ctl.keep_downloaded(id, false);
            }
            ctl.cancel_downloads(ids);
            ctl.toast(if ids.len() == 1 { "Download cancelled" } else { "Downloads cancelled" });
        };
        if ids.len() < 2 {
            cancel(self, &ids);
        } else {
            self.confirm_action(
                "Cancel these downloads?",
                &crate::confirmation::Message::StopDownloads { pending: ids.len(), keep_playlist }.text(),
                "Stop downloads",
                move |ctl| cancel(ctl, &ids),
            );
        }
    }

    /// Brings every row for this song up to date with whether it's downloaded or on its way.
    fn mark_download(&self, id: &str) {
        let (offline, downloads) = (self.is_offline(), self.downloads.borrow());
        let (downloaded, progress) = (downloads.has(id), downloads.progress_of(id));
        self.each_row_of(id, |track| {
            let changed = track.downloaded != downloaded || track.progress != progress;
            track.downloaded = downloaded;
            track.progress = progress;
            changed
        });
        // With no server, whether it plays goes for the recording's rows on other albums too. (A kept
        // copy is found by the song, which a row doesn't have.)
        let kept = |id: &str| {
            let (page, playback, history) = (self.page.borrow(), self.playback.borrow(), self.history.borrow());
            page.songs.iter().chain(&playback.queue).chain(history.iter().map(|played| &played.song)).find(|song| song.id == id).is_some_and(|song| self.plays_offline(song))
        };
        self.each_row_like(id, |track| {
            let unavailable = offline && downloads.plays_for(&track.id, true).is_none() && !kept(&track.id);
            std::mem::replace(&mut track.unavailable, unavailable) != unavailable
        });
        drop(downloads);
        let page = self.page.borrow();
        if !page.offers.is_empty() {
            let offers = self.ui.global::<ui::View>().get_offers();
            for (row, offer_data) in page.offers.iter().enumerate() {
                if !offer_data.song.is_empty()
                    && crate::ids::same(&offer_data.song, id)
                    && let Some(mut offer) = offers.row_data(row)
                {
                    let unavailable = self.offer_unavailable(offer_data);
                    if std::mem::replace(&mut offer.unavailable, unavailable) != unavailable {
                        offers.set_row_data(row, offer);
                    }
                }
            }
        }
    }

    /// Runs a few times a second while songs are downloading: moves the progress bars along.
    pub fn tick_downloads(self: &Rc<Self>) {
        let ids: Vec<String> = {
            let mut downloads = self.downloads.borrow_mut();
            downloads.save_if_due(false);
            if downloads.jobs.is_empty() {
                return;
            }
            // Only the ones under way can have moved.
            downloads.jobs.iter().filter(|job| job.progress.load(Ordering::Relaxed) > 0).map(|job| job.song.id.clone()).collect()
        };
        for id in ids {
            self.mark_download(&id);
        }
        if self.download_note_is_old() { return self.sync_downloads(); }
        self.sync_download_button();
        self.sync_download_progress();
    }

    /// Shows the overall progress on the taskbar button.
    fn sync_download_progress(&self) {
        #[cfg(windows)]
        {
            let downloads = self.downloads.borrow();
            crate::taskbar::set_progress((!downloads.jobs.is_empty()).then(|| downloads.batch_progress()));
        }
    }

    /// Refreshes everything that summarises the downloads: the sidebar line, Settings, the
    /// page's download button, and the Downloads page itself when it's showing.
    pub fn sync_downloads(self: &Rc<Self>) {
        let downloads = self.downloads.borrow();
        let (status, note) = self.downloads_line(&downloads);
        let app = self.ui.global::<ui::App>();
        app.set_download_status(status.into());
        app.set_download_note(note.into());
        let settings = self.ui.global::<ui::Settings>();
        // While a move is unfinished, said with it (X5): never a bare "Nothing downloaded".
        let shown = if downloads.is_empty() { String::new() } else { downloads.summary() };
        let summary = self.move_standing.borrow().storage(&shown).unwrap_or_else(|| downloads.summary());
        settings.set_downloads_summary(summary.into());
        settings.set_downloads_folder(downloads.dir.display().to_string().into());
        settings.set_downloads_folder_custom(downloads.dir != account_dir(&crate::config::Settings::default(), &self.paths.downloads, &downloads.account));
        drop(downloads);
        self.sync_download_progress();
        if matches!(self.current_route(), Some(Route::Downloads)) {
            let scroll = self.ui.global::<ui::View>().get_scroll_y();
            self.show_downloads(scroll);
        } else {
            self.sync_download_button();
        }
    }

    /// The download button on an album or playlist: 0 nothing saved, 1 in progress, 2 all saved.
    pub fn sync_download_button(&self) {
        let page = self.page.borrow();
        let downloads = self.downloads.borrow();
        let view = self.ui.global::<ui::View>();
        if matches!(self.current_route(), Some(Route::Downloads)) {
            // On the Downloads page the button shows the whole batch, and cancels it.
            let busy = !downloads.jobs.is_empty();
            view.set_can_download(busy);
            view.set_download_state(if busy { 1 } else { 0 });
            view.set_download_done((downloads.batch_done + downloads.batch_failed) as i32);
            view.set_download_total(downloads.batch_total as i32);
            view.set_download_progress(downloads.batch_progress());
            return;
        }
        let offered = page.songs.iter().any(|song| !crate::ids::not_in_library(song))
            && (page.playlist.is_some() || matches!(self.current_route(), Some(Route::Album(_)) | Some(Route::Liked)));
        view.set_can_download(offered);
        // (An entry that isn't in the library is no part of it: there is nothing to save.)
        let songs: Vec<&Song> = page.songs.iter().filter(|song| !crate::ids::not_in_library(song)).collect();
        // (Nor is one that is here only while a flow has it, but on a page kept downloaded.)
        let list = self.page_collection();
        let saved = songs.iter().filter(|s| downloads.stays(&s.id, list.as_deref())).count();
        let partial: f32 = songs.iter().map(|s| downloads.progress_of(&s.id).max(0.0)).sum();
        let busy = songs.iter().any(|s| downloads.queued(&s.id));
        view.set_download_state(if busy { 1 } else if saved == songs.len() && saved > 0 { 2 } else { 0 });
        view.set_download_done(saved as i32);
        view.set_download_total(songs.len() as i32);
        view.set_download_progress((saved as f32 + partial) / songs.len().max(1) as f32);
    }

    /// The button was pressed: cancel what's under way, download what's missing, or remove it
    /// all if nothing is.
    pub fn toggle_page_download(self: &Rc<Self>) {
        if matches!(self.current_route(), Some(Route::Downloads)) {
            let ids: Vec<String> = self.downloads.borrow().waiting().into_iter().map(|song| song.id).collect();
            return self.cancel_page_downloads(ids, None);
        }
        let songs = crate::ids::in_library(self.page.borrow().songs.clone());
        let collection = self.page_collection();
        let (all_saved, waiting) = {
            let downloads = self.downloads.borrow();
            let busy = songs.iter().any(|s| downloads.queued(&s.id));
            let waits = |s: &&Song| downloads.queued(&s.id) || busy && downloads.held.iter().any(|held| held.id == s.id);
            let waiting: Vec<String> = songs.iter().filter(waits).map(|s| s.id.clone()).collect();
            (songs.iter().all(|s| downloads.stays(&s.id, collection.as_deref())), waiting)
        };
        if !waiting.is_empty() {
            self.cancel_page_downloads(waiting, collection);
        } else if all_saved {
            let ids: Vec<String> = songs.iter().map(|s| s.id.clone()).collect();
            self.confirm_remove_downloads(ids, collection);
        } else {
            // A playlist downloaded as a whole stays that way as songs are added to it.
            if let Some(id) = &collection {
                self.keep_downloaded(id, true);
            }
            self.download_list(songs, collection.as_deref());
        }
    }

    /// Called when a page has loaded: if it's a playlist that's kept downloaded, fetch any of
    /// its songs that aren't saved yet. (Of one drawn from its kept copy once the server has
    /// answered: `Controller::take_reading`.)
    pub fn top_up_page(self: &Rc<Self>) {
        if self.older_copy_shown() { return; }
        let Some(id) = self.page_collection() else { return };
        if self.is_offline() || !self.downloads.borrow().collections.contains(&id) {
            return;
        }
        let songs = self.page.borrow().songs.clone();
        self.download_songs_with(songs, true, flows::For::List(&id));
    }

    /// Builds the Downloads page from what's on disk and what's on its way; no server involved.
    pub fn show_downloads(self: &Rc<Self>, scroll: f32) {
        let (songs, summary, waiting) = {
            let downloads = self.downloads.borrow();
            (downloads.songs(), downloads.summary(), downloads.jobs.len())
        };
        let held = self.downloads.borrow().held.len();
        let song_notes = {
            let downloads = self.downloads.borrow();
            download_dates(songs.iter().map(|s| downloads.added_at(&s.id)))
        };
        let meta = match (songs.is_empty(), waiting) {
            (true, _) if held > 0 => format!("{held} waiting to download"),
            (true, _) => String::new(),
            (false, 0) if held > 0 => format!("{summary}, and {held} more waiting to download"),
            (false, 0) => summary,
            (false, 1) => format!("{summary}, and 1 more on its way"),
            (false, n) => format!("{summary}, and {n} more on their way"),
        };
        let trouble = self.downloads.borrow().trouble();
        // (What went wrong comes first.)
        let rest = if trouble.is_empty() { self.downloads_rest(&self.downloads.borrow()) } else { None };
        let page = PageData {
            label: "On this PC".into(),
            title: "Downloads".into(),
            meta,
            notice_action: if trouble.is_empty() { String::new() } else { "Retry failed".into() },
            notice: rest.map_or(trouble, resting::reason),
            notice_calm: rest.is_some(),
            cover: songs.first().map(|s| s.cover_art.clone()).unwrap_or_default(),
            can_play: !songs.is_empty(),
            show_album: true,
            show_cover: true,
            show_number: true,
            songs,
            song_notes,
            context: "Downloads".into(),
            play: PlaySource::Songs,
            empty: "Songs you download are kept here, ready to play even when your server can't be reached. Use the download button on an album or playlist, or a song's menu.".into(),
            ..Default::default()
        };
        self.apply_page(page, scroll);
    }
}

#[cfg(test)]
pub(crate) fn recap_test_complete_download(ctl: &Rc<Controller>) {
    let song = Song { id: "downloaded".into(), title: "Downloaded".into(), ..Default::default() };
    let fetched = || Ok(Fetched {
        entry: Entry { song: song.clone(), file: "downloaded.flac".into(), bytes: 1, at: 5 },
        created: false,
    });
    for attempt in [1, 2] {
        ctl.downloads.borrow_mut().jobs.push(Job {
            song: song.clone(), attempt, progress: Arc::default(), cancel: Arc::default(), asked_on: 0,
        });
        ctl.download_finished(&song.id, attempt, fetched());
    }
    ctl.download_finished(&song.id, 3, fetched()); // A cancelled attempt.
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("nexus-downloads-test-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// The name a song's download gets.
    fn named(id: &str, extension: &str) -> String {
        format!("{}.{extension}", crate::ids::file_key(id))
    }

    /// A folder in which no download has a file.
    fn into(dir: &Path) -> Folder {
        Folder { dir: dir.into(), named: HashSet::new() }
    }

    fn entry(id: &str, file: &str, bytes: u64) -> Entry {
        Entry { song: Song { id: id.into(), title: id.to_uppercase(), suffix: "flac".into(), duration: 100, ..Default::default() }, file: file.into(), bytes, at: 5 }
    }

    /// Which download plays is core's rule (`ids::plays_for`); here, that the table made of it
    /// goes along with the downloads, and that a stand-in is asked for only with no server.
    #[test]
    fn a_stand_in_comes_and_goes_with_the_downloads() {
        let (plain, four, nine) = ("song:recording:low", "album-song:4:recording:low", "album-song:9:recording:low");
        let dir = folder("stand-ins");
        let mut downloads = Downloads::load(dir.clone(), "walker");
        let plays = |downloads: &Downloads, id: &str| (downloads.plays_for(id, false).map(str::to_owned), downloads.plays_for(id, true).map(str::to_owned));
        let some = |id: &str| Some(id.to_string());
        assert_eq!(plays(&downloads, plain), (None, None));
        downloads.add(entry(nine, "nine.flac", 5));
        assert_eq!(plays(&downloads, plain), (None, some(nine)));
        downloads.add(entry(four, "four.flac", 5));
        assert_eq!(plays(&downloads, plain), (None, some(four)));
        assert_eq!(plays(&downloads, nine), (some(nine), some(nine)), "its own first");
        assert!(!downloads.has(plain));
        assert_eq!(plays(&downloads, "song:recording:high"), (None, None));
        downloads.remove(four);
        assert_eq!(plays(&downloads, four), (None, some(nine)));
        downloads.remove(nine);
        assert_eq!(plays(&downloads, four), (None, None));
        let _ = fs::remove_dir_all(dir);
    }

    /// W7c item 5: two accounts given the same place never share a file name (each has a
    /// folder of its own in it). A file is never put over one that has its name. A move plans the signed-in account's files alone.
    #[test]
    fn downloads_are_each_accounts_own_whatever_place_is_chosen() {
        let place = folder("place");
        let default = folder("default");
        let mut settings = crate::config::Settings::default();
        for who in ["nexus-7-aa", "nexus-8-bb"] {
            settings.downloads_dirs.insert(who.into(), place.display().to_string());
        }
        let (a, b) = (account_dir(&settings, &default, "nexus-7-aa"), account_dir(&settings, &default, "nexus-8-bb"));
        assert_ne!(a, b);
        assert!(a.starts_with(&place) && b.starts_with(&place) && a != place && b != place);
        assert_eq!(account_dir(&settings, &default, ""), default, "nobody signed in");
        assert_eq!(account_dir(&crate::config::Settings::default(), &default, "nexus-9-cc"), default.join("nexus-9-cc"));
        // Published, never over what has the name: a late go leaves the file there as it was.
        fs::create_dir_all(&a).unwrap();
        fs::write(a.join("1.flac"), b"theirs").unwrap();
        fs::write(a.join("1.flac.5.part"), b"late").unwrap();
        assert!(!publish(&a.join("1.flac.5.part"), &a.join("1.flac")).unwrap());
        assert_eq!(fs::read(a.join("1.flac")).unwrap(), b"theirs");
        assert!(!a.join("1.flac.5.part").exists());
        fs::write(a.join("2.flac.6.part"), b"mine").unwrap();
        assert!(publish(&a.join("2.flac.6.part"), &a.join("2.flac")).unwrap());
        // A move of one account's: its list and files only.
        let shared = folder("shared");
        fs::write(index_file(&shared, "x"), list(&[entry("1", "1.flac", 6)])).unwrap();
        fs::write(index_file(&shared, "y"), list(&[entry("2", "2.flac", 4)])).unwrap();
        fs::write(shared.join("1.flac"), b"xxxxxx").unwrap();
        fs::write(shared.join("2.flac"), b"yyyy").unwrap();
        let plan = plan_for(&shared, "x").unwrap();
        let names: Vec<String> = plan.names.iter().map(|name| name.to_string_lossy().into_owned()).collect();
        assert_eq!(names, vec!["1.flac".to_string(), "index-x.json".to_string()]);
        for dir in [place, default, shared] {
            let _ = fs::remove_dir_all(dir);
        }
    }

    /// W7c item 4: a download held under an older login than the one in use is handed back
    /// to be asked for at once; under the current one (or with nothing newer that may send)
    /// it waits for the renewal; cancelled, it is not asked for again.
    #[test]
    fn a_download_held_under_an_older_login_is_asked_for_again_at_once() {
        let dir = folder("held");
        let mut downloads = Downloads::load(dir.clone(), "a");
        let song = |id: &str| Song { id: id.into(), ..Song::default() };
        let older = Client::new("http://127.0.0.1:9", "a", "p");
        let current = Client::new("http://127.0.0.1:9", "a", "p");
        assert_eq!(downloads.hold(song("old"), older.identity(), Some(&current)).map(|song| song.id), Some("old".into()));
        assert!(downloads.hold(song("now"), current.identity(), Some(&current)).is_none());
        current.set_aside();
        assert!(downloads.hold(song("aside"), older.identity(), Some(&current)).is_none(), "nothing newer that may send: it waits");
        downloads.forget_held(&["now".to_string()]);
        let held: Vec<String> = downloads.take_held().into_iter().map(|song| song.id).collect();
        assert_eq!(held, vec!["aside".to_string()]);
        let _ = fs::remove_dir_all(&dir);
    }

    /// C82 part 1, on the app's own paths: core's check finds a refused login accepted again
    /// and the app installs a fresh client for the SAME login (the same number and generation).
    /// A download still out on the old client, and one still waiting behind it for a worker,
    /// report their refusal only after the held list was drained: each is asked for again once,
    /// under the new client, and arrives. A refusal of the new client itself is held, not asked
    /// for again in a loop, and goes once the login is renewed again. No song is fetched more
    /// than once under any one client.
    #[test]
    fn a_download_that_reports_late_after_the_same_login_recovers_is_asked_for_again_and_arrives() {
        use std::sync::Mutex;
        use std::time::{Duration, Instant};
        #[derive(Default)]
        struct Server {
            /// Stream calls by song id.
            calls: HashMap<String, usize>,
            /// Songs whose stream call waits here until `release`.
            stall: Vec<String>,
            waiting: usize,
            /// Let go: what a stalled call is answered with (true: the login refused).
            release: Option<bool>,
        }
        let event_loop = crate::controller::test_loop::take();
        let dir = folder("c82-late");
        let ctl = crate::controller::Controller::test_window(crate::config::Paths::in_dir(&dir));
        let server = Arc::new(Mutex::new(Server::default()));
        let served = server.clone();
        let address = crate::subsonic::fake::server(move |target, _, stream| {
            let (path, query) = target.split_once('?').unwrap_or((target, ""));
            if path != "/rest/stream" {
                return crate::subsonic::fake::ok(stream, "");
            }
            let id = query.split('&').find_map(|pair| pair.strip_prefix("id=")).unwrap_or_default().to_string();
            let mut state = served.lock().unwrap();
            *state.calls.entry(id.clone()).or_default() += 1;
            let mut refuse = false;
            if state.stall.contains(&id) {
                state.waiting += 1;
                refuse = loop {
                    if let Some(refuse) = state.release {
                        break refuse;
                    }
                    drop(state);
                    std::thread::sleep(Duration::from_millis(5));
                    state = served.lock().unwrap();
                };
                state.waiting -= 1;
                state.stall.retain(|stalled| *stalled != id);
            }
            drop(state);
            if refuse {
                let body = r#"{"subsonic-response":{"status":"failed","version":"1.16.1","error":{"code":40,"message":"Wrong username or password"}}}"#;
                let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            } else {
                let audio = vec![7u8; 1000];
                let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: audio/mpeg\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", audio.len());
                let _ = stream.write_all(&audio);
            }
        });
        let login = crate::config::MusicLogin { server: address.clone(), username: "walker".into(), salt: "pinch".into(), token: "0123abcd".into(), count: 3 };
        let first = Client::from_pair(&login.server, &login.username, &login.salt, &login.token);
        first.handed_as((3, 1));
        ctl.set_test_client(first.clone());
        let song = |id: &str| Song { id: id.into(), title: id.to_uppercase(), suffix: "mp3".into(), size: 1000, duration: 10, ..Song::default() };
        let run_until = |what: &str, done: &dyn Fn() -> bool| {
            let deadline = Instant::now() + Duration::from_secs(20);
            while !done() {
                assert!(Instant::now() < deadline, "waited 20 s for: {what}");
                if let Ok(job) = event_loop.jobs.recv_timeout(Duration::from_millis(10)) {
                    job();
                }
            }
        };
        let settle = || {
            let deadline = Instant::now() + Duration::from_millis(400);
            while Instant::now() < deadline {
                if let Ok(job) = event_loop.jobs.recv_timeout(Duration::from_millis(10)) {
                    job();
                }
            }
        };
        let calls = |id: &str| server.lock().unwrap().calls.get(id).copied().unwrap_or(0);
        let held = |id: &str| ctl.downloads.borrow().held.iter().any(|song| song.id == id);

        // Three songs, two workers: "one" and "two" are out on the first client, "three" waits
        // for a worker, still holding it.
        server.lock().unwrap().stall = vec!["one".into(), "two".into()];
        ctl.download_songs(vec![song("one"), song("two"), song("three")]);
        run_until("two stream calls out", &|| server.lock().unwrap().waiting == 2);
        // The refusal is seen elsewhere, and core's check of the same login is accepted: the
        // same pair, number and generation, made afresh.
        first.set_aside();
        assert_eq!(first.check_login(), Some(true));
        ctl.music_login_renewed(&login, (3, 1));
        let second = ctl.client().unwrap();
        assert!(!second.is(&first) && second.handed() == (3, 1) && first.retired());
        // Now the old client's calls report: refused.
        server.lock().unwrap().release = Some(true);
        run_until("the three songs downloaded or held", &|| {
            ["one", "two", "three"].iter().all(|id| ctl.downloads.borrow().has(id) || held(id))
        });
        settle();
        for id in ["one", "two", "three"] {
            assert!(!held(id), "{id}: reported late, it was held under the same login, where nothing asks for it again");
            assert!(ctl.downloads.borrow().has(id), "{id}: downloaded under the new client");
        }
        // Once each on the first client ("three" never went: the client was retired), once on
        // the second.
        assert_eq!((calls("one"), calls("two"), calls("three")), (2, 2, 1));

        // A refusal of the new client itself is held (not asked for again in a loop) and goes
        // once the login is renewed again.
        {
            let mut state = server.lock().unwrap();
            state.stall = vec!["four".into()];
            state.release = None;
        }
        ctl.download_songs(vec![song("four")]);
        run_until("four out", &|| server.lock().unwrap().waiting == 1);
        second.set_aside();
        server.lock().unwrap().release = Some(true);
        run_until("four held", &|| held("four"));
        settle();
        assert_eq!(calls("four"), 1, "a refusal under the login in use is not asked for again until it is renewed");
        assert!(second.check_login() == Some(true));
        ctl.music_login_renewed(&login, (3, 1));
        run_until("four downloaded", &|| ctl.downloads.borrow().has("four"));
        settle();
        assert_eq!(calls("four"), 2);
        assert_eq!((calls("one"), calls("two"), calls("three")), (2, 2, 1), "nothing downloaded twice");

        ctl.release_test_window();
        drop(ctl);
        let _ = fs::remove_dir_all(&dir);
    }

    /// C82b: when the song that reports late is the last of its batch, it is not counted off
    /// the batch nor starts a new one: the sidebar goes on counting it ("Downloading 3 of 3"),
    /// and the batch's message comes once, when it has really landed, with every song counted.
    #[test]
    fn the_last_song_of_a_batch_asked_for_again_after_the_same_login_recovers_is_counted_in_its_batch() {
        use std::sync::Mutex;
        use std::time::{Duration, Instant};
        let event_loop = crate::controller::test_loop::take();
        let dir = folder("c82b-last");
        let ctl = crate::controller::Controller::test_window(crate::config::Paths::in_dir(&dir));
        // Stream calls by song id; "three"'s first call waits until let go, then is refused.
        let state: Arc<Mutex<(HashMap<String, usize>, bool, bool)>> = Arc::default();
        let served = state.clone();
        let address = crate::subsonic::fake::server(move |target, _, stream| {
            let (path, query) = target.split_once('?').unwrap_or((target, ""));
            if path != "/rest/stream" {
                return crate::subsonic::fake::ok(stream, "");
            }
            let id = query.split('&').find_map(|pair| pair.strip_prefix("id=")).unwrap_or_default().to_string();
            let first = {
                let mut state = served.lock().unwrap();
                *state.0.entry(id.clone()).or_default() += 1;
                state.0[&id] == 1
            };
            if id == "three" && first {
                served.lock().unwrap().1 = true;
                while !served.lock().unwrap().2 {
                    std::thread::sleep(Duration::from_millis(5));
                }
                let body = r#"{"subsonic-response":{"status":"failed","version":"1.16.1","error":{"code":40,"message":"Wrong username or password"}}}"#;
                let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                return;
            }
            let audio = vec![7u8; 1000];
            let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: audio/mpeg\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", audio.len());
            let _ = stream.write_all(&audio);
        });
        let login = crate::config::MusicLogin { server: address.clone(), username: "walker".into(), salt: "pinch".into(), token: "0123abcd".into(), count: 3 };
        let first = Client::from_pair(&login.server, &login.username, &login.salt, &login.token);
        first.handed_as((3, 1));
        ctl.set_test_client(first.clone());
        let song = |id: &str| Song { id: id.into(), title: id.to_uppercase(), suffix: "mp3".into(), size: 1000, duration: 10, ..Song::default() };
        let has = |id: &str| ctl.downloads.borrow().has(id);
        // What the window says, each time it changes: the message, and the sidebar's line.
        let seen: std::cell::RefCell<Vec<(String, String)>> = Default::default();
        let look = || {
            let said = (ctl.ui.global::<ui::Toast>().get_text().to_string(), ctl.ui.global::<ui::App>().get_download_status().to_string());
            let mut seen = seen.borrow_mut();
            if seen.last() != Some(&said) {
                seen.push(said);
            }
        };
        let run_until = |what: &str, done: &dyn Fn() -> bool| {
            let deadline = Instant::now() + Duration::from_secs(20);
            while !done() {
                assert!(Instant::now() < deadline, "waited 20 s for: {what}");
                if let Ok(job) = event_loop.jobs.recv_timeout(Duration::from_millis(10)) {
                    job();
                    look();
                }
            }
        };

        // Two workers: "one" and "two" land, and "three", the last of the batch, is out on the
        // first client when its login is refused elsewhere and core's check accepts it again.
        ctl.download_songs(vec![song("one"), song("two"), song("three")]);
        run_until("one and two landed, three out", &|| has("one") && has("two") && state.lock().unwrap().1);
        first.set_aside();
        assert_eq!(first.check_login(), Some(true));
        ctl.music_login_renewed(&login, (3, 1));
        seen.borrow_mut().clear();
        look();
        // Now it reports: refused, under a client that is no longer the one in use.
        state.lock().unwrap().2 = true;
        run_until("three landed", &|| has("three"));
        let deadline = Instant::now() + Duration::from_millis(400);
        while Instant::now() < deadline {
            if let Ok(job) = event_loop.jobs.recv_timeout(Duration::from_millis(10)) {
                job();
                look();
            }
        }
        assert_eq!(state.lock().unwrap().0["three"], 2);
        let seen = seen.into_inner();
        let messages: Vec<&str> = seen.iter().map(|(said, _)| said.as_str()).filter(|said| said.contains("downloaded")).collect();
        assert_eq!(messages.first().copied(), Some("3 songs downloaded"), "the batch's one message, every song counted: {seen:?}");
        assert!(messages.iter().all(|said| *said == "3 songs downloaded"), "{seen:?}");
        for (said, sidebar) in &seen {
            assert!(sidebar.is_empty() || sidebar == "Downloading 3 of 3", "the sidebar while three was on its way again: {seen:?}");
            assert!(!said.contains("downloaded") || sidebar.is_empty(), "the batch's message came before its last song landed: {seen:?}");
        }
        assert_eq!(ctl.downloads.borrow().batch_total, 0, "the batch is over");

        ctl.release_test_window();
        drop(ctl);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_last_song_refused_before_recovery_stays_in_its_batch_too() {
        let event_loop = crate::controller::test_loop::take();
        let dir = folder("late-renewal");
        let address = crate::subsonic::fake::server(move |_, _, stream| {
            let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: audio/flac\r\nContent-Length: 5\r\nConnection: close\r\n\r\naudio");
        });
        let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
        let first = Client::new(&address, "walker", "p");
        ctl.set_test_client(first.clone());
        ctl.load_account();
        let song = entry("last", "", 5).song;
        {
            let mut downloads = ctl.downloads.borrow_mut();
            downloads.batch_total = 12;
            downloads.batch_done = 11;
            downloads.jobs.push(Job { song, attempt: 1, progress: Arc::default(), cancel: Arc::default(), asked_on: first.identity() });
        }
        first.set_aside();
        ctl.download_finished("last", 1, Err(FetchFailure::Held));
        let said = || ctl.ui.global::<ui::Toast>().get_text().to_string();
        assert!(!said().contains("downloaded"), "too early: {}", said());
        assert_eq!(ctl.downloads.borrow().batch_total, 12);
        ctl.set_test_client(Client::new(&address, "walker", "p"));
        ctl.ask_waiting();
        assert_eq!(ctl.ui.global::<ui::App>().get_download_status().as_str(), "Downloading 12 of 12");
        while !ctl.downloads.borrow().jobs.is_empty() {
            event_loop.jobs.recv_timeout(std::time::Duration::from_secs(10)).unwrap()();
        }
        assert_eq!(said(), "12 songs downloaded");
        assert_eq!(ctl.downloads.borrow().batch_total, 0);
        assert!(ctl.saver.flush());
        ctl.release_test_window();
        let _ = fs::remove_dir_all(dir);
    }

    /// C87: what is still to be fetched is kept for the next start: what waits, what a refusal
    /// or a server out of reach stopped; never what is had, was cancelled, or the server said no to.
    #[test]
    fn what_still_waits_is_kept_for_the_next_start_and_nothing_else_is() {
        let dir = folder("c87-waiting");
        let song = |id: &str| Song { id: id.into(), ..Song::default() };
        let ids = |songs: &[Song]| songs.iter().map(|song| song.id.clone()).collect::<Vec<_>>();
        let mut downloads = Downloads::load(dir.clone(), "a");
        fs::write(dir.join("had.mp3"), b"x").unwrap();
        downloads.add(entry("had", "had.mp3", 1));
        // Kept as the app last closed: the one that has arrived since is not waited for.
        downloads.wait_for(["had", "one", "two"].map(song).into());
        assert_eq!(ids(&downloads.waiting()), ["one", "two"]);
        downloads.jobs.push(Job { song: song("zero"), attempt: 1, progress: Arc::default(), cancel: Arc::default(), asked_on: 0 });
        assert_eq!(ids(&downloads.waiting()), ["zero", "one", "two"], "what is under way comes first");
        downloads.forget_held(&["one".to_string()]);
        assert_eq!(ids(&downloads.waiting()), ["zero", "two"], "cancelled");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn c94_start_retires_already_downloaded_songs_from_the_saved_waiting_list() {
        let _event_loop = crate::controller::test_loop::take();
        let dir = folder("c94-restart");
        let ctl = crate::controller::Controller::test_window(crate::config::Paths::in_dir(&dir));
        ctl.set_test_client(Client::new("http://127.0.0.1:1", "walker", "p"));
        ctl.load_account();
        let file = waiting_file(&ctl.paths.settings, &ctl.account());
        let had = entry("had", "had.mp3", 1);
        let next = entry("next", "next.mp3", 1);
        ctl.downloads.borrow_mut().add(had.clone());
        fs::write(&file, serde_json::to_vec(&[&had.song, &next.song]).unwrap()).unwrap();
        ctl.restore_waiting();
        assert!(ctl.saver.flush());
        let saved: Vec<Song> = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        assert_eq!(saved.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), ["next"]);
        ctl.downloads.borrow_mut().add(next);
        ctl.restore_waiting();
        assert!(ctl.saver.flush());
        assert!(!file.exists(), "nothing left to fetch");
        ctl.release_test_window();
        let _ = fs::remove_dir_all(dir);
    }

    /// Seed the queue without starting workers, so an arrival can be delivered while the prompt is open.
    fn waiting_playlist(dir: &Path, address: &str, ids: &[&str]) -> Rc<Controller> {
        let ctl = Controller::test_window(crate::config::Paths::in_dir(dir));
        ctl.set_test_client(Client::new(address, "walker", &fastrand::u64(..).to_string()));
        ctl.load_account();
        if !ids.is_empty() {
            ctl.keep_downloaded("ferry", true);
            let mut downloads = ctl.downloads.borrow_mut();
            for id in ids {
                downloads.next_attempt += 1;
                let job = Job {
                    song: entry(id, "", 0).song, attempt: downloads.next_attempt, progress: Arc::default(),
                    cancel: Arc::default(), asked_on: ctl.client().unwrap().identity(),
                };
                downloads.under_way.insert(job.song.id.clone(), job.progress.clone());
                downloads.jobs.push(job);
                downloads.batch_total += 1;
            }
            drop(downloads);
            ctl.keep_waiting();
        }
        ctl
    }

    fn playlist_server() -> (String, std::sync::mpsc::Receiver<String>) {
        let (calls, received) = std::sync::mpsc::channel();
        let address = crate::subsonic::fake::server(move |target, _, stream| {
            let (path, query) = target.split_once('?').unwrap_or((target, ""));
            match path {
                "/rest/getStarred2" => crate::subsonic::fake::ok(stream, r#""starred2":{"song":[
                    {"id":"extra","title":"Extra","suffix":"flac"}]}"#),
                "/rest/getPlaylist" => crate::subsonic::fake::ok(stream, r#""playlist":{"id":"ferry","entry":[
                    {"id":"row","title":"Row","suffix":"flac"},{"id":"new","title":"New","suffix":"flac"}]}"#),
                "/rest/stream" => {
                    let id = query.split('&').find_map(|part| part.strip_prefix("id=")).unwrap();
                    let _ = calls.send(id.to_string());
                    let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: audio/flac\r\nContent-Length: 5\r\nConnection: close\r\n\r\nmusic");
                }
                _ => crate::subsonic::fake::ok(stream, ""),
            }
        });
        (address, received)
    }

    fn finish_playlist_jobs(events: &crate::controller::test_loop::Loop, ctl: &Controller, expected: &str) {
        let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !ctl.downloads.borrow().has(expected) || !ctl.downloads.borrow().jobs.is_empty() {
            events.jobs.recv_timeout(until.saturating_duration_since(std::time::Instant::now())).unwrap()();
        }
        assert!(ctl.saver.flush());
    }

    #[test]
    fn c94_a_cancel_outside_the_kept_playlist_expires_before_a_later_remote_add() {
        let events = crate::controller::test_loop::take();
        let dir = folder("c94-later-add");
        let reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = reads.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let address = crate::subsonic::fake::server(move |path, _, stream| {
            if path.starts_with("/rest/getPlaylist") {
                let first = count.fetch_add(1, Ordering::SeqCst) == 0;
                crate::subsonic::fake::ok(stream, if first { r#""playlist":{"id":"ferry","entry":[]}"# }
                    else { r#""playlist":{"id":"ferry","entry":[{"id":"album","title":"Album","suffix":"flac"}]}"# });
            } else if path.starts_with("/rest/stream") {
                tx.send(()).unwrap();
                let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: audio/flac\r\nContent-Length: 5\r\nConnection: close\r\n\r\nmusic");
            } else { crate::subsonic::fake::ok(stream, ""); }
        });
        let ctl = waiting_playlist(&dir, &address, &["album"]);
        ctl.open_song_menu(entry("album", "", 0).song, 0., 0.);
        ctl.menu_activated("cancel-download");
        let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while ctl.downloads.borrow().cancelled.contains("album") {
            events.jobs.recv_timeout(until.saturating_duration_since(std::time::Instant::now())).expect("check after cancellation")();
        }
        assert_eq!(reads.load(Ordering::SeqCst), 1);
        ctl.sync_collections();
        finish_playlist_jobs(&events, &ctl, "album");
        assert_eq!(rx.try_iter().count(), 1);
        ctl.release_test_window();
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn c94_local_like_and_playlist_add_release_just_the_songs_added_to_kept_lists() {
        let events = crate::controller::test_loop::take();
        let dir = folder("c94-like-add");
        let (address, calls) = playlist_server();
        let ctl = waiting_playlist(&dir, &address, &[]);
        ctl.keep_downloaded("liked", true);
        ctl.keep_downloaded("ferry", true);
        fs::write(cancellation_path(&ctl), taken_out(&["album", "extra", "row"])).unwrap();
        ctl.load_account();
        ctl.press_likes(&[entry("extra", "", 0).song], true);
        ctl.add_to_playlist("ferry".into(), vec![entry("album", "", 0).song]);
        finish_playlist_jobs(&events, &ctl, "extra");
        finish_playlist_jobs(&events, &ctl, "album");
        let mut asked = calls.try_iter().collect::<Vec<_>>();
        asked.sort();
        assert_eq!(asked, ["album", "extra"]);
        assert_eq!(read_taken_out(&cancellation_path(&ctl)), ["row"]);
        ctl.release_test_window();
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn c94_missing_collections_at_start_cannot_erase_cancellations() {
        let _events = crate::controller::test_loop::take();
        let dir = folder("c94-away-drive");
        let (address, _) = playlist_server();
        let ctl = waiting_playlist(&dir, &address, &[]);
        let path = cancellation_path(&ctl);
        fs::write(&path, taken_out(&["row"])).unwrap();
        ctl.load_account();
        assert!(ctl.saver.flush());
        assert_eq!(read_taken_out(&path), ["row"]);
        ctl.release_test_window();
        let _ = fs::remove_dir_all(dir);
    }

    /// Only ids, as a 1.x of before 1.0.0 wrote them, are none: nobody has one of those.
    #[test]
    fn a_list_of_mere_ids_is_no_list_of_songs_taken_out() {
        let _events = crate::controller::test_loop::take();
        let dir = folder("c94-ids");
        let (address, _) = playlist_server();
        let ctl = waiting_playlist(&dir, &address, &[]);
        fs::write(cancellation_path(&ctl), br#"["row"]"#).unwrap();
        ctl.load_account();
        assert!(ctl.downloads.borrow().cancelled.is_empty());
        ctl.release_test_window();
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn c94_remove_one_from_a_kept_playlist_survives_restart_until_download() {
        let events = crate::controller::test_loop::take();
        let dir = folder("c94-remove-one");
        let (address, calls) = playlist_server();
        let ctl = waiting_playlist(&dir, &address, &[]);
        ctl.keep_downloaded("ferry", true);
        ctl.sync_collections();
        finish_playlist_jobs(&events, &ctl, "row");
        assert_eq!(calls.try_iter().count(), 2);
        let song = entry("row", "", 0).song;
        ctl.open_song_menu(song.clone(), 0., 0.);
        ctl.menu_activated("remove-download");
        assert!(!ctl.downloads.borrow().has("row"));
        assert!(ctl.saver.flush());
        assert!(ctl.downloads.borrow().cancelled.contains("row"));
        ctl.release_test_window();
        drop(ctl);
        let ctl = waiting_playlist(&dir, &address, &[]);
        assert!(ctl.downloads.borrow().cancelled.contains("row"));
        ctl.download_songs(vec![song]);
        finish_playlist_jobs(&events, &ctl, "row");
        assert_eq!(calls.try_iter().collect::<Vec<_>>(), ["row"]);
        assert!(!cancellation_path(&ctl).exists());
        ctl.release_test_window();
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn c94_stop_downloads_survives_opening_a_kept_playlist_and_restarting_until_download() {
        let events = crate::controller::test_loop::take();
        let dir = folder("c94-stop");
        let (address, calls) = playlist_server();
        let ids = ["done", "active", "next"];
        let open = |ctl: &Rc<Controller>| {
            ctl.page.replace(PageData {
                playlist: Some(crate::subsonic::Playlist { id: "ferry".into(), ..Default::default() }),
                songs: ids.map(|id| entry(id, "", 0).song).into(), ..Default::default()
            });
            ctl.top_up_page();
        };
        let ctl = waiting_playlist(&dir, &address, &ids);
        ctl.wire_actions();
        ctl.navigate(Route::Downloads);
        ctl.toggle_page_download();
        let prompt = ctl.ui.global::<ui::Prompt>();
        assert_eq!(prompt.get_confirm_label().as_str(), "Stop downloads");
        fs::write(ctl.downloads.borrow().dir.join("done.flac"), b"music").unwrap();
        ctl.download_finished("done", 1, Ok(Fetched { entry: entry("done", "done.flac", 5), created: true }));
        prompt.invoke_confirmed("".into());
        assert_eq!(ctl.downloads.borrow().pending_count(), 0);
        assert!(ctl.saver.flush());
        open(&ctl);
        let queued = ctl.downloads.borrow().pending_count();
        finish_playlist_jobs(&events, &ctl, "done");
        assert_eq!(queued, 0, "opening starts the cancelled downloads again");
        ctl.release_test_window();
        drop(ctl);

        let ctl = waiting_playlist(&dir, &address, &[]);
        open(&ctl);
        assert_eq!(ctl.downloads.borrow().pending_count(), 0, "cancelled before restart");
        assert!(calls.try_recv().is_err());
        ctl.toggle_page_download();
        finish_playlist_jobs(&events, &ctl, "next");
        let mut asked = calls.try_iter().collect::<Vec<_>>();
        asked.sort();
        assert_eq!(asked, ["active", "next"], "Download asks only for what is missing");
        assert_eq!(ctl.downloads.borrow().downloaded_count(), 3);
        assert!(!cancellation_path(&ctl).exists());
        ctl.release_test_window();
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn c94_row_cancel_survives_sign_in_while_a_new_playlist_addition_downloads() {
        let events = crate::controller::test_loop::take();
        let dir = folder("c94-row");
        let (address, calls) = playlist_server();
        let ctl = waiting_playlist(&dir, &address, &["row", "leaving"]);
        let row = entry("row", "", 0).song;
        ctl.open_song_menu(row.clone(), 0., 0.);
        ctl.menu_activated("cancel-download");
        assert_eq!(ctl.downloads.borrow().pending_count(), 1);
        assert!(!ctl.downloads.borrow().to_come("row"));
        ctl.sign_out("", None);
        assert!(ctl.saver.flush());
        ctl.release_test_window();
        drop(ctl);

        let other = crate::config::Paths::in_dir(&dir).settings.with_file_name("downloads-cancelled-other.json");
        fs::write(&other, taken_out(&["new"])).unwrap();
        let ctl = waiting_playlist(&dir, &address, &[]);
        ctl.ask_waiting();
        ctl.sync_collections();
        finish_playlist_jobs(&events, &ctl, "new");
        assert_eq!(calls.try_iter().collect::<Vec<_>>(), ["new"], "signing in before opening the playlist");
        ctl.open_song_menu(row, 0., 0.);
        ctl.menu_activated("download");
        finish_playlist_jobs(&events, &ctl, "row");
        assert_eq!(calls.try_iter().collect::<Vec<_>>(), ["row"]);
        assert!(!cancellation_path(&ctl).exists(), "asking for the row releases its exception");
        assert_eq!(fs::read(&other).unwrap(), taken_out(&["new"]));
        ctl.release_test_window();
        let _ = fs::remove_dir_all(dir);
    }

    /// The file of what was taken out, with these songs in it.
    fn taken_out(ids: &[&str]) -> Vec<u8> {
        let all: Vec<_> = ids.iter().map(|id| serde_json::json!({ "song": entry(id, "", 0).song })).collect();
        serde_json::to_vec(&all).unwrap()
    }

    /// The songs it has, by the id each has now.
    fn read_taken_out(file: &Path) -> Vec<String> {
        let all: Vec<serde_json::Value> = serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
        all.iter().map(|one| one["song"]["id"].as_str().unwrap_or("no song").to_string()).collect()
    }

    fn cancellation_path(ctl: &Controller) -> PathBuf {
        ctl.paths.settings.with_file_name(format!("downloads-cancelled-{}.json", ctl.account()))
    }

    #[test]
    fn c94_cancel_replaces_a_damaged_list_and_retires_missing_songs() {
        let events = crate::controller::test_loop::take();
        let dir = folder("c94-cancel-many");
        let (address, _calls) = playlist_server();
        let ctl = waiting_playlist(&dir, &address, &[]);
        ctl.wire_actions();
        ctl.keep_downloaded("ferry", true);
        let file = cancellation_path(&ctl);
        fs::write(&file, b"[broken").unwrap();
        ctl.load_account();
        let ids: Vec<_> = (0..5000).map(|n| format!("{n:032x}")).collect();
        ctl.downloads.borrow_mut().wait_for(ids.iter().map(|id| entry(id, "", 0).song).collect());
        ctl.cancel_page_downloads(ids.clone(), None);
        ctl.ui.global::<ui::Prompt>().invoke_confirmed("".into());
        assert!(ctl.saver.flush());
        let mut saved = read_taken_out(&file);
        saved.sort();
        assert_eq!(saved, ids);
        // The only kept playlist has replaced its entire contents.
        ctl.sync_collections();
        finish_playlist_jobs(&events, &ctl, "new");
        assert!(!file.exists());
        ctl.release_test_window();
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn c94_a_cancelled_song_absent_from_likes_but_still_on_a_kept_playlist_stays_cancelled() {
        let events = crate::controller::test_loop::take();
        let dir = folder("c94-kept-twice");
        let (address, calls) = playlist_server();
        let ctl = waiting_playlist(&dir, &address, &[]);
        ctl.keep_downloaded("ferry", true);
        ctl.keep_downloaded("liked", true);
        let file = cancellation_path(&ctl);
        fs::write(&file, taken_out(&["row", "gone"])).unwrap();
        // An interrupted saver can also leave an older waiting list.
        let stale = waiting_file(&ctl.paths.settings, &ctl.account());
        fs::write(&stale, serde_json::to_vec(&[entry("row", "", 0).song]).unwrap()).unwrap();
        ctl.load_account();
        ctl.ask_waiting();
        ctl.sync_collections();
        finish_playlist_jobs(&events, &ctl, "extra");
        finish_playlist_jobs(&events, &ctl, "new");
        let mut streams = calls.try_iter().collect::<Vec<_>>();
        streams.sort();
        assert_eq!(streams, ["extra", "new"]);
        assert_eq!(read_taken_out(&file), ["row"]);
        ctl.keep_downloaded("ferry", false);
        assert!(ctl.saver.flush());
        assert!(!file.exists());
        ctl.release_test_window();
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn c94_restoring_a_download_and_removing_a_kept_list_retire_exceptions() {
        let _events = crate::controller::test_loop::take();
        let dir = folder("c94-cancel-retire");
        let (address, _calls) = playlist_server();
        let ctl = waiting_playlist(&dir, &address, &[]);
        ctl.wire_actions();
        ctl.keep_downloaded("ferry", true);
        let file = cancellation_path(&ctl);
        fs::write(&file, taken_out(&["saved", "row"])).unwrap();
        // A different run (including an older app) downloaded one of them.
        fs::write(ctl.downloads.borrow().dir.join("saved.flac"), b"music").unwrap();
        ctl.downloads.borrow_mut().add(entry("saved", "saved.flac", 5));
        ctl.downloads.borrow_mut().save_if_due(true);
        ctl.load_account();
        assert!(ctl.saver.flush());
        assert_eq!(read_taken_out(&file), ["row"]);
        ctl.keep_downloaded("unrelated", true);
        ctl.confirm_remove_downloads(vec!["row".into(), "saved".into()], Some("ferry".into()));
        ctl.ui.global::<ui::Prompt>().invoke_confirmed("".into());
        assert!(ctl.saver.flush());
        assert!(!file.exists());
        ctl.release_test_window();
        let _ = fs::remove_dir_all(dir);
    }

    /// C87, on the app's own paths: closed with songs still waiting, the next start fetches the
    /// rest, once each, when the server has answered and not before; not the one cancelled, the
    /// one had or (asked for and come) removed meanwhile. A server out of reach keeps them; one
    /// it hasn't got is asked for once, and is not waited for again.
    #[test]
    fn downloads_still_waiting_when_the_app_closes_carry_on_at_the_next_start() {
        use std::sync::Mutex;
        use std::time::{Duration, Instant};
        let event_loop = crate::controller::test_loop::take();
        let dir = folder("c87-restart");
        // Stream calls by song id, and how streams are answered: held back, a 502, or the song.
        #[derive(Clone, Copy, PartialEq)]
        enum How { Hold, Down, Play }
        let state: Arc<Mutex<(HashMap<String, usize>, How)>> = Arc::new(Mutex::new((HashMap::new(), How::Hold)));
        let served = state.clone();
        let address = crate::subsonic::fake::server(move |target, _, stream| {
            let (path, query) = target.split_once('?').unwrap_or((target, ""));
            if path != "/rest/stream" {
                if served.lock().unwrap().1 == How::Down {
                    let _ = write!(stream, "HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                    return;
                }
                return crate::subsonic::fake::ok(stream, "");
            }
            let id = query.split('&').find_map(|pair| pair.strip_prefix("id=")).unwrap_or_default().to_string();
            *served.lock().unwrap().0.entry(id.clone()).or_default() += 1;
            while served.lock().unwrap().1 == How::Hold && !["had", "removed"].contains(&id.as_str()) {
                std::thread::sleep(Duration::from_millis(5));
            }
            if served.lock().unwrap().1 == How::Down && id == "two" {
                let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: audio/mpeg\r\nContent-Length: 1000\r\nConnection: close\r\n\r\nhalf of it");
            } else if served.lock().unwrap().1 == How::Down && !["had", "removed"].contains(&id.as_str()) {
                let _ = write!(stream, "HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            } else if id == "gone" {
                let body = r#"{"subsonic-response":{"status":"failed","version":"1.16.1","error":{"code":70,"message":"data not found"}}}"#;
                let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            } else {
                let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: audio/mpeg\r\nContent-Length: 1000\r\nConnection: close\r\n\r\n");
                let _ = stream.write_all(&[7u8; 1000]);
            }
        });
        let song = |id: &str| Song { id: id.into(), title: id.to_uppercase(), suffix: "mp3".into(), size: 1000, duration: 10, ..Song::default() };
        let start = || {
            let ctl = crate::controller::Controller::test_window(crate::config::Paths::in_dir(&dir));
            ctl.set_test_client(Client::new(&address, "walker", "p"));
            ctl.load_account();
            ctl
        };
        let close = |ctl: Rc<Controller>| {
            ctl.downloads.borrow_mut().save_if_due(true);
            assert!(ctl.saver.flush());
            ctl.turn.set(ctl.turn.get().wrapping_add(1));
            ctl.release_test_window();
        };
        let run_until = |what: &str, done: &dyn Fn() -> bool| {
            let deadline = Instant::now() + Duration::from_secs(20);
            while !done() {
                assert!(Instant::now() < deadline, "waited 20 s for: {what}");
                if let Ok(job) = event_loop.jobs.recv_timeout(Duration::from_millis(10)) {
                    job();
                }
            }
        };
        let waits = |ctl: &Rc<Controller>| ctl.downloads.borrow().waiting().into_iter().map(|song| song.id).collect::<Vec<_>>();
        let calls = || { let mut calls: Vec<_> = state.lock().unwrap().0.drain().collect(); calls.sort(); calls };
        let once = |ids: &[&str]| ids.iter().map(|id| (id.to_string(), 1)).collect::<Vec<_>>();

        let ctl = start();
        ctl.download_songs(["had", "removed", "one", "two", "three", "gone", "dropped"].map(song).into());
        run_until("two arrived, two out", &|| ctl.downloads.borrow().downloaded_count() == 2 && state.lock().unwrap().0.len() == 4);
        assert!(ctl.remove_downloads(&["removed".to_string()]));
        ctl.cancel_downloads(&["dropped".to_string()]);
        close(ctl);
        state.lock().unwrap().1 = How::Down;
        std::thread::sleep(Duration::from_millis(100));
        calls();

        // The next start: nothing is asked for until the server has answered.
        let ctl = start();
        assert_eq!(waits(&ctl), ["one", "two", "three", "gone"]);
        assert!(calls().is_empty());
        // It answers, and is gone again: each tried once, and still waited for.
        ctl.came_online();
        run_until("all tried", &|| ctl.downloads.borrow().jobs.is_empty());
        assert_eq!(calls(), once(&["gone", "one", "three", "two"]));
        assert_eq!(ctl.downloads.borrow().failed.len(), 4, "said, with Retry failed");
        // With the app left open they go when it is back: so it is looked at, and found gone.
        run_until("the server is known to be gone", &|| ctl.unreachable.get());
        let dir_of_songs = ctl.downloads.borrow().dir.clone();
        assert!(fs::read_dir(&dir_of_songs).unwrap().flatten().all(|file| !file.file_name().to_string_lossy().ends_with(".part")));
        close(ctl);

        // And the next: back for good. "three" had arrived as the app closed, unlisted: it is
        // taken as it is, not fetched again.
        state.lock().unwrap().1 = How::Play;
        fs::write(dir_of_songs.join(named("three", "mp3")), [7u8; 1000]).unwrap();
        let ctl = start();
        ctl.came_online();
        ctl.came_online();
        run_until("the rest", &|| ctl.downloads.borrow().jobs.is_empty());
        assert_eq!(calls(), once(&["gone", "one", "two"]));
        assert!(["had", "one", "two", "three"].iter().all(|id| ctl.downloads.borrow().has(id)));
        assert_eq!(ctl.downloads.borrow().downloaded_count(), 4);
        assert!(waits(&ctl).is_empty(), "the server hasn't got it: not waited for");
        close(ctl);
        let ctl = start();
        ctl.came_online();
        assert!(waits(&ctl).is_empty() && ctl.downloads.borrow().jobs.is_empty() && calls().is_empty());
        close(ctl);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_write_failure_waits_for_the_next_start_without_fetching_to_a_missing_drive() {
        let event_loop = crate::controller::test_loop::take();
        let dir = folder("write-retry");
        let calls = Arc::new(AtomicU32::new(0));
        let seen = calls.clone();
        let address = crate::subsonic::fake::server(move |target, _, stream| {
            if !target.starts_with("/rest/stream") { return crate::subsonic::fake::ok(stream, ""); }
            seen.fetch_add(1, Ordering::Relaxed);
            let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: audio/flac\r\nContent-Length: 5\r\nConnection: close\r\n\r\naudio");
        });
        let start = || {
            let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
            ctl.set_test_client(Client::new(&address, "walker", "p"));
            ctl.load_account();
            ctl
        };
        let finish = |ctl: &Rc<Controller>| {
            while !ctl.downloads.borrow().jobs.is_empty() {
                event_loop.jobs.recv_timeout(std::time::Duration::from_secs(10)).unwrap()();
            }
            assert!(ctl.saver.flush());
        };
        let ctl = start();
        let songs = ctl.downloads.borrow().dir.clone();
        fs::remove_dir(&songs).unwrap();
        ctl.download_songs(vec![entry("one", "", 5).song]);
        finish(&ctl);
        assert!(ctl.downloads.borrow().to_come("one"), "a failed write left the waiting list");
        assert!(ctl.downloads.borrow().trouble().contains("downloads folder"));
        assert_eq!(ctl.downloads.borrow().trouble(), "Can't save to the downloads folder.", "the reason must fit before Retry failed");
        assert_eq!(calls.load(Ordering::Relaxed), 0);
        ctl.release_test_window();
        drop(ctl);

        fs::create_dir(&songs).unwrap();
        let ctl = start();
        ctl.came_online();
        finish(&ctl);
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert_eq!(fs::read(songs.join(named("one", "flac"))).unwrap(), b"audio");
        assert!(ctl.downloads.borrow().waiting().is_empty());
        ctl.release_test_window();
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn no_room_says_what_to_do_once_and_retry_starts_the_waiting_download() {
        let event_loop = crate::controller::test_loop::take();
        let dir = folder("space");
        let address = crate::subsonic::fake::server(move |target, _, stream| {
            if !target.starts_with("/rest/stream") { return crate::subsonic::fake::ok(stream, ""); }
            let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: audio/flac\r\nContent-Length: 5\r\nConnection: close\r\n\r\naudio");
        });
        let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
        ctl.set_test_client(Client::new(&address, "walker", "p"));
        ctl.load_account();
        // More than the drive has free, even before the reserve.
        let mut song = entry("one", "", 5).song;
        song.size = free_space(&dir).unwrap() + SPARE;
        ctl.downloads.borrow_mut().wait_for(vec![song]);
        ctl.ask_waiting();
        let said = || ctl.ui.global::<ui::Toast>().get_text().to_string();
        assert!(said().contains("Free up") && said().contains("Downloads"), "{}", said());
        assert!(ctl.downloads.borrow().trouble().contains("Free up"));
        ctl.toast("Another message");
        ctl.ask_waiting();
        assert_eq!(said(), "Another message");
        assert!(ctl.downloads.borrow().jobs.is_empty());
        assert_eq!(ctl.downloads.borrow().waiting().len(), 1);

        // Make it fit, then press the existing action on Downloads.
        ctl.downloads.borrow_mut().held[0].size = 5;
        ctl.retry_downloads();
        assert!(ctl.downloads.borrow().queued("one"));
        while !ctl.downloads.borrow().jobs.is_empty() {
            event_loop.jobs.recv_timeout(std::time::Duration::from_secs(10)).unwrap()();
        }
        assert!(ctl.downloads.borrow().has("one"));
        assert!(ctl.downloads.borrow().trouble().is_empty());
        assert!(ctl.saver.flush());
        ctl.release_test_window();
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_song_that_fits_keeps_its_own_failure_and_can_be_retried() {
        let event_loop = crate::controller::test_loop::take();
        let dir = folder("mixed-retry");
        let calls = Arc::new(AtomicU32::new(0));
        let seen = calls.clone();
        let address = crate::subsonic::fake::server(move |target, _, stream| {
            if !target.starts_with("/rest/stream") { return crate::subsonic::fake::ok(stream, ""); }
            if seen.fetch_add(1, Ordering::Relaxed) == 0 {
                let _ = write!(stream, "HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            } else {
                let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: audio/flac\r\nContent-Length: 5\r\nConnection: close\r\n\r\naudio");
            }
        });
        let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
        ctl.set_test_client(Client::new(&address, "walker", "p"));
        ctl.load_account();
        let finish = || {
            while !ctl.downloads.borrow().jobs.is_empty() {
                event_loop.jobs.recv_timeout(std::time::Duration::from_secs(10)).unwrap()();
            }
        };
        ctl.download_songs(vec![Song { size: free_space(&dir).unwrap() + SPARE, ..entry("large", "", 0).song }]);
        ctl.download_songs(vec![Song { size: 5, ..entry("small", "", 5).song }]);
        finish();
        let said = ctl.ui.global::<ui::Toast>().get_text().to_string();
        let reason = ctl.downloads.borrow().failed.last().unwrap().1.clone();
        ctl.retry_downloads();
        finish();
        let expected = format!("“SMALL” couldn't be downloaded. {reason}");
        assert_eq!((said, ctl.downloads.borrow().has("small")), (expected, true));
        assert_eq!(calls.load(Ordering::Relaxed), 2);
        assert!(ctl.downloads.borrow().to_come("large"));
        assert_eq!(ctl.downloads.borrow().trouble(), NO_ROOM);
        assert!(ctl.saver.flush());
        ctl.release_test_window();
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn waiting_original_uses_the_response_length_after_a_server_retag() {
        let event_loop = crate::controller::test_loop::take();
        let dir = folder("retagged-server");
        let address = crate::subsonic::fake::server(move |target, _, stream| {
            if !target.starts_with("/rest/stream") { return crate::subsonic::fake::ok(stream, ""); }
            let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: audio/flac\r\nContent-Length: 1000\r\nConnection: close\r\n\r\n");
            let count = if target.contains("id=cut") { 700 } else { 1000 };
            let _ = stream.write_all(&[7; 1000][..count]);
        });
        let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
        ctl.set_test_client(Client::new(&address, "walker", "p"));
        ctl.load_account();
        let songs = ["cut", "whole"].map(|id| Song { size: 700, ..entry(id, "", 700).song });
        ctl.downloads.borrow_mut().wait_for(songs.into());
        ctl.ask_waiting();
        while !ctl.downloads.borrow().jobs.is_empty() {
            event_loop.jobs.recv_timeout(std::time::Duration::from_secs(10)).unwrap()();
        }
        let downloads = ctl.downloads.borrow();
        assert!(!downloads.has("cut"));
        assert!(!downloads.dir.join(named("cut", "flac")).exists());
        assert!(downloads.to_come("cut"));
        assert!(downloads.has("whole"));
        assert_eq!(fs::read(downloads.path_of("whole").unwrap()).unwrap(), [7; 1000]);
        drop(downloads);
        assert!(ctl.saver.flush());
        ctl.release_test_window();
        let _ = fs::remove_dir_all(dir);
    }

    /// A song Aurral picked for a playlist of its own: no size is ever given, and the length is a
    /// catalogue's, not the file's. Room is asked for by the length in time; whether it came whole
    /// is said by the answer alone, and it is fetched once.
    #[test]
    fn a_song_of_a_flow_asks_for_room_and_is_whole_by_its_answer() {
        let of = |duration: u32| Song { id: "flow-song:6f0d2f2e:81c0a9f8".into(), size: 0, duration, suffix: "flac".into(), ..Default::default() };
        assert_eq!(expected_bytes(&of(200), 0), 25_000_000);
        assert_eq!(expected_bytes(&Song { bit_rate: 900, ..of(200) }, 0), 22_500_000);
        assert_eq!(expected_bytes(&Song { suffix: "mp3".into(), ..of(200) }, 0), 8_000_000);
        assert_eq!(expected_bytes(&of(200), 192), 4_800_000);
        assert_eq!(expected_bytes(&Song { size: 700, ..of(200) }, 0), 700, "a size that is known");

        let event_loop = crate::controller::test_loop::take();
        let dir = folder("flow");
        let asked = Arc::new(AtomicU32::new(0));
        let count = asked.clone();
        let address = crate::subsonic::fake::server(move |target, _, stream| {
            if !target.starts_with("/rest/stream") { return crate::subsonic::fake::ok(stream, ""); }
            count.fetch_add(1, Ordering::Relaxed);
            let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: audio/flac\r\nContent-Length: 1000\r\nConnection: close\r\n\r\n");
            let _ = stream.write_all(&[7; 1000][..if target.contains("cut") { 700 } else { 1000 }]);
        });
        let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
        ctl.set_test_client(Client::new(&address, "walker", "p"));
        ctl.load_account();
        // Ten minutes by the catalogue, and a thousand bytes: whole all the same.
        for (song, whole) in [(of(600), true), (Song { id: "flow-song:6f0d2f2e:cut".into(), ..of(600) }, false)] {
            asked.store(0, Ordering::Relaxed);
            ctl.download_songs(vec![song.clone()]);
            while !ctl.downloads.borrow().jobs.is_empty() {
                event_loop.jobs.recv_timeout(std::time::Duration::from_secs(10)).unwrap()();
            }
            assert_eq!((ctl.downloads.borrow().has(&song.id), asked.load(Ordering::Relaxed)), (whole, 1), "{}", song.id);
        }
        ctl.download_songs(vec![of(600)]);
        assert!(ctl.downloads.borrow().jobs.is_empty(), "it is there");
        assert!(ctl.saver.flush());
        ctl.release_test_window();
        let _ = fs::remove_dir_all(dir);
    }

    /// Beside files that aren't the song a whole copy gets the next free name, and none is replaced;
    /// one that came just before the app was closed is found under the second name too.
    #[test]
    fn c93_look_at_both_names_before_fetching_and_find_a_whole_copy_under_the_second() {
        let event_loop = crate::controller::test_loop::take();
        let dir = folder("two-names");
        let calls = Arc::new(AtomicU32::new(0));
        let seen = calls.clone();
        let address = crate::subsonic::fake::server(move |target, _, stream| {
            if !target.starts_with("/rest/stream") { return crate::subsonic::fake::ok(stream, ""); }
            seen.fetch_add(1, Ordering::Relaxed);
            let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: audio/flac\r\nContent-Length: 5\r\nConnection: close\r\n\r\naudio");
        });
        let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
        ctl.set_test_client(Client::new(&address, "walker", "p"));
        ctl.load_account();
        let folder = ctl.downloads.borrow().dir.clone();
        let file = |id: &str, ending: &str| folder.join(named(id, ending));
        fs::write(file("one", "flac"), "old").unwrap();
        fs::write(file("one", "2.flac"), "cut").unwrap();
        fs::write(file("two", "2.flac"), "whole").unwrap();
        let full: Vec<_> = std::iter::once("flac".to_string()).chain((2..=100).map(|number| format!("{number}.flac"))).map(|ending| file("full", &ending)).collect();
        for name in &full { fs::write(name, "cut").unwrap(); }
        let finish = || {
            while !ctl.downloads.borrow().jobs.is_empty() {
                event_loop.jobs.recv_timeout(std::time::Duration::from_secs(10)).unwrap()();
            }
        };
        let songs = ["one", "two", "full"].map(|id| Song { size: 5, ..entry(id, "", 5).song });
        ctl.download_songs(songs.into());
        finish();
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert_eq!(ctl.downloads.borrow().path_of("one"), Some(file("one", "3.flac")));
        assert_eq!(ctl.downloads.borrow().path_of("two"), Some(file("two", "2.flac")));
        assert!(!file("two", "flac").exists());
        assert!(ctl.downloads.borrow().to_come("full"));
        assert_eq!(ctl.downloads.borrow().trouble(), "No free name in the downloads folder.");
        assert_eq!(ctl.ui.global::<ui::Toast>().get_text(), "2 songs downloaded; 1 couldn't be. See Downloads.");
        fs::remove_file(&full[0]).unwrap();
        ctl.retry_downloads();
        finish();
        assert_eq!(calls.load(Ordering::Relaxed), 2);
        assert_eq!(fs::read(&full[0]).unwrap(), b"audio");
        assert!(full[1..].iter().all(|name| fs::read(name).unwrap() == b"cut"));
        assert_eq!((fs::read(file("one", "flac")).unwrap(), fs::read(file("one", "2.flac")).unwrap()), (b"old".to_vec(), b"cut".to_vec()));
        assert!(ctl.downloads.borrow().trouble().is_empty());
        assert!(ctl.saver.flush());
        ctl.release_test_window();
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn an_unlisted_short_original_is_neither_counted_nor_overwritten() {
        let dir = folder("short");
        let calls = Arc::new(AtomicU32::new(0));
        let seen = calls.clone();
        let address = crate::subsonic::fake::server(move |target, _, stream| {
            seen.fetch_add(1, Ordering::Relaxed);
            if target.contains("id=bad") {
                // Without a response length, the saved original size still catches a short body.
                let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: audio/flac\r\nConnection: close\r\n\r\ncut");
            } else {
                let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: audio/flac\r\nContent-Length: 5\r\nConnection: close\r\n\r\naudio");
            }
        });
        let client = Client::new(&address, "walker", "p");
        let get = |id, size, quality| {
            let mut song = entry(id, "", size).song;
            song.size = size;
            fetch(&client, &into(&dir), &song, quality, &AtomicU32::default(), &AtomicBool::default())
        };
        for (id, short) in [("short", "ab"), ("empty", "")] {
            let name = dir.join(named(id, "flac"));
            fs::write(&name, short).unwrap();
            let good = get(id, 5, 0).ok().unwrap();
            assert_eq!(fs::read(dir.join(&good.entry.file)).unwrap(), b"audio");
            assert_eq!(fs::read(&name).unwrap(), short.as_bytes(), "could belong to someone else");
            assert!(!get(id, 5, 0).ok().unwrap().created, "another start before the list was saved");
        }
        assert!(get("bad", 5, 0).is_err());
        assert!(!dir.join(named("bad", "flac")).exists());
        fs::write(dir.join(named("unknown", "flac")), "some").unwrap();
        // 100 s at 128 kbps: 1.6 MB.
        fs::write(dir.join(named("converted", "mp3")), vec![7; 1_500_000]).unwrap();
        assert!(!get("unknown", 0, 0).ok().unwrap().created);
        assert!(!get("converted", 500, 128).ok().unwrap().created);
        assert_eq!(calls.load(Ordering::Relaxed), 3);
        // The server's conversion stopped early, and it said nothing of it.
        assert!(get("half", 500, 128).is_err());
        assert!(!dir.join(named("half", "mp3")).exists());
        assert_eq!(calls.load(Ordering::Relaxed), 4);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn c94_download_dates_match_individual_labels_across_midnight_and_unknown_times() {
        let now = crate::local_time::now().timestamp();
        let times = [now, now - 1, 0, now - 86_400, now - 91_000, 1, i64::MAX, now];
        assert_eq!(download_dates(times.into_iter()), times.map(crate::added::date_label));
    }

    #[test]
    fn a_retagged_download_stays_listed_but_an_empty_file_does_not() {
        let dir = folder("retagged");
        let mut good = entry("good", "good.mp3", 3);
        good.song.size = 50; // converted, so the server's original length doesn't apply
        fs::write(index_file(&dir, "a"), list(&[good, entry("tagged", "tagged.flac", 5), entry("empty", "empty.flac", 5)])).unwrap();
        fs::write(dir.join("good.mp3"), "abc").unwrap();
        fs::write(dir.join("tagged.flac"), "tags and audio").unwrap();
        fs::write(dir.join("empty.flac"), "").unwrap();
        let mut downloads = Downloads::load(dir.clone(), "a");
        assert!(downloads.has("good"));
        assert!(!downloads.has("empty"));
        assert!(downloads.has("tagged"));
        downloads.save(crate::config::Durable::Flushed);
        assert_eq!(Downloads::load(dir.clone(), "a").path_of("tagged"), Some(dir.join("tagged.flac")));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_late_refusal_waits_if_offline_or_moving_when_the_answer_arrives() {
        let _event_loop = crate::controller::test_loop::take();
        let dir = folder("late-hold");
        let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
        ctl.set_test_client(Client::new("http://127.0.0.1:9", "walker", "p"));
        ctl.load_account();
        for (id, offline) in [("offline", true), ("moving", false)] {
            ctl.settings.borrow_mut().offline = offline;
            ctl.moving_downloads.set(!offline);
            let job = Job { song: entry(id, "", 5).song, attempt: 1, progress: Arc::default(), cancel: Arc::default(), asked_on: 0 };
            ctl.downloads.borrow_mut().jobs.push(job);
            ctl.downloads.borrow_mut().batch_total = 1;
            ctl.download_finished(id, 1, Err(FetchFailure::Held));
            assert!(ctl.downloads.borrow().held.iter().any(|song| song.id == id), "{id} didn't wait");
            assert!(ctl.downloads.borrow().jobs.is_empty());
            assert!(ctl.downloads.borrow().trouble().is_empty());
        }
        ctl.release_test_window();
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_song_that_arrived_on_a_retired_client_gets_its_cover_from_the_current_one() {
        let _event_loop = crate::controller::test_loop::take();
        let dir = folder("late-cover");
        let address = crate::subsonic::fake::server(move |target, _, stream| {
            assert!(target.starts_with("/rest/getCoverArt"));
            let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: 5\r\nConnection: close\r\n\r\nimage");
        });
        let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
        ctl.set_test_client(Client::new(&address, "walker", "p"));
        ctl.load_account();
        fs::create_dir_all(&ctl.paths.covers).unwrap();
        let mut arrived = entry("one", "one.flac", 5);
        arrived.song.cover_art = "cover".into();
        let job = Job { song: arrived.song.clone(), attempt: 1, progress: Arc::default(), cancel: Arc::default(), asked_on: 0 };
        ctl.downloads.borrow_mut().jobs.push(job);
        ctl.downloads.borrow_mut().batch_total = 1;
        ctl.download_finished("one", 1, Ok(Fetched { entry: arrived, created: true }));
        let start = std::time::Instant::now();
        while !fs::read_dir(&ctl.paths.covers).unwrap().flatten().any(|file| fs::read(file.path()).unwrap_or_default() == b"image") {
            assert!(start.elapsed().as_secs() < 5, "cover missing");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        ctl.release_test_window();
        let _ = fs::remove_dir_all(dir);
    }

    /// C87, on the app's own paths: songs of a batch that were cut off, asked for again while
    /// the batch goes on and come by then, are not said as failed when it ends; one that failed
    /// in an earlier batch takes nothing off this one's.
    #[test]
    fn a_batch_says_nothing_failed_when_what_was_cut_off_has_come_since() {
        use std::sync::Mutex;
        use std::time::{Duration, Instant};
        let event_loop = crate::controller::test_loop::take();
        let dir = folder("c87-count");
        // Whether the server cuts songs off, and whether "last" is let go.
        let state: Arc<Mutex<(bool, bool)>> = Arc::new(Mutex::new((true, false)));
        let served = state.clone();
        let address = crate::subsonic::fake::server(move |target, _, stream| {
            if !target.starts_with("/rest/stream") {
                return crate::subsonic::fake::ok(stream, "");
            }
            let last = target.contains("id=last");
            while last && !served.lock().unwrap().1 {
                std::thread::sleep(Duration::from_millis(5));
            }
            if !last && served.lock().unwrap().0 || target.contains("id=lost") {
                let _ = write!(stream, "HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            } else {
                let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: audio/mpeg\r\nContent-Length: 1000\r\nConnection: close\r\n\r\n");
                let _ = stream.write_all(&[7u8; 1000]);
            }
        });
        let ctl = crate::controller::Controller::test_window(crate::config::Paths::in_dir(&dir));
        ctl.set_test_client(Client::new(&address, "walker", "p"));
        let song = |id: &str| Song { id: id.into(), title: id.to_uppercase(), suffix: "mp3".into(), size: 1000, duration: 10, ..Song::default() };
        let run_until = |what: &str, done: &dyn Fn() -> bool| {
            let deadline = Instant::now() + Duration::from_secs(20);
            while !done() {
                assert!(Instant::now() < deadline, "waited 20 s for: {what}");
                if let Ok(job) = event_loop.jobs.recv_timeout(Duration::from_millis(10)) {
                    job();
                }
            }
        };
        let failed = || ctl.downloads.borrow().failed.len();
        let said = || ctl.ui.global::<ui::Toast>().get_text().to_string();
        let over = || ctl.downloads.borrow().jobs.is_empty();

        ctl.download_songs(["one", "two", "last"].map(song).into());
        run_until("two cut off, the last on its way", &|| failed() == 2);
        state.lock().unwrap().0 = false;
        ctl.came_online();
        run_until("both have come", &|| ctl.downloads.borrow().downloaded_count() == 2);
        state.lock().unwrap().1 = true;
        run_until("the batch is over", &over);
        assert_eq!((failed(), said().as_str()), (0, "3 songs downloaded"));

        // "before" failed in a batch that is over; "lost" fails in this one, and is said.
        *state.lock().unwrap() = (true, false);
        ctl.download_songs(vec![song("before")]);
        run_until("that batch is over", &over);
        ctl.download_songs(vec![song("lost"), song("last-again")]);
        run_until("lost has failed", &|| failed() == 2);
        state.lock().unwrap().0 = false;
        ctl.download_songs(vec![song("before")]);
        run_until("the one from before has come", &|| ctl.downloads.borrow().has("before"));
        state.lock().unwrap().1 = true;
        run_until("this batch is over", &over);
        assert_eq!((failed(), said().as_str()), (1, "2 songs downloaded; 1 couldn't be. See Downloads."));
        ctl.turn.set(ctl.turn.get().wrapping_add(1));
        ctl.release_test_window();
        drop(ctl);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn each_account_has_its_own_list() {
        let dir = folder("accounts");
        fs::write(dir.join("a.flac"), b"audio").unwrap();
        fs::write(dir.join("index-server_ann.json"), serde_json::to_vec(&vec![entry("a", "a.flac", 5)]).unwrap()).unwrap();
        fs::write(dir.join("collections-server_ann.json"), br#"["liked"]"#).unwrap();
        // A list nobody's name is on is nobody's: it is not read, nor taken by who signs in.
        fs::write(dir.join("index.json"), serde_json::to_vec(&vec![entry("c", "a.flac", 5)]).unwrap()).unwrap();
        // Nobody signed in: nothing shown.
        assert!(Downloads::load(dir.clone(), "").is_empty());
        let mut first = Downloads::load(dir.clone(), "server_ann");
        assert!(first.has("a") && !first.has("c") && first.collections == ["liked"]);
        assert!(dir.join("index.json").exists());
        // Someone else starts with none, and what they download is theirs alone.
        let mut second = Downloads::load(dir.clone(), "server_bob");
        assert!(second.is_empty() && second.collections.is_empty());
        fs::write(dir.join("b.mp3"), b"audio").unwrap();
        second.add(entry("b", "b.mp3", 5));
        second.save_if_due(true);
        first.save_if_due(true);
        assert!(Downloads::load(dir.clone(), "server_bob").has("b"));
        assert!(!Downloads::load(dir.clone(), "server_ann").has("b"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn says_what_a_download_was_saved_as_and_what_went_wrong() {
        let dir = folder("saved");
        fs::write(dir.join("a.flac"), b"x").unwrap();
        fs::write(dir.join("b.mp3"), b"x").unwrap();
        let mut downloads = Downloads::load(dir.clone(), "someone");
        // A hundred seconds of audio in 1,600,000 bytes is 128 kbps.
        downloads.add(entry("a", "a.flac", 12_000_000));
        downloads.add(entry("b", "b.mp3", 1_600_000));
        let song = |id: &str| entry(id, "", 0).song;
        assert_eq!(downloads.saved_as(&song("a")), Some(("flac".to_string(), 960)));
        assert_eq!(downloads.saved_as(&song("b")), Some(("mp3".to_string(), 128)));
        assert_eq!(downloads.saved_as(&song("c")), None);

        assert_eq!(downloads.trouble(), "");
        downloads.failed.push((song("x"), "Can't reach the server.".into()));
        assert_eq!(downloads.trouble(), "“X” couldn't be downloaded. Can't reach the server.");
        downloads.failed.push((song("y"), "The disk is full.".into()));
        downloads.failed.push((song("z"), "The disk is full.".into()));
        assert_eq!(downloads.trouble(), "“Z” and 2 other songs couldn't be downloaded. The disk is full.");
        let _ = fs::remove_dir_all(dir);
    }

    /// PD1c: a download whose connection goes silent and is never closed, after the answer's
    /// head or part-way through the song, ends by itself within IDLE, exactly as one whose
    /// connection is dropped at the same point ends: failed, for the same reason (so the same
    /// words and Retry), its connection let go, and nothing left in the folder.
    #[test]
    fn a_download_on_a_silent_connection_ends_as_a_dropped_one_does() {
        use std::sync::Mutex;
        use std::time::Duration;
        let names = |dir: &Path| fs::read_dir(dir).unwrap().flatten().map(|e| e.file_name()).collect::<Vec<_>>();
        let dir = folder("silent");
        let size = 300_000usize;
        let (let_go_tx, let_go) = std::sync::mpsc::channel();
        let let_go_tx = Arc::new(Mutex::new(let_go_tx));
        let address = crate::subsonic::fake::server(move |target, _, stream| {
            let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: audio/flac\r\nContent-Length: {size}\r\n\r\n");
            let sent = if target.contains("mid") { 100_000 } else { 0 };
            let _ = stream.write_all(&vec![9u8; sent]);
            let _ = stream.flush();
            if target.contains("silent") {
                // Says nothing more and never closes: only the app's letting go ends this.
                let mut nothing = [0u8; 64];
                while matches!(stream.read(&mut nothing), Ok(1..)) {}
                let _ = let_go_tx.lock().unwrap().send(());
            }
        });
        let client = Client::new(&address, "walker", "p");
        let song = |id: &str| {
            let mut song = entry(id, "", size as u64).song;
            song.size = size as u64;
            song
        };
        for (dropped, silent) in [("dropped-head", "silent-head"), ("dropped-mid", "silent-mid")] {
            let reason = |result: Result<Fetched, FetchFailure>| match result {
                Err(FetchFailure::Failed { shape, reason }) => (shape, reason),
                other => panic!("not failed: {:?}", other.map(|fetched| fetched.entry.file)),
            };
            let was = reason(fetch(&client, &into(&dir), &song(dropped), 0, &AtomicU32::default(), &AtomicBool::default()));
            let (tx, rx) = std::sync::mpsc::channel();
            let began = std::time::Instant::now();
            let (theirs, folder_, quiet) = (client.clone(), dir.clone(), song(silent));
            std::thread::spawn(move || {
                let _ = tx.send(fetch(&theirs, &into(&folder_), &quiet, 0, &AtomicU32::default(), &AtomicBool::default()));
            });
            let ended = rx.recv_timeout(IDLE + Duration::from_secs(10)).unwrap_or_else(|_| panic!("{silent}: the download never ended (a dropped one: {was:?})"));
            assert!(began.elapsed() >= IDLE / 2, "{silent} ended before it was silent for long: {:?}", began.elapsed());
            assert_eq!(reason(ended), was, "{silent} ends as {dropped} does");
            let_go.recv_timeout(Duration::from_secs(10)).unwrap_or_else(|_| panic!("{silent}: its connection was never let go"));
            assert!(names(&dir).is_empty(), "{silent}: left {:?}", names(&dir));
        }
        let _ = fs::remove_dir_all(dir);
    }

    /// "Too many calls" (429) is no failure: the download waits as long as the server says and
    /// goes on; covers aren't asked for meanwhile; what is cancelled in the wait ends at once.
    #[test]
    fn a_server_that_is_busy_is_waited_for() {
        use std::sync::atomic::AtomicUsize;
        let dir = folder("busy");
        let asked = Arc::new(AtomicUsize::new(0));
        let (seen, covers) = (asked.clone(), Arc::new(AtomicUsize::new(0)));
        let pictures = covers.clone();
        let address = crate::subsonic::fake::server(move |target, _, stream| {
            if target.contains("getCoverArt") {
                pictures.fetch_add(1, Ordering::SeqCst);
            }
            // The first is refused for two seconds; "long" always, for a quarter of an hour.
            let wait = if target.contains("id=long") { 900 } else { 2 };
            if target.contains("/rest/stream") && (wait == 900 || seen.fetch_add(1, Ordering::SeqCst) == 0) {
                let _ = write!(stream, "HTTP/1.1 429 Too Many Requests\r\nRetry-After: {wait}\r\nContent-Type: text/plain\r\nContent-Length: 8\r\nConnection: close\r\n\r\nTry late");
                return;
            }
            let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: audio/flac\r\nContent-Length: 5\r\nConnection: close\r\n\r\n12345");
        });
        let client = Client::new(&address, "walker", "p");
        let song = |id: &str| Song { size: 5, ..entry(id, "", 5).song };
        let told = AtomicUsize::new(0);
        let count = || { told.fetch_add(1, Ordering::SeqCst); };
        // Before anything is known of it, `fetch` says it is busy and leaves nothing behind.
        assert!(matches!(fetch(&client, &into(&dir), &song("one"), 0, &AtomicU32::default(), &AtomicBool::default()), Err(FetchFailure::Busy)));
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        assert!(client.busy_for().is_some());
        assert!(matches!(client.cover("al-1", 200), Err(crate::subsonic::ApiError::Busy(_))));
        assert_eq!(covers.load(Ordering::SeqCst), 0, "a cover was asked for in the wait");
        let began = std::time::Instant::now();
        let fetched = fetch_in_turn(&client, &into(&dir), &song("one"), 0, &AtomicU32::default(), &AtomicBool::default(), &count).unwrap();
        assert!(began.elapsed().as_millis() > 1000, "asked again too soon");
        assert_eq!((fetched.entry.bytes, told.load(Ordering::SeqCst), asked.load(Ordering::SeqCst)), (5, 2, 2));
        assert!(client.busy_for().is_none());

        let cancel = Arc::new(AtomicBool::default());
        let press = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(500));
            press.store(true, Ordering::Relaxed);
        });
        let began = std::time::Instant::now();
        assert!(matches!(fetch_in_turn(&client, &into(&dir), &song("long"), 0, &AtomicU32::default(), &cancel, &count), Err(FetchFailure::Cancelled)));
        assert!(began.elapsed().as_secs() < 10);
        assert!(crate::subsonic::ApiError::Busy(773).to_string().ends_with("Try again in 13 minutes."));
        let _ = fs::remove_dir_all(dir);
    }

    /// Aurral does 5,000 calls for a person in 15 minutes, all their devices together. Downloads
    /// rest before that, at 2,000 of this PC's own, so that what plays is never refused for them.
    #[test]
    fn downloads_rest_before_the_server_would_refuse_what_plays() {
        let dir = folder("rest");
        let streams = Arc::new(AtomicU32::new(0));
        let seen = streams.clone();
        let address = crate::subsonic::fake::server(move |target, _, stream| {
            if target.contains("getCoverArt") {
                let _ = write!(stream, "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                return;
            }
            seen.fetch_add(1, Ordering::SeqCst);
            let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: audio/flac\r\nContent-Length: 5\r\nConnection: close\r\n\r\n12345");
        });
        let client = Client::new(&address, "walker", "p");
        let song = |id: &str| Song { size: 5, ..entry(id, "", 5).song };
        std::thread::scope(|threads| {
            for _ in 0..4 {
                threads.spawn(|| for _ in 0..499 { let _ = client.cover("al-1", 200); });
            }
        });
        let none = || {};
        fetch_in_turn(&client, &into(&dir), &song("one"), 0, &AtomicU32::default(), &AtomicBool::default(), &none).expect("there is room yet");
        for _ in 0..3 { let _ = client.cover("al-1", 200); }

        let (told, cancel) = (AtomicU32::new(0), AtomicBool::default());
        // (Nothing is asserted before the wait is ended: it would hold this thread for its 15 minutes.)
        let (so_far, busy, played, ended) = std::thread::scope(|threads| {
            let waits = threads.spawn(|| {
                let count = || { told.fetch_add(1, Ordering::SeqCst); };
                fetch_in_turn(&client, &into(&dir), &song("two"), 0, &AtomicU32::default(), &cancel, &count)
            });
            std::thread::sleep(std::time::Duration::from_millis(500));
            let so_far = (told.load(Ordering::SeqCst), streams.load(Ordering::SeqCst));
            let busy = client.busy_for();
            let mut played = Vec::new();
            if let Ok((mut sound, _)) = client.open_stream(&client.stream_url("pressed", 0, 0), None, std::time::Duration::from_secs(10)) {
                let _ = sound.read_to_end(&mut played);
            }
            cancel.store(true, Ordering::Relaxed);
            (so_far, busy, played, waits.join().unwrap())
        });
        assert_eq!(so_far, (1, 1), "the next one rests, and says so");
        assert_eq!((busy, played.as_slice()), (None, &b"12345"[..]), "a song pressed meanwhile plays");
        assert!(matches!(ended, Err(FetchFailure::Cancelled)));
        let _ = fs::remove_dir_all(dir);
    }

    /// Refused once (429), this PC's downloads rest at 1,000 calls: others use more than was thought.
    /// What is pressed plays all the same.
    #[test]
    fn after_a_refusal_downloads_rest_at_half_their_share() {
        let dir = folder("rest-refused");
        let streams = Arc::new(AtomicU32::new(0));
        let seen = streams.clone();
        let address = crate::subsonic::fake::server(move |target, _, stream| {
            if target.contains("getCoverArt") {
                let _ = write!(stream, "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            } else if seen.fetch_add(1, Ordering::SeqCst) == 0 {
                let _ = write!(stream, "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            } else {
                let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: audio/flac\r\nContent-Length: 5\r\nConnection: close\r\n\r\n12345");
            }
        });
        let client = Client::new(&address, "walker", "p");
        let song = Song { size: 5, ..entry("one", "", 5).song };
        std::thread::scope(|threads| {
            for _ in 0..2 {
                threads.spawn(|| for _ in 0..490 { let _ = client.cover("al-1", 200); });
            }
        });
        assert_eq!(client.downloads_wait(), None);
        // Refused, waited for and fetched: there is room yet, and after twenty more there is none.
        fetch_in_turn(&client, &into(&dir), &song, 0, &AtomicU32::default(), &AtomicBool::default(), &|| {}).expect("there is room for one yet");
        assert_eq!(client.downloads_wait(), None);
        for _ in 0..20 { let _ = client.cover("al-1", 200); }
        assert_eq!((client.busy_for(), client.downloads_wait().is_some()), (None, true), "Aurral would answer, and the downloads rest");
        let mut played = Vec::new();
        let (mut sound, _) = client.open_stream(&client.stream_url("pressed", 0, 0), None, std::time::Duration::from_secs(10)).expect("a pressed song plays");
        let _ = sound.read_to_end(&mut played);
        assert_eq!((played.as_slice(), streams.load(Ordering::SeqCst)), (&b"12345"[..], 3));
        let _ = fs::remove_dir_all(dir);
    }

    /// PD1c: a slow download still bringing bytes is never cut, however long the whole song
    /// takes: here about twice IDLE, a little at a time, and it is kept whole.
    #[test]
    fn a_slow_download_still_bringing_bytes_is_kept_whole() {
        let dir = folder("slow");
        let body: Arc<Vec<u8>> = Arc::new((0..96_000u32).map(|i| (i % 229) as u8).collect());
        let pieces = 16u32;
        let gap = IDLE * 2 / pieces;
        let theirs = body.clone();
        let address = crate::subsonic::fake::server(move |_, _, stream| {
            let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: audio/flac\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", theirs.len());
            for piece in theirs.chunks(theirs.len() / pieces as usize) {
                let _ = stream.write_all(piece);
                let _ = stream.flush();
                std::thread::sleep(gap);
            }
        });
        let client = Client::new(&address, "walker", "p");
        let mut song = entry("slow", "", body.len() as u64).song;
        song.size = body.len() as u64;
        let began = std::time::Instant::now();
        let fetched = fetch(&client, &into(&dir), &song, 0, &AtomicU32::default(), &AtomicBool::default()).ok().expect("the slow download was cut");
        assert!(began.elapsed() > IDLE, "it came faster than IDLE: this proves nothing");
        assert_eq!(fs::read(dir.join(&fetched.entry.file)).unwrap(), *body);
        let _ = fs::remove_dir_all(dir);
    }

    fn list(entries: &[Entry]) -> Vec<u8> {
        serde_json::to_vec(entries).unwrap()
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        names
    }

    /// A downloads folder of the person's: the app's list and songs, and files of theirs.
    fn their_folder(name: &str) -> PathBuf {
        // (One down, so that what `..` names is a file of the test's own.)
        let from = folder(name).join("dl");
        fs::create_dir_all(from.join("sub")).unwrap();
        // Named in the list with a folder in them, and there: never followed.
        fs::write(from.join("../c.flac"), b"outside").unwrap();
        fs::write(from.join("sub/d.flac"), b"below").unwrap();
        fs::write(from.join("index-someone.json"), list(&[entry("a", "a.flac", 3), entry("b", "b.flac", 3), entry("c", "../c.flac", 3), entry("d", "sub/d.flac", 3)])).unwrap();
        fs::write(from.join("collections-someone.json"), br#"["liked"]"#).unwrap();
        fs::write(from.join("a.flac"), b"one").unwrap();
        fs::write(from.join("b.flac"), b"two").unwrap();
        // Theirs: named like the app's, and a list of strings with no list of downloads beside it.
        for (name, text) in [("index-tax.tmp", "theirs"), ("index-tax.json", "theirs too"), ("collections-tax.json", r#"["a list of theirs"]"#), ("notes.txt", "and theirs")] {
            fs::write(from.join(name), text).unwrap();
        }
        from
    }

    const THEIRS: [&str; 5] = ["collections-tax.json", "index-tax.json", "index-tax.tmp", "notes.txt", "sub"];
    const APPS: [&str; 4] = ["a.flac", "b.flac", "collections-someone.json", "index-someone.json"];

    #[test]
    fn the_move_is_decided_before_anything_moves_and_takes_only_the_apps_files() {
        let from = their_folder("plan");
        let planned: Vec<String> = plan(&from).names.into_iter().map(|name| name.to_string_lossy().into_owned()).collect();
        // A song named with a folder in it, or `..`, isn't followed; nor is a list of theirs.
        assert_eq!(planned, APPS);
        let to = folder("plan-to");
        assert_eq!(move_folder(&from, &to), Moved::All(4));
        assert_eq!(names(&to), APPS);
        assert_eq!(names(&from), THEIRS);
        let _ = fs::remove_dir_all(from.parent().unwrap());
        let _ = fs::remove_dir_all(to);
    }

    #[test]
    fn a_name_taken_in_the_new_folder_stops_the_move_before_it_starts() {
        // The new folder was a downloads folder once: its own list has the same name. Nothing
        // moves, and nothing in either folder is touched.
        let from = their_folder("taken");
        let to = folder("taken-to");
        fs::write(to.join("index-someone.json"), list(&[entry("z", "z.flac", 3)])).unwrap();
        fs::write(to.join("z.flac"), b"theirs, listed there").unwrap();
        let before = (names(&from), names(&to));
        assert_eq!(move_folder(&from, &to), Moved::Taken(1));
        assert_eq!((names(&from), names(&to)), before);
        let _ = fs::remove_dir_all(from.parent().unwrap());
        let _ = fs::remove_dir_all(to);
    }

    #[test]
    fn what_moved_is_put_back_by_the_moves_own_list_when_a_file_cant_move() {
        // b.flac can't be moved, by rename or by copy: what moved comes back, and what was in
        // the new folder before stays there.
        let from = their_folder("back");
        let to = folder("back-to");
        // The new folder's own: a list of another account's, and the song it names. Put back
        // by looking at that folder, they would be taken too.
        fs::write(to.join("index-other.json"), list(&[entry("t", "theirs.flac", 3)])).unwrap();
        fs::write(to.join("theirs.flac"), b"in the new folder already").unwrap();
        let stuck = MoveSteps {
            rename: |from, to| if from.ends_with("b.flac") { Err(std::io::Error::other("no")) } else { fs::rename(from, to) },
            flush: |_| Err(std::io::Error::other("no")),
            ..MOVING
        };
        let before = names(&from);
        assert_eq!(move_folder_by(&from, &to, &plan(&from), &stuck), Moved::Back { stuck: 1, of: 4 });
        assert_eq!(names(&from), before);
        assert_eq!(names(&to), ["index-other.json", "theirs.flac"]);
        // And one that can't come back either: said, with how many are left where.
        let split = MoveSteps {
            rename: |from, to| {
                let back = to.to_string_lossy().contains("split-from");
                if from.ends_with("b.flac") || (back && to.ends_with("a.flac")) { Err(std::io::Error::other("no")) } else { fs::rename(from, to) }
            },
            flush: |_| Err(std::io::Error::other("no")),
            ..MOVING
        };
        let (from, to) = (their_folder("split-from"), folder("split-to"));
        assert_eq!(move_folder_by(&from, &to, &plan(&from), &split), Moved::Split { left: 1 });
        assert!(to.join("a.flac").exists() && from.join("b.flac").exists() && from.join("index-someone.json").exists());
        for dir in ["back", "back-to", "split-from", "split-to"] {
            let _ = fs::remove_dir_all(folder(dir));
        }
    }

    #[test]
    fn across_drives_a_song_arrives_whole_or_not_at_all() {
        // Another drive: copied. Killed once the copy is written and before it has its name:
        // nothing at the song's name in the new folder, and the song whole in the old.
        let from = their_folder("copy");
        let to = folder("copy-to");
        let killed = MoveSteps { rename: |_, _| Err(std::io::Error::other("another drive")), flush: |_| panic!("killed"), ..MOVING };
        let planned = plan(&from);
        assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| move_folder_by(&from, &to, &planned, &killed))).is_err());
        assert!(!to.join("a.flac").exists() && fs::read(from.join("a.flac")).unwrap() == b"one");
        // What it was copying into is there, under a temporary name of the app's, never the song's.
        assert!(!names(&to).is_empty() && names(&to).iter().all(|name| name.starts_with("a.flac.") && name.ends_with(".tmp")), "{:?}", names(&to));
        // Not killed: each copied whole, and gone from the old folder.
        let (from, to) = (their_folder("copy2"), folder("copy2-to"));
        let copying = MoveSteps { rename: |_, _| Err(std::io::Error::other("another drive")), ..MOVING };
        assert_eq!(move_folder_by(&from, &to, &plan(&from), &copying), Moved::All(4));
        assert_eq!(fs::read(to.join("a.flac")).unwrap(), b"one");
        assert_eq!(names(&from), THEIRS);
        for dir in ["copy", "copy-to", "copy2", "copy2-to"] {
            let _ = fs::remove_dir_all(folder(dir));
        }
    }

    #[test]
    fn a_move_takes_the_songs_first_and_the_lists_last() {
        // C57-3: a song whose name sorts after the list's moved after it, and a kill between
        // left the old folder with songs and no list (nothing downloaded at the next start).
        let from = their_folder("order");
        fs::write(from.join("index-someone.json"), list(&[entry("a", "a.flac", 3), entry("b", "b.flac", 3), entry("z", "z.flac", 3)])).unwrap();
        fs::write(from.join("z.flac"), b"zed").unwrap();
        let planned: Vec<String> = plan(&from).names.into_iter().map(|name| name.to_string_lossy().into_owned()).collect();
        assert_eq!(planned, ["a.flac", "b.flac", "z.flac", "collections-someone.json", "index-someone.json"]);
        let _ = fs::remove_dir_all(from.parent().unwrap());
    }

    fn record_of(from: &Path, to: &Path) -> Record {
        let planned = plan(from);
        let files = planned.names.iter().zip(&planned.lengths).map(|(name, length)| Moving { name: name.to_string_lossy().into_owned(), length: *length }).collect();
        Record {
            account: "someone".into(), from: from.display().to_string(), to: to.display().to_string(), chosen: "chosen".into(),
            previous: None, previous_shown: from.display().to_string(), files,
        }
    }

    /// What a start decides of `record`, the setting naming `now` and the record's folders the
    /// ones its settings make.
    fn stopped_move(record: &Record, now: &Path) -> Decision {
        moving::decide(&look_in(record, now, &(PathBuf::from(&record.to), PathBuf::from(&record.from))))
    }

    fn strings(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| name.to_string()).collect()
    }

    #[test]
    fn a_move_stopped_part_way_is_finished_at_the_next_start() {
        // Killed after the first song: the record says what was moving, and the next start
        // (the setting still naming the old folder) moves the rest, the lists last.
        let (from, to) = (their_folder("killed"), folder("killed-to"));
        let record = record_of(&from, &to);
        let killed = MoveSteps { rename: |from, to| if from.ends_with("b.flac") { panic!("killed") } else { fs::rename(from, to) }, ..MOVING };
        let planned = plan(&from);
        assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| move_folder_by(&from, &to, &planned, &killed))).is_err());
        let Decision::Finish { moves, drop_from } = stopped_move(&record, &from) else { panic!("{:?}", stopped_move(&record, &from)) };
        assert_eq!((moves.clone(), drop_from), (strings(&["b.flac", "collections-someone.json", "index-someone.json"]), vec![]));
        assert_eq!(carry(&from, &to, &moves, &MOVING), 0);
        assert_eq!(names(&to), APPS);
        assert_eq!(names(&from), THEIRS);
        // All there now (a close's case: moved, the setting never saved): only the setting is
        // left to do, from either folder the setting may name.
        assert_eq!(stopped_move(&record, &from), Decision::Finish { moves: vec![], drop_from: vec![] });
        assert_eq!(stopped_move(&record, &to), Decision::Finish { moves: vec![], drop_from: vec![] });
        // A setting that names neither (the settings lost meanwhile): set aside and said, never
        // forgotten in silence (NOTE-6).
        assert_eq!(stopped_move(&record, Path::new("/elsewhere")), Decision::Disagrees);
        for dir in ["killed", "killed-to"] {
            let _ = fs::remove_dir_all(folder(dir));
        }
    }

    #[test]
    fn a_stopped_move_that_had_not_begun_or_cant_be_looked_at_is_left_as_it_is() {
        let (from, to) = (their_folder("unbegun"), folder("unbegun-to"));
        let record = record_of(&from, &to);
        // Nothing moved (or all put back): nothing is moved after all.
        assert_eq!(stopped_move(&record, &from), Decision::Forget);
        // The new folder not there (a drive not plugged in): the record waits.
        let _ = fs::remove_dir_all(&to);
        fs::rename(from.join("a.flac"), std::env::temp_dir().join(format!("nexus-downloads-test-{}-aside.flac", std::process::id()))).unwrap();
        assert_eq!(stopped_move(&record, &from), Decision::Wait(Side::To));
        let _ = fs::remove_file(std::env::temp_dir().join(format!("nexus-downloads-test-{}-aside.flac", std::process::id())));
        let _ = fs::remove_dir_all(folder("unbegun"));
    }

    #[test]
    fn a_copy_cut_after_its_naming_loses_its_old_copy_and_someone_elses_file_puts_the_move_back() {
        // Across drives, stopped between the copy's naming and the first's going: whole in
        // both. The old copy goes, nothing is copied again.
        let (from, to) = (their_folder("both"), folder("both-to"));
        let record = record_of(&from, &to);
        fs::copy(from.join("a.flac"), to.join("a.flac")).unwrap();
        assert_eq!(stopped_move(&record, &from), Decision::Finish { moves: strings(&["b.flac", "collections-someone.json", "index-someone.json"]), drop_from: strings(&["a.flac"]) });
        // A file of someone else's with a song's name appears in the new folder: never
        // written over; what had moved goes back, and that file stays.
        let (from, to) = (their_folder("theirs"), folder("theirs-to"));
        let record = record_of(&from, &to);
        fs::rename(from.join("a.flac"), to.join("a.flac")).unwrap();
        fs::write(to.join("b.flac"), b"someone else's, longer").unwrap();
        let Decision::PutBack { moves, because: moving::Because::Theirs } = stopped_move(&record, &from) else { panic!("{:?}", stopped_move(&record, &from)) };
        assert_eq!(moves, strings(&["a.flac"]));
        assert_eq!(carry(&to, &from, &moves, &MOVING), 0);
        assert_eq!(fs::read(to.join("b.flac")).unwrap(), b"someone else's, longer");
        assert_eq!(fs::read(from.join("b.flac")).unwrap(), b"two");
        assert!(from.join("a.flac").is_file() && !to.join("a.flac").exists());
        // W3 (NOTE-1): a file in the new folder as long as the old one is *now*, but not as
        // long as the record has it, is not the app's copy: the old one is not removed.
        let (from, to) = (their_folder("grown"), folder("grown-to"));
        let record = record_of(&from, &to);
        fs::write(from.join("a.flac"), b"one, rewritten since").unwrap();
        fs::write(to.join("a.flac"), b"one, rewritten since").unwrap();
        assert!(matches!(stopped_move(&record, &from), Decision::Forget), "nothing of the app's moved");
        fs::rename(from.join("b.flac"), to.join("b.flac")).unwrap();
        assert!(matches!(stopped_move(&record, &from), Decision::PutBack { .. }), "{:?}", stopped_move(&record, &from));
        for dir in ["both", "both-to", "theirs", "theirs-to", "grown", "grown-to"] {
            let _ = fs::remove_dir_all(folder(dir));
        }
    }

    #[test]
    fn carrying_stops_at_the_first_file_that_cant_move_and_says_how_many_are_left() {
        let (from, to) = (their_folder("carry"), folder("carry-to"));
        fs::write(to.join("b.flac"), b"in the way").unwrap();
        let moves = strings(&["a.flac", "b.flac", "index-someone.json"]);
        assert_eq!(carry(&from, &to, &moves, &MOVING), 2);
        assert!(to.join("a.flac").is_file() && from.join("index-someone.json").is_file());
        for dir in ["carry", "carry-to"] {
            let _ = fs::remove_dir_all(folder(dir));
        }
    }

    /// W3 (NOTE-3): a move stops at the first file that can't be moved; nothing after it (the
    /// lists least of all) is moved only to be brought back.
    #[test]
    fn a_move_stops_at_the_first_file_that_cant_be_moved() {
        thread_local!(static TRIED: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) });
        let (from, to) = (their_folder("first-stuck"), folder("first-stuck-to"));
        let stuck = MoveSteps {
            rename: |from, to| {
                TRIED.with_borrow_mut(|tried| tried.push(from.file_name().unwrap().to_string_lossy().into_owned()));
                if from.ends_with("a.flac") && to.to_string_lossy().contains("first-stuck-to") { Err(std::io::Error::other("no")) } else { fs::rename(from, to) }
            },
            flush: |_| Err(std::io::Error::other("no")),
            ..MOVING
        };
        let before = names(&from);
        assert_eq!(move_folder_by(&from, &to, &plan(&from), &stuck), Moved::Back { stuck: 1, of: 4 });
        assert_eq!(TRIED.with_borrow(|tried| tried.clone()), ["a.flac"], "nothing tried after the stuck one");
        assert_eq!(names(&from), before);
        for dir in ["first-stuck", "first-stuck-to"] {
            let _ = fs::remove_dir_all(folder(dir));
        }
    }

    /// W2 (NOTE-2): a record's folders are checked against the settings: `to` the chosen
    /// folder's account folder, `from` the one the setting before made.
    #[test]
    fn a_records_folders_are_checked_against_the_settings() {
        let (default, chosen) = (folder("check-default"), folder("check-chosen"));
        let settings = crate::config::Settings::default();
        let (from, to) = (default.join("someone"), chosen.join("someone"));
        fs::create_dir_all(&from).unwrap();
        fs::create_dir_all(&to).unwrap();
        let record = Record {
            account: "someone".into(), from: from.display().to_string(), to: to.display().to_string(), chosen: chosen.display().to_string(),
            previous: None, previous_shown: default.display().to_string(), files: vec![Moving { name: "a.flac".into(), length: 3 }],
        };
        fs::write(to.join("a.flac"), b"one").unwrap();
        let look = look_at(&record, &settings, &default);
        assert!(look.agrees && look.setting == Setting::From, "{look:?}");
        assert!(matches!(moving::decide(&look), Decision::Finish { .. }));
        // `to` not the chosen folder's: nothing is moved or removed by it.
        let mut wrong = record.clone();
        wrong.chosen = default.display().to_string();
        assert_eq!(moving::decide(&look_at(&wrong, &settings, &default)), Decision::Disagrees);
        // `from` not what the setting before made.
        let mut wrong = record.clone();
        wrong.previous = Some(chosen.display().to_string());
        assert_eq!(moving::decide(&look_at(&wrong, &settings, &default)), Decision::Disagrees);
        for dir in ["check-default", "check-chosen"] {
            let _ = fs::remove_dir_all(folder(dir));
        }
    }

    /// W1b: while a move is unsettled, the list is read beside its other folder (a song moved
    /// already is still downloaded, there) and is never written: not by a removal, not by a
    /// playlist kept, not by a save. (A playlist let go, `forget_collections`, has the same
    /// guard; it is called by "Remove all" alone, which the audit counts.)
    #[test]
    fn a_list_read_beside_an_unsettled_move_keeps_the_moved_songs_and_is_not_written() {
        let (from, to) = (their_folder("beside"), folder("beside-to"));
        fs::rename(from.join("a.flac"), to.join("a.flac")).unwrap();
        let list_before = fs::read(from.join("index-someone.json")).unwrap();
        let mut downloads = Downloads::load_beside(from.clone(), "someone", Some(&to));
        assert!(downloads.has("a") && downloads.has("b"));
        assert_eq!(downloads.path_of("a").unwrap(), to.join("a.flac"));
        assert_eq!(downloads.path_of("b").unwrap(), from.join("b.flac"));
        downloads.freeze(true);
        downloads.remove_many(&["b".into()]);
        downloads.keep_collection("p", true);
        downloads.unsaved = true;
        downloads.save_if_due(true);
        assert!(downloads.has("b") && from.join("b.flac").is_file());
        assert_eq!(fs::read(from.join("index-someone.json")).unwrap(), list_before);
        assert_eq!(fs::read(from.join("collections-someone.json")).unwrap(), br#"["liked"]"#);
        // Read the plain way, the moved song is not downloaded (the shorter list a save would
        // have written over the fuller one).
        assert!(!Downloads::load(from.clone(), "someone").has("a"));
        for dir in ["beside", "beside-to"] {
            let _ = fs::remove_dir_all(folder(dir));
        }
    }

    /// X1 (MUST-1): the old folder renamed away, or made again empty, at a start: never made by
    /// the reading of an unsettled list, and the move waits for it; back, it finishes whole.
    #[test]
    fn an_old_folder_that_cant_be_reached_is_never_made_and_the_move_waits_for_it() {
        let (from, to) = (their_folder("old-gone"), folder("old-gone-to"));
        let record = record_of(&from, &to);
        fs::rename(from.join("a.flac"), to.join("a.flac")).unwrap();
        let away = from.parent().unwrap().join("away");
        fs::rename(&from, &away).unwrap();
        // Read while unsettled: the old folder is not made.
        let downloads = Downloads::load_beside(from.clone(), "someone", Some(&to));
        assert!(!from.exists(), "the old folder was made again");
        assert!(downloads.is_empty(), "the list is in the old folder: nothing to read");
        assert_eq!(stopped_move(&record, &from), Decision::Wait(Side::From));
        // Made again empty (another card at its letter): still waits, nothing finished.
        fs::create_dir_all(&from).unwrap();
        assert_eq!(stopped_move(&record, &from), Decision::Wait(Side::From));
        // Back: the rest moves, the lists last.
        fs::remove_dir(&from).unwrap();
        fs::rename(&away, &from).unwrap();
        let Decision::Finish { moves, .. } = stopped_move(&record, &from) else { panic!("{:?}", stopped_move(&record, &from)) };
        assert_eq!(moves, strings(&["b.flac", "collections-someone.json", "index-someone.json"]));
        // Both folders gone at once: waits, for the old one first.
        let to_away = from.parent().unwrap().join("to-away");
        fs::rename(&from, &away).unwrap();
        fs::rename(&to, &to_away).unwrap();
        assert_eq!(stopped_move(&record, &from), Decision::Wait(Side::From));
        for dir in ["old-gone", "old-gone-to"] {
            let _ = fs::remove_dir_all(folder(dir));
        }
    }

    /// NOTE-3: with the setting still on the old folder and the list already in the new one (a
    /// setting that couldn't be saved), the list is read from there and its songs play.
    #[test]
    fn an_unsettled_list_is_read_from_the_other_folder_when_it_is_there() {
        let (from, to) = (folder("list-there"), their_folder("list-there-to"));
        let downloads = Downloads::load_beside(from.clone(), "someone", Some(&to));
        assert!(downloads.has("a") && downloads.has("b"));
        assert_eq!(downloads.path_of("a").unwrap(), to.join("a.flac"));
        for dir in ["list-there", "list-there-to"] {
            let _ = fs::remove_dir_all(folder(dir));
        }
    }

    /// C57-3: the record of a move is on the disk before anything of it moves, and the start
    /// settles one before the account's downloads are read.
    #[test]
    fn the_record_is_written_before_the_move_and_settled_before_the_downloads_are_read() {
        fn body<'a>(source: &'a str, name: &str) -> &'a str {
            let start = source.find(&format!("fn {name}(")).unwrap();
            let end = source[start..].find("\n    }\n").map_or(source.len(), |at| start + at);
            &source[start..end]
        }
        let moving = body(include_str!("downloads.rs"), "move_downloads");
        let written = moving.find("write_surely(&record_file").unwrap();
        assert!(written < moving.find("std::thread::spawn").unwrap() && written < moving.find("move_folder_by(").unwrap());
        assert!(moving.find("save_surely(").unwrap() < moving.rfind("remove_surely(&record_file)").unwrap());
        let loading = body(include_str!("controller.rs"), "load_account");
        assert!(loading.find("settle_stopped_move(").unwrap() < loading.find("Downloads::load_beside(").unwrap());
        // Read beside the move's other folder, and frozen as the move stands.
        assert!(loading.find("Downloads::load_beside(").unwrap() < loading.find(".freeze(!settled)").unwrap());
        // And the account's Storage line is brought up to date after it (X5).
        let entering = body(include_str!("controller.rs"), "enter");
        assert!(entering.find("self.load_account();").unwrap() < entering.find("self.sync_downloads();").unwrap());
        assert!(loading.find("settle_stopped_move(").unwrap() < loading.find("clear_account_leftovers(").unwrap());
    }

    #[test]
    fn a_temporary_name_that_is_taken_is_passed_over_and_left_as_it_is() {
        // Across drives, the first name a copy would be made under is had already, by a file
        // of whoever's: it isn't touched, the next is used, and the move goes through.
        thread_local!(static COUNT: std::cell::Cell<u32> = const { std::cell::Cell::new(0) });
        let (from, to) = (their_folder("taken-temp"), folder("taken-temp-to"));
        fs::write(to.join("a.flac.999.0.tmp"), b"not the app's").unwrap();
        let counted = MoveSteps {
            rename: |_, _| Err(std::io::Error::other("another drive")),
            temp: |to| {
                let count = COUNT.get();
                COUNT.set(count + 1);
                to.with_file_name(format!("{}.999.{count}.tmp", to.file_name().unwrap().to_string_lossy()))
            },
            ..MOVING
        };
        assert_eq!(move_folder_by(&from, &to, &plan(&from), &counted), Moved::All(4));
        assert_eq!(fs::read(to.join("a.flac.999.0.tmp")).unwrap(), b"not the app's");
        assert_eq!(names(&to), ["a.flac", "a.flac.999.0.tmp", "b.flac", "collections-someone.json", "index-someone.json"]);
        let _ = fs::remove_dir_all(folder("taken-temp"));
        let _ = fs::remove_dir_all(to);
    }

    #[test]
    fn a_move_never_writes_over_a_list_it_couldnt_read_nor_rewrites_a_clean_one() {
        let dir = folder("unread-list");
        fs::write(dir.join("index-someone.json"), b"half a lis").unwrap();
        let mut downloads = Downloads::load(dir.clone(), "someone");
        assert!(downloads.ready_to_move().is_err_and(|said| said.contains("couldn't be read")));
        assert_eq!(fs::read(dir.join("index-someone.json")).unwrap(), b"half a lis");
        // A list that reads, with nothing unwritten: not written again (a rewrite would lose
        // the spaces it was written with here).
        let written = serde_json::to_vec_pretty(&[entry("a", "a.flac", 3)]).unwrap();
        fs::write(dir.join("index-someone.json"), &written).unwrap();
        fs::write(dir.join("a.flac"), b"one").unwrap();
        let mut downloads = Downloads::load(dir.clone(), "someone");
        assert!(downloads.ready_to_move().is_ok());
        assert_eq!(fs::read(dir.join("index-someone.json")).unwrap(), written);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_list_made_good_can_be_moved_and_one_that_cant_be_read_when_planned_cant() {
        // A damaged list, loaded; then a song arrives and the list is written whole again.
        let dir = folder("made-good");
        fs::write(dir.join("index-someone.json"), b"half a lis").unwrap();
        let mut downloads = Downloads::load(dir.clone(), "someone");
        fs::write(dir.join("a.flac"), b"one").unwrap();
        downloads.add(entry("a", "a.flac", 3));
        downloads.save_if_due(true);
        assert!(serde_json::from_slice::<Vec<Entry>>(&fs::read(dir.join("index-someone.json")).unwrap()).is_ok());
        assert_eq!(downloads.ready_to_move(), Ok(()), "a list written good since was still refused");
        assert_eq!(plan_for(&dir, "someone").map(|plan| plan.names.len()), Ok(2));
        // The list in use can't be read as the move is planned: refused, not "moved" with the
        // songs left where they are. Another account's that can't be read is left out, as before.
        fs::write(dir.join("index-other.json"), b"not a list").unwrap();
        assert_eq!(plan_for(&dir, "someone").map(|plan| plan.names.len()), Ok(2));
        fs::write(dir.join("index-someone.json"), b"half a lis").unwrap();
        assert!(plan_for(&dir, "someone").is_err_and(|said| said.contains("couldn't be read")));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn the_drive_is_told_without_touching_a_file_of_theirs() {
        let (from, to) = (folder("probe"), folder("probe-to"));
        fs::write(from.join("move-test.part"), "theirs").unwrap();
        fs::write(to.join("move-test.part"), "theirs too").unwrap();
        assert!(same_drive(&from, &to));
        assert_eq!((names(&from), names(&to)), (vec!["move-test.part".to_string()], vec!["move-test.part".to_string()]));
        assert_eq!((fs::read_to_string(from.join("move-test.part")).unwrap(), fs::read_to_string(to.join("move-test.part")).unwrap()), ("theirs".to_string(), "theirs too".to_string()));
        let _ = fs::remove_dir_all(from);
        let _ = fs::remove_dir_all(to);
    }

    #[test]
    fn only_the_apps_own_cut_short_downloads_are_cleared() {
        let dir = folder("partials");
        fs::write(dir.join("index-someone.json"), list(&[entry("a", "a.flac", 3)])).unwrap();
        fs::write(dir.join("a.flac"), b"one").unwrap();
        // And what a copy across drives left: only for a song the list names.
        for name in ["b-1_X.mp3.7.part", "a.flac.part", "video.mp4.part", "movie.2.part", "report.part", "two words.mp3.3.part", "a.flac.12.3.tmp", "b.flac.12.3.tmp", "a.flac.x.3.tmp"] {
            fs::write(dir.join(name), "x").unwrap();
        }
        let _ = Downloads::load(dir.clone(), "someone");
        assert_eq!(names(&dir), ["a.flac", "a.flac.x.3.tmp", "b.flac.12.3.tmp", "index-someone.json", "movie.2.part", "report.part", "two words.mp3.3.part", "video.mp4.part"]);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn on_the_windows_thread_only_a_press_waits_for_the_disk_and_once() {
        let dir = folder("window");
        crate::config::mark_window_thread();
        let flushes = crate::config::window_flushes;
        let mut downloads = Downloads::load(dir.clone(), "someone");
        let ids: Vec<String> = (0..20).map(|n| format!("s{n}")).collect();
        let before = flushes();
        // In passing: a batch arriving and ending, Recently played, the settings saved by a
        // new queue, the crash note's marker.
        for id in &ids {
            fs::write(dir.join(format!("{id}.flac")), b"x").unwrap();
            downloads.add(entry(id, &format!("{id}.flac"), 1));
            downloads.save_if_due(false);
        }
        downloads.save_if_due(true);
        crate::config::save_history(&dir.join("history.json"), &[]);
        crate::config::Settings::default().save_in_passing(&dir.join("settings.json"));
        assert_eq!(flushes(), before, "a write in passing waited for the disk on the window's thread");
        // A press: twenty downloads removed at once, the list flushed once.
        downloads.remove_many(&ids);
        assert_eq!(flushes(), before + 1);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn moves_a_folder_of_downloads() {
        let (from, to) = (folder("from"), folder("to"));
        fs::write(from.join("a.flac"), b"one").unwrap();
        fs::write(from.join("index-someone.json"), serde_json::to_vec(&[entry("a", "a.flac", 3)]).unwrap()).unwrap();
        fs::write(from.join("c.flac.7.part"), b"half").unwrap();
        fs::create_dir_all(from.join("a folder")).unwrap();
        assert_eq!(move_folder(&from, &to), Moved::All(2));
        assert_eq!(fs::read(to.join("a.flac")).unwrap(), b"one");
        assert!(to.join("index-someone.json").exists() && !from.join("a.flac").exists());
        // A file still arriving stays behind, and folders aren't touched.
        assert!(from.join("c.flac.7.part").exists() && from.join("a folder").exists() && !to.join("c.flac.7.part").exists());
        assert_eq!((size_label(340 * 1024 * 1024), size_label(12_400 * 1024 * 1024)), ("340 MB".to_string(), "12.1 GB".to_string()));
        let _ = fs::remove_dir_all(from);
        let _ = fs::remove_dir_all(to);
    }
}
