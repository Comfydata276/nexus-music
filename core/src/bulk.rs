//! Asking for many albums at once.
//!
//! Bringing playlists over from Spotify can leave hundreds of songs the library doesn't
//! have, on as many albums by as many artists. Asking Lidarr for those one at a time, each
//! waiting for Lidarr to finish with the one before, would take hours and lose its place if
//! the app closed. So a batch is worked through in three steps, and written down as it goes:
//!
//! 1. Each album is looked up in Lidarr, several at a time. Playlists name albums loosely
//!    ("Supernatural (Remastered)"), and often name the single a song came out on, so the
//!    match is by what's left once the trimmings are gone, with the song itself as a way in
//!    when the name finds nothing.
//! 2. Each artist is dealt with in one go. One Lidarr doesn't have is added with exactly the
//!    releases wanted; Lidarr then reads the artist in, marks those and looks for them by
//!    itself, in its own time, whether or not this app is still open.
//! 3. As Lidarr finishes with each artist, what it ended up with is checked against what
//!    was asked, and put right if it differs.
//!
//! Nothing here limits how many albums a batch can hold. Lidarr reads in a few artists at a
//! time, so a very large batch is accepted in minutes and worked through by Lidarr over an
//! hour or more.
//!
//! The job's rules are here: what it asks Lidarr and MusicBrainz, in what order, how it
//! waits and when it gives up, and how the batch stands. Where it's written down, the thread
//! it runs on and the threads it looks albums up on are the app's (see `Desk`).
//!
//! In a prepared server batch, each artist group checkpoints its per-line results and
//! exact placements before giving back the endpoint mutation turn. Between groups nothing
//! is half-applied: Lidarr may still be learning, but its outstanding work and settings to
//! restore are journaled. A crash before or at the boundary uses the existing per-line
//! recovery rule; it never resends a slot whose before-effect record is already durable.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::asked::{Asked, Fill};
use crate::lidarr::{AlbumPlacement, BulkLidarr, Listed, PlacementRecovery, Setup, Turn};
use crate::musicbrainz::MusicBrainz;
use crate::nexus::requests::{MusicBrainzId, Refusal};
use crate::offer::{Offer, VARIOUS};
use crate::text::{same_artist, undecorated, words};

/// How many albums are looked up at once.
pub const LOOKUPS: usize = 3;
/// How many things in a row can go wrong before the batch stops to be carried on later:
/// that many together means Lidarr can't be reached, not that one album is awkward.
const GIVE_UP: usize = 5;
/// How often Lidarr is asked how it's getting on with the artists it was given.
const POLL: Duration = Duration::from_secs(5);
/// How long Lidarr must have had nothing under way for an artist before what it ended up
/// with is looked at: it does its reading-in as several jobs with a moment between them.
const QUIET: Duration = Duration::from_secs(10);
/// How many times finishing an artist is put off because Lidarr is at them again once the turn
/// is finishing's: after that, the artist found quiet before the turn is enough.
const PUT_OFF: u32 = 3;
/// How long Lidarr's list of jobs can go without changing at all before the batch stops
/// waiting for it. (It reads artists in a few at a time and finishes most of them together
/// at the end, so a long wait for the first to finish means nothing.)
const STALLED: Duration = Duration::from_secs(30 * 60);
/// How long an artist Lidarr has finished with can go on listing nothing before it's given
/// up on.
const NOTHING_LISTED: Duration = Duration::from_secs(10 * 60);

pub const NOT_KNOWN: &str = "Lidarr doesn't know it by that name";
const NO_ANSWER: &str = "MusicBrainz was too busy to say what it came out on";
/// How long to wait before asking MusicBrainz again when it's too busy to answer, each time
/// it is. Its search is shared by everyone and turns callers away for a minute at a stretch.
const ASK_AGAIN: [u64; 3] = [5, 15, 30];

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub enum State {
    /// Not looked up yet.
    #[default]
    Waiting,
    /// Lidarr knows it; it hasn't been asked for yet.
    Found,
    /// Lidarr has been asked, and is still reading the artist in.
    Asked,
    /// On Lidarr's list.
    Done,
    /// Lidarr doesn't know it by the names given.
    Unknown,
    /// Lidarr turned it down.
    Failed,
}

/// One album to ask for, as a playlist named it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Want {
    pub artist: String,
    /// May be empty, if the playlist didn't say; then the songs are all there is to go on.
    pub album: String,
    /// The songs wanted from it, by title.
    pub songs: Vec<String>,
    /// Where those songs go once they arrive.
    pub fills: Vec<Fill>,
    pub state: State,
    /// What Lidarr calls it, once found.
    pub offer: Option<Offer>,
    /// Why it couldn't be asked for.
    pub reason: String,
    /// Lidarr's number for its artist, once asked.
    pub lidarr_artist: i64,
    /// It's been noted as asked for (see `asked`).
    pub noted: bool,
    /// A confirmed placement by this batch, separate from its note.
    #[serde(skip_serializing_if = "is_false")]
    pub placed: bool,
    /// It couldn't be asked for, for a reason that may have passed: worth another go.
    pub again: bool,
}

fn is_false(value: &bool) -> bool { !value }

/// A projected row for each original server batch line, including aliases of
/// the same canonical want. Slot numbers are stable within its saved batch.
#[derive(Debug, Clone, PartialEq)]
pub struct IndexedLine {
    pub index: usize,
    pub slot: usize,
    pub state: State,
    pub offer: Option<Offer>,
    pub reason: String,
    /// This group's intent was flushed before an upstream write could start.
    pub before_effect: bool,
    pub placement: Option<AlbumPlacement>,
    pub placed: bool,
}

/// A server's endpoint turn and durable checkpoint for one prepared batch.
pub trait PreparedBatch {
    /// Acquire the endpoint mutation turn and its upstream place. Dropping the guard
    /// gives both back. Poll delays and the gap between artist groups hold neither.
    fn turn(&self) -> Result<Box<dyn Turn + '_>, Refusal>;
    /// Check the account's live access while holding the turn, including a refusal
    /// latched by the server's per-write gate.
    fn check_access(&self) -> Result<(), Refusal>;
    /// Persist the prepared snapshot and publish the group's terminal lines and
    /// exact placements in the same transaction. This runs before releasing the turn.
    /// Pending or uncertain lines retain their before-effect evidence. If the effect
    /// may have applied despite an upstream error, the same per-line recovery can
    /// be used under this turn before publishing its ownership.
    fn checkpoint(&self, checkpoint: PreparedCheckpoint) -> Result<(), Refusal>;
    /// Canonical releases already asked for by other work on this endpoint, including
    /// accepted work still settling. Read under the turn for the given artist. These
    /// are kept during the first-artist proof and cannot prove this batch's placement.
    fn protected_releases(&self, artist: &str) -> Result<HashSet<String>, Refusal>;
    /// Where the batch has got to, said as each part begins, for a caller that says how long
    /// things take. Nothing depends on what is done with it.
    fn stage(&self, _stage: PreparedStage) {}
}

/// A part of a prepared batch's work, by its place in the batch alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreparedStage {
    /// Asking for one artist's releases, from waiting for the turn to giving it back.
    Asking { group: usize, of: usize },
    /// Watching Lidarr read in that group's artist, the first it was given.
    Watching { group: usize, of: usize },
    /// Seeing Lidarr through every artist it was given.
    Settling,
}

pub struct PreparedCheckpoint {
    /// The whole prepared batch, for restarting from this boundary.
    pub saved: Vec<u8>,
    /// The current group's original indices, including aliases of a canonical slot.
    pub lines: Vec<IndexedLine>,
}

#[derive(PartialEq)]
pub enum PreparedError {
    Refused(Refusal),
    Lidarr(String),
}

impl std::fmt::Debug for PreparedError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Refused(reason) => f.debug_tuple("Refused").field(reason).finish(),
            Self::Lidarr(_) => f.write_str("Lidarr(..)"),
        }
    }
}

impl From<Refusal> for PreparedError {
    fn from(reason: Refusal) -> Self { Self::Refused(reason) }
}

impl From<String> for PreparedError {
    fn from(reason: String) -> Self { Self::Lidarr(reason) }
}

impl PreparedError {
    fn sentence(self) -> String {
        match self {
            Self::Refused(reason) => reason.sentence(None).into_owned(),
            Self::Lidarr(reason) => reason,
        }
    }
}

/// An exact temporary artist setting to transfer to the server's recovery journal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedWayBack {
    pub artist: i64,
    pub artist_id: MusicBrainzId,
    pub address: String,
    pub before: String,
}

pub const INTERRUPTED_EFFECT: &str = "Lidarr's change could not be confirmed after the server restarted.";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Indexed {
    slots: Vec<usize>,
    before_effect: BTreeSet<usize>,
    #[serde(default)]
    placements: BTreeMap<usize, AlbumPlacement>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Batch {
    wants: Vec<Want>,
    #[serde(skip_serializing_if = "Option::is_none")]
    indexed: Option<Indexed>,
    /// Artists whose "new releases" setting was turned off while their singles were read
    /// in: Lidarr's number for each, what to put back, and on which Lidarr.
    restore: Vec<Back>,
    /// Why the batch stopped before its end, if it did.
    stopped: String,
    /// Whether a Lidarr (named by its address), told which of a new artist's releases are
    /// wanted, marks those and no others. Every Lidarr this was tried against does. It's
    /// still watched for once per Lidarr before artists are added that way in number: one
    /// that marked everything instead would set about fetching whole discographies.
    proof: Option<(String, bool)>,
}

/// A way back: an artist's "new releases" setting to put back, and the Lidarr it was turned
/// off on (by its address, as `Lidarr::address` has it). It is acted on only at that Lidarr;
/// for another it is left as it is, and isn't work left to do. 0.40.10 wrote no address: such
/// an entry is for whichever Lidarr is set up, as 0.40.10 took it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(from = "Written", into = "Written")]
struct Back {
    artist: i64,
    before: String,
    lidarr: Option<String>,
    artist_id: Option<MusicBrainzId>,
}

/// Prepared batches add the exact artist ID. Direct apps still write the old tuple.
#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum Written {
    ForArtist(i64, String, String, MusicBrainzId),
    At(i64, String, String),
    Old(i64, String),
}

impl From<Written> for Back {
    fn from(written: Written) -> Back {
        match written {
            Written::ForArtist(artist, before, lidarr, artist_id) =>
                Back { artist, before, lidarr: Some(lidarr), artist_id: Some(artist_id) },
            Written::At(artist, before, lidarr) => Back { artist, before, lidarr: Some(lidarr), artist_id: None },
            Written::Old(artist, before) => Back { artist, before, lidarr: None, artist_id: None },
        }
    }
}

impl From<Back> for Written {
    fn from(back: Back) -> Written {
        match (back.lidarr, back.artist_id) {
            (Some(lidarr), Some(artist_id)) => Written::ForArtist(back.artist, back.before, lidarr, artist_id),
            (Some(lidarr), None) => Written::At(back.artist, back.before, lidarr),
            (None, _) => Written::Old(back.artist, back.before),
        }
    }
}

impl Back {
    fn saved(&self) -> Option<SavedWayBack> {
        Some(SavedWayBack {
            artist: self.artist,
            artist_id: self.artist_id.clone()?,
            address: self.lidarr.clone()?,
            before: self.before.clone(),
        })
    }

    /// Whether this is to be acted on at the Lidarr at `lidarr`.
    fn for_lidarr(&self, lidarr: &str) -> bool {
        self.lidarr.as_deref().is_none_or(|at| at == lidarr)
    }

    /// A way back for `artist` at the Lidarr at `lidarr`.
    fn of(&self, lidarr: &str, artist: i64) -> bool {
        self.artist == artist && self.for_lidarr(lidarr)
    }
}

/// How checking an artist Lidarr was found to have finished with went (`Job::finish`).
#[derive(Debug, PartialEq, Eq)]
enum Finished {
    /// Wanted, put back and crossed off.
    Done,
    /// Lidarr lists nothing for them yet: worth looking again later.
    Empty,
    /// Lidarr was at the artist again by the time this had the turn: nothing done yet.
    Busy,
    /// Marked although Lidarr may undo it: looked at again at the next look.
    Marked,
}

/// What the batch has to say to the rest of the app.
pub enum Event {
    /// The counts have moved.
    Changed,
    /// These are on Lidarr's list (or as good as): note them, to be followed up.
    Noted(Vec<Asked>),
    /// These turned out not to be: forget them (by what they are: see `asked::forget`).
    Forgot(Vec<Asked>),
    /// Everything that could be asked for has been; Lidarr may still be reading artists in.
    Asked,
    /// The batch has ended, or stopped.
    Ended,
}

pub type Tell = dyn Fn(Event) + Send + Sync;

/// What the job needs of the app.
pub trait Desk: Send + Sync {
    /// Writes the batch down where it's kept between runs, or removes what's written there
    /// (`None`: there's nothing to keep). `flushed`: wait for the disk, as while the batch
    /// holds a way back (a power cut must not leave the file without it); otherwise in
    /// passing.
    fn keep(&self, batch: Option<Vec<u8>>, flushed: bool);
    /// Writes the batch down, waiting for the disk, and says whether it is there: for what
    /// must be kept before Lidarr is changed (the settings to put back). Every app says;
    /// `true` for a write that failed is a way back that isn't there.
    fn keep_checked(&self, batch: Vec<u8>) -> bool;
    /// The time, in seconds since 1970: when something was noted as asked for.
    fn now(&self) -> i64;
    /// Whether singles and EPs are asked for as well as albums. Read once a run, when the
    /// looking up starts.
    fn singles(&self) -> bool;
    /// Runs `work` on `count` threads at once, and returns once every one has finished.
    /// Each goes on looking albums up until none are left, so running it once, on the
    /// calling thread, looks them all up one at a time; that's what this does unless the
    /// app says otherwise.
    ///
    /// One at a time is not quite the same as three. The look-ups stop for the batch to be
    /// carried on later once `GIVE_UP` (five) have failed in a row, counted across all of
    /// them, and any that succeeds starts the count again. With three at once, one that
    /// succeeds while the others are failing resets the count, so a Lidarr that fails most
    /// look-ups but not all is worked through; one at a time, five failures in a row stop
    /// the batch where three would have carried on. The Windows app runs three. An app
    /// that runs one should know it gives up sooner on a Lidarr like that; to give the same
    /// answers it must run `count` at once, and then each request must say which look-up it
    /// belongs to if the app needs to tell them apart, as they arrive on threads it started.
    fn together(&self, count: usize, work: &(dyn Fn() + Sync)) {
        let _ = count;
        work()
    }
}

/// The batch's file is where the way back from a change to Lidarr is written down: those of
/// the batch's own requests, and of one asked for by itself (`requests::request`).
impl crate::lidarr::WayBack for Job {
    fn turn(&self) -> Box<dyn crate::lidarr::Turn + '_> {
        Box::new(self.turn.lock().unwrap_or_else(|stuck| stuck.into_inner()))
    }

    /// Written down, surely (`Desk::keep_checked`), before Lidarr is changed. The caller holds
    /// the turn, so an entry found here was written by a step that finished: it is on the
    /// disk, and is that step's (`Ok(false)`); none is ever seen half made.
    fn keep(&self, lidarr: &str, artist: i64, before: &str) -> Result<bool, String> {
        self.keep_back(Back { artist, before: before.to_string(), lidarr: Some(lidarr.to_string()), artist_id: None })
    }

    fn keep_for_artist(&self, lidarr: &str, artist: i64, before: &str, artist_id: &str) -> Result<bool, String> {
        let artist_id = if self.with(|batch| batch.indexed.is_some()) {
            Some(MusicBrainzId::new(artist_id).ok_or("Lidarr's artist has no canonical identity.")?)
        } else {
            None
        };
        self.keep_back(Back { artist, before: before.to_string(), lidarr: Some(lidarr.to_string()), artist_id })
    }

    fn before_request_album(&self, placement: &AlbumPlacement) -> Result<(), String> {
        self.keep_placements(std::slice::from_ref(placement))
    }

    /// Crossed off: only the way back this request wrote, not one the batch had before it.
    fn put_back(&self, lidarr: &str, artist: i64, before: &str) {
        let crossed = self.with(|batch| {
            let had = batch.restore.len();
            batch.restore.retain(|known| !(known.artist == artist && known.before == before && known.lidarr.as_deref() == Some(lidarr)));
            batch.restore.len() != had
        });
        if crossed {
            self.save();
        }
    }
}

/// An artist Lidarr has whose albums weren't marked when it was their turn, because what
/// Lidarr was doing could have undone it. Settling marks them when it is done with the artist.
/// Only in memory: a batch taken up again asks for them anew.
#[derive(Debug, Clone, Copy)]
struct Aside {
    /// When they are marked whatever Lidarr is doing.
    until: Instant,
    /// How often they have been marked since: once, and once more if that was undone.
    marks: u8,
}

impl Aside {
    fn late(self) -> bool {
        self.until <= Instant::now()
    }
}

/// A batch of albums being asked for, and the job that works through it. The app has one.
pub struct Job {
    batch: Mutex<Batch>,
    running: AtomicBool,
    stopping: AtomicBool,
    /// The first artist added in one go is being watched (see `Batch::proof`).
    watching: AtomicBool,
    /// When the counts were last said and the batch last written down (see `progress`).
    told: Mutex<Option<(Instant, Instant)>>,
    desk: Box<dyn Desk>,
    /// One step of the way back at a time (`WayBack::turn`). Never taken by the window's
    /// thread.
    turn: Mutex<()>,
    /// How many times in a row finishing has found an artist busy again once it had the turn
    /// (`finish`): after `PUT_OFF`, it goes by the look before the turn.
    put_off: Mutex<HashMap<i64, u32>>,
    /// Artists put aside while asking (`put_aside`).
    aside: Mutex<HashMap<i64, Aside>>,
    /// Held by whoever writes the batch down, from taking the copy to writing it, so that a
    /// copy taken earlier is never written over one taken later; the batch itself is let go
    /// before the disk is touched (`save`).
    writing: Mutex<()>,
}

/// What a title comes down to for comparing: its words, without what's often tacked on.
fn key(title: &str) -> String {
    words(&undecorated(title)).join(" ")
}

fn same_want(a: &Want, b: &Want) -> bool {
    words(&a.artist) == words(&b.artist) && if a.album.is_empty() || b.album.is_empty() { a.album == b.album && a.songs == b.songs } else { key(&a.album) == key(&b.album) }
}

/// Whether the batch has something still to do with the Lidarr at `lidarr`. A way back for
/// another Lidarr isn't: it waits, as it is, for that one to be set up again.
fn unfinished_in(batch: &Batch, lidarr: &str) -> bool {
    batch.restore.iter().any(|back| back.for_lidarr(lidarr)) || batch.wants.iter().any(|want| matches!(want.state, State::Waiting | State::Found | State::Asked))
}

impl Job {
    pub fn new(desk: impl Desk + 'static) -> Job {
        Job {
            batch: Mutex::new(Batch::default()),
            running: AtomicBool::new(false),
            stopping: AtomicBool::new(false),
            watching: AtomicBool::new(false),
            told: Mutex::new(None),
            desk: Box::new(desk),
            turn: Mutex::new(()),
            put_off: Mutex::new(HashMap::new()),
            aside: Mutex::new(HashMap::new()),
            writing: Mutex::new(()),
        }
    }

    fn with<T>(&self, act: impl FnOnce(&mut Batch) -> T) -> T {
        act(&mut self.batch.lock().unwrap_or_else(|stuck| stuck.into_inner()))
    }

    /// Takes up the batch that was under way when the app last closed, as it was written down
    /// (see `Desk::keep`), and says whether it could be read. What can't be read is left
    /// alone: what to do with it, and what to tell the person, is the app's.
    pub fn load(&self, written: &[u8]) -> bool {
        let Ok(batch) = serde_json::from_slice::<Batch>(written) else { return false };
        if batch.indexed.as_ref().is_some_and(|index| {
            let slots = index.slots.iter().copied().collect::<BTreeSet<_>>();
            slots.is_empty() || slots.iter().any(|&slot| slot >= batch.wants.len())
                || slots.len() != batch.wants.len() || !index.before_effect.is_subset(&slots)
                || index.placements.iter().any(|(slot, placement)| {
                    !index.before_effect.contains(slot) || batch.wants.get(*slot).and_then(|want| want.offer.as_ref())
                        .is_none_or(|offer| offer.artist_id != placement.artist || offer.album != placement.release)
                })
                || batch.wants.iter().enumerate().any(|(slot, want)| {
                    want.placed && !index.placements.get(&slot).is_some_and(AlbumPlacement::newly_placed)
                })
        }) {
            return false;
        }
        self.with(|now| *now = batch);
        true
    }

    /// Writes the batch down: a copy taken under the batch's lock, written after it is let go
    /// (the Requests page reads the batch on the window's thread, which never waits on a
    /// disk), under the writers' lock, so that a copy taken earlier is never written over one
    /// taken later. While it holds a way back, flushed.
    fn save(&self) {
        let _writing = self.writing.lock().unwrap_or_else(|stuck| stuck.into_inner());
        let (json, flushed) = self.with(|batch| {
            let json = if batch.wants.is_empty() && batch.restore.is_empty() && batch.proof.is_none() { None } else { serde_json::to_vec(batch).ok() };
            (json, !batch.restore.is_empty())
        });
        self.desk.keep(json, flushed);
    }

    /// Writes the batch down as `save` does, flushed, and says whether it is on the disk
    /// (`Desk::keep_checked`).
    fn save_checked(&self) -> bool {
        let _writing = self.writing.lock().unwrap_or_else(|stuck| stuck.into_inner());
        let json = self.with(|batch| serde_json::to_vec(batch).ok());
        json.is_some_and(|json| self.desk.keep_checked(json))
    }

    /// Hands over albums to ask for. If a batch is still under way they join it; otherwise they
    /// replace what's left of the last one.
    pub fn start(&self, lidarr: &str, wants: Vec<Want>) {
        self.with(|batch| {
            if !unfinished_in(batch, lidarr) {
                batch.wants.clear();
                batch.stopped.clear();
            }
            for mut want in wants {
                match batch.wants.iter_mut().find(|known| same_want(known, &want)) {
                    // Asked for again: its songs' playlists are added to what's known, and one
                    // that came to nothing is tried afresh.
                    Some(known) => {
                        for fill in want.fills {
                            if !known.fills.contains(&fill) {
                                known.fills.push(fill);
                            }
                        }
                        if matches!(known.state, State::Unknown | State::Failed) {
                            known.state = State::Waiting;
                            known.again = false;
                            known.reason.clear();
                        }
                    }
                    None => {
                        want.state = State::Waiting;
                        batch.wants.push(want);
                    }
                }
            }
        });
        self.save();
    }

    /// Keep a single server batch after every original line's lookup has ended.
    /// The caller serializes this job's lifecycle and prepares Found, Unknown or
    /// Failed rows in submission order. Found rows with an identical canonical
    /// release share a slot. An unresolved or failed lookup keeps its own slot.
    pub fn start_indexed(&self, wants: Vec<Want>) -> Result<(), String> {
        if self.running() || self.with(|batch| batch.indexed.is_some() || !batch.wants.is_empty() || !batch.restore.is_empty()) {
            return Err("The indexed batch has already been started.".into());
        }
        if wants.is_empty() {
            return Err("The indexed batch has no lines.".into());
        }
        let mut saved = Batch::default();
        let mut index = Indexed::default();
        let mut by_release = HashMap::<(String, String), usize>::new();
        for mut want in wants {
            // Placement evidence belongs to the effect this job is about to perform.
            want.placed = false;
            let slot = match (want.state, &want.offer) {
                (State::Found, Some(offer)) if !offer.artist_id.is_empty() && !offer.album.is_empty() => {
                    *by_release.entry((offer.artist_id.clone(), offer.album.clone())).or_insert(saved.wants.len())
                }
                (State::Unknown | State::Failed, _) => saved.wants.len(),
                _ => return Err("The indexed batch still has an unresolved lookup.".into()),
            };
            index.slots.push(slot);
            if let Some(known) = saved.wants.get_mut(slot) {
                for fill in want.fills {
                    if !known.fills.contains(&fill) {
                        known.fills.push(fill);
                    }
                }
            } else {
                saved.wants.push(want);
            }
        }
        saved.indexed = Some(index);
        let _writing = self.writing.lock().unwrap_or_else(|stuck| stuck.into_inner());
        if !serde_json::to_vec(&saved).ok().is_some_and(|json| self.desk.keep_checked(json)) {
            return Err("The indexed batch could not be saved.".into());
        }
        self.with(|batch| *batch = saved);
        Ok(())
    }

    pub fn indexed_lines(&self) -> Option<Vec<IndexedLine>> {
        self.with(|batch| {
            let indexed = batch.indexed.as_ref()?;
            indexed.slots.iter().enumerate().map(|(index, &slot)| {
                let want = batch.wants.get(slot)?;
                Some(IndexedLine {
                    index,
                    slot,
                    state: want.state,
                    offer: want.offer.clone(),
                    reason: want.reason.clone(),
                    before_effect: indexed.before_effect.contains(&slot),
                    placement: indexed.placements.get(&slot).cloned(),
                    placed: want.placed && indexed.placements.get(&slot).is_some_and(AlbumPlacement::newly_placed),
                })
            }).collect()
        })
    }

    fn keep_back(&self, back: Back) -> Result<bool, String> {
        let address = back.lidarr.as_deref().unwrap_or_default();
        if let Some(known) = self.with(|batch| batch.restore.iter().find(|known| known.of(address, back.artist)).cloned()) {
            if back.artist_id.is_some() && known.artist_id != back.artist_id {
                return Err("The saved Lidarr setting belongs to a different artist.".into());
            }
            return Ok(false);
        }
        self.with(|batch| batch.restore.push(back.clone()));
        if self.save_checked() {
            return Ok(true);
        }
        self.with(|batch| batch.restore.retain(|known| *known != back));
        Err("What Lidarr's settings would have to be put back to couldn't be written down on this PC first, so they weren't changed".into())
    }

    /// Take the exact saved settings before finishing or abandoning this batch.
    /// The design does not say how to recover a number-only server record: take
    /// its identity from the server's older authoritative journal, never the number alone.
    pub fn saved_way_backs(&self) -> Result<Vec<SavedWayBack>, Refusal> {
        self.with(|batch| batch.restore.iter().map(|back| back.saved().ok_or(Refusal::LidarrCouldNotRestore)).collect())
    }

    /// Clear one exact entry after the caller has durably transferred or restored
    /// it. The caller serializes this with execution of the batch.
    pub fn clear_saved_way_back(&self, saved: &SavedWayBack) -> Result<(), Refusal> {
        let removed = self.with(|batch| {
            let at = batch.restore.iter().position(|back| back.saved().as_ref() == Some(saved))?;
            Some((at, batch.restore.remove(at)))
        });
        if let Some((at, back)) = removed && !self.save_checked() {
            self.with(|batch| batch.restore.insert(at.min(batch.restore.len()), back));
            return Err(Refusal::NotDealtWith);
        }
        Ok(())
    }

    /// On restart reconcile only observations from the original endpoint and
    /// exact artist/release. A listed release can be recorded in history even
    /// when this batch has no evidence of having placed it.
    pub fn reconcile_indexed(&self, slot: usize, outcome: PlacementRecovery) -> Result<(), String> {
        if self.running() {
            return Err("The indexed batch is running.".into());
        }
        let previous = self.with(|batch| {
            let indexed = batch.indexed.as_ref()?;
            if !indexed.before_effect.contains(&slot) {
                return None;
            }
            let want = batch.wants.get_mut(slot)?;
            if !matches!(want.state, State::Found | State::Asked) {
                return None;
            }
            let previous = want.clone();
            match outcome {
                PlacementRecovery::Unconfirmed => {
                    want.state = State::Failed;
                    want.reason = INTERRUPTED_EFFECT.into();
                    want.placed = false;
                }
                PlacementRecovery::Listed { placed } => {
                    want.state = State::Done;
                    want.reason.clear();
                    want.placed = placed && indexed.placements.get(&slot).is_some_and(AlbumPlacement::newly_placed);
                }
            }
            want.again = false;
            Some(previous)
        }).ok_or("This batch slot has no uncertain effect.")?;
        if self.save_checked() {
            return Ok(());
        }
        self.with(|batch| {
            if let Some(want) = batch.wants.get_mut(slot) {
                *want = previous;
            }
        });
        Err("The recovered batch result could not be saved.".into())
    }

    fn keep_before_effect(&self, places: &[usize]) -> Result<(), String> {
        let indexed = self.with(|batch| {
            let Some(index) = &mut batch.indexed else { return Ok(false) };
            if places.iter().any(|slot| index.before_effect.contains(slot)) {
                return Err("This batch effect has already been attempted.");
            }
            index.before_effect.extend(places.iter().copied());
            Ok(true)
        })?;
        if !indexed || self.save_checked() {
            return Ok(());
        }
        self.with(|batch| {
            if let Some(index) = &mut batch.indexed {
                for slot in places {
                    index.before_effect.remove(slot);
                }
            }
        });
        Err("The changes to Lidarr could not be saved before they were sent.".into())
    }

    /// Commit the first album-level observation at the actual placement write.
    /// The earlier group marker alone never proves that this request placed it.
    fn keep_placements(&self, placements: &[AlbumPlacement]) -> Result<(), String> {
        if placements.is_empty() {
            return Ok(());
        }
        let added = self.with(|batch| {
            let Some(index) = &mut batch.indexed else { return Vec::new() };
            let mut added = Vec::new();
            for placement in placements {
                let Some(slot) = batch.wants.iter().position(|want| want.offer.as_ref().is_some_and(|offer| {
                    offer.album == placement.release && offer.artist_id == placement.artist
                })) else { continue };
                if index.before_effect.contains(&slot) && let std::collections::btree_map::Entry::Vacant(entry) = index.placements.entry(slot) {
                    entry.insert(placement.clone());
                    added.push(slot);
                }
            }
            added
        });
        if added.is_empty() || self.save_checked() {
            return Ok(());
        }
        self.with(|batch| {
            if let Some(index) = &mut batch.indexed {
                for slot in added {
                    index.placements.remove(&slot);
                }
            }
        });
        Err("The exact albums could not be journaled before they were sent to Lidarr.".into())
    }

    /// Whether there's a batch with something still to do with the Lidarr at `lidarr` (its
    /// address, as `Lidarr::address` has it).
    pub fn unfinished(&self, lidarr: &str) -> bool {
        self.with(|batch| unfinished_in(batch, lidarr))
    }

    pub fn running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    /// Stops asking for more. What Lidarr has already been asked for stays asked for, and is
    /// still checked.
    pub fn stop(&self) {
        self.stopping.store(true, Ordering::SeqCst);
    }

    fn stopping(&self) -> bool {
        self.stopping.load(Ordering::SeqCst)
    }

    /// Has another go at what couldn't be asked for last time for a reason that may have passed.
    /// Says whether there was anything to have another go at.
    pub fn again(&self) -> bool {
        if self.running() {
            return false;
        }
        let any = self.with(|batch| {
            let mut any = false;
            for want in batch.wants.iter_mut().filter(|want| want.again && matches!(want.state, State::Unknown | State::Failed)) {
                want.state = State::Waiting;
                want.again = false;
                want.reason.clear();
                any = true;
            }
            any
        });
        self.save();
        any
    }

    /// Forgets a batch that has ended: its results have been read.
    pub fn clear(&self) {
        if self.running() {
            return;
        }
        self.with(|batch| {
            batch.wants.clear();
            batch.indexed = None;
            batch.stopped.clear();
        });
        self.save();
    }

    pub fn summary(&self) -> Summary {
        self.with(|batch| {
            let count = |state: State| batch.wants.iter().filter(|want| want.state == state).count();
            let reading: HashSet<i64> = batch.wants.iter().filter(|want| want.state == State::Asked).map(|want| want.lidarr_artist).collect();
            Summary {
                total: batch.wants.len(),
                waiting: count(State::Waiting),
                found: count(State::Found),
                listed: count(State::Asked) + count(State::Done),
                reading: reading.len(),
                unknown: count(State::Unknown),
                failed: count(State::Failed),
                again: batch.wants.iter().filter(|want| want.again && matches!(want.state, State::Unknown | State::Failed)).count(),
                running: self.running(),
                watching: self.watching.load(Ordering::SeqCst),
                stopped: batch.stopped.clone(),
            }
        })
    }

    /// The albums of the batch that couldn't be asked for, with why.
    pub fn missed(&self) -> Vec<Want> {
        self.with(|batch| batch.wants.iter().filter(|want| matches!(want.state, State::Unknown | State::Failed)).cloned().collect())
    }
}

/// How a batch stands.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Summary {
    pub total: usize,
    /// Not looked up yet; found and not yet asked for.
    pub waiting: usize,
    pub found: usize,
    /// On Lidarr's list, counting those Lidarr is still reading the artist in for.
    pub listed: usize,
    /// How many artists Lidarr is still reading in.
    pub reading: usize,
    pub unknown: usize,
    pub failed: usize,
    /// How many of those are worth another go.
    pub again: usize,
    pub running: bool,
    /// Lidarr is being watched with the first artist, before the rest are handed over.
    pub watching: bool,
    pub stopped: String,
}

fn albums(n: usize) -> String {
    if n == 1 { "1 album".into() } else { format!("{n} albums") }
}

impl Summary {
    /// What to say about the batch at the top of the Requests page, and the names of what
    /// can be done about it: the first is the likelier. Empty where there's nothing.
    pub fn notice(&self) -> (String, &'static str, &'static str) {
        let (text, action) = self.said();
        match action {
            // Some of what couldn't be asked for might be now.
            "Clear" if self.again > 0 => (text, "Try again", "Clear"),
            _ => (text, action, ""),
        }
    }

    fn said(&self) -> (String, &'static str) {
        let missed = self.unknown + self.failed;
        let left = self.waiting + self.found;
        if self.total == 0 {
            (String::new(), "")
        } else if self.running && self.waiting > 0 {
            let looked = self.total - self.waiting;
            let not_found = if self.unknown == 0 { String::new() } else { format!(", {} not found", self.unknown) };
            (format!("Looking up {} in Lidarr: {looked} done{not_found}.", albums(self.total)), "Stop")
        } else if self.running && self.watching {
            (format!("Putting {} on Lidarr's list. Lidarr is reading in the first artist; the rest follow once that's been checked.", albums(self.found + self.listed)), "Stop")
        } else if self.running && self.found > 0 {
            (format!("Putting {} on Lidarr's list: {} done.", albums(self.found + self.listed), self.listed), "Stop")
        } else if self.running {
            let on_list = format!("{} {} on Lidarr's list.", albums(self.listed), if self.listed == 1 { "is" } else { "are" });
            match self.reading {
                0 => (on_list, ""),
                1 => (format!("{on_list} Lidarr is still reading in 1 artist."), ""),
                n => (format!("{on_list} Lidarr is still reading in {n} artists."), ""),
            }
        } else if !self.stopped.is_empty() && (left > 0 || self.reading > 0) {
            (format!("Stopped with {} of {} still to ask for. {}", left, albums(self.total), self.stopped), "Carry on")
        } else if missed > 0 {
            let rest = if missed == 1 { "The other one is".to_string() } else { format!("The other {missed} are") };
            (format!("{} of {} {} on Lidarr's list. {rest} listed below.", self.listed, albums(self.total), if self.listed == 1 { "is" } else { "are" }), "Clear")
        } else {
            (String::new(), "")
        }
    }
}

// ---- finding ---------------------------------------------------------------------------------------

/// Of what Lidarr found, the release a playlist meant by this artist and album name: the
/// same title once the trimmings are off both, by that artist. Of several, one named
/// exactly as asked goes first, then an album before a single before an EP. Singles and EPs
/// only count if `singles` says so.
pub fn choose(found: &[Offer], artist: &str, album: &str, singles: bool) -> Option<Offer> {
    let wanted = key(album);
    let exact = words(album);
    let rank = |offer: &Offer| match offer.kind() {
        "Album" => 0,
        "Single" => 1,
        _ => 2,
    };
    found
        .iter()
        .filter(|offer| singles || offer.kind() == "Album")
        .filter(|offer| !wanted.is_empty() && key(&offer.title) == wanted && same_artist(&offer.artist, artist))
        // A studio release before a soundtrack of the same name.
        .min_by_key(|offer| (words(&offer.title) != exact, offer.soundtrack, rank(offer)))
        .cloned()
}

/// One question to Lidarr, asked again after a moment if it couldn't be answered.
fn twice<T>(lidarr: &dyn BulkLidarr, ask: impl Fn() -> Result<T, String>) -> Result<T, String> {
    ask().or_else(|_| {
        lidarr.pause(Duration::from_secs(2))?;
        ask()
    })
}

/// How looking an album up went.
enum Lookup {
    Is(Offer),
    /// Lidarr doesn't know it.
    Not,
    /// It wasn't found by name, and what its songs came out on couldn't be asked.
    Unsure,
}

impl Job {
    /// A search of Lidarr's, which it passes on to a service of its own that now and then is
    /// too busy to answer. Lidarr then answers with an error, and is asked again a few times,
    /// further apart. A Lidarr that can't be reached at all isn't waited on like that.
    fn search(&self, lidarr: &dyn BulkLidarr, term: &str) -> Result<Vec<Offer>, String> {
        let mut waits = [2, 6, 15].iter();
        loop {
            match lidarr.find_any(term) {
                Ok(found) => return Ok(found),
                Err(reason) => {
                    let answered = reason.starts_with("Lidarr answered");
                    let Some(&wait) = waits.next().filter(|&&wait| !self.stopping() && (answered || wait == 2)) else { return Err(reason) };
                    lidarr.pause(Duration::from_secs(wait))?;
                }
            }
        }
    }

    /// What a song came out on, according to MusicBrainz, which is asked again after a while if
    /// it's too busy to say. An error if it stayed that way.
    fn release_of(&self, lidarr: &dyn BulkLidarr, musicbrainz: &MusicBrainz, want: &Want, song: &str, singles: bool) -> Result<Option<String>, String> {
        let mut waits = ASK_AGAIN.iter();
        loop {
            match musicbrainz.release_with(&want.artist, song, &want.album, singles) {
                Ok(release) => return Ok(release),
                Err(reason) => {
                    let Some(&wait) = waits.next().filter(|_| !self.stopping()) else { return Err(reason) };
                    lidarr.pause(Duration::from_secs(wait))?;
                }
            }
        }
    }

    /// Finds an album by the name a playlist gives it, as Lidarr's search answers.
    fn by_name(&self, lidarr: &dyn BulkLidarr, want: &Want, singles: bool) -> Result<Option<Offer>, String> {
        let found = self.search(lidarr, &format!("{} {}", want.album, want.artist))?;
        if let Some(offer) = choose(&found, &want.artist, &want.album, singles) {
            return Ok(Some(offer));
        }
        // Lidarr's search can be thrown by the trimmings; ask without them.
        let bare = undecorated(&want.album);
        if bare != want.album.trim() {
            let found = self.search(lidarr, &format!("{bare} {}", want.artist))?;
            return Ok(choose(&found, &want.artist, &want.album, singles));
        }
        Ok(None)
    }

    /// Finds what Lidarr calls an album. An error only if Lidarr couldn't be asked.
    fn find(&self, lidarr: &dyn BulkLidarr, musicbrainz: &MusicBrainz, want: &Want, singles: bool) -> Result<Lookup, String> {
        // Lidarr's search fails outright for some words ("Thriller" is one), whatever else is
        // asked with them. That isn't the end of it: the album can still be found by its songs,
        // and looked up by the name that gives, which is a different question to Lidarr.
        let mut failed = None;
        if !want.album.is_empty() {
            match self.by_name(lidarr, want, singles) {
                Ok(Some(offer)) => return Ok(Lookup::Is(offer)),
                Ok(None) => {}
                Err(reason) if reason.starts_with("Lidarr answered") => failed = Some(reason),
                Err(reason) => return Err(reason),
            }
        }
        // By one of its songs: MusicBrainz says what the song came out on, by the name Lidarr
        // knows it by.
        let mut unsure = false;
        for song in want.songs.iter().take(2) {
            let release = match self.release_of(lidarr, musicbrainz, want, song, singles) {
                Ok(Some(release)) => release,
                Ok(None) => continue,
                Err(_) => {
                    unsure = true;
                    continue;
                }
            };
            let found = self.search(lidarr, &format!("lidarr:{release}"))?;
            if let Some(offer) = found.into_iter().find(|offer| offer.album == release && (singles || offer.kind() == "Album")) {
                return Ok(Lookup::Is(offer));
            }
        }
        match failed {
            Some(reason) => Err(reason),
            None => Ok(if unsure { Lookup::Unsure } else { Lookup::Not }),
        }
    }
}

// ---- the work ----------------------------------------------------------------------------------------

impl Job {
    /// Gets ready to work through the batch, if it isn't being worked through already: says
    /// whether it is to be. The app then calls `work_through` on a thread of its own, or
    /// `not_started` if it couldn't start one.
    pub fn begin(&self) -> bool {
        if self.running.swap(true, Ordering::SeqCst) {
            return false;
        }
        self.stopping.store(false, Ordering::SeqCst);
        self.with(|batch| batch.stopped.clear());
        true
    }

    /// Works through the batch, start to end. Takes minutes: Lidarr is seen through every
    /// artist it was given.
    pub fn work_through(&self, lidarr: &dyn BulkLidarr, musicbrainz: &MusicBrainz, tell: &Tell) {
        tell(Event::Changed);
        let outcome = self.work(lidarr, musicbrainz, tell);
        self.with(|batch| {
            if let Err(reason) = outcome {
                batch.stopped = reason;
            }
        });
        self.save();
        self.running.store(false, Ordering::SeqCst);
        tell(Event::Ended);
    }

    /// Server execution for a caller holding the endpoint turn throughout.
    /// Reconcile uncertain slots from a prior run before calling this.
    pub fn work_prepared(&self, lidarr: &dyn BulkLidarr, tell: &Tell) -> Result<(), String> {
        self.run_prepared(lidarr, tell, None).map_err(PreparedError::sentence)
    }

    /// Server execution that checkpoints and gives back the turn after each group.
    /// Begin with a reconciled batch and with no endpoint turn held.
    pub fn work_prepared_in_turns(
        &self, lidarr: &dyn BulkLidarr, tell: &Tell, control: &dyn PreparedBatch,
    ) -> Result<(), PreparedError> {
        self.run_prepared(lidarr, tell, Some(control))
    }

    fn run_prepared(
        &self, lidarr: &dyn BulkLidarr, tell: &Tell, control: Option<&dyn PreparedBatch>,
    ) -> Result<(), PreparedError> {
        let ready = self.with(|batch| batch.indexed.as_ref().is_some_and(|index| {
            !index.before_effect.iter().any(|&slot| {
                batch.wants.get(slot).is_none_or(|want| matches!(want.state, State::Found | State::Asked))
            })
        }));
        if !ready {
            return Err("Reconcile the indexed batch before working through it.".to_owned().into());
        }
        if !self.begin() {
            return Err("The indexed batch is already running.".to_owned().into());
        }
        tell(Event::Changed);
        let asked = self.ask_all(lidarr, tell, control);
        if control.is_none() {
            self.save();
        }
        if asked.is_ok() {
            tell(Event::Asked);
        }
        let outcome = asked.and_then(|()| self.settle(lidarr, tell, control));
        let outcome = match control {
            None => {
                self.save();
                outcome
            }
            Some(_) if outcome == Err(PreparedError::Refused(Refusal::SwitchedOff)) => {
                self.with(|batch| {
                    for want in batch.wants.iter_mut().filter(|want| matches!(want.state, State::Found | State::Asked)) {
                        want.state = State::Failed;
                        want.reason = Refusal::SwitchedOff.sentence(None).into_owned();
                    }
                });
                if self.save_checked() { outcome } else { Err(Refusal::NotDealtWith.into()) }
            }
            Some(_) => outcome,
        };
        self.not_started();
        tell(Event::Ended);
        outcome
    }

    fn checkpoint(&self, control: &dyn PreparedBatch, artist: &str) -> Result<(), PreparedError> {
        let saved = self.with(|batch| serde_json::to_vec(batch)).map_err(|_| Refusal::NotDealtWith)?;
        let mut lines = self.indexed_lines().ok_or(Refusal::NotDealtWith)?;
        lines.retain(|line| line.offer.as_ref().is_some_and(|offer| offer.artist_id == artist));
        control.checkpoint(PreparedCheckpoint { saved, lines })?;
        Ok(())
    }

    /// The app couldn't start the thread to work through the batch on.
    pub fn not_started(&self) {
        self.running.store(false, Ordering::SeqCst);
    }

    fn work(&self, lidarr: &dyn BulkLidarr, musicbrainz: &MusicBrainz, tell: &Tell) -> Result<(), String> {
        if self.with(|batch| batch.indexed.is_some()) {
            return Err("An indexed batch must use the prepared worker.".into());
        }
        let found = self.find_all(lidarr, musicbrainz, tell);
        let asked = found.and_then(|()| self.ask_all(lidarr, tell, None).map_err(PreparedError::sentence));
        if self.stopping() {
            // What hasn't been asked for won't be.
            self.with(|batch| batch.wants.retain(|want| !matches!(want.state, State::Waiting | State::Found)));
        }
        self.save();
        if asked.is_ok() {
            tell(Event::Asked);
        }
        // Whatever became of the asking, Lidarr is seen through the artists it was given.
        let settled = self.settle(lidarr, tell, None).map_err(PreparedError::sentence);
        asked.and(settled)
    }

    /// Says the counts have moved, and writes the batch down: neither more often than is useful.
    fn progress(&self, tell: &Tell) {
        let (say, write) = {
            let mut told = self.told.lock().unwrap_or_else(|stuck| stuck.into_inner());
            let now = Instant::now();
            let (said, wrote) = told.get_or_insert((now - Duration::from_secs(60), now));
            let say = said.elapsed() >= Duration::from_millis(400);
            let write = wrote.elapsed() >= Duration::from_secs(5);
            if say {
                *said = now;
            }
            if write {
                *wrote = now;
            }
            (say, write)
        };
        if write {
            self.save();
        }
        if say {
            tell(Event::Changed);
        }
    }

    fn find_all(&self, lidarr: &dyn BulkLidarr, musicbrainz: &MusicBrainz, tell: &Tell) -> Result<(), String> {
        let todo: Vec<usize> = self.with(|batch| batch.wants.iter().enumerate().filter(|(_, want)| want.state == State::Waiting).map(|(at, _)| at).collect());
        if todo.is_empty() {
            return Ok(());
        }
        let singles = self.desk.singles();
        let (next, errors) = (AtomicUsize::new(0), AtomicUsize::new(0));
        let last: Mutex<String> = Mutex::new(String::new());
        self.desk.together(LOOKUPS.min(todo.len()), &|| {
            while !self.stopping() && errors.load(Ordering::SeqCst) < GIVE_UP {
                let Some(&at) = todo.get(next.fetch_add(1, Ordering::SeqCst)) else { break };
                let want = self.with(|batch| batch.wants[at].clone());
                match self.find(lidarr, musicbrainz, &want, singles) {
                    Ok(found) => {
                        errors.store(0, Ordering::SeqCst);
                        self.with(|batch| {
                            let want = &mut batch.wants[at];
                            want.reason.clear();
                            want.again = false;
                            match found {
                                Lookup::Is(offer) => {
                                    want.state = State::Found;
                                    want.offer = Some(offer);
                                }
                                Lookup::Not => {
                                    want.state = State::Unknown;
                                    want.reason = NOT_KNOWN.into();
                                }
                                Lookup::Unsure => {
                                    want.state = State::Unknown;
                                    want.again = true;
                                    want.reason = if want.album.is_empty() { NO_ANSWER.into() } else { format!("{NOT_KNOWN}, and {NO_ANSWER}") };
                                }
                            }
                        });
                    }
                    Err(reason) => {
                        errors.fetch_add(1, Ordering::SeqCst);
                        self.with(|batch| batch.wants[at].reason = reason.trim_end_matches('.').to_string());
                        *last.lock().unwrap_or_else(|stuck| stuck.into_inner()) = reason;
                    }
                }
                self.progress(tell);
            }
        });
        if errors.load(Ordering::SeqCst) >= GIVE_UP {
            // Lidarr can't be reached: these are still to look up when it can.
            self.with(|batch| batch.wants.iter_mut().filter(|want| want.state == State::Waiting).for_each(|want| want.reason.clear()));
            return Err(last.into_inner().unwrap_or_else(|stuck| stuck.into_inner()));
        }
        if !self.stopping() {
            // One that couldn't be looked up while those around it could.
            self.with(|batch| {
                for want in batch.wants.iter_mut().filter(|want| want.state == State::Waiting && !want.reason.is_empty()) {
                    want.state = State::Failed;
                    want.again = true;
                }
            });
        }
        Ok(())
    }
}

/// How asking for one album went.
enum Went {
    /// It's on Lidarr's list.
    Listed { placed: bool },
    /// Lidarr has been asked and is reading the artist in; to be checked when it's done.
    /// With whether it can be counted as asked for already.
    Sent(bool),
    Failed(String),
}

fn not_listed(offer: &Offer) -> String {
    format!("Lidarr has {} but doesn't list “{}” among their releases", offer.artist, offer.title)
}

fn prepared_turn(control: Option<&dyn PreparedBatch>) -> Result<Option<Box<dyn Turn + '_>>, Refusal> {
    let Some(control) = control else { return Ok(None) };
    let turn = control.turn()?;
    control.check_access()?;
    Ok(Some(turn))
}

fn check_prepared_group(known: &HashMap<String, i64>, artist: &str, offers: &[Offer]) -> Result<(), Refusal> {
    if offers.is_empty() || MusicBrainzId::new(artist).is_none()
        || offers.iter().any(|offer| offer.artist_id != artist || MusicBrainzId::new(&offer.album).is_none())
    {
        return Err(Refusal::SearchAgain);
    }
    if let Some(&number) = known.get(artist) {
        check_artist_number(known, artist, number)?;
    }
    Ok(())
}

fn check_artist_number(known: &HashMap<String, i64>, artist: &str, number: i64) -> Result<(), Refusal> {
    if number > 0 && known.get(artist) == Some(&number)
        && !known.iter().any(|(other, &id)| other != artist && id == number)
    {
        Ok(())
    } else {
        Err(Refusal::SearchAgain)
    }
}

fn check_current_artist(lidarr: &dyn BulkLidarr, artist: &str, number: i64) -> Result<(), PreparedError> {
    check_artist_number(&lidarr.artist_numbers()?, artist, number)?;
    Ok(())
}

fn check_unique_row(row: &Listed, listed: &[Listed]) -> Result<(), Refusal> {
    if row.id > 0 && listed.iter().filter(|other| other.id == row.id || other.album == row.album).count() == 1 {
        Ok(())
    } else {
        Err(Refusal::NoLongerListed)
    }
}

fn checked_release(offer: &Offer, listed: &[Listed]) -> Result<(), Refusal> {
    if let Some(row) = listed.iter().find(|row| row.album == offer.album) {
        check_unique_row(row, listed)?;
    }
    Ok(())
}

impl Job {
    /// A note of something asked for, to be followed up when it arrives.
    fn note(&self, want: &Want, offer: &Offer) -> Asked {
        Asked { album: offer.album.clone(), title: offer.title.clone(), artist: offer.artist.clone(), at: self.desk.now(), fills: want.fills.clone(), ..Default::default() }
    }

    fn ask_all(
        &self, lidarr: &dyn BulkLidarr, tell: &Tell, control: Option<&dyn PreparedBatch>,
    ) -> Result<(), PreparedError> {
        // By artist, in the order they come.
        let mut groups: Vec<(String, Vec<usize>)> = Vec::new();
        self.with(|batch| {
            for (at, want) in batch.wants.iter().enumerate().filter(|(_, want)| want.state == State::Found) {
                let Some(offer) = &want.offer else { continue };
                match groups.iter_mut().find(|(artist, _)| *artist == offer.artist_id) {
                    Some((_, places)) => places.push(at),
                    None => groups.push((offer.artist_id.clone(), vec![at])),
                }
            }
        });
        if groups.is_empty() {
            return Ok(());
        }
        let mut known = if control.is_some() { HashMap::new() } else { twice(lidarr, || lidarr.artist_numbers())? };
        // Whom Lidarr is watching, by the list read in this turn (none if it wasn't).
        let mut watched = HashSet::new();
        let mut setup: Option<Setup> = None;
        let mut errors = 0;
        let of = groups.len();
        for (group, (artist, places)) in (1..).zip(groups) {
            if self.stopping() {
                break;
            }
            if let Some(control) = control {
                control.stage(PreparedStage::Asking { group, of });
            }
            let turn = prepared_turn(control)?;
            // Endpoint state and root defaults may have changed while another job had the turn.
            if control.is_some() {
                (known, watched) = twice(lidarr, || lidarr.artists_watched())?;
                setup = None;
            }
            let offers: Vec<Offer> = self.with(|batch| places.iter().filter_map(|&at| batch.wants.get(at)?.offer.clone()).collect());
            // What "Various Artists" already lists and is put aside (`put_aside`).
            let mut various: Option<(i64, HashSet<String>)> = None;
            if control.is_some() {
                check_prepared_group(&known, &artist, &offers)?;
                if artist == VARIOUS && let Some(&number) = known.get(&artist) {
                    let listed = lidarr.listed(number)?;
                    for offer in &offers {
                        checked_release(offer, &listed)?;
                    }
                    let unwanted: HashSet<String> = listed.into_iter().filter(|row| !row.wanted && !row.have)
                        .map(|row| row.album).filter(|album| offers.iter().any(|offer| offer.album == *album)).collect();
                    if !unwanted.is_empty() && twice(lidarr, || lidarr.mark_at_risk(number))? {
                        self.put_aside(number);
                        various = Some((number, unwanted));
                    }
                }
            }
            self.keep_before_effect(&places)?;
            // Whether this is an artist to watch Lidarr with (see `Batch::proof`).
            let mut unproven = false;
            let went = match known.get(&artist) {
                // "Various Artists", which soundtracks are credited to, isn't an artist whose
                // releases Lidarr can read in: its albums are put there one at a time.
                _ if artist == VARIOUS => Ok((
                    various.as_ref().map_or(0, |(number, _)| *number),
                    offers
                        .iter()
                        .map(|offer| {
                            if various.as_ref().is_some_and(|(_, albums)| albums.contains(&offer.album)) {
                                return Went::Sent(false);
                            }
                            match lidarr.request_placement(offer, self) {
                                Ok(placed) => Went::Listed { placed },
                                Err(reason) => Went::Failed(reason.trim_end_matches('.').to_string()),
                            }
                        })
                        .collect(),
                )),
                Some(&number) => self.ask_known(lidarr, number, &offers, control.is_some(), watched.contains(&number)).map(|went| (number, went)),
                None => self.ask_new(lidarr, &mut setup, &offers).map(|(number, went, watch)| {
                    known.insert(artist.clone(), number);
                    unproven = watch;
                    (number, went)
                }).map_err(PreparedError::from),
            };
            let number = went.as_ref().map(|(number, _)| *number).unwrap_or_default();
            let mut failed = None;
            match went {
                Err(reason) => {
                    errors += 1;
                    let text = match &reason {
                        PreparedError::Lidarr(text) => std::borrow::Cow::Borrowed(text.as_str()),
                        PreparedError::Refused(reason) => reason.sentence(None),
                    };
                    self.with(|batch| places.iter().for_each(|&at| {
                        if let Some(want) = batch.wants.get_mut(at) {
                            want.reason = text.trim_end_matches('.').to_string();
                        }
                    }));
                    failed = Some(reason);
                }
                Ok((number, went)) => {
                    errors = 0;
                    let notes = self.with(|batch| {
                        let mut notes = Vec::new();
                        for (&at, went) in places.iter().zip(went) {
                            let Some(want) = batch.wants.get_mut(at) else { continue };
                            want.lidarr_artist = number;
                            want.reason.clear();
                            let counts = match went {
                                Went::Listed { placed } => {
                                    want.state = State::Done;
                                    want.placed = placed;
                                    true
                                }
                                Went::Sent(counts) => {
                                    want.state = State::Asked;
                                    counts
                                }
                                Went::Failed(reason) => {
                                    want.state = State::Failed;
                                    want.reason = reason;
                                    false
                                }
                            };
                            if let (true, Some(offer)) = (counts, want.offer.clone()) {
                                want.noted = true;
                                notes.push(self.note(want, &offer));
                            }
                        }
                        notes
                    });
                    if !notes.is_empty() {
                        tell(Event::Noted(notes));
                    }
                }
            }
            if let Some(control) = control {
                self.checkpoint(control, &artist)?;
                control.check_access()?;
            }
            drop(turn);
            if let Some(reason) = failed {
                if matches!(reason, PreparedError::Refused(_)) || errors >= GIVE_UP {
                    self.with(|batch| batch.wants.iter_mut().filter(|want| want.state == State::Found).for_each(|want| want.reason.clear()));
                    return Err(reason);
                }
            }
            if unproven {
                // Written down first: the artist is with Lidarr whatever happens next.
                if control.is_none() {
                    self.save();
                }
                self.watching.store(true, Ordering::SeqCst);
                tell(Event::Changed);
                if let Some(control) = control {
                    control.stage(PreparedStage::Watching { group, of });
                }
                let seen = self.watch(lidarr, number, &offers, control);
                self.watching.store(false, Ordering::SeqCst);
                match seen {
                    Ok(Some(holds)) => {
                        self.with(|batch| batch.proof = Some((lidarr.address().to_string(), holds)));
                        self.save();
                    }
                    // Couldn't be told from this artist; the next is watched too.
                    Ok(None) => {}
                    // Lidarr never got round to them: the rest wait.
                    Err(reason) => return Err(reason),
                }
            }
            if control.is_none() {
                self.progress(tell);
            }
        }
        if !self.stopping() {
            let failed = self.with(|batch| {
                let mut failed = false;
                for want in batch.wants.iter_mut().filter(|want| want.state == State::Found && !want.reason.is_empty()) {
                    want.state = State::Failed;
                    want.again = true;
                    failed = true;
                }
                failed
            });
            if failed && control.is_some() && !self.save_checked() {
                return Err(Refusal::NotDealtWith.into());
            }
        }
        Ok(())
    }

    /// Leaves an artist's marks to settling, which makes them when Lidarr is done with the
    /// artist; the batch goes on with the others. Waited for as long as settling waits for a
    /// Lidarr that gets nowhere, and not longer whatever else Lidarr does meanwhile.
    fn put_aside(&self, artist: i64) {
        self.aside().entry(artist).or_insert(Aside { until: Instant::now() + STALLED, marks: 0 });
    }

    fn aside(&self) -> std::sync::MutexGuard<'_, HashMap<i64, Aside>> {
        self.aside.lock().unwrap_or_else(|stuck| stuck.into_inner())
    }

    /// Asks for releases of an artist Lidarr already has.
    /// `watched`: Lidarr said it is watching them, in this turn.
    fn ask_known(&self, lidarr: &dyn BulkLidarr, artist: i64, offers: &[Offer], prepared: bool, watched: bool) -> Result<Vec<Went>, PreparedError> {
        let listed = twice(lidarr, || lidarr.listed(artist))?;
        if prepared {
            for offer in offers {
                checked_release(offer, &listed)?;
            }
        }
        // Lidarr may be reading the artist in still: their singles, for an earlier go at this,
        // or all of them, if they were added a moment before the app last closed. Then what
        // isn't listed yet may be soon, and is looked for again when Lidarr has finished.
        let mut reading = self.with(|batch| batch.restore.iter().any(|known| known.of(&lidarr.way_back_address(), artist)));
        if !reading && offers.iter().any(|offer| !listed.iter().any(|known| known.album == offer.album)) {
            reading = listed.is_empty() || twice(lidarr, || lidarr.busy_with(&HashSet::from([artist])))?.contains(&artist);
        }
        let mut wanted = Vec::new();
        let mut placements = Vec::new();
        let mut went = Vec::new();
        let mut changed = false;
        for offer in offers {
            went.push(match listed.iter().find(|known| known.album == offer.album) {
                Some(known) => {
                    let placement = AlbumPlacement::from_listed(&offer.artist_id, artist, known);
                    let placed = placement.newly_placed();
                    if placed {
                        wanted.push(known.id);
                        placements.push(placement);
                    }
                    Went::Listed { placed }
                }
                None if reading => Went::Sent(false),
                // Lidarr only lists the kinds of release an artist's profile names. A single, an
                // EP or a soundtrack may just need the artist moved to a profile that names those.
                // What it is to be put back to is on the disk before Lidarr is changed, or Lidarr
                // isn't changed. (If changing it fails after, what was written down stays: it
                // may have been changed all the same, and putting back what wasn't is nothing.)
                None if offer.kind() != "Album" || offer.soundtrack => match {
                    // One step of the way back (`WayBack::turn`).
                    let _turn = crate::lidarr::WayBack::turn(self);
                    lidarr.start_listing_singles_kept(artist, offer, self)
                } {
                    Ok(Some(_)) => {
                        reading = true;
                        changed = true;
                        Went::Sent(false)
                    }
                    Ok(None) => Went::Failed(not_listed(offer)),
                    Err(reason) => Went::Failed(reason.trim_end_matches('.').to_string()),
                },
                None => Went::Failed(not_listed(offer)),
            });
        }
        // Marked while Lidarr reads the artist in, it would be undone, and nobody would look
        // again. A change of profile makes Lidarr read them in, if not yet at this moment.
        if prepared && !wanted.is_empty() && (changed || twice(lidarr, || lidarr.mark_at_risk(artist))?) {
            self.put_aside(artist);
            for went in went.iter_mut().filter(|went| matches!(went, Went::Listed { placed: true })) {
                *went = Went::Sent(false);
            }
            return Ok(went);
        }
        // Reading the artist's record and writing it back is a step of its own: another step
        // changing the same record meanwhile would be written over (`WayBack::turn`).
        {
            let _turn = crate::lidarr::WayBack::turn(self);
            lidarr.want_before(artist, &wanted, watched, &|| self.keep_placements(&placements))?;
        }
        Ok(went)
    }

    /// Asks for releases of an artist Lidarr doesn't have yet. Returns Lidarr's number for
    /// them, how asking for each release went, and whether Lidarr is to be watched with them.
    fn ask_new(&self, lidarr: &dyn BulkLidarr, setup: &mut Option<Setup>, offers: &[Offer]) -> Result<(i64, Vec<Went>, bool), String> {
        let proof = self.with(|batch| batch.proof.clone()).filter(|(address, _)| address == lidarr.address()).map(|(_, holds)| holds);
        if proof == Some(false) {
            // The long way: one release at a time, each seen onto the list before the next.
            let went: Vec<Went> = offers
                .iter()
                .map(|offer| match lidarr.request_placement(offer, self) {
                    Ok(placed) => Went::Listed { placed },
                    Err(reason) => Went::Failed(reason.trim_end_matches('.').to_string()),
                })
                .collect();
            let first = offers.first().ok_or("Nothing was asked for.")?;
            let number = lidarr.artist_numbers()?.get(&first.artist_id).copied().unwrap_or_default();
            return Ok((number, went, false));
        }
        let setup = match setup {
            Some(setup) => setup,
            None => setup.insert(twice(lidarr, || lidarr.setup())?),
        };
        let placements: Vec<_> = offers.iter().map(|offer| AlbumPlacement::unlisted(offer, None)).collect();
        let number = lidarr.add_wanting_before(setup, offers, &|| self.keep_placements(&placements))?;
        Ok((number, offers.iter().map(|_| Went::Sent(true)).collect(), proof.is_none()))
    }

    /// Watches Lidarr read in the first artist added with a list of what's wanted, to see that
    /// it marks those releases and no others. `Some(true)` if it did; `Some(false)` if it marked
    /// more, which are then unmarked; `None` if that can't be told from this artist (they have
    /// nothing else to mark, or asking was stopped). An error if Lidarr never got round to them.
    fn watch(
        &self, lidarr: &dyn BulkLidarr, artist: i64, offers: &[Offer], control: Option<&dyn PreparedBatch>,
    ) -> Result<Option<bool>, PreparedError> {
        let artist_id = offers.first().ok_or(Refusal::SearchAgain)?.artist_id.as_str();
        let mut moved = Instant::now();
        let mut jobs = 0;
        let mut quiet: Option<Instant> = None;
        let only = HashSet::from([artist]);
        while moved.elapsed() < STALLED {
            lidarr.pause(Duration::from_secs(3))?;
            if self.stopping() {
                return Ok(None);
            }
            let _turn = prepared_turn(control)?;
            match lidarr.busy(&only) {
                Ok((busy, _)) if busy.is_empty() => {
                    if quiet.get_or_insert_with(Instant::now).elapsed() < QUIET {
                        continue;
                    }
                }
                Ok((_, stamp)) => {
                    // Still at it, or still getting to it.
                    if stamp != jobs {
                        jobs = stamp;
                        moved = Instant::now();
                    }
                    quiet = None;
                    continue;
                }
                Err(_) => {
                    quiet = None;
                    continue;
                }
            }
            // The design does not say what a proof should infer from another ask
            // arriving while Lidarr learns this artist. Keep those releases and
            // leave them out of the proof.
            let protected = if let Some(control) = control {
                check_current_artist(lidarr, artist_id, artist)?;
                control.protected_releases(artist_id)?
            } else {
                HashSet::new()
            };
            let Ok(listed) = lidarr.listed(artist) else { continue };
            if listed.is_empty() {
                continue;
            }
            let more: Vec<_> = listed.iter()
                .filter(|known| !protected.contains(&known.album) && !offers.iter().any(|offer| offer.album == known.album))
                .collect();
            if control.is_some() {
                for row in &more {
                    check_unique_row(row, &listed)?;
                }
            }
            let unwanted: Vec<_> = more.iter().filter(|row| row.wanted).map(|row| row.id).collect();
            if !unwanted.is_empty() {
                let result = lidarr.unwant(&unwanted);
                if let Some(control) = control {
                    control.check_access()?;
                    result?;
                }
                return Ok(Some(false));
            }
            let can_tell = if control.is_some() { !more.is_empty() } else { listed.len() > offers.len() };
            return Ok(can_tell.then_some(true));
        }
        Err("Lidarr hasn't read in the first artist it was given. The rest can be asked for once it has.".to_owned().into())
    }

    /// Sees Lidarr through the artists it's reading in: as it finishes with each, checks that
    /// what was asked for is on its list, and puts it there if it isn't.
    fn settle(
        &self, lidarr: &dyn BulkLidarr, tell: &Tell, control: Option<&dyn PreparedBatch>,
    ) -> Result<(), PreparedError> {
        let mut quiet: HashMap<i64, Instant> = HashMap::new();
        let mut empty: HashMap<i64, Instant> = HashMap::new();
        let mut moved = Instant::now();
        let mut jobs = 0;
        let mut errors = 0;
        if let Some(control) = control {
            control.stage(PreparedStage::Settling);
        }
        loop {
            let waiting: HashSet<i64> = self.with(|batch| {
                batch.wants.iter().filter(|want| want.state == State::Asked).map(|want| want.lidarr_artist).chain(batch.restore.iter().filter(|back| back.for_lidarr(&lidarr.way_back_address())).map(|back| back.artist)).collect()
            });
            if waiting.is_empty() {
                return Ok(());
            }
            let busy = {
                let _turn = prepared_turn(control)?;
                lidarr.busy(&waiting)
            };
            match busy {
                Err(reason) => {
                    errors += 1;
                    if errors >= GIVE_UP {
                        // Whether the mark of one put aside would last can't be told either, and
                        // that is the question whoever runs the batch has an answer to.
                        if let Some(&artist) = waiting.iter().find(|artist| self.aside().contains_key(artist)) {
                            let _turn = prepared_turn(control)?;
                            lidarr.mark_at_risk(artist)?;
                            errors = 0;
                            continue;
                        }
                        return Err(reason.into());
                    }
                }
                Ok((busy, stamp)) => {
                    errors = 0;
                    if stamp != jobs {
                        jobs = stamp;
                        moved = Instant::now();
                    }
                    quiet.retain(|artist, _| !busy.contains(artist));
                    for &artist in &waiting {
                        let late = self.aside().get(&artist).is_some_and(|aside| aside.late());
                        if !late && (busy.contains(&artist) || quiet.entry(artist).or_insert_with(Instant::now).elapsed() < QUIET) {
                            continue;
                        }
                        let given_up = empty.get(&artist).is_some_and(|since| since.elapsed() > NOTHING_LISTED);
                        let finished = if let Some(control) = control {
                            let _turn = prepared_turn(Some(control))?;
                            let artist_id = self.settling_artist(artist, &lidarr.way_back_address())?;
                            let result = match check_current_artist(lidarr, artist_id.as_str(), artist) {
                                Ok(()) => {
                                    let protected = control.protected_releases(artist_id.as_str())?;
                                    self.finish(lidarr, artist, given_up, tell, Some(&protected))
                                }
                                Err(PreparedError::Refused(Refusal::SearchAgain)) => self.not_there(lidarr, artist),
                                Err(reason) => return Err(reason),
                            };
                            if !matches!(result, Ok(Finished::Busy | Finished::Empty)) {
                                self.checkpoint(control, artist_id.as_str())?;
                            }
                            control.check_access()?;
                            result
                        } else {
                            self.finish(lidarr, artist, given_up, tell, None)
                        };
                        if finished.is_ok() {
                            errors = 0;
                        }
                        match finished {
                            Ok(Finished::Done | Finished::Marked) => moved = Instant::now(),
                            Ok(Finished::Empty) => {
                                empty.entry(artist).or_insert_with(Instant::now);
                            }
                            // Busy again by the time it was this one's turn: quiet for a while
                            // first, as before.
                            Ok(Finished::Busy) => {
                                quiet.remove(&artist);
                            }
                            Err(reason) => {
                                errors += 1;
                                if matches!(reason, PreparedError::Refused(_)) || errors >= GIVE_UP {
                                    return Err(reason);
                                }
                            }
                        }
                    }
                }
            }
            if moved.elapsed() > STALLED {
                return Err("Lidarr hasn't finished reading in the artists it was given. What was asked for is with Lidarr.".to_owned().into());
            }
            if control.is_none() {
                self.progress(tell);
            }
            lidarr.pause(POLL)?;
        }
    }

    fn settling_artist(&self, artist: i64, address: &str) -> Result<MusicBrainzId, Refusal> {
        self.with(|batch| {
            let mut exact = None;
            let mut identify = |id: MusicBrainzId| {
                if exact.as_ref().is_some_and(|known| known != &id) {
                    return Err(Refusal::SearchAgain);
                }
                exact = Some(id);
                Ok(())
            };
            for want in batch.wants.iter().filter(|want| want.state == State::Asked && want.lidarr_artist == artist) {
                let id = want.offer.as_ref().and_then(|offer| MusicBrainzId::new(&offer.artist_id)).ok_or(Refusal::SearchAgain)?;
                identify(id)?;
            }
            for back in batch.restore.iter().filter(|back| back.of(address, artist)) {
                identify(back.artist_id.clone().ok_or(Refusal::LidarrCouldNotRestore)?)?;
            }
            exact.ok_or(Refusal::SearchAgain)
        })
    }

    /// Puts back what an artist was set to do with new releases, if that was changed.
    fn put_back(&self, lidarr: &dyn BulkLidarr, artist: i64) -> Result<(), String> {
        let address = lidarr.way_back_address();
        if let Some(before) = self.with(|batch| batch.restore.iter().find(|known| known.of(&address, artist)).map(|known| known.before.clone())) {
            lidarr.set_new_releases(artist, &before)?;
            self.with(|batch| batch.restore.retain(|known| !known.of(&address, artist)));
        }
        Ok(())
    }

    /// An artist someone has taken out of Lidarr since: what was still waited for of theirs has
    /// failed, and nothing else. (Whoever runs the batch knows that nothing is to be put back.)
    fn not_there(&self, lidarr: &dyn BulkLidarr, artist: i64) -> Result<Finished, PreparedError> {
        let _turn = crate::lidarr::WayBack::turn(self);
        self.put_back(lidarr, artist)?;
        self.aside().remove(&artist);
        self.with(|batch| {
            for want in batch.wants.iter_mut().filter(|want| want.state == State::Asked && want.lidarr_artist == artist) {
                want.state = State::Failed;
                want.reason = Refusal::SearchAgain.sentence(None).trim_end_matches('.').to_string();
                want.again = true;
            }
        });
        Ok(Finished::Done)
    }

    /// Checks one artist Lidarr has finished reading in.
    fn finish(
        &self, lidarr: &dyn BulkLidarr, artist: i64, given_up: bool, tell: &Tell,
        protected: Option<&HashSet<String>>,
    ) -> Result<Finished, PreparedError> {
        // Wanted, put back and crossed off, as one step of the way back (`WayBack::turn`):
        // what Lidarr lists is read once the step is this one's, so that what is decided from
        // it isn't from before another step changed the artist.
        let turn = crate::lidarr::WayBack::turn(self);
        // It was found idle before the turn was this one's: looked at again, now that it is;
        // but not more than `PUT_OFF` times, or finishing could be put off for ever.
        let put_off = || self.put_off.lock().unwrap_or_else(|stuck| stuck.into_inner());
        let times = put_off().get(&artist).copied().unwrap_or(0);
        // One put aside is waited for by time instead.
        let aside = self.aside().get(&artist).copied();
        let late = aside.is_some_and(Aside::late);
        let waits = if aside.is_some() { !late } else { times < PUT_OFF };
        if waits && lidarr.busy_with(&HashSet::from([artist]))?.contains(&artist) {
            *put_off().entry(artist).or_default() += 1;
            return Ok(Finished::Busy);
        }
        let listed = lidarr.listed(artist)?;
        let places: Vec<(usize, Offer)> = self.with(|batch| {
            batch.wants.iter().enumerate().filter(|(_, want)| want.state == State::Asked && want.lidarr_artist == artist).filter_map(|(at, want)| Some((at, want.offer.clone()?))).collect()
        });
        if listed.is_empty() && !places.is_empty() && !given_up {
            return Ok(Finished::Empty);
        }
        if protected.is_some() {
            for (_, offer) in &places {
                checked_release(offer, &listed)?;
            }
        }
        let placements: Vec<_> = places.iter().filter_map(|(_, offer)| {
            let row = listed.iter().find(|known| known.album == offer.album)?;
            let placement = AlbumPlacement::from_listed(&offer.artist_id, artist, row);
            placement.newly_placed().then_some(placement)
        }).collect();
        let wanted: Vec<_> = placements.iter().filter_map(|placement| placement.album_number).collect();
        if protected.is_some() && waits && !wanted.is_empty() && lidarr.mark_at_risk(artist)? {
            *put_off().entry(artist).or_default() += 1;
            return Ok(Finished::Busy);
        }
        // Marked late, at the risk of it being undone: looked at again before any is said to be
        // on the list, marked once more if it was, and not a third time.
        let marks = aside.map_or(0, |aside| aside.marks);
        let undone = late && marks > 1;
        if !undone {
            lidarr.want_before(artist, &wanted, false, &|| self.keep_placements(&placements))?;
        }
        if late && !undone && !wanted.is_empty() {
            self.aside().entry(artist).and_modify(|aside| aside.marks += 1);
            return Ok(Finished::Marked);
        }
        // The time is up for the marks and for nothing else: what Lidarr doesn't list yet, and the
        // setting that is off until it does, are seen to as if nothing had been put aside.
        if !late {
            self.put_back(lidarr, artist)?;
        }
        put_off().remove(&artist);
        self.aside().remove(&artist);
        drop(turn);
        let (notes, gone) = self.with(|batch| {
            let (mut notes, mut gone) = (Vec::new(), Vec::new());
            for (at, offer) in &places {
                let Some(want) = batch.wants.get_mut(*at) else { continue };
                if undone && placements.iter().any(|placement| placement.release == offer.album) {
                    want.state = State::Failed;
                    want.reason = crate::lidarr::would_not_keep(offer).trim_end_matches('.').to_string();
                    want.again = true;
                } else if let Some(row) = listed.iter().find(|known| known.album == offer.album) {
                    want.placed = placements.iter().any(|placement| placement.release == offer.album)
                        || (!protected.is_some_and(|other| other.contains(&offer.album))
                            && batch.indexed.as_ref().and_then(|index| index.placements.get(at)).is_some_and(|placement| {
                            (row.wanted || row.have) && placement.newly_placed()
                                && placement.artist_number.is_none_or(|number| number == artist)
                                && placement.album_number.is_none_or(|number| number == row.id)
                            }));
                    want.state = State::Done;
                    if !want.noted {
                        want.noted = true;
                        notes.push(self.note(want, offer));
                    }
                } else if !late {
                    want.state = State::Failed;
                    want.reason = not_listed(offer);
                    if want.noted {
                        want.noted = false;
                        gone.push(Asked { album: offer.album.clone(), title: offer.title.clone(), artist: offer.artist.clone(), ..Default::default() });
                    }
                }
            }
            (notes, gone)
        });
        if protected.is_none() {
            self.save();
        }
        if !notes.is_empty() {
            tell(Event::Noted(notes));
        }
        if !gone.is_empty() {
            tell(Event::Forgot(gone));
        }
        Ok(Finished::Done)
    }
}

#[cfg(test)]
mod tests {
    use crate::lidarr::Lidarr;
    use std::sync::{Arc, mpsc};

    use super::*;

    /// The address of the Lidarr the tests use (`Lidarr::new("lidarr.test", …)`).
    const HERE: &str = "http://lidarr.test";
    use crate::http::STOPPED;

    #[test]
    fn takes_a_studio_release_before_a_soundtrack_of_the_same_name() {
        let found = [Offer { soundtrack: true, ..offer("Purple Rain", "Prince", "") }, offer("Purple Rain", "Prince", "Single"), Offer { soundtrack: true, ..offer("Still Falling for You", "Ellie Goulding", "Single") }];
        assert_eq!(choose(&found, "Prince", "Purple Rain", true).map(|offer| (offer.kind, offer.soundtrack)), Some(("Single".into(), false)));
        // A soundtrack when that's all there is.
        assert_eq!(choose(&found, "Prince", "Purple Rain", false).map(|offer| offer.soundtrack), Some(true));
        assert_eq!(choose(&found, "Ellie Goulding", "Still Falling For You (From \"Bridget Jones's Baby\" Original Motion Picture Soundtrack)", true).map(|offer| offer.soundtrack), Some(true));
    }

    fn offer(title: &str, artist: &str, kind: &str) -> Offer {
        Offer { album: format!("{title}/{artist}/{kind}"), title: title.into(), artist: artist.into(), kind: kind.into(), ..Default::default() }
    }

    #[test]
    fn picks_the_release_a_playlist_meant() {
        let found = [
            offer("Need You Now (Lady Antebellum)", "Cranius", "Single"),
            offer("Need You Now", "Lady A", "Single"),
            offer("Need You Now", "Lady A", ""),
            offer("Supernatural", "Santana", ""),
            offer("Supernatural", "Des’ree", ""),
            offer("“Heroes”", "David Bowie", ""),
            offer("Freakin’ Out", "Dexter and The Moonrocks", "Single"),
            offer("Written in the Stars", "Tinie Tempah", "Single"),
            offer("Written in the Stars", "Elton John", "Single"),
        ];
        let kind = |artist: &str, album: &str, singles: bool| choose(&found, artist, album, singles).map(|offer| (offer.artist, offer.kind));
        // The album before the single of the same name.
        assert_eq!(kind("Lady A", "Need You Now", true), Some(("Lady A".into(), String::new())));
        // What Spotify tacks on to a name doesn't matter, nor how quotes are written.
        assert_eq!(kind("Santana", "Supernatural (Remastered)", true), Some(("Santana".into(), String::new())));
        assert_eq!(kind("David Bowie", "\"Heroes\" (2017 Remaster)", true), Some(("David Bowie".into(), String::new())));
        assert_eq!(kind("Dexter and The Moonrocks", "Freakin' Out", true), Some(("Dexter and The Moonrocks".into(), "Single".into())));
        // A song a playlist lists by its single is asked for as that single...
        assert_eq!(kind("Tinie Tempah", "Written in the Stars (feat. Eric Turner)", true), Some(("Tinie Tempah".into(), "Single".into())));
        // ...unless singles are switched off.
        assert_eq!(kind("Tinie Tempah", "Written in the Stars (feat. Eric Turner)", false), None);
        // Someone else's album of the same name isn't it.
        assert_eq!(kind("Carlos Nobody", "Supernatural", true), None);
        assert_eq!(kind("Santana", "", true), None);
    }

    #[test]
    fn says_how_a_batch_stands() {
        let mut summary = Summary { total: 80, waiting: 43, unknown: 3, found: 34, running: true, ..Default::default() };
        assert_eq!(summary.notice(), ("Looking up 80 albums in Lidarr: 37 done, 3 not found.".to_string(), "Stop", ""));
        summary = Summary { total: 80, found: 37, listed: 40, unknown: 3, running: true, ..Default::default() };
        assert_eq!(summary.notice(), ("Putting 77 albums on Lidarr's list: 40 done.".to_string(), "Stop", ""));
        summary.watching = true;
        assert!(summary.notice().0.starts_with("Putting 77 albums on Lidarr's list. Lidarr is reading in the first artist"));
        summary = Summary { total: 80, listed: 77, reading: 12, unknown: 3, running: true, ..Default::default() };
        assert_eq!(summary.notice(), ("77 albums are on Lidarr's list. Lidarr is still reading in 12 artists.".to_string(), "", ""));
        summary = Summary { total: 80, listed: 77, unknown: 2, failed: 1, ..Default::default() };
        assert_eq!(summary.notice(), ("77 of 80 albums are on Lidarr's list. The other 3 are listed below.".to_string(), "Clear", ""));
        // One of them only because MusicBrainz was busy.
        summary.again = 1;
        assert_eq!((summary.notice().1, summary.notice().2), ("Try again", "Clear"));
        summary = Summary { total: 80, waiting: 40, listed: 40, stopped: "Couldn't reach Lidarr.".into(), ..Default::default() };
        assert_eq!(summary.notice(), ("Stopped with 40 of 80 albums still to ask for. Couldn't reach Lidarr.".to_string(), "Carry on", ""));
        assert_eq!(Summary { total: 80, listed: 80, ..Default::default() }.notice(), (String::new(), "", ""));
        assert_eq!(Summary::default().notice(), (String::new(), "", ""));
    }

    /// Keeps nothing, and asks for albums only.
    struct Nowhere;

    impl Desk for Nowhere {
        fn keep(&self, _: Option<Vec<u8>>, _: bool) {}

        fn keep_checked(&self, _: Vec<u8>) -> bool {
            true
        }

        fn now(&self) -> i64 {
            0
        }

        fn singles(&self) -> bool {
            false
        }
    }

    fn mbid(number: i64) -> String {
        format!("00000000-0000-0000-0000-{number:012x}")
    }

    fn prepared_want(artist: i64) -> Want {
        Want {
            state: State::Found,
            offer: Some(Offer { artist_id: mbid(artist), album: mbid(artist + 100), ..Offer::default() }),
            ..Want::default()
        }
    }

    #[derive(Clone, Default)]
    struct PreparedDisk(Arc<Mutex<Vec<u8>>>);

    impl Desk for PreparedDisk {
        fn keep(&self, batch: Option<Vec<u8>>, _: bool) {
            if let Some(batch) = batch {
                self.keep_checked(batch);
            }
        }

        fn keep_checked(&self, batch: Vec<u8>) -> bool {
            *self.0.lock().unwrap() = batch;
            true
        }

        fn now(&self) -> i64 { 0 }
        fn singles(&self) -> bool { false }
    }

    struct GroupControl<'a> {
        turn: &'a Mutex<()>,
        disk: PreparedDisk,
        access: &'a dyn Fn() -> Result<(), Refusal>,
        enter: &'a dyn Fn(),
        publish: &'a dyn Fn(&[IndexedLine]) -> Result<(), Refusal>,
    }

    impl PreparedBatch for GroupControl<'_> {
        fn turn(&self) -> Result<Box<dyn Turn + '_>, Refusal> {
            (self.enter)();
            Ok(Box::new(self.turn.lock().unwrap()))
        }

        fn check_access(&self) -> Result<(), Refusal> { (self.access)() }

        fn checkpoint(&self, checkpoint: PreparedCheckpoint) -> Result<(), Refusal> {
            assert!(self.turn.try_lock().is_err());
            (self.publish)(&checkpoint.lines)?;
            assert!(self.disk.keep_checked(checkpoint.saved));
            Ok(())
        }

        fn protected_releases(&self, _: &str) -> Result<HashSet<String>, Refusal> { Ok(HashSet::new()) }
    }

    #[derive(Default)]
    struct GroupLine {
        turn: Mutex<()>,
        writes: Mutex<Vec<i64>>,
    }

    impl crate::http::Http for GroupLine {
        fn send(&self, request: &crate::http::Request) -> Result<crate::http::Response, crate::http::Failure> {
            use crate::http::{Method, Response};
            assert!(self.turn.try_lock().is_err(), "upstream calls in the fixture need a turn");
            let path = request.url.strip_prefix("http://lidarr.test/api/v1/").unwrap();
            let mut writes = self.writes.lock().unwrap();
            // Another account can change the current Lidarr number between artist groups.
            let second = if writes.contains(&30) { 12 } else { 2 };
            let answer = match (path, request.method) {
                ("artist", Method::Get) => serde_json::json!((1..=6).map(|artist| {
                    serde_json::json!({ "id": if artist == 2 { second } else { artist }, "foreignArtistId": mbid(artist) })
                }).collect::<Vec<_>>()),
                (path, Method::Get) if path.starts_with("album?artistId=") => {
                    let artist: i64 = path.strip_prefix("album?artistId=").unwrap().parse().unwrap();
                    let release = if artist == 12 { 2 } else { artist };
                    let album = artist * 10;
                    serde_json::json!([{ "id": album, "foreignAlbumId": mbid(release + 100), "monitored": writes.contains(&album) }])
                }
                (path, Method::Get) if path.starts_with("artist/") => serde_json::json!({ "monitored": true }),
                ("command", Method::Get) => serde_json::json!([]),
                ("album/monitor", Method::Put(body)) => {
                    let ids: serde_json::Value = serde_json::from_str(body).unwrap();
                    writes.extend(ids["albumIds"].as_array().unwrap().iter().map(|id| id.as_i64().unwrap()));
                    serde_json::json!({})
                }
                ("command", Method::Post(_)) => serde_json::json!({}),
                _ => panic!("unexpected Lidarr call {path}"),
            };
            Ok(Response::new(200, Vec::new(), move || Ok(answer.to_string())))
        }
    }

    #[test]
    fn other_accounts_take_the_turn_after_a_batch_group_commits() {
        let upstream = Arc::new(GroupLine::default());
        let lidarr = Lidarr::new(HERE, "key", None, upstream.clone());
        let disk = PreparedDisk::default();
        let batch = Job::new(disk.clone());
        let tail = std::iter::repeat_n(6, crate::nexus::requests::BATCH_MAX_LINES - 4);
        batch.start_indexed([1, 1, 2, 5].into_iter().chain(tail).map(prepared_want).collect()).unwrap();
        let (first_ready, first_done) = std::sync::mpsc::sync_channel(1);
        let (others_ready, others_done) = std::sync::mpsc::sync_channel(1);
        let first = AtomicBool::new(false);
        std::thread::scope(|scope| {
            let (other_upstream, other_lidarr, first_disk) = (&upstream, &lidarr, &disk);
            scope.spawn(move || {
                first_done.recv_timeout(Duration::from_secs(5)).unwrap();
                for artist in [3, 4] {
                    let other_disk = PreparedDisk::default();
                    let other = Job::new(other_disk.clone());
                    other.start_indexed(vec![prepared_want(artist)]).unwrap();
                    other.work_prepared_in_turns(other_lidarr, &|_| {}, &GroupControl {
                        turn: &other_upstream.turn, disk: other_disk, access: &|| Ok(()), enter: &|| {}, publish: &|_| Ok(()),
                    }).unwrap();
                }
                // The other accounts only start after the first account gives up the turn.
                let first_lines = Job::new(Nowhere);
                assert!(first_lines.load(&first_disk.0.lock().unwrap()));
                assert!(first_lines.indexed_lines().unwrap().first().unwrap().placed);
                others_ready.send(()).unwrap();
            });
            batch.work_prepared_in_turns(&lidarr, &|_| {}, &GroupControl {
                turn: &upstream.turn,
                disk: disk.clone(),
                access: &|| Ok(()),
                enter: &|| {
                    if first.swap(false, Ordering::SeqCst) {
                        others_done.recv_timeout(Duration::from_secs(5)).unwrap();
                    }
                },
                publish: &|rows| {
                    if rows.first().is_some_and(|row| row.index == 0) {
                        assert_eq!(rows.iter().map(|row| (row.index, row.state, row.placed)).collect::<Vec<_>>(),
                            [(0, State::Done, true), (1, State::Done, true)]);
                        assert_eq!(rows[0].placement.as_ref().unwrap().album_number, Some(10));
                        first.store(true, Ordering::SeqCst);
                        first_ready.send(()).unwrap();
                    }
                    Ok(())
                },
            }).unwrap();
        });
        assert_eq!(*upstream.writes.lock().unwrap(), [10, 30, 40, 120, 50, 60]);
    }

    /// A Lidarr with artists 1 to 4 and "Various Artists" (9), two albums each (10 and 11 of
    /// artist 1), that writes an artist's albums back as they were when it began to read them
    /// in: what is marked meanwhile is lost (as Lidarr 3.1.6 does it).
    #[derive(Default)]
    struct WritesBack(Mutex<WritingBack>);

    #[derive(Default)]
    struct WritingBack {
        wanted: BTreeSet<i64>,
        /// Whom it is reading in (0: everyone, and names nobody), what was wanted then, and
        /// after how many more looks at its jobs it is done.
        reading: Option<(i64, BTreeSet<i64>, usize)>,
        /// A change of profile has it read the artist in, this much later.
        profile: bool,
        /// How many looks at its jobs don't show yet that it is to read someone in.
        unseen: usize,
        /// How many looks it is before it gets to whom it is to read in: till then that stands in
        /// its line, and their albums are as they are marked by then.
        queued: usize,
        /// What it is set to do with new releases ("none" if empty): those it first lists when
        /// it has read someone in are wanted with "all".
        new_releases: String,
        /// How that was set while someone was still to be read in.
        set_early: Vec<String>,
        /// Artists someone has deleted.
        gone: BTreeSet<i64>,
        /// Begins to read an artist in again just after their albums have been read here.
        again: bool,
        /// How many marks it loses by itself straight away.
        loses: usize,
        /// Its list of artists says whom it watches, which is everyone but these.
        watching: bool,
        unwatched: BTreeSet<i64>,
        calls: Vec<String>,
    }

    impl WritesBack {
        fn reading(artist: i64, looks: usize) -> Arc<WritesBack> {
            let at = WritesBack::default();
            at.0.lock().unwrap().reading = Some((artist, BTreeSet::new(), looks));
            Arc::new(at)
        }

        fn wanted(&self) -> Vec<i64> {
            self.0.lock().unwrap().wanted.iter().copied().collect()
        }

        fn marks(&self) -> Vec<String> {
            self.0.lock().unwrap().calls.iter().filter(|call| call.starts_with("PUT album/monitor")).cloned().collect()
        }
    }

    impl crate::http::Http for WritesBack {
        fn send(&self, request: &crate::http::Request) -> Result<crate::http::Response, crate::http::Failure> {
            use crate::http::Method;
            let path = request.url.strip_prefix("http://lidarr.test/api/v1/").unwrap();
            let mut now = self.0.lock().unwrap();
            let call = match request.method {
                Method::Get => format!("GET {path}"),
                Method::Post(_) => format!("POST {path}"),
                Method::Put(body) if path == "album/monitor" => format!("PUT {path} {}", serde_json::from_str::<serde_json::Value>(body).unwrap()["albumIds"]),
                Method::Put(_) => format!("PUT {path}"),
            };
            now.calls.push(call);
            let id = |artist: i64| if artist == 9 { VARIOUS.to_owned() } else { mbid(artist) };
            let answer = match (path, request.method) {
                ("artist", Method::Get) => serde_json::json!((1..=13).filter(|artist| !now.gone.contains(artist))
                    .map(|artist| match now.watching {
                        true => serde_json::json!({ "id": artist, "foreignArtistId": id(artist), "monitored": !now.unwatched.contains(&artist) }),
                        false => serde_json::json!({ "id": artist, "foreignArtistId": id(artist) }),
                    }).collect::<Vec<_>>()),
                ("metadataprofile", Method::Get) => {
                    let profile = |id, kinds: &[&str]| serde_json::json!({ "id": id, "name": if id == 1 { "Standard" } else { "Albums, EPs and singles" }, "primaryAlbumTypes":
                        kinds.iter().map(|kind| serde_json::json!({ "allowed": true, "albumType": { "name": kind } })).collect::<Vec<_>>() });
                    serde_json::json!([profile(1, &["Album"]), profile(2, &["Album", "EP", "Single"])])
                }
                (path, Method::Get) if path.starts_with("album?artistId=") => {
                    let artist: i64 = path.strip_prefix("album?artistId=").unwrap().parse().unwrap();
                    let mut listed = vec![(artist * 10, artist + 100), (artist * 10 + 1, artist + 200)];
                    if now.profile && now.reading.is_none() { listed.extend([(artist * 10 + 2, artist + 300), (artist * 10 + 3, artist + 400)]); }
                    let answer = serde_json::json!(listed.iter().map(|(album, release)| serde_json::json!({ "id": album, "foreignAlbumId": mbid(*release), "albumType": "Album", "monitored": now.wanted.contains(album) })).collect::<Vec<_>>());
                    if now.reading.is_none() && std::mem::take(&mut now.again) {
                        now.reading = Some((artist, now.wanted.clone(), 3));
                    }
                    answer
                }
                (path, Method::Get) if path.starts_with("artist/") =>
                    serde_json::json!({ "monitored": true, "metadataProfileId": if now.profile { 2 } else { 1 },
                        "monitorNewItems": if now.new_releases.is_empty() { "none" } else { &now.new_releases } }),
                (path, Method::Put(body)) if path.starts_with("artist/") => {
                    let set = serde_json::from_str::<serde_json::Value>(body).unwrap()["monitorNewItems"].as_str().unwrap().to_owned();
                    if now.reading.is_some() { now.set_early.push(set.clone()); }
                    now.new_releases = set;
                    if !std::mem::replace(&mut now.profile, true) {
                        let was = now.wanted.clone();
                        now.reading = Some((path.strip_prefix("artist/").unwrap().parse().unwrap(), was, 3));
                    }
                    serde_json::json!({})
                }
                ("album/monitor", Method::Put(body)) => {
                    let ids: serde_json::Value = serde_json::from_str(body).unwrap();
                    if now.loses > 0 { now.loses -= 1; } else { now.wanted.extend(ids["albumIds"].as_array().unwrap().iter().map(|id| id.as_i64().unwrap())); }
                    serde_json::json!({})
                }
                ("command", Method::Get) if now.reading.is_some() && now.unseen > 0 => {
                    now.unseen -= 1;
                    serde_json::json!([])
                }
                ("command", Method::Get) if now.reading.is_some() && now.queued > 0 => {
                    now.queued -= 1;
                    let wanted = now.wanted.clone();
                    let (artist, was, _) = now.reading.as_mut().unwrap();
                    *was = wanted;
                    serde_json::json!([{ "id": 1, "name": "RefreshArtist", "status": "queued", "body": { "artistIds": [artist] } }])
                }
                ("command", Method::Get) => {
                    let jobs = match &mut now.reading {
                        None => serde_json::json!([]),
                        Some((artist, _, looks)) => {
                            *looks = looks.saturating_sub(1);
                            let named = if *artist == 0 { vec![] } else { vec![*artist] };
                            serde_json::json!([{ "id": 1, "name": "RefreshArtist", "status": "started", "body": { "artistIds": named } }])
                        }
                    };
                    if let Some((artist, was, _)) = now.reading.take_if(|(_, _, looks)| *looks == 0) {
                        let theirs = |album: &i64| artist == 0 || album / 10 == artist;
                        now.wanted.retain(|album| !theirs(album) || was.contains(album));
                        if now.profile && now.new_releases == "all" { now.wanted.extend([artist * 10 + 2, artist * 10 + 3]); }
                    }
                    jobs
                }
                ("command", Method::Post(_)) => serde_json::json!({}),
                _ => panic!("unexpected Lidarr call {path}"),
            };
            Ok(crate::http::Response::new(200, Vec::new(), move || Ok(answer.to_string())))
        }

        /// (Settling looks every few seconds; here it looks on, and its quiet passes for real.)
        fn pause(&self, _: Duration) -> Result<(), crate::http::Failure> {
            std::thread::sleep(Duration::from_millis(50));
            Ok(())
        }
    }

    /// The batch worked through as the server does it, and how its lines ended.
    fn worked(upstream: &Arc<WritesBack>, batch: &Job, disk: PreparedDisk, seen: &dyn Fn(&[IndexedLine])) -> Vec<(State, bool)> {
        let turn = Mutex::new(());
        batch.work_prepared_in_turns(&Lidarr::new(HERE, "key", None, upstream.clone()), &|_| {}, &GroupControl {
            turn: &turn, disk, access: &|| Ok(()), enter: &|| {}, publish: &|lines| { seen(lines); Ok(()) },
        }).unwrap();
        batch.indexed_lines().unwrap().iter().map(|line| (line.state, line.placed)).collect()
    }

    fn batch_of(wants: Vec<Want>) -> (Job, PreparedDisk) {
        let disk = PreparedDisk::default();
        let batch = Job::new(disk.clone());
        batch.start_indexed(wants).unwrap();
        (batch, disk)
    }

    #[test]
    fn s19h_an_album_of_an_artist_lidarr_is_reading_in_is_marked_when_that_is_done() {
        for artist in [2, 0] {
            let upstream = WritesBack::reading(artist, 8);
            let (batch, disk) = batch_of([1, 2, 3].map(prepared_want).into());
            let published = Mutex::new(Vec::new());
            let ends = worked(&upstream, &batch, disk, &|lines| published.lock().unwrap().extend(lines.iter().map(|line| (line.index, line.state))));
            // Said to be done, and it is.
            assert_eq!((ends, upstream.wanted()), (vec![(State::Done, true); 3], vec![10, 20, 30]), "read in: {artist}");
            let published = published.into_inner().unwrap();
            if artist == 2 {
                // The others didn't wait for it.
                assert_eq!(published, [(0, State::Done), (1, State::Asked), (2, State::Done), (1, State::Done)]);
                assert_eq!(upstream.marks(), ["PUT album/monitor [10]", "PUT album/monitor [30]", "PUT album/monitor [20]"]);
            } else {
                assert_eq!(published[..3], [(0, State::Asked), (1, State::Asked), (2, State::Asked)]);
                assert_eq!(upstream.marks().len(), 3);
            }
        }
    }

    #[test]
    fn s19h_with_lidarr_idle_each_artist_costs_one_look_at_its_jobs_and_nothing_else_changes() {
        let upstream = Arc::new(WritesBack::default());
        let (batch, disk) = batch_of([1, 2].map(prepared_want).into());
        assert_eq!(worked(&upstream, &batch, disk, &|_| {}), [(State::Done, true); 2]);
        assert_eq!(upstream.0.lock().unwrap().calls, [
            "GET artist", "GET album?artistId=1", "GET command", "GET artist/1", "PUT album/monitor [10]", "POST command",
            "GET artist", "GET album?artistId=2", "GET command", "GET artist/2", "PUT album/monitor [20]", "POST command",
        ]);
    }

    /// Lidarr's list of artists, read in the same turn right before, says it watches them: it
    /// isn't asked again before the mark. One it doesn't watch is asked, as before.
    #[test]
    fn s19i_an_artist_lidarr_said_it_watches_a_moment_ago_is_not_asked_again() {
        let upstream = Arc::new(WritesBack::default());
        {
            let mut now = upstream.0.lock().unwrap();
            now.watching = true;
            now.unwatched.insert(2);
        }
        let (batch, disk) = batch_of([1, 2].map(prepared_want).into());
        assert_eq!(worked(&upstream, &batch, disk, &|_| {}), [(State::Done, true); 2]);
        assert_eq!(upstream.0.lock().unwrap().calls, [
            "GET artist", "GET album?artistId=1", "GET command", "PUT album/monitor [10]", "POST command",
            "GET artist", "GET album?artistId=2", "GET command", "GET artist/2", "PUT album/monitor [20]", "POST command",
        ]);
    }

    #[test]
    fn s19h_an_album_is_not_marked_while_lidarr_reads_the_artist_in_for_a_single_of_the_same_import() {
        // Also if Lidarr's jobs don't show it yet when the album's turn comes.
        for unseen in [0, 1] {
            let upstream = Arc::new(WritesBack::default());
            upstream.0.lock().unwrap().unseen = unseen;
            let mut single = prepared_want(1);
            single.offer = single.offer.map(|offer| Offer { album: mbid(301), kind: "Single".into(), ..offer });
            let (batch, disk) = batch_of(vec![prepared_want(1), single]);
            assert_eq!(worked(&upstream, &batch, disk, &|_| {}), [(State::Done, true); 2]);
            assert_eq!(upstream.wanted(), [10, 12]);
            assert_eq!(upstream.marks(), ["PUT album/monitor [10,12]"]);
        }
    }

    /// Lidarr was done with the artist, and begins again between settling's look and its mark.
    #[test]
    fn s19h_an_album_put_aside_waits_for_a_second_reading_that_begins_as_it_is_to_be_marked() {
        let upstream = WritesBack::reading(1, 3);
        upstream.0.lock().unwrap().again = true;
        let (batch, disk) = batch_of([1].map(prepared_want).into());
        assert_eq!(worked(&upstream, &batch, disk, &|_| {}), [(State::Done, true)]);
        assert!(!upstream.0.lock().unwrap().again, "it never began again");
        // It gets to the end of what it is doing.
        let lidarr = Lidarr::new(HERE, "key", None, upstream.clone());
        while lidarr.mark_at_risk(1).unwrap() {}
        assert_eq!((upstream.wanted(), upstream.marks().len()), (vec![10], 1));
    }

    /// An album and a single of one artist, whom Lidarr only gets to long after the album's time
    /// is up. The album is marked then, and nothing else of theirs is settled with it.
    #[test]
    fn s19h_the_time_is_up_for_the_mark_and_for_nothing_else_of_the_artist() {
        // Their profile is still to be changed for the single, or has been and Lidarr is at it.
        for changed in [false, true] {
            let upstream = Arc::new(WritesBack::default());
            {
                let mut now = upstream.0.lock().unwrap();
                now.new_releases = "all".into();
                now.queued = 9;
                if changed {
                    (now.profile, now.new_releases) = (true, "none".into());
                    now.reading = Some((1, BTreeSet::new(), 3));
                }
            }
            let mut single = prepared_want(1);
            single.offer = single.offer.map(|offer| Offer { album: mbid(301), kind: "Single".into(), ..offer });
            let (batch, disk) = batch_of(vec![prepared_want(1), single]);
            let seen = Mutex::new(Vec::new());
            let ends = worked(&upstream, &batch, disk, &|lines| {
                seen.lock().unwrap().push(lines.iter().map(|line| line.state).collect::<Vec<_>>());
                batch.aside().values_mut().for_each(|aside| aside.until = Instant::now());
            });
            let now = upstream.0.lock().unwrap();
            assert_eq!(ends, [(State::Done, true); 2], "changed before: {changed}");
            // The album first, with Lidarr still to begin; and it is kept.
            assert!(seen.into_inner().unwrap().contains(&vec![State::Done, State::Asked]), "changed before: {changed}");
            assert_eq!(now.wanted, BTreeSet::from([10, 12]), "a single nobody asked for is wanted, or one that was isn't");
            assert_eq!(now.set_early, [""; 0], "put back before Lidarr has read them in");
            assert_eq!(now.new_releases, if changed { "none" } else { "all" });
            assert_eq!(now.calls.iter().filter(|call| call.starts_with("PUT album/monitor")).collect::<Vec<_>>(), ["PUT album/monitor [10]", "PUT album/monitor [12]"]);
        }
    }

    /// Someone deletes an artist in Lidarr while the import waits for it: that artist's line
    /// has failed, and the others go on.
    #[test]
    fn s19h_an_artist_deleted_from_lidarr_fails_only_their_own_line() {
        let upstream = WritesBack::reading(0, 5);
        let (batch, disk) = batch_of([1, 2, 3].map(prepared_want).into());
        let ends = worked(&upstream, &batch, disk, &|lines| {
            if lines.iter().any(|line| line.index == 2) { upstream.0.lock().unwrap().gone.insert(2); }
        });
        assert_eq!(ends, [(State::Done, true), (State::Failed, false), (State::Done, true)]);
        assert_eq!(upstream.wanted(), [10, 30]);
        let line = &batch.indexed_lines().unwrap()[1];
        assert_eq!(crate::nexus::requests::refusal_for(&line.reason, line.offer.as_ref()), Refusal::SearchAgain);
    }

    /// Five in a row end the import: not five artists among many that go well.
    #[test]
    fn s19h_lines_that_fail_between_others_that_go_well_do_not_end_the_import() {
        let artists: Vec<i64> = (1..=8).chain(10..=13).collect();
        let upstream = Arc::new(RefusesSome { lidarr: WritesBack::reading(0, 13), from: AtomicBool::new(false), seen: AtomicUsize::new(0) });
        let (batch, disk) = batch_of(artists.iter().copied().map(prepared_want).collect());
        let turn = Mutex::new(());
        let result = batch.work_prepared_in_turns(&Lidarr::new(HERE, "key", None, upstream.clone()), &|_| {}, &GroupControl {
            turn: &turn, disk, access: &|| Ok(()), enter: &|| {},
            publish: &|lines| {
                if lines.iter().any(|line| line.index == 11) { upstream.from.store(true, Ordering::SeqCst); }
                Ok(())
            },
        });
        assert_eq!(result, Ok(()));
        assert!(batch.indexed_lines().unwrap().iter().all(|line| line.state == State::Done));
        assert_eq!(upstream.lidarr.wanted(), artists.iter().map(|artist| artist * 10).collect::<Vec<_>>());
    }

    /// Lidarr's jobs can't be read while an import settles with an artist put aside: whether
    /// their mark would last is asked once more before the import gives up on it, and in the
    /// turn, as every other call to Lidarr there is.
    #[test]
    fn s19i_the_last_look_before_settling_gives_up_is_in_the_turn() {
        let turn: &'static Mutex<()> = Box::leak(Box::new(Mutex::new(())));
        let upstream = Arc::new(Unturned { lidarr: WritesBack::reading(1, 50), turn, failing: AtomicBool::new(false), refused: AtomicUsize::new(0), outside: Mutex::new(Vec::new()) });
        let (batch, disk) = batch_of(vec![prepared_want(1)]);
        let result = batch.work_prepared_in_turns(&Lidarr::new(HERE, "key", None, upstream.clone()), &|_| {}, &GroupControl {
            turn, disk, access: &|| Ok(()), enter: &|| {},
            publish: &|lines| {
                if lines.iter().any(|line| line.state == State::Asked) { upstream.failing.store(true, Ordering::SeqCst); }
                Ok(())
            },
        });
        assert!(result.is_err(), "Lidarr's jobs were never read again");
        assert_eq!(upstream.refused.load(Ordering::SeqCst), GIVE_UP + 1, "five looks and the last one");
        assert_eq!(upstream.outside.lock().unwrap().as_slice(), [""; 0], "sent outside the turn");
    }

    /// A Lidarr that notes every call sent while nobody has the turn, and refuses to say what
    /// it is doing from a moment on.
    struct Unturned {
        lidarr: Arc<WritesBack>,
        turn: &'static Mutex<()>,
        failing: AtomicBool,
        refused: AtomicUsize,
        outside: Mutex<Vec<String>>,
    }

    impl crate::http::Http for Unturned {
        fn send(&self, request: &crate::http::Request) -> Result<crate::http::Response, crate::http::Failure> {
            if self.turn.try_lock().is_ok() {
                self.outside.lock().unwrap().push(request.url.to_string());
            }
            if self.failing.load(Ordering::SeqCst) && request.url.ends_with("/command") && matches!(request.method, crate::http::Method::Get) {
                self.refused.fetch_add(1, Ordering::SeqCst);
                return Ok(crate::http::Response::new(500, Vec::new(), || Ok(String::new())));
            }
            self.lidarr.send(request)
        }

        fn pause(&self, wait: Duration) -> Result<(), crate::http::Failure> {
            self.lidarr.pause(wait)
        }
    }

    /// A Lidarr that, once everything has been asked for, refuses every second look at an
    /// artist's albums, six times in all.
    struct RefusesSome {
        lidarr: Arc<WritesBack>,
        from: AtomicBool,
        seen: AtomicUsize,
    }

    impl crate::http::Http for RefusesSome {
        fn send(&self, request: &crate::http::Request) -> Result<crate::http::Response, crate::http::Failure> {
            if self.from.load(Ordering::SeqCst) && request.url.contains("album?artistId=") {
                let seen = self.seen.fetch_add(1, Ordering::SeqCst);
                if seen < 12 && seen.is_multiple_of(2) {
                    return Ok(crate::http::Response::new(500, Vec::new(), || Ok(String::new())));
                }
            }
            self.lidarr.send(request)
        }

        fn pause(&self, wait: Duration) -> Result<(), crate::http::Failure> {
            self.lidarr.pause(wait)
        }
    }

    /// An app that works through a batch by itself does as it did.
    #[test]
    fn s19h_a_batch_the_server_has_not_prepared_puts_nothing_aside() {
        let upstream = WritesBack::reading(1, usize::MAX);
        let batch = Job::new(Nowhere);
        batch.with(|batch| batch.wants = [1, 2].map(prepared_want).into());
        batch.ask_all(&Lidarr::new(HERE, "key", None, upstream.clone()), &|_| {}, None).unwrap();
        assert!(batch.with(|batch| batch.wants.iter().all(|want| want.state == State::Done)));
        assert_eq!(upstream.0.lock().unwrap().calls, [
            "GET artist", "GET album?artistId=1", "GET artist/1", "PUT album/monitor [10]", "POST command",
            "GET album?artistId=2", "GET artist/2", "PUT album/monitor [20]", "POST command",
        ]);
    }

    #[test]
    fn s19h_an_album_by_various_artists_waits_as_well_and_one_lidarr_holds_already_does_not() {
        let upstream = WritesBack::reading(9, 8);
        upstream.0.lock().unwrap().wanted.insert(91);
        upstream.0.lock().unwrap().reading.as_mut().unwrap().1.insert(91);
        let various = |release| Want { offer: Some(Offer { artist_id: VARIOUS.into(), album: mbid(release), ..Offer::default() }), ..prepared_want(9) };
        let (batch, disk) = batch_of(vec![various(109), various(209), prepared_want(1)]);
        let first = Mutex::new(None);
        let ends = worked(&upstream, &batch, disk, &|lines| {
            first.lock().unwrap().get_or_insert(lines.iter().map(|line| line.state).collect::<Vec<_>>());
        });
        assert_eq!(first.into_inner().unwrap().unwrap(), [State::Asked, State::Done]);
        assert_eq!(ends, [(State::Done, true), (State::Done, false), (State::Done, true)]);
        assert_eq!(upstream.wanted(), [10, 90, 91]);
    }

    /// Lidarr is at something without end: it is marked when the time is up, at the old risk, and
    /// is done only if Lidarr still has it at the next look. Marked once more, never twice more.
    #[test]
    fn s19h_after_its_time_an_album_is_marked_all_the_same_and_looked_at_again() {
        for (loses, end, marks) in [(0, State::Done, 1), (1, State::Done, 2), (2, State::Failed, 2), (9, State::Failed, 2)] {
            let upstream = WritesBack::reading(0, usize::MAX);
            upstream.0.lock().unwrap().loses = loses;
            let (batch, disk) = batch_of([1].map(prepared_want).into());
            let ends = worked(&upstream, &batch, disk, &|_| {
                // Its half hour is over as soon as it has been put aside.
                batch.aside().values_mut().for_each(|aside| aside.until = Instant::now());
            });
            assert_eq!((ends[0].0, upstream.marks().len()), (end, marks), "loses {loses}");
            assert_eq!(upstream.wanted().is_empty(), end == State::Failed);
            let line = &batch.indexed_lines().unwrap()[0];
            if end == State::Failed {
                assert_eq!(crate::nexus::requests::refusal_for(&line.reason, line.offer.as_ref()), Refusal::WouldNotKeep);
            }
        }
    }

    #[test]
    fn switched_off_between_groups_stops_with_the_closed_code() {
        use crate::nexus::requests::{BatchLineProgress, BatchLineView, RequestsAccess};

        let upstream = Arc::new(GroupLine::default());
        let lidarr = Lidarr::new(HERE, "key", None, upstream.clone());
        let disk = PreparedDisk::default();
        let batch = Job::new(disk.clone());
        batch.start_indexed([1, 2, 3].into_iter().map(prepared_want).collect()).unwrap();
        let switch = std::cell::Cell::new(RequestsAccess::On);
        let committed = std::cell::Cell::new(false);
        let result = batch.work_prepared_in_turns(&lidarr, &|_| {}, &GroupControl {
            turn: &upstream.turn, disk: disk.clone(), access: &|| switch.get().check(),
            enter: &|| { if committed.get() { switch.set(RequestsAccess::Off) } },
            publish: &|_| { committed.set(true); Ok(()) },
        });
        assert_eq!(result, Err(PreparedError::Refused(Refusal::SwitchedOff)));
        assert_eq!(*upstream.writes.lock().unwrap(), [10]);
        let recovered = Job::new(Nowhere);
        assert!(recovered.load(&disk.0.lock().unwrap()));
        let rows = recovered.indexed_lines().unwrap();
        assert!(rows[0].placed);
        for row in &rows[1..] {
            assert!(matches!(BatchLineView::from_indexed(row).unwrap().progress,
                BatchLineProgress::Failed { reason: Refusal::SwitchedOff, .. }));
            assert!(!row.before_effect);
        }
    }

    #[test]
    fn a_cut_at_a_group_checkpoint_does_not_repeat_the_placement() {
        use crate::nexus::requests::{batch_effect_confirmed, ArtistTarget, LidarrNumber};

        let upstream = Arc::new(GroupLine::default());
        let lidarr = Lidarr::new(HERE, "key", None, upstream.clone());
        let disk = PreparedDisk::default();
        let batch = Job::new(disk.clone());
        batch.start_indexed([1, 2].into_iter().map(prepared_want).collect()).unwrap();
        let result = batch.work_prepared_in_turns(&lidarr, &|_| {}, &GroupControl {
            turn: &upstream.turn, disk: disk.clone(), access: &|| Ok(()), enter: &|| {},
            publish: &|rows| {
                assert!(rows[0].placed);
                // Lidarr has applied the group, but the process cuts before commit.
                Err(Refusal::NotDealtWith)
            },
        });
        assert_eq!(result, Err(PreparedError::Refused(Refusal::NotDealtWith)));
        let recovered = Job::new(disk.clone());
        let bytes = disk.0.lock().unwrap().clone();
        assert!(recovered.load(&bytes));
        let rows = recovered.indexed_lines().unwrap();
        assert_eq!((rows[0].state, rows[0].before_effect, rows[0].placed), (State::Found, true, false));
        let target = ArtistTarget { artist: MusicBrainzId::new(&mbid(1)).unwrap(), id: LidarrNumber::new(1).unwrap() };
        {
            let _turn = upstream.turn.lock().unwrap();
            let current = lidarr.known_artist(target.artist.as_str()).unwrap().map(|(number, _)| number);
            let listed = lidarr.listed(1).unwrap();
            let confirmed = batch_effect_confirmed(rows[0].offer.as_ref().unwrap(), &target, current, &listed, rows[0].placement.as_ref());
            assert_eq!(confirmed, PlacementRecovery::Listed { placed: true });
            recovered.reconcile_indexed(rows[0].slot, confirmed).unwrap();
        }
        recovered.work_prepared_in_turns(&lidarr, &|_| {}, &GroupControl {
            turn: &upstream.turn, disk: disk.clone(), access: &|| Ok(()), enter: &|| {},
            publish: &|rows| { assert_eq!(rows[0].index, 1); Ok(()) },
        }).unwrap();
        let after_commit = Job::new(disk.clone());
        let bytes = disk.0.lock().unwrap().clone();
        assert!(after_commit.load(&bytes));
        after_commit.work_prepared_in_turns(&lidarr, &|_| {}, &GroupControl {
            turn: &upstream.turn, disk, access: &|| Ok(()), enter: &|| panic!("completed groups cannot take a turn"), publish: &|_| Ok(()),
        }).unwrap();
        assert_eq!(*upstream.writes.lock().unwrap(), [10, 20]);
    }

    #[test]
    fn indexed_way_back_preserves_the_exact_artist_after_a_reload() {
        use crate::lidarr::WayBack;

        let disk = PreparedDisk::default();
        let batch = Job::new(disk.clone());
        batch.start_indexed(vec![prepared_want(1)]).unwrap();
        assert_eq!(batch.keep_for_artist(HERE, 7, "all", &mbid(1)), Ok(true));
        assert!(batch.keep_for_artist(HERE, 7, "all", &mbid(2)).is_err());
        let recovered = Job::new(disk.clone());
        let bytes = disk.0.lock().unwrap().clone();
        assert!(recovered.load(&bytes));
        let original = SavedWayBack { artist: 7, artist_id: MusicBrainzId::new(&mbid(1)).unwrap(), address: HERE.into(), before: "all".into() };
        assert_eq!(recovered.saved_way_backs(), Ok(vec![original.clone()]));
        let other = SavedWayBack { artist_id: MusicBrainzId::new(&mbid(2)).unwrap(), ..original.clone() };
        assert_eq!(recovered.clear_saved_way_back(&other), Ok(()));
        assert_eq!(recovered.saved_way_backs(), Ok(vec![original.clone()]));
        assert_eq!(recovered.clear_saved_way_back(&original), Ok(()));
        let readback = Job::new(Nowhere);
        assert!(readback.load(&disk.0.lock().unwrap()));
        assert_eq!(readback.saved_way_backs(), Ok(vec![]));
    }

    #[test]
    fn indexed_jobs_keep_distinct_wants_and_reject_corrupt_saved_slots() {
        let found = |name: &str| Want {
            state: State::Found,
            offer: Some(Offer { album: name.into(), artist_id: "ar1".into(), ..Offer::default() }),
            ..Want::default()
        };
        let job = Job::new(Nowhere);
        job.start_indexed(vec![
            found("al1"), found("al1"), found("al2"),
            Want { state: State::Unknown, ..Want::default() },
            Want { state: State::Failed, ..Want::default() },
        ]).unwrap();
        let rows = job.indexed_lines().unwrap();
        assert_eq!(rows.iter().map(|row| row.slot).collect::<Vec<_>>(), [0, 0, 1, 2, 3]);
        assert_eq!(rows.iter().map(|row| row.state).collect::<Vec<_>>(),
            [State::Found, State::Found, State::Found, State::Unknown, State::Failed]);

        let saved = job.with(|batch| serde_json::to_value(batch).unwrap());
        let recovered = Job::new(Nowhere);
        assert!(recovered.load(&serde_json::to_vec(&saved).unwrap()));
        for bad in [
            serde_json::json!({ "slots": [0, 0, 1, 2, 4], "before_effect": [] }),
            serde_json::json!({ "slots": [0, 0, 0, 2, 3], "before_effect": [] }),
            serde_json::json!({ "slots": [0, 0, 1, 2, 3], "before_effect": [4] }),
        ] {
            let mut corrupted = saved.clone();
            corrupted["indexed"] = bad;
            assert!(!recovered.load(&serde_json::to_vec(&corrupted).unwrap()));
        }
        let mut unproven = saved;
        unproven["wants"][0]["placed"] = serde_json::json!(true);
        assert!(!recovered.load(&serde_json::to_vec(&unproven).unwrap()));
        assert_eq!(recovered.indexed_lines().unwrap(), rows);
    }

    #[test]
    fn joins_a_batch_that_is_under_way() {
        let job = Job::new(Nowhere);
        let want = |artist: &str, album: &str| Want { artist: artist.into(), album: album.into(), songs: vec!["A song".into()], ..Default::default() };
        job.start(HERE, vec![want("Santana", "Supernatural (Remastered)"), want("Lady A", "Need You Now")]);
        assert_eq!((job.summary().total, job.summary().waiting), (2, 2));
        assert!(job.unfinished(HERE));
        // The same album again, and a new one: one more to do, not two.
        job.with(|batch| batch.wants[0].state = State::Unknown);
        job.start(HERE, vec![want("santana", "Supernatural"), want("Coldplay", "Parachutes")]);
        assert_eq!((job.summary().total, job.summary().waiting), (3, 3));
        // Once it's all done, the next lot replaces it.
        job.with(|batch| batch.wants.iter_mut().for_each(|want| want.state = State::Done));
        assert!(!job.unfinished(HERE));
        job.start(HERE, vec![want("Coldplay", "Parachutes")]);
        assert_eq!(job.summary().total, 1);
        job.clear();
        assert_eq!(job.summary().total, 0);
    }

    /// A Lidarr that has one artist with two albums, neither wanted yet, and knows nothing
    /// else. Every request is written down; nothing is waited for.
    struct Scripted {
        asked: Mutex<Vec<String>>,
        waits: Mutex<Vec<Duration>>,
    }

    impl crate::http::Http for Scripted {
        fn send(&self, request: &crate::http::Request) -> Result<crate::http::Response, crate::http::Failure> {
            use crate::http::Method;
            let (method, body) = match request.method {
                Method::Get => ("GET", ""),
                Method::Post(body) => ("POST", body),
                Method::Put(body) => ("PUT", body),
            };
            let path = request.url.trim_start_matches("http://lidarr.test/api/v1/");
            self.asked.lock().unwrap().push(format!("{method} {path} {body}"));
            let albums = r#"[{"id":11,"title":"Glass Orchard","foreignAlbumId":"al1","albumType":"Album","artistId":5,"monitored":false,"artist":{"artistName":"Quillon Vane","foreignArtistId":"ar1"}},
                             {"id":12,"title":"Paper Tides","foreignAlbumId":"al2","albumType":"Album","artistId":5,"monitored":false,"artist":{"artistName":"Quillon Vane","foreignArtistId":"ar1"}}]"#;
            let answer = match (method, path) {
                ("GET", path) if path.starts_with("album/lookup?term=") && path.contains("Quillon") => albums.to_string(),
                ("GET", "artist") => r#"[{"id":5,"artistName":"Quillon Vane","foreignArtistId":"ar1"}]"#.to_string(),
                ("GET", "album?artistId=5") => albums.to_string(),
                ("GET", "artist/5") => r#"{"id":5,"monitored":true}"#.to_string(),
                ("GET", _) => "[]".to_string(),
                _ => "{}".to_string(),
            };
            Ok(crate::http::Response::new(200, Vec::new(), move || Ok(answer)))
        }

        fn pause(&self, wait: Duration) -> Result<(), crate::http::Failure> {
            self.waits.lock().unwrap().push(wait);
            Ok(())
        }
    }

    /// Asks for albums only, and looks them up on as many threads as it's asked for.
    struct Threads;

    impl Desk for Threads {
        fn keep(&self, _: Option<Vec<u8>>, _: bool) {}

        fn keep_checked(&self, _: Vec<u8>) -> bool {
            true
        }

        fn now(&self) -> i64 {
            0
        }

        fn singles(&self) -> bool {
            false
        }

        fn together(&self, count: usize, work: &(dyn Fn() + Sync)) {
            std::thread::scope(|scope| {
                for _ in 0..count {
                    scope.spawn(work);
                }
            });
        }
    }

    /// Works through a batch of three, the first two of which Lidarr has.
    fn work_through(job: Job) -> (Vec<(State, String)>, Vec<String>, Vec<String>) {
        let http = Arc::new(Scripted { asked: Mutex::default(), waits: Mutex::default() });
        let lidarr = Lidarr::new("lidarr.test", "key", None, http.clone());
        let musicbrainz = MusicBrainz::new(http.clone(), crate::listenbrainz::ListenBrainz::new(http.clone()));
        let want = |artist: &str, album: &str| Want { artist: artist.into(), album: album.into(), ..Default::default() };
        job.start(HERE, vec![want("Quillon Vane", "Glass Orchard (Remastered)"), want("Quillon Vane", "Paper Tides"), want("Nobody", "Nothing")]);
        let noted: Arc<Mutex<Vec<String>>> = Arc::default();
        let told = noted.clone();
        assert!(job.begin() && !job.begin());
        job.work_through(&lidarr, &musicbrainz, &move |event| {
            if let Event::Noted(notes) = event {
                told.lock().unwrap().extend(notes.into_iter().map(|note| format!("{} {}", note.title, note.at)));
            }
        });
        assert!(!job.running() && http.waits.lock().unwrap().is_empty());
        let states = job.with(|batch| batch.wants.iter().map(|want| (want.state, want.reason.clone())).collect());
        let mut asked = http.asked.lock().unwrap().clone();
        // Three look-ups at once come back in any order; after them, one at a time.
        asked[..3].sort();
        let noted = noted.lock().unwrap().clone();
        (states, asked, noted)
    }

    #[test]
    fn looks_up_one_at_a_time_or_on_threads_alike() {
        let one = work_through(Job::new(Nowhere));
        let three = work_through(Job::new(Threads));
        assert_eq!(one, three);
        let (states, asked, noted) = one;
        assert_eq!(states, [(State::Done, String::new()), (State::Done, String::new()), (State::Unknown, NOT_KNOWN.to_string())]);
        assert_eq!(
            asked,
            [
                "GET album/lookup?term=Glass%20Orchard%20%28Remastered%29%20Quillon%20Vane ",
                "GET album/lookup?term=Nothing%20Nobody ",
                "GET album/lookup?term=Paper%20Tides%20Quillon%20Vane ",
                "GET artist ",
                "GET album?artistId=5 ",
                "GET artist/5 ",
                r#"PUT album/monitor {"albumIds":[11,12],"monitored":true}"#,
                r#"POST command {"albumIds":[11,12],"name":"AlbumSearch"}"#,
            ]
        );
        assert_eq!(noted, ["Glass Orchard 0", "Paper Tides 0"]);
    }

    /// A Lidarr that keeps one artist on a profile of albums only, and once their profile is
    /// changed is forever reading them in; asked over an app that has been told to stop, so
    /// every wait is cut short.
    struct Stopped(AtomicBool);

    impl crate::http::Http for Stopped {
        fn send(&self, request: &crate::http::Request) -> Result<crate::http::Response, crate::http::Failure> {
            let path = request.url.trim_start_matches("http://lidarr.test/api/v1/").to_string();
            if matches!(request.method, crate::http::Method::Put(_)) && path == "artist/5" {
                self.0.store(true, Ordering::SeqCst);
            }
            let entry = |item: &str, name: &str, allowed: bool| serde_json::json!({ item: { "id": 1, "name": name }, "allowed": allowed });
            let profile = |id: i64, name: &str, singles: bool| {
                serde_json::json!({ "id": id, "name": name,
                    "primaryAlbumTypes": [entry("albumType", "Album", true), entry("albumType", "Single", singles), entry("albumType", "EP", singles)],
                    "secondaryAlbumTypes": [entry("albumType", "Studio", true)],
                    "releaseStatuses": [entry("releaseStatus", "Official", true)] })
            };
            let answer = match path.as_str() {
                path if path.starts_with("album/lookup") => {
                    r#"[{"title":"A Single","foreignAlbumId":"al1","albumType":"Single","artist":{"artistName":"Someone","foreignArtistId":"ar1"}}]"#.to_string()
                }
                "artist" => r#"[{"id":5,"artistName":"Someone","foreignArtistId":"ar1"}]"#.to_string(),
                "album?artistId=5" => r#"[{"id":8,"title":"An Album","foreignAlbumId":"al0","albumType":"Album","monitored":true}]"#.to_string(),
                "metadataprofile" => serde_json::json!([profile(1, "Standard", false), profile(2, "Albums, EPs and singles", true)]).to_string(),
                "artist/5" => r#"{"id":5,"metadataProfileId":1,"monitorNewItems":"all","monitored":true}"#.to_string(),
                "command" if self.0.load(Ordering::SeqCst) => r#"[{"id":1,"name":"RefreshArtist","status":"started","body":{"artistIds":[5]}}]"#.to_string(),
                "command" => "[]".to_string(),
                _ => "{}".to_string(),
            };
            Ok(crate::http::Response::new(200, Vec::new(), move || Ok(answer)))
        }

        fn pause(&self, _: Duration) -> Result<(), crate::http::Failure> {
            Err(crate::http::Failure::Stopped)
        }
    }

    /// Keeps what's written down, and asks for singles too.
    struct Kept(Arc<Mutex<Option<Vec<u8>>>>);

    impl Desk for Kept {
        fn keep(&self, batch: Option<Vec<u8>>, _: bool) {
            *self.0.lock().unwrap() = batch;
        }

        fn keep_checked(&self, batch: Vec<u8>) -> bool {
            self.keep(Some(batch), true);
            true
        }

        fn now(&self) -> i64 {
            0
        }

        fn singles(&self) -> bool {
            true
        }
    }

    /// Writes down what's kept in passing, and can't make sure of anything on the disk.
    struct Unsure(Arc<Mutex<Option<Vec<u8>>>>);

    impl Desk for Unsure {
        fn keep(&self, batch: Option<Vec<u8>>, _: bool) {
            *self.0.lock().unwrap() = batch;
        }

        fn keep_checked(&self, _: Vec<u8>) -> bool {
            false
        }

        fn now(&self) -> i64 {
            0
        }

        fn singles(&self) -> bool {
            true
        }
    }

    #[test]
    fn the_batch_is_where_a_request_by_itself_writes_its_way_back_down() {
        // Asked for by itself (or one release at a time by the batch, when Lidarr can't be
        // told which releases are wanted): the batch's file has the way back before Lidarr is
        // changed, so a kill after the change leaves it there for the next run to put back.
        use crate::lidarr::tests::{KilledAfterChange, Stopping, single};
        let kept = Arc::new(Mutex::new(None));
        let job = Job::new(Kept(kept.clone()));
        let lidarr = Lidarr::new("lidarr.test", "key", None, Arc::new(KilledAfterChange(Stopping { asked: Default::default() })));
        assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| lidarr.request(&single(), &job))).is_err());
        let written: serde_json::Value = serde_json::from_slice(kept.lock().unwrap().as_ref().expect("nothing written down")).unwrap();
        assert_eq!(written["restore"], serde_json::json!([[5, "all", HERE]]));
        // Not killed: put back, and crossed off.
        let kept = Arc::new(Mutex::new(None));
        let job = Job::new(Kept(kept.clone()));
        let lidarr = Lidarr::new("lidarr.test", "key", None, Arc::new(Stopping { asked: Default::default() }));
        let _ = lidarr.request(&single(), &job);
        assert!(job.with(|batch| batch.restore.is_empty()));
    }

    struct HoldWrite {
        entered: mpsc::Sender<()>,
        release: mpsc::Receiver<()>,
    }

    /// Records each write's flush flag and number of wants. The first write can be held.
    struct Held {
        writes: Arc<Mutex<Vec<(bool, usize)>>>,
        first: Mutex<Option<HoldWrite>>,
    }

    impl Desk for Held {
        fn keep(&self, batch: Option<Vec<u8>>, flushed: bool) {
            let first = self.first.lock().unwrap().take();
            if let Some(hold) = first {
                hold.entered.send(()).unwrap();
                let _ = hold.release.recv();
            }
            let wants = batch.and_then(|json| serde_json::from_slice::<serde_json::Value>(&json).ok()).map_or(0, |json| json["wants"].as_array().map_or(0, Vec::len));
            self.writes.lock().unwrap().push((flushed, wants));
        }

        fn keep_checked(&self, batch: Vec<u8>) -> bool {
            self.keep(Some(batch), true);
            true
        }

        fn now(&self) -> i64 {
            0
        }

        fn singles(&self) -> bool {
            true
        }
    }

    #[test]
    fn the_batch_is_written_down_after_it_is_let_go_and_never_older_over_newer() {
        let writes = Arc::new(Mutex::new(Vec::new()));
        let (entered, writing) = mpsc::channel();
        let (release, released) = mpsc::channel();
        let job = Job::new(Held { writes: writes.clone(), first: Mutex::new(Some(HoldWrite { entered, release: released })) });
        let job = &job;
        let want = |at| Want { artist: format!("Someone {at}"), album: format!("Album {at}"), ..Default::default() };
        std::thread::scope(move |scope| {
            scope.spawn(move || job.start(HERE, vec![want(0)]));
            writing.recv_timeout(Duration::from_secs(30)).expect("the first write did not start");
            // Only the thread doing the disk write could have taken these locks so far.
            assert!(job.batch.try_lock().is_ok(), "the window must be able to read during a disk write");
            assert!(job.writing.try_lock().is_err(), "another writer must wait for this write");
            let (added, want_added) = mpsc::channel();
            for at in 1..8 {
                let added = added.clone();
                scope.spawn(move || {
                    job.with(|batch| batch.wants.push(want(at)));
                    added.send(()).unwrap();
                    job.save();
                });
            }
            drop(added);
            for _ in 1..8 {
                want_added.recv_timeout(Duration::from_secs(30)).expect("a want could not be added during the write");
            }
            release.send(()).unwrap();
        });
        let writes = writes.lock().unwrap();
        assert_eq!(writes.len(), 8);
        assert_eq!(writes[0].1, 1);
        assert!(writes.windows(2).all(|pair| pair[0].1 <= pair[1].1), "{writes:?}");
        assert_eq!(writes.last().map(|last| last.1), Some(8));
    }

    #[test]
    fn while_the_batch_holds_a_way_back_every_write_of_it_waits_for_the_disk() {
        let writes = Arc::new(Mutex::new(Vec::new()));
        let job = Job::new(Held { writes: writes.clone(), first: Mutex::new(None) });
        job.start(HERE, vec![Want { artist: "Someone".into(), album: "A Single".into(), ..Default::default() }]);
        assert!(!writes.lock().unwrap().last().unwrap().0, "with no way back, progress is written in passing");
        job.with(|batch| batch.restore.push(Back { artist: 5, before: "all".into(), lidarr: Some(HERE.into()), artist_id: None }));
        std::thread::scope(|scope| {
            scope.spawn(|| job.save());
            scope.spawn(|| job.save());
        });
        assert!(writes.lock().unwrap().iter().rev().take(2).all(|(flushed, _)| *flushed));
    }

    /// A Lidarr with one artist, whose "new releases" setting is kept (and whose profile, so
    /// that every request goes the way of a change, isn't), and a disk the batch is written
    /// to; and a note of every moment the setting was off with no way back on the disk.
    #[derive(Default)]
    struct World {
        setting: String,
        disk: Option<serde_json::Value>,
        broken: Vec<String>,
        /// How long a thread (by name) waits before each kind of step: "read", "off", "keep".
        waits: HashMap<(String, &'static str), u64>,
        /// The first checked write fails.
        first_fails: bool,
    }

    fn wait(world: &Arc<Mutex<World>>, step: &'static str) {
        let name = std::thread::current().name().unwrap_or("").to_string();
        let ms = world.lock().unwrap().waits.get(&(name, step)).copied().unwrap_or(0);
        std::thread::sleep(Duration::from_millis(ms));
    }

    fn kept_on_disk(world: &World) -> bool {
        world.disk.as_ref().is_some_and(|disk| disk["restore"].as_array().is_some_and(|restore| restore.iter().any(|entry| entry[0] == 5)))
    }

    struct Lid(Arc<Mutex<World>>);

    impl crate::http::Http for Lid {
        fn send(&self, request: &crate::http::Request) -> Result<crate::http::Response, crate::http::Failure> {
            use crate::http::Method;
            let (method, body) = match request.method {
                Method::Get => ("GET", ""),
                Method::Post(body) => ("POST", body),
                Method::Put(body) => ("PUT", body),
            };
            let path = request.url.trim_start_matches("http://lidarr.test/api/v1/").to_string();
            let entry = |item: &str, name: &str, allowed: bool| serde_json::json!({ item: { "id": 1, "name": name }, "allowed": allowed });
            let profile = |id: i64, name: &str, singles: bool| {
                serde_json::json!({ "id": id, "name": name,
                    "primaryAlbumTypes": [entry("albumType", "Album", true), entry("albumType", "Single", singles), entry("albumType", "EP", singles)],
                    "secondaryAlbumTypes": [entry("albumType", "Studio", true)],
                    "releaseStatuses": [entry("releaseStatus", "Official", true)] })
            };
            let answer = match (method, path.as_str()) {
                ("GET", "artist") => r#"[{"id":5,"artistName":"Someone","foreignArtistId":"ar1"}]"#.to_string(),
                ("GET", "metadataprofile") => serde_json::json!([profile(1, "Standard", false), profile(2, crate::lidarr::tests::SINGLES, true)]).to_string(),
                ("GET", "artist/5") => {
                    let setting = self.0.lock().unwrap().setting.clone();
                    wait(&self.0, "read");
                    serde_json::json!({ "id": 5, "metadataProfileId": 1, "monitorNewItems": setting, "monitored": true }).to_string()
                }
                ("PUT", "artist/5") => {
                    let off = body.contains(r#""monitorNewItems":"none""#);
                    if off {
                        wait(&self.0, "off");
                    }
                    let mut world = self.0.lock().unwrap();
                    if off && !kept_on_disk(&world) {
                        let who = std::thread::current().name().unwrap_or("").to_string();
                        world.broken.push(format!("{who} turned it off with no way back on the disk"));
                    }
                    world.setting = if off { "none".into() } else { "all".into() };
                    "{}".to_string()
                }
                ("GET", "album?artistId=5") => r#"[{"id":9,"title":"A Single","foreignAlbumId":"al1","albumType":"Single"}]"#.to_string(),
                ("GET", "command") => "[]".to_string(),
                _ => "{}".to_string(),
            };
            Ok(crate::http::Response::new(200, Vec::new(), move || Ok(answer)))
        }

        fn pause(&self, _: Duration) -> Result<(), crate::http::Failure> {
            Err(crate::http::Failure::Stopped)
        }
    }

    struct Disk(Arc<Mutex<World>>);

    impl Desk for Disk {
        fn keep(&self, batch: Option<Vec<u8>>, _: bool) {
            self.0.lock().unwrap().disk = batch.and_then(|json| serde_json::from_slice(&json).ok());
        }

        fn keep_checked(&self, batch: Vec<u8>) -> bool {
            wait(&self.0, "keep");
            let mut world = self.0.lock().unwrap();
            if std::mem::take(&mut world.first_fails) {
                return false;
            }
            world.disk = serde_json::from_slice(&batch).ok();
            true
        }

        fn now(&self) -> i64 {
            0
        }

        fn singles(&self) -> bool {
            true
        }
    }

    /// Two requests for one artist's single, by themselves, on threads of their own: A, and B
    /// a moment after.
    fn two_at_once(world: World) -> Arc<Mutex<World>> {
        let world = Arc::new(Mutex::new(World { setting: "all".into(), ..world }));
        let job = Job::new(Disk(world.clone()));
        let lidarr = Lidarr::new("lidarr.test", "key", None, Arc::new(Lid(world.clone())));
        let single = crate::lidarr::tests::single();
        std::thread::scope(|scope| {
            for (name, after) in [("A", 0), ("B", 30)] {
                let (job, lidarr, single) = (&job, &lidarr, single.clone());
                std::thread::Builder::new()
                    .name(name.into())
                    .spawn_scoped(scope, move || {
                        std::thread::sleep(Duration::from_millis(after));
                        let _ = lidarr.request(&single, job);
                    })
                    .unwrap();
            }
        });
        assert!(job.with(|batch| batch.restore.is_empty()), "{:?}", job.with(|batch| batch.restore.clone()));
        world
    }

    #[test]
    fn nobody_is_told_a_way_back_is_kept_that_isnt_on_the_disk() {
        // A's way back can't be written (and takes a while to fail); B, a moment after, must
        // not take A's entry, not yet on the disk and about to go, for its own.
        let waits = HashMap::from([(("A".to_string(), "keep"), 150)]);
        let world = two_at_once(World { waits, first_fails: true, ..Default::default() });
        let world = world.lock().unwrap();
        assert!(world.broken.is_empty(), "{:?}", world.broken);
        assert_eq!(world.setting, "all");
    }

    #[test]
    fn a_request_crosses_off_only_its_own_way_back_and_none_is_crossed_off_under_another() {
        // Both read "all". A turns it off, puts it back and crosses it off while B, which found
        // A's entry, is still on its way to turning it off: then B's change has no way back.
        let waits = HashMap::from([(("A".to_string(), "off"), 100), (("B".to_string(), "off"), 400)]);
        let world = two_at_once(World { waits, ..Default::default() });
        let world = world.lock().unwrap();
        assert!(world.broken.is_empty(), "{:?}", world.broken);
        assert_eq!(world.setting, "all");
        // A way back the batch had from before a request is the batch's: the request doesn't
        // cross it off.
        let world = Arc::new(Mutex::new(World { setting: "all".into(), ..Default::default() }));
        let job = Job::new(Disk(world.clone()));
        assert!(job.load(br#"{"wants":[],"restore":[[5,"all"]],"stopped":"","proof":null}"#));
        let lidarr = Lidarr::new("lidarr.test", "key", None, Arc::new(Lid(world.clone())));
        std::thread::scope(|scope| {
            scope.spawn(|| lidarr.request(&crate::lidarr::tests::single(), &job));
        });
        assert_eq!(job.with(|batch| batch.restore.clone()), [Back { artist: 5, before: "all".into(), lidarr: None, artist_id: None }]);
    }

    #[test]
    fn a_setting_that_cant_be_written_down_first_is_not_changed_on_lidarr() {
        // The same single as below; but what is to be put back can't be made sure of on the
        // disk before Lidarr is changed: so Lidarr isn't, and the batch says why.
        let kept = Arc::new(Mutex::new(None));
        let job = Job::new(Unsure(kept.clone()));
        let changed = Arc::new(Stopped(AtomicBool::new(false)));
        let http: Arc<dyn crate::http::Http> = changed.clone();
        let lidarr = Lidarr::new("lidarr.test", "key", None, http.clone());
        let musicbrainz = MusicBrainz::new(http.clone(), crate::listenbrainz::ListenBrainz::new(http));
        job.start(HERE, vec![Want { artist: "Someone".into(), album: "A Single".into(), ..Default::default() }]);
        assert!(job.begin());
        job.work_through(&lidarr, &musicbrainz, &|_| {});
        assert!(!changed.0.load(Ordering::SeqCst), "Lidarr was changed with nothing written down to put it back");
        let written: serde_json::Value = serde_json::from_slice(kept.lock().unwrap().as_ref().unwrap()).unwrap();
        assert_eq!(written["restore"], serde_json::json!([]));
        assert_eq!(written["wants"][0]["state"], "Failed");
        assert!(written["wants"][0]["reason"].as_str().unwrap().contains("couldn't be written down"), "{}", written["wants"][0]["reason"]);
    }

    #[test]
    fn a_setting_to_put_back_is_kept_however_the_wait_ends() {
        // A single of an artist whose profile lists albums only: their "new releases" setting
        // is turned off while Lidarr reads their singles in. Every wait for Lidarr is cut
        // short; what's to be put back is written down, to be put back once Lidarr is done.
        let kept = Arc::new(Mutex::new(None));
        let job = Job::new(Kept(kept.clone()));
        let http: Arc<dyn crate::http::Http> = Arc::new(Stopped(AtomicBool::new(false)));
        let lidarr = Lidarr::new("lidarr.test", "key", None, http.clone());
        let musicbrainz = MusicBrainz::new(http.clone(), crate::listenbrainz::ListenBrainz::new(http));
        job.start(HERE, vec![Want { artist: "Someone".into(), album: "A Single".into(), ..Default::default() }]);
        assert!(job.begin());
        job.work_through(&lidarr, &musicbrainz, &|_| {});
        let written: serde_json::Value = serde_json::from_slice(kept.lock().unwrap().as_ref().unwrap()).unwrap();
        assert_eq!(written["restore"], serde_json::json!([[5, "all", HERE]]));
        assert_eq!(written["stopped"], STOPPED);
        assert!(job.unfinished(HERE));
        // Read back, it is taken up; cut short, or empty, it is not, and the app is told so.
        let again = Job::new(Nowhere);
        let written = kept.lock().unwrap().clone().unwrap();
        assert!(!again.load(b"") && !again.load(&written[..written.len() / 2]) && !again.unfinished(HERE));
        assert!(again.load(&written) && again.unfinished(HERE));
    }

    /// A Lidarr whose artist record is written back whole by every PUT, as the real one's is,
    /// and whose answers are held until something else has happened: what decides the order of
    /// two threads, not how long either sleeps.
    struct Answering {
        state: Mutex<Lidarrs>,
        happened: std::sync::Condvar,
    }

    #[derive(Default)]
    struct Lidarrs {
        /// The artist's record. Its `_v` counts the writes, so that one written back over a
        /// later write shows.
        record: serde_json::Value,
        album_wanted: bool,
        happened: HashSet<&'static str>,
        /// Every record written back over one written after it was read.
        stale: Vec<String>,
    }

    impl Answering {
        fn new() -> Self {
            let record = serde_json::json!({ "id": 5, "metadataProfileId": 1, "monitorNewItems": "all", "monitored": false, "_v": 0 });
            Answering { state: Mutex::new(Lidarrs { record, ..Default::default() }), happened: Default::default() }
        }

        fn note(&self, event: &'static str) {
            self.state.lock().unwrap().happened.insert(event);
            self.happened.notify_all();
        }

        /// Held until `event` has happened; or, if it can't (the other thread is waiting for
        /// this one's turn), for a second.
        fn until(&self, event: &'static str) {
            let state = self.state.lock().unwrap();
            let _ = self.happened.wait_timeout_while(state, Duration::from_secs(1), |state| !state.happened.contains(event)).unwrap();
        }
    }

    impl crate::http::Http for Answering {
        fn send(&self, request: &crate::http::Request) -> Result<crate::http::Response, crate::http::Failure> {
            use crate::http::Method;
            let (method, body) = match request.method {
                Method::Get => ("GET", ""),
                Method::Post(body) => ("POST", body),
                Method::Put(body) => ("PUT", body),
            };
            let who = std::thread::current().name().unwrap_or("").to_string();
            let path = request.url.trim_start_matches("http://lidarr.test/api/v1/").to_string();
            let entry = |item: &str, name: &str, allowed: bool| serde_json::json!({ item: { "id": 1, "name": name }, "allowed": allowed });
            let profile = |id: i64, name: &str, singles: bool| {
                serde_json::json!({ "id": id, "name": name,
                    "primaryAlbumTypes": [entry("albumType", "Album", true), entry("albumType", "Single", singles), entry("albumType", "EP", singles)],
                    "secondaryAlbumTypes": [entry("albumType", "Studio", true)],
                    "releaseStatuses": [entry("releaseStatus", "Official", true)] })
            };
            let album = |monitored: bool| serde_json::json!({ "id": 9, "title": "A Single", "foreignAlbumId": "al1", "albumType": "Single", "monitored": monitored });
            let answer = match (method, path.as_str()) {
                // (The same record stands for "Various Artists" too, for the one request that
                // writes theirs.)
                ("GET", "artist") => serde_json::json!([{ "id": 5, "artistName": "Someone", "foreignArtistId": "ar1" }, { "id": 5, "artistName": "Various Artists", "foreignArtistId": crate::offer::VARIOUS }]).to_string(),
                ("GET", "metadataprofile") => serde_json::json!([profile(1, "Standard", false), profile(2, crate::lidarr::tests::SINGLES, true)]).to_string(),
                ("GET", "artist/5") => {
                    // The record as it is when asked for; the answer arrives later, for the batch.
                    let record = self.state.lock().unwrap().record.clone();
                    if who == "batch" {
                        self.note("the batch read the artist");
                        self.until("the single put the setting back");
                    }
                    record.to_string()
                }
                ("PUT", "artist/5") => {
                    let mut record: serde_json::Value = serde_json::from_str(body).unwrap();
                    let (was, now) = {
                        let mut state = self.state.lock().unwrap();
                        let was = state.record["monitorNewItems"].clone();
                        let writes = state.record["_v"].as_i64().unwrap();
                        if record["_v"].as_i64() != Some(writes) {
                            state.stale.push(format!("{who} wrote back a record read before the last write ({record})"));
                        }
                        record["_v"] = (writes + 1).into();
                        state.record = record;
                        (was, state.record["monitorNewItems"].clone())
                    };
                    if who == "single" && now == "none" {
                        self.note("the single turned the setting off");
                    }
                    if who == "single" && was == "none" && now == "all" {
                        self.note("the single put the setting back");
                    }
                    "{}".to_string()
                }
                ("GET", "album?artistId=5") => {
                    // The single, waiting for Lidarr to list the release: held until the batch
                    // has read the artist meanwhile (which, one step at a time, it can't).
                    if who == "single" {
                        self.until("the batch read the artist");
                    }
                    serde_json::json!([album(self.state.lock().unwrap().album_wanted)]).to_string()
                }
                ("PUT", "album/monitor") => {
                    self.state.lock().unwrap().album_wanted = true;
                    "{}".to_string()
                }
                ("GET", "album/9") => album(self.state.lock().unwrap().album_wanted).to_string(),
                ("GET", "command") => "[]".to_string(),
                _ => "{}".to_string(),
            };
            Ok(crate::http::Response::new(200, Vec::new(), move || Ok(answer)))
        }

        fn pause(&self, _: Duration) -> Result<(), crate::http::Failure> {
            Ok(())
        }
    }

    #[test]
    fn a_batch_reads_and_writes_an_artist_only_in_its_turn() {
        // A single asked for by itself turns the artist's "new releases" setting off while
        // Lidarr reads their singles in. Meanwhile the batch wants a release of the same
        // artist, which reads the artist's record and writes it back: read while the setting
        // was off and written after it was put back, it would write the old record over the
        // new (leaving the setting off for good). Both of the batch's ways of wanting (asking,
        // and finishing), keeping track of an artist, and an album by Various Artists.
        type Step = fn(&Job, &Lidarr);
        let steps: [(&str, Step); 4] = [
            ("asking", |job, lidarr| {
                job.ask_known(lidarr, 5, &[crate::lidarr::tests::single()], false, false).unwrap();
            }),
            ("finishing", |job, lidarr| {
                job.with(|batch| {
                    batch.wants.push(Want { state: State::Asked, lidarr_artist: 5, offer: Some(crate::lidarr::tests::single()), ..Default::default() });
                });
                job.finish(lidarr, 5, false, &|_| {}, None).unwrap();
            }),
            ("keeping track of the artist", |job, lidarr| {
                lidarr.add_artist("ar1", "Someone", job).unwrap();
            }),
            ("an album by Various Artists", |job, lidarr| {
                let album = Offer { artist_id: crate::offer::VARIOUS.into(), artist: "Various Artists".into(), kind: "Album".into(), ..crate::lidarr::tests::single() };
                lidarr.request(&album, job).unwrap();
            }),
        ];
        for (what, step) in steps {
            let http = Arc::new(Answering::new());
            let job = Job::new(Kept(Arc::new(Mutex::new(None))));
            let lidarr = Lidarr::new("lidarr.test", "key", None, http.clone());
            std::thread::scope(|scope| {
                let (job, lidarr, http) = (&job, &lidarr, &http);
                std::thread::Builder::new().name("single".into()).spawn_scoped(scope, || lidarr.request(&crate::lidarr::tests::single(), job).unwrap()).unwrap();
                std::thread::Builder::new()
                    .name("batch".into())
                    .spawn_scoped(scope, move || {
                        http.until("the single turned the setting off");
                        step(job, lidarr);
                    })
                    .unwrap();
            });
            let state = http.state.lock().unwrap();
            assert!(state.stale.is_empty(), "{what}: {:?}", state.stale);
            assert_eq!(state.record["monitorNewItems"], "all", "{what}: the artist's setting was left off");
            assert!(job.with(|batch| batch.restore.is_empty()), "{what}");
        }
    }

    /// A Lidarr that has artist 5 with "new releases" off, and writes down every request;
    /// busy reading artist 5 in, if the flag says so.
    struct Recording(Mutex<Vec<String>>, bool);

    impl crate::http::Http for Recording {
        fn send(&self, request: &crate::http::Request) -> Result<crate::http::Response, crate::http::Failure> {
            use crate::http::Method;
            let (method, body) = match request.method {
                Method::Get => ("GET", ""),
                Method::Post(body) => ("POST", body),
                Method::Put(body) => ("PUT", body),
            };
            let path = request.url.split("/api/v1/").nth(1).unwrap_or("").to_string();
            self.0.lock().unwrap().push(format!("{method} {path} {body}"));
            let answer = match (method, path.as_str()) {
                ("GET", "artist/5") => r#"{"id":5,"metadataProfileId":2,"monitorNewItems":"none","monitored":true}"#,
                ("GET", "command") if self.1 => r#"[{"name":"RefreshArtist","status":"started","body":{"artistId":5}}]"#,
                ("GET", "album?artistId=5") | ("GET", "command") => "[]",
                _ => "{}",
            };
            Ok(crate::http::Response::new(200, Vec::new(), move || Ok(answer.to_string())))
        }

        fn pause(&self, _: Duration) -> Result<(), crate::http::Failure> {
            Err(crate::http::Failure::Stopped)
        }
    }

    fn recording(address: &str) -> (Lidarr, Arc<Recording>) {
        recording_busy(address, false)
    }

    fn recording_busy(address: &str, busy: bool) -> (Lidarr, Arc<Recording>) {
        let http = Arc::new(Recording(Mutex::new(Vec::new()), busy));
        (Lidarr::new(address, "key", None, http.clone()), http)
    }

    fn puts(http: &Recording) -> Vec<String> {
        http.0.lock().unwrap().iter().filter(|line| line.starts_with("PUT")).cloned().collect()
    }

    #[test]
    fn a_way_back_is_put_back_only_at_the_lidarr_it_was_written_for() {
        // A single asked for on Lidarr A, cut off after the artist's setting was turned off.
        use crate::lidarr::tests::{KilledAfterChange, Stopping, single};
        let kept = Arc::new(Mutex::new(None));
        let first = Job::new(Kept(kept.clone()));
        let a = Lidarr::new("lidarr.test", "key", None, Arc::new(KilledAfterChange(Stopping { asked: Default::default() })));
        assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| a.request(&single(), &first))).is_err());
        let written = kept.lock().unwrap().clone().unwrap();
        // The next start: Settings now names Lidarr B. Artist 5 there is someone else.
        let elsewhere = "http://lidarr-b.test";
        let kept = Arc::new(Mutex::new(None));
        let job = Job::new(Kept(kept.clone()));
        assert!(job.load(&written));
        assert!(!job.unfinished(elsewhere), "a way back for another Lidarr was taken for work to do here");
        let (b, sent_b) = recording("lidarr-b.test");
        let musicbrainz = MusicBrainz::new(sent_b.clone(), crate::listenbrainz::ListenBrainz::new(sent_b.clone()));
        assert!(job.begin());
        job.work_through(&b, &musicbrainz, &|_| {});
        assert_eq!(job.finish(&b, 5, true, &|_| {}, None), Ok(Finished::Done));
        assert_eq!(puts(&sent_b), Vec::<String>::new(), "A's setting was written to B");
        // Left in the file as it was, for A.
        let now: serde_json::Value = serde_json::from_slice(kept.lock().unwrap().as_ref().unwrap()).unwrap();
        assert_eq!(now["restore"], serde_json::json!([[5, "all", HERE]]));
        // Settings names A again: put back there, and crossed off.
        assert!(job.unfinished(HERE));
        let (a, sent_a) = recording("lidarr.test");
        assert_eq!(job.finish(&a, 5, true, &|_| {}, None), Ok(Finished::Done));
        assert_eq!(puts(&sent_a).len(), 1);
        assert!(puts(&sent_a)[0].contains(r#""monitorNewItems":"all""#), "{:?}", puts(&sent_a));
        assert!(job.with(|batch| batch.restore.is_empty()));
    }

    #[test]
    fn a_way_back_from_0_40_10_is_for_whichever_lidarr_is_set_up_and_is_written_as_it_was() {
        let old = br#"{"wants":[],"restore":[[5,"all"]],"stopped":"","proof":null}"#;
        let job = Job::new(Kept(Arc::new(Mutex::new(None))));
        assert!(job.load(old));
        let written = job.with(|batch| serde_json::to_value(&*batch).unwrap());
        assert_eq!(written["restore"], serde_json::json!([[5, "all"]]));
        let (b, sent_b) = recording("lidarr-b.test");
        assert!(job.unfinished(&b.way_back_address()));
        assert_eq!(job.finish(&b, 5, true, &|_| {}, None), Ok(Finished::Done));
        assert_eq!(puts(&sent_b).len(), 1);
        assert!(job.with(|batch| batch.restore.is_empty()));
    }

    #[test]
    fn an_artist_found_idle_is_looked_at_again_once_finishing_has_the_turn() {
        // Found idle a moment ago; by the time finishing has the turn, Lidarr is reading the
        // artist in again (another step's change). Nothing is wanted or put back yet.
        let job = Job::new(Kept(Arc::new(Mutex::new(None))));
        job.with(|batch| batch.restore.push(Back { artist: 5, before: "all".into(), lidarr: Some(HERE.into()), artist_id: None }));
        let (lidarr, sent) = recording_busy("lidarr.test", true);
        assert_eq!(job.finish(&lidarr, 5, true, &|_| {}, None), Ok(Finished::Busy));
        assert_eq!(puts(&sent), Vec::<String>::new());
        assert_eq!(job.with(|batch| batch.restore.len()), 1);
    }

    #[test]
    fn a_way_back_names_its_lidarr_without_the_name_and_password_in_its_address() {
        // An address saved with a reverse proxy's name and password in it (and an empty port).
        let (before, _) = recording("http://walk:old-secret@lidarr.test:/base/");
        let kept = Arc::new(Mutex::new(None));
        let job = Job::new(Kept(kept.clone()));
        assert_eq!(crate::lidarr::WayBack::keep(&job, &before.way_back_address(), 5, "all"), Ok(true));
        let written = String::from_utf8(kept.lock().unwrap().clone().unwrap()).unwrap();
        assert!(!written.contains("walk") && !written.contains("old-secret"), "{written}");
        assert!(written.contains(r#"[5,"all","http://lidarr.test/base"]"#), "{written}");
        // The password changed since: still that Lidarr's way back, and put back there.
        let (after, sent) = recording("http://walk:new-secret@lidarr.test/base");
        assert!(job.unfinished(&after.way_back_address()));
        assert_eq!(job.finish(&after, 5, true, &|_| {}, None), Ok(Finished::Done));
        assert_eq!(puts(&sent).len(), 1);
        assert!(job.with(|batch| batch.restore.is_empty()));
    }

    #[test]
    fn finishing_is_put_off_for_an_artist_busy_in_the_turn_three_times_and_not_a_fourth() {
        // Found quiet before the turn each time; busy again once finishing has it, four times.
        let job = Job::new(Kept(Arc::new(Mutex::new(None))));
        job.with(|batch| batch.restore.push(Back { artist: 5, before: "all".into(), lidarr: Some(HERE.into()), artist_id: None }));
        let (lidarr, sent) = recording_busy("lidarr.test", true);
        for _ in 0..3 {
            assert_eq!(job.finish(&lidarr, 5, true, &|_| {}, None), Ok(Finished::Busy));
        }
        assert_eq!(puts(&sent), Vec::<String>::new());
        assert_eq!(job.finish(&lidarr, 5, true, &|_| {}, None), Ok(Finished::Done), "finishing was put off for ever");
        assert_eq!(puts(&sent).len(), 1);
        assert!(job.with(|batch| batch.restore.is_empty()));
    }
}
