//! The play queue and transport: what plays next, shuffle and repeat, seeking, play counts
//! and lyrics. All on the UI thread; the audio itself is the engine's business.

use nexus_core::link::{command::SourceList, sound::{SoundTick, SoundTracker}, view::Press as LinkPress};

use std::collections::{HashMap, HashSet, hash_map::DefaultHasher};
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use slint::{ComponentHandle, Model, ModelRc, VecModel};

use nexus_core::levelling::in_album_order;
use nexus_core::nexus::quality::{self, Heard, Quality, words::{self, File}};
use nexus_core::queue::{Lineup, Step as QueueStep, StepOutcome, compare_lists, follow_list};
use nexus_core::queue_keys::{Stands, row_of, stands};

use crate::diagnostics::{self, FaultPlace, FaultShape, SoundOutput};
use crate::audio::engine::{Event, TrackRequest};
use crate::config::{Durable, SavedQueue, Settings, VOLUME_LEVELS};
use crate::controller::{Controller, Route, with};
use crate::jam_guest::aims::{self, Asked, Control};
use crate::journal::{self, Began, Sound, Stopped};
use crate::songcache::Least;
use crate::subsonic::{ApiError, Lyrics, Song};
use crate::ui;

/// Start fetching the following track once this much of the current one remains.
const PRELOAD_SECONDS: f64 = 25.0;
/// Rows shown in the queue panel.
const QUEUE_ROWS: usize = 400;
/// How many of those Now Playing shows.
const UP_NEXT_ROWS: usize = 6;

/// How many paused places a queue keeps for entries put behind requests (`Playback::left`).
const LEFT_KEPT: usize = 8;
use crate::sync::HISTORY_LENGTH;
use crate::ways::{What, Who};
/// What to say when the reconnect tries end and the song waits for the server: left out while
/// paused, because the music will stay paused when the server returns (WIN-PAUSED-NO-RECONNECTING).
fn reconnect_lost_notice(playing: bool, refused: bool) -> Option<&'static str> {
    playing.then(|| {
        crate::offline::unreached(
            false,
            refused,
            "Lost the connection to the server. The music will carry on when it's back.",
        )
    })
}

/// Songs' ids as numbers: enough to see which of a queue is which (`show_queue`).
pub(crate) fn song_numbers<'a>(ids: impl Iterator<Item = &'a str>) -> Vec<u64> {
    ids.map(|id| {
        let mut number = DefaultHasher::new();
        id.hash(&mut number);
        number.finish()
    }).collect()
}

/// File types the built-in decoders handle; anything else is converted by the server.
pub const NATIVE_SUFFIXES: [&str; 12] =
    ["mp3", "flac", "m4a", "aac", "ogg", "oga", "wav", "aiff", "aif", "mka", "caf", "mp4"];

/// What was opened for a track, for the words about its sound.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Form {
    /// The server's file as it is, streamed or kept from an earlier stream.
    AsStored,
    /// The copy downloaded to this PC: the ending of its name, and its bytes.
    Saved { suffix: String, bytes: u64 },
    /// An MP3 the server makes of it, for the limit on streaming.
    Limited,
    /// The same, as this app can't decode the file.
    Undecodable,
}

/// A download a song plays from.
struct SavedCopy {
    path: PathBuf,
    suffix: String,
    bytes: u64,
    /// The song it was downloaded as, if that is another album's.
    stands_in: Option<Box<Song>>,
}

/// The sound of the current track, or of the next.
#[derive(Debug, Clone)]
pub(crate) struct Sounding {
    token: u64,
    form: Form,
    /// What the engine found in it, and the size of its file if that is on this PC.
    heard: Option<(Heard, Option<u64>)>,
}

impl Sounding {
    /// Whether the file that plays is, as far as its ending and its size say, the very one the
    /// server has. A copy on this PC may be an MP3 made of an MP3, or from before the server's
    /// was replaced.
    fn is_the_servers(&self, song: &Song) -> bool {
        let same = |bytes: u64| bytes == 0 || song.size == 0 || bytes == song.size;
        match &self.form {
            Form::AsStored => self.size().is_none_or(same),
            Form::Saved { suffix, .. } => suffix.eq_ignore_ascii_case(&song.suffix) && self.size().is_none_or(same),
            Form::Limited | Form::Undecodable => false,
        }
    }

    /// Of a file on this PC, its size.
    fn size(&self) -> Option<u64> {
        let saved = if let Form::Saved { bytes, .. } = &self.form { Some(*bytes) } else { None };
        self.heard.and_then(|(_, size)| size).or(saved).filter(|bytes| *bytes > 0)
    }

    fn heard(&self) -> Option<&Heard> {
        self.heard.as_ref().map(|(heard, _)| heard)
    }
}

pub struct Playback {
    pub queue: Vec<Song>,
    /// Indices into `queue`, in the order they play.
    pub order: Vec<usize>,
    /// Position of the current track within `order`.
    pub cursor: usize,
    /// Changes with queue edits and moves between entries, even between copies of one song.
    pub(crate) queue_revision: u64,
    revision_entry: Option<(usize, usize)>,
    /// The queue number and entry last painted in the local seek rail.
    seek_entry: Option<(u64, usize)>,
    pub context: String,
    /// The page the queue was started from (its route key), and for each entry of `queue`
    /// its position in that page's song list. Used to mark the row that's playing: the
    /// same song in another list, or a second copy in this one, is a different row.
    pub source: String,
    pub(crate) link_source: Option<SourceList>,
    pub origins: Vec<Option<usize>>,
    /// The ids of every song in that page's list, as last seen: how changes to it are noticed.
    pub source_list: Vec<String>,
    /// The list was last seen with no songs at all (every one taken off). An empty
    /// `source_list` then still says how the list stood, and the queue follows it when songs
    /// come back to it (an Undo, say); otherwise an empty one means the list isn't known
    /// (C102). Not saved: an Undo doesn't outlive the run either.
    pub(crate) source_list_emptied: bool,
    /// Where the song that plays stood on its list once it left it while playing, for that
    /// play only (the `turn` it was noted at); nothing stored (C102 fix round 1, `follow_list`).
    /// The same entry starting again (Repeat one) is the same song in the same place: it keeps
    /// it (`same_entry_again`, fix round 2).
    pub(crate) lost_place: Option<(u64, nexus_core::queue::LostPlace)>,
    pub shuffle: bool,
    pub repeat: u8,
    pub playing: bool,
    pub volume: f32,
    pub muted: bool,
    pub position: f64,
    /// Rises each time an entry becomes the one the queue is on, the same one again included.
    pub(crate) turn: u64,
    /// The newest number given to an entry of the queue (`Song::entry`). Numbers only rise, and
    /// none is given twice, whatever queue it was in (J6).
    entries: u64,
    /// The turn at which each entry of this queue was last the one the queue was on: an entry
    /// that has been on since a menu was opened on it is not that menu's to act on any more.
    began: HashMap<u64, u64>,
    token_counter: u64,
    /// Engine token of the current track; 0 when the engine has nothing loaded.
    pub(crate) current_token: u64,
    next_token: u64,
    /// Of the current track and of the next.
    pub(crate) sounding: Vec<Sounding>,
    next_cursor: usize,
    /// Where to start when the current track is first loaded (a restored session).
    resume_at: f64,
    /// The entries that were paused when requests were put on before them, and the places they
    /// were paused at: when the queue comes to one again it carries on from there, not from its
    /// start (J5 fault 6, J6 H1). By number, so another copy of the song starts at its start.
    /// The newest few only. Not saved: after a restart the queue starts from its saved place.
    left: Vec<(u64, f64)>,
    listened: f64,
    last_tick: f64,
    scrobbled: bool,
    /// Track position when the queue was last written to disk.
    saved_at: f64,
    /// Songs whose original files the decoders rejected.
    needs_transcode: HashSet<String>,
    failures: u32,
    /// Songs passed over in a row since one was last heard because the server no longer has them.
    gone: usize,
    /// How many times in a row the current song's stream has been asked for again after the
    /// connection failed, and whether it's now waiting for the server to come back.
    reconnects: u32,
    waiting_for_server: bool,
    /// Whether the current unheard track came by itself or by Next (not pressed directly, not
    /// handed over from another device, not paused), so it may be passed over if the server is
    /// found gone before it starts sounding (WIN-PASS-OVER-WHEN-JUST-GONE).
    passable_offline: bool,
    /// The current song's last try ended because its connection went silent, and the load
    /// about to be asked for is its retry: told to the engine as `TrackRequest::after_silence`
    /// (PD1f). Set only by `retry_current`; taken by the next load, whatever it is.
    retry_after_silence: bool,
    /// The current song's last try that failed on the connection ended because it went silent.
    ended_silent: bool,
    /// Whether the load last asked for was a retry after silence (what the engine was told).
    #[cfg(test)]
    asked_after_silence: bool,
    /// The music login's gate the current song was asked for on (`Client::identity`): a stream
    /// that stops on another one than the login in use now is asked for again at once under
    /// the current one (W7c item 4, C82).
    opened_with: u64,
    /// Where the song had got to when last looked at, and for how many looks in a row (four
    /// a second) it hasn't moved although it's meant to be playing.
    seen_at: Option<f64>,
    stuck_ticks: u32,
    link_sound: SoundTracker,
    /// Similar songs are being fetched to continue after the queue.
    /// Songs whose kept copy was thrown away because it wouldn't play.
    dropped_kept: HashSet<String>,
    /// Songs whose downloaded copy wouldn't play this session: they're streamed instead.
    bad_downloads: HashSet<String>,
    pub(crate) autoplay_loading: bool,
    /// The song they're being found for. An answer for any other is out of date.
    autoplay_seed: String,
    /// The queue ran out while those songs were still on their way: start them on arrival.
    autoplay_resume: bool,
    /// The track that last triggered an early autoplay lookup, so each track asks only once.
    autoplay_asked: u64,
    /// Song IDs that entered this queue through autoplay.
    journal_autoplay: HashSet<String>,
    journal_from: Option<journal::PlayedFrom>,
    journal_generation: u64,
}

/// A queue entry as a menu was opened on it: its number (`Song::entry`), in which queue, and
/// the turn the queue was at then.
#[derive(Clone)]
pub(crate) struct OpenedOn {
    entry: u64,
    queue: u64,
    turn: u64,
}

impl Playback {
    /// Whether the queue knows how the list it was started from stood, and so can follow it.
    pub(crate) fn knows_its_list(&self) -> bool {
        !self.source_list.is_empty() || self.source_list_emptied
    }

    pub fn new(settings: &Settings) -> Playback {
        Playback {
            queue: Vec::new(),
            order: Vec::new(),
            cursor: 0,
            queue_revision: 0,
            revision_entry: None,
            seek_entry: None,
            context: String::new(),
            source: String::new(),
            link_source: None,
            origins: Vec::new(),
            source_list: Vec::new(),
            source_list_emptied: false,
            lost_place: None,
            shuffle: settings.shuffle,
            repeat: settings.repeat.min(2),
            playing: false,
            volume: settings.volume.clamp(0.0, 1.0),
            muted: settings.muted,
            position: 0.0,
            turn: 0,
            entries: 0,
            began: HashMap::new(),
            token_counter: 0,
            current_token: 0,
            next_token: 0,
            sounding: Vec::new(),
            next_cursor: 0,
            resume_at: 0.0,
            left: Vec::new(),
            listened: 0.0,
            last_tick: 0.0,
            scrobbled: false,
            saved_at: 0.0,
            needs_transcode: HashSet::new(),
            failures: 0,
            gone: 0,
            reconnects: 0,
            waiting_for_server: false,
            passable_offline: false,
            retry_after_silence: false,
            ended_silent: false,
            #[cfg(test)]
            asked_after_silence: false,
            opened_with: 0,
            seen_at: None,
            stuck_ticks: 0,
            link_sound: SoundTracker::default(),
            dropped_kept: HashSet::new(),
            bad_downloads: HashSet::new(),
            autoplay_loading: false,
            autoplay_seed: String::new(),
            autoplay_resume: false,
            autoplay_asked: 0,
            journal_autoplay: HashSet::new(),
            journal_from: None,
            journal_generation: journal::generation(),
        }
    }

    fn journal_next(&self) -> Began {
        if self.current().is_some_and(|song| !song.queued && self.journal_autoplay.contains(&song.id)) {
            Began::AddedByItself
        } else {
            Began::NextInQueue
        }
    }

    /// The engine has the current song, or is getting it.
    pub(crate) fn is_loaded(&self) -> bool {
        self.current_token != 0
    }

    /// The queue ran out, and songs to go on with are on their way.
    pub(crate) fn waits_for_more(&self) -> bool {
        self.autoplay_resume
    }

    pub fn current(&self) -> Option<&Song> {
        self.order.get(self.cursor).and_then(|&i| self.queue.get(i))
    }

    fn undo_too_late(&self, previous_cursor: usize, decoding: u64) -> bool {
        self.cursor != previous_cursor || (self.next_token != 0 && decoding == self.next_token)
    }

    /// Where the current track sits in the list of the page it was played from.
    pub fn current_origin(&self) -> Option<usize> {
        self.order.get(self.cursor).and_then(|&i| self.origins.get(i).copied().flatten())
    }

    /// The entry that plays is about to start again (Repeat one, say): where it stood on its
    /// list goes with it into the turn about to begin (C102 fix round 2).
    fn same_entry_again(&mut self) {
        if let Some((noted, _)) = &mut self.lost_place
            && *noted == self.turn
        {
            *noted += 1;
        }
    }

    /// The engine has been told which track to run into next.
    #[cfg(test)]
    pub(crate) fn armed(&self) -> bool {
        self.next_token != 0
    }

    /// The place the entry the queue is on was left at, if it is the one paused before
    /// requests: it is taken, and the entry carries on from there once.
    fn take_left(&mut self) -> Option<f64> {
        let entry = self.current()?.entry;
        let at = self.left.iter().position(|&(left, _)| left == entry)?;
        Some(self.left.remove(at).1)
    }

    /// The places left in entries of the queue, by where each entry is in it.
    fn left_in_place(&self) -> Vec<(usize, f64)> {
        self.left.iter().filter_map(|&(left, at)| self.queue.iter().position(|song| song.entry == left).map(|index| (index, at))).collect()
    }

    /// The places of `left_in_place` again, for the entries' numbers now.
    fn left_again(&mut self, left: Vec<(usize, f64)>) {
        self.left = left.into_iter().filter_map(|(index, at)| self.queue.get(index).map(|song| (song.entry, at))).collect();
    }

    /// Whether the entry the queue comes to after this one carries on from a place in it: it is
    /// started when it is come to, not run into from the end of this one.
    fn follows_left(&self, cursor: usize) -> bool {
        self.order.get(cursor).and_then(|&index| self.queue.get(index)).is_some_and(|song| self.left.iter().any(|&(left, _)| left == song.entry))
    }

    /// The track that follows when the current one ends by itself.
    fn following(&self) -> Option<usize> {
        if self.order.is_empty() {
            None
        } else if self.repeat == 2 {
            Some(self.cursor)
        } else if self.cursor + 1 < self.order.len() {
            Some(self.cursor + 1)
        } else if self.repeat == 1 {
            Some(0)
        } else {
            None
        }
    }

    /// This is asked for, under this token. Of others only the current and the next still count.
    pub(crate) fn opening(&mut self, token: u64, form: Form) {
        let (current, next) = (self.current_token, self.next_token);
        self.sounding.retain(|of| of.token != token && (of.token == current || of.token == next));
        self.sounding.push(Sounding { token, form, heard: None });
    }

    /// Downloads have other ids now: what is known of them goes along. (The queue keeps its own.)
    pub(crate) fn downloads_have_new_ids(&mut self, ids: &nexus_core::renamed::NewIds) {
        self.bad_downloads = self.bad_downloads.iter().map(|id| ids.now(id).to_owned()).collect();
    }

    /// Whether what was opened for the current song is a download.
    fn opened_a_download(&self) -> bool {
        self.sounding.iter().any(|of| of.token == self.current_token && matches!(of.form, Form::Saved { .. }))
    }

    fn new_token(&mut self) -> u64 {
        self.token_counter += 1;
        self.token_counter
    }

    /// Puts the current track first and shuffles the rest behind it.
    fn shuffle_order(&mut self) {
        let Some(&current) = self.order.get(self.cursor) else { return };
        let mut rest: Vec<usize> = (0..self.queue.len()).filter(|&i| i != current).collect();
        fastrand::shuffle(&mut rest);
        self.order = std::iter::once(current).chain(rest).collect();
        self.cursor = 0;
    }

    /// How many of the entries straight after the current one were queued by hand: the
    /// length of "Next in queue".
    pub fn queued_ahead(&self) -> usize {
        self.order.iter().skip(self.cursor + 1).take_while(|&&entry| self.queue.get(entry).is_some_and(|song| song.queued)).count()
    }

    /// Rearranges the order with `rearrange`, then puts what was queued by hand back where
    /// it was: straight after the current track, in the order it was queued.
    fn rearrange_keeping_queued(&mut self, rearrange: impl FnOnce(&mut Self)) {
        let ahead: Vec<usize> = self.order.iter().skip(self.cursor + 1).take(self.queued_ahead()).copied().collect();
        rearrange(self);
        let Some(&current) = self.order.get(self.cursor) else { return };
        if ahead.is_empty() {
            return;
        }
        self.order.retain(|entry| !ahead.contains(entry));
        self.cursor = self.order.iter().position(|&entry| entry == current).unwrap_or(0);
        for (place, entry) in ahead.into_iter().enumerate() {
            self.order.insert(self.cursor + 1 + place, entry);
        }
    }

    /// The entry `offset` places after the current track, as a menu is opened on it, in the
    /// queue numbered `queue` (`Controller::queue_number`).
    pub(crate) fn opened_on(&mut self, offset: usize, queue: u64) -> Option<OpenedOn> {
        self.stamp();
        let index = *self.order.get(self.cursor + 1 + offset)?;
        Some(OpenedOn { entry: self.queue.get(index)?.entry, queue, turn: self.turn })
    }

    /// Where an entry a menu was opened on is now, as a place after the current track. The menu
    /// follows its entry wherever it has been moved, whatever else came or went (J6); `None` if
    /// it is not ahead any more, if it has been on since the menu was opened (it came back
    /// ahead after it played: Back, or Shuffle), or if the whole queue was replaced.
    pub(crate) fn place_now(&self, opened: &OpenedOn, queue: u64) -> Option<usize> {
        if opened.queue != queue || self.began.get(&opened.entry).is_some_and(|&turn| turn > opened.turn) {
            return None;
        }
        self.place_of(opened.entry)
    }

    /// Where the entry with this number is, as a place after the current track: `None` if it is
    /// not ahead (or, which cannot happen, is there twice).
    pub(crate) fn place_of(&self, entry: u64) -> Option<usize> {
        if entry == 0 {
            return None;
        }
        let mut found = self.order.iter().enumerate().skip(self.cursor + 1)
            .filter(|&(_, &index)| self.queue.get(index).is_some_and(|song| song.entry == entry));
        match (found.next(), found.next()) {
            (Some((at, _)), None) => Some(at - self.cursor - 1),
            _ => None,
        }
    }

    /// Gives every entry of the queue that has none a number of its own, and a second copy
    /// carrying another's number (a song taken from the queue itself) a new one: by these the
    /// queue's menus, its keys and a Jam's guests know each entry wherever it goes (J6).
    pub(crate) fn stamp(&mut self) {
        let mut seen = HashSet::with_capacity(self.queue.len());
        for song in &mut self.queue {
            if song.entry == 0 || !seen.insert(song.entry) {
                self.entries += 1;
                song.entry = self.entries;
                seen.insert(song.entry);
            }
        }
    }

    /// The newest entry number given: every entry numbered at or below it has been in the
    /// queue by now.
    pub(crate) fn newest(&self) -> u64 {
        self.entries
    }

    /// The queue is on an entry (perhaps the same one again): a new turn, and that entry is
    /// noted as on in it.
    pub(crate) fn turned(&mut self) {
        self.turn += 1;
        self.stamp();
        if let Some(entry) = self.current().map(|song| song.entry) {
            self.began.insert(entry, self.turn);
        }
    }

    /// A whole queue is in the place of what was: every entry in it is a new one.
    fn numbered_anew(&mut self) {
        self.began.clear();
        self.left.clear();
        self.queue.iter_mut().for_each(|song| song.entry = 0);
        self.turned();
    }

    /// Entries brought back (an Undo) are new ones: none of them carries a number an entry had
    /// before, which a guest's Clear may have been meant for. `kept`: the numbers in the queue
    /// just before, which stay as they were.
    fn renumber_returning(&mut self, kept: &HashSet<u64>) {
        self.queue.iter_mut().filter(|song| !kept.contains(&song.entry)).for_each(|song| song.entry = 0);
        self.stamp();
    }

    /// A guest's Clear: takes out every entry ahead numbered at most `upto`, and those in
    /// `also`, wherever they are; what came after is kept. Says how many went.
    pub(crate) fn clear_upto(&mut self, upto: u64, also: &[u64]) -> usize {
        let mut gone = 0;
        let mut at = self.cursor + 1;
        while at < self.order.len() {
            let entry = self.queue.get(self.order[at]).map_or(0, |song| song.entry);
            if entry != 0 && (entry <= upto || also.contains(&entry)) {
                self.drop_at(at);
                gone += 1;
            } else {
                at += 1;
            }
        }
        gone
    }

    /// Takes the entry at this place in the playing order out of the queue.
    pub(crate) fn drop_at(&mut self, at: usize) {
        if at >= self.order.len() {
            return;
        }
        let removed = self.order.remove(at);
        self.queue.remove(removed);
        if removed < self.origins.len() {
            self.origins.remove(removed);
        }
        for index in self.order.iter_mut() {
            if *index > removed {
                *index -= 1;
            }
        }
        if at < self.cursor {
            self.cursor -= 1;
        }
    }

    /// Queues songs by hand: at the top of "Next in queue" with `play_next`, otherwise at
    /// the bottom of it.
    pub(crate) fn queue_up(&mut self, songs: Vec<Song>, play_next: bool) {
        let mut at = self.cursor + 1 + if play_next { 0 } else { self.queued_ahead() };
        for mut song in songs {
            // (A new entry, whichever it was a copy of.)
            (song.queued, song.entry) = (true, 0);
            self.queue.push(song);
            self.order.insert(at, self.queue.len() - 1);
            at += 1;
        }
        self.origins.resize(self.queue.len(), None);
    }

    /// Whether moving the entry `from` places after the current track to `to` places after
    /// it, as `queued` says, would change anything: there is such an entry and such a
    /// place, and it is not where and what it is already.
    pub(crate) fn moves_ahead(&self, from: usize, to: usize, queued: bool) -> bool {
        let base = self.cursor + 1;
        let (at, to) = (base + from, base + to);
        at < self.order.len() && to < self.order.len() && (at != to || self.order.get(at).and_then(|&entry| self.queue.get(entry)).is_some_and(|song| song.queued != queued))
    }

    /// Moves the entry `from` places after the current track to `to` places after it, into
    /// "Next in queue" or out of it as `queued` says.
    fn move_ahead(&mut self, from: usize, to: usize, queued: bool) {
        let base = self.cursor + 1;
        let (from, to) = (base + from, base + to);
        if from >= self.order.len() || to >= self.order.len() {
            return;
        }
        let entry = self.order.remove(from);
        self.order.insert(to, entry);
        if let Some(song) = self.queue.get_mut(entry) {
            song.queued = queued;
        }
    }

    /// A queue in the place of another, with what guests of a Jam here asked for and have not
    /// heard straight behind what it begins with. No other entry of it is one of theirs.
    fn carry_requests(&mut self) {
        let carry = self.current().and_then(crate::jam::carry);
        self.queue.iter_mut().for_each(|song| song.request = 0);
        let Some(carry) = carry else { return };
        if let Some(&first) = self.order.get(self.cursor) {
            self.queue[first].request = carry.first;
            self.queue_up(carry.songs, false);
        }
    }

    /// Puts `song` on in front of the queue, with the requests that wait behind it: what the
    /// queue stood on comes after them, and the rest of it after that. They go in at that place
    /// in the list too, so that shuffling and not shuffling finds the rest still to come.
    fn put_on_before(&mut self, song: Song) {
        let carry = crate::jam::carry(&song).unwrap_or_default();
        // (One that has its place in the queue already is moved, not asked for twice.)
        let mut at = self.cursor;
        while let Some(&entry) = self.order.get(at) {
            let mark = self.queue[entry].request;
            if mark != 0 && (mark == carry.first || carry.songs.iter().any(|song| song.request == mark)) {
                self.drop_at(at);
            } else {
                at += 1;
            }
        }
        let place = self.order.get(self.cursor).copied().unwrap_or(self.queue.len());
        self.stamp();
        if let Some(entry) = self.queue.get(place).filter(|_| self.position > 0.0).map(|stood_on| stood_on.entry) {
            self.left.retain(|&(left, _)| left != entry);
            if self.left.len() == LEFT_KEPT {
                self.left.remove(0);
            }
            self.left.push((entry, self.position));
        }
        let first = Song { request: carry.first, queued: false, ..song };
        let songs: Vec<Song> = std::iter::once(first).chain(carry.songs.into_iter().map(|song| Song { queued: true, ..song })).collect();
        let many = songs.len();
        if let Some(stood_on) = self.queue.get_mut(place) {
            stood_on.queued = false;
        }
        self.origins.resize(self.queue.len(), None);
        self.queue.splice(place..place, songs);
        self.origins.splice(place..place, std::iter::repeat_n(None, many));
        self.order.iter_mut().filter(|entry| **entry >= place).for_each(|entry| *entry += many);
        self.order.splice(self.cursor..self.cursor, place..place + many);
    }

    fn lineup(&self) -> Lineup {
        Lineup {
            songs: self.queue.clone(),
            origins: self.origins.clone(),
            order: self.order.clone(),
            cursor: self.cursor,
        }
    }

    /// Restores just the queue structure. The current track and its transport are live.
    fn restore_lineup(&mut self, before: Lineup) {
        self.queue = before.songs;
        self.origins = before.origins;
        self.order = before.order;
    }

    /// Empties part of what's to come: with `queued`, the songs queued by hand; otherwise
    /// the rest of the list behind them.
    fn clear_ahead(&mut self, queued: bool) {
        let ahead = self.queued_ahead();
        if queued {
            for _ in 0..ahead {
                self.drop_at(self.cursor + 1);
            }
        } else {
            while self.order.len() > self.cursor + 1 + ahead {
                self.drop_at(self.order.len() - 1);
            }
        }
    }

    /// Makes the entry `offset` places after the current track the current one. Songs
    /// queued by hand that it jumps over aren't lost: they stay next, after it. Returns
    /// whether there was such an entry.
    fn jump_ahead(&mut self, offset: usize) -> bool {
        let at = self.cursor + 1 + offset;
        if at >= self.order.len() {
            return false;
        }
        let ahead = self.queued_ahead();
        if offset < ahead {
            // One of the queued songs: it comes to the front of them.
            let entry = self.order.remove(at);
            self.cursor += 1;
            self.order.insert(self.cursor, entry);
        } else {
            let waiting: Vec<usize> = self.order.drain(self.cursor + 1..self.cursor + 1 + ahead).collect();
            self.cursor = at - ahead;
            for (place, entry) in waiting.into_iter().enumerate() {
                self.order.insert(self.cursor + 1 + place, entry);
            }
        }
        true
    }
}

/// Where songs about to be played came from: the page's route key, each song's position in
/// that page's list, and the ids of the whole list.
pub struct PlayFrom {
    pub key: String,
    pub rows: Vec<usize>,
    pub list: Vec<String>,
}

/// What the lyrics page says in large letters when the server has none for the song, and what when
/// all that is known is that none are kept here: nobody could ask it.
const NO_LYRICS: &str = "No lyrics for this song";
const NO_LYRICS_HERE: &str = "No lyrics kept on this PC";

/// Below `NO_LYRICS_HERE`, why the server wasn't asked: offline, or it gave no answer while the app
/// counts as online.
const LYRICS_OFFLINE: &str = "Your server can't be asked about this song while you're offline.";
const LYRICS_UNASKED: &str = "Your server couldn't be asked about this song just now.";

/// How long after an ask without an answer an open lyrics page asks by itself, each time twice as
/// long as the time before; and how many times, in about eight minutes, before it leaves it.
const LYRICS_AGAIN_MS: u64 = 15_000;
const LYRICS_AGAIN_MOST: u32 = 5;

#[derive(Default)]
pub struct LyricsState {
    song_id: String,
    /// The server could not be asked about it: the next look asks.
    unasked: bool,
    /// When the open page asks by itself (the lists' clock), and how often it has.
    again_ms: Option<u64>,
    again: u32,
    /// Start time of each line, for timed lyrics.
    times: Vec<f64>,
    active: i32,
}

/// Shared between the window thread and the one-thread lyrics prefetch pool so a newer queue
/// (or Offline mode) stops an older prefetch before its next song, and an in-flight song is
/// never asked a second time while unasked songs stay eligible for later.
#[derive(Default)]
pub(crate) struct LyricsAhead {
    pub(crate) latest: u64,
    pub(crate) turn: u64,
    pub(crate) in_flight: Option<String>,
    pub(crate) done: Vec<String>,
    pub(crate) rest_until: Option<Instant>,
}

/// A song was pressed that can't play: there is no server, and it isn't here.
pub(crate) const NOT_WHILE_OFFLINE: &str = "That isn't downloaded, so it can't play while you're offline";

impl Controller {
    // ---- starting playback ---------------------------------------------------------------------

    /// Replaces the queue and starts playing from `start`. With no song but the list itself
    /// `asked` for, a shuffled one may open with any of them.
    pub fn play_songs(self: &Rc<Self>, songs: Vec<Song>, start: usize, context: &str, asked: Asked) {
        self.play_songs_from_origin(songs, start, context, asked, None);
    }

    pub(crate) fn play_songs_from_origin(
        self: &Rc<Self>, songs: Vec<Song>, start: usize, context: &str, asked: Asked,
        from: Option<journal::PlayedFrom>,
    ) {
        // Where these songs came from, if the caller said (see `play_from`).
        let (source, origins, source_list) = match self.play_from.take() {
            Some(from) if from.rows.len() == songs.len() => {
                (from.key, from.rows.into_iter().map(Some).collect::<Vec<_>>(), from.list)
            }
            // The list is known, but not which of its rows each song is.
            Some(from) => (from.key, vec![None; songs.len()], Vec::new()),
            None => (String::new(), vec![None; songs.len()], Vec::new()),
        };
        // What stands for a song that isn't in the library is passed over; chosen itself, it says so.
        // So is a row that only names a song: on "Your stats", one that was heard and isn't in this
        // PC's copy of the library (a flow's own song never is).
        let nothing = |song: &Song| song.id.is_empty() || crate::ids::not_in_library(song);
        let (songs, origins, start) = if songs.iter().any(nothing) {
            if asked == Asked::Song && songs.get(start).is_some_and(nothing) {
                return self.toast(crate::ids::NOT_IN_LIBRARY);
            }
            let before = songs.iter().take(start).filter(|song| !nothing(song)).count();
            let (kept, kept_origins): (Vec<_>, Vec<_>) = songs.into_iter().zip(origins).filter(|(song, _)| !nothing(song)).unzip();
            if kept.is_empty() {
                return self.toast(crate::ids::NOT_IN_LIBRARY);
            }
            (kept, kept_origins, before)
        } else {
            (songs, origins, start)
        };
        if self.in_a_jam() {
            let (all, context, from) = (songs.clone(), context.to_owned(), from.clone());
            let played_from = (!source.is_empty()).then(|| PlayFrom { key: source.clone(), rows: origins.iter().flatten().copied().collect(), list: source_list.clone() });
            if self.guest_plays(&songs, start, asked, move |ctl| {
                ctl.play_from.replace(played_from);
                ctl.play_songs_from_origin(all, start, &context, asked, from);
            }) {
                return;
            }
        }
        let any_start = asked == Asked::List;
        let selected = if any_start && self.link_controls_remote() && self.ui.global::<ui::Player>().get_shuffle() && !songs.is_empty() {
            fastrand::usize(..songs.len())
        } else {
            start
        };
        let page = SourceList::from_route_key(&source);
        let elsewhere = if any_start {
            self.link_play_list(&songs, selected, context, page)
        } else {
            self.link_play(&songs, selected, context, page)
        };
        if elsewhere {
            return;
        }
        // The song that was pressed can't play: no other starts in its place, and what is here stays.
        if asked == Asked::Song && songs.get(start).is_some_and(|song| self.cant_play_offline(song)) {
            return self.not_while_offline();
        }
        // Offline, only what's downloaded can play: skip the rest.
        let (songs, origins, start) = if self.is_offline() {
            let mut kept = Vec::new();
            let mut kept_origins = Vec::new();
            let mut kept_start = 0;
            for (index, (song, origin)) in songs.into_iter().zip(origins).enumerate() {
                if self.plays_offline(&song) {
                    if index == start {
                        kept_start = kept.len();
                    }
                    kept.push(song);
                    kept_origins.push(origin);
                }
            }
            (kept, kept_origins, kept_start)
        } else {
            (songs, origins, start)
        };
        if songs.is_empty() {
            if self.is_offline() {
                self.not_while_offline();
            }
            return;
        }
        let _way = self.way_in(Who::Here, What::Playing);
        journal::stop(Stopped::AnotherChoice);
        journal::beginning(self.journal_choice());
        // Each list remembers whether it plays shuffled. Songs that aren't from a list (a
        // search result, say) leave shuffle as it is.
        let listed = (!source.is_empty()).then(|| self.list_prefs(&source).shuffle);
        {
            let mut pb = self.playback.borrow_mut();
            let shuffle = listed.unwrap_or(pb.shuffle);
            pb.shuffle = shuffle;
            self.settings.borrow_mut().shuffle = shuffle;
            pb.order = (0..songs.len()).collect();
            pb.cursor =
                if shuffle && any_start { fastrand::usize(..songs.len()) } else { start.min(songs.len() - 1) };
            pb.queue = songs;
            pb.origins = origins;
            pb.source = source;
            pb.source_list = source_list;
            pb.source_list_emptied = false;
            pb.journal_autoplay.clear();
            pb.journal_from = from;
            pb.journal_generation = journal::generation();
            pb.context = context.to_string();
            // A new queue: nothing in it was queued by hand.
            for song in pb.queue.iter_mut() {
                song.queued = false;
            }
            if pb.shuffle {
                pb.shuffle_order();
            }
            pb.carry_requests();
            pb.playing = true;
            (pb.failures, pb.gone) = (0, 0);
            pb.autoplay_resume = false;
        }
        self.whole_queue();
        // (A new queue starting: in passing.)
        self.save_settings_in_passing();
        self.start_current(0.0);
        self.sync_transport();
        self.sync_page_shuffle();
    }

    pub(crate) fn not_while_offline(&self) {
        diagnostics::fault(FaultPlace::Playback, FaultShape::Unavailable);
        self.toast(NOT_WHILE_OFFLINE);
    }

    /// "Play first request": the song plays now, the other requests after it, and then what was
    /// paused here, from where it was. With no server too, where the song is on this PC; one that
    /// isn't is refused as any song pressed is, and what is paused stays as it is.
    pub(crate) fn play_before_what_is_paused(self: &Rc<Self>, song: Song) {
        if self.playback.borrow().current().is_none() || self.cant_play_offline(&song) {
            return self.play_songs(vec![song], 0, "", Asked::Song);
        }
        if self.guest_takes(Control::Song(aims::Song { title: &song.title, artist: song.artist_label() }))
            || self.link_play(std::slice::from_ref(&song), 0, "", None)
        {
            return;
        }
        let _way = self.way_in(Who::Here, What::Playing);
        journal::stop(Stopped::AnotherChoice);
        journal::beginning(self.journal_choice());
        let left = {
            let mut pb = self.playback.borrow_mut();
            pb.put_on_before(song);
            pb.playing = true;
            (pb.failures, pb.gone) = (0, 0);
            pb.autoplay_resume = false;
            pb.left_in_place()
        };
        self.whole_queue();
        // (Numbered anew as a whole queue: the places left go with their entries.)
        self.playback.borrow_mut().left_again(left);
        self.start_current(0.0);
        self.sync_transport();
    }

    fn journal_choice(&self) -> Began {
        match self.ways.whose() {
            Some(Who::Elsewhere) => Began::AnotherDevice,
            Some(Who::Guest) => Began::Jam,
            Some(Who::Nobody) => Began::NextInQueue,
            _ => Began::PressedHere,
        }
    }

    /// Loads the track at the cursor into the engine.
    fn start_current(self: &Rc<Self>, at: f64) {
        let at = if at == 0.0 { self.playback.borrow_mut().take_left().unwrap_or(at) } else { at };
        self.load_current(at, true, false);
    }

    /// As `start_current`, for a track reached by itself or by Next: if the server is found gone
    /// before it starts sounding, playback may pass over it to a later song on this PC. A song
    /// resuming from its saved middle (`take_left`) is not unheard, so it waits at its place.
    fn start_current_passable(self: &Rc<Self>, at: f64) {
        let at = if at == 0.0 { self.playback.borrow_mut().take_left().unwrap_or(at) } else { at };
        self.load_current(at, true, at == 0.0);
    }

    fn load_current(self: &Rc<Self>, at: f64, new_entry: bool, passable: bool) {
        let Some(client) = self.client() else { return };
        let (request, playing) = {
            let mut pb = self.playback.borrow_mut();
            let Some(song) = pb.current().cloned() else { return };
            let token = pb.new_token();
            pb.current_token = token;
            if new_entry {
                pb.turned();
                pb.link_sound.start(token);
                pb.passable_offline = passable && pb.playing;
                pb.reconnects = 0;
            } else {
                pb.link_sound.reload(token);
            }
            pb.next_token = 0;
            pb.position = at;
            pb.resume_at = 0.0;
            pb.listened = 0.0;
            pb.last_tick = at;
            pb.scrobbled = false;
            pb.waiting_for_server = false;
            pb.opened_with = client.identity();
            let after_silence = std::mem::take(&mut pb.retry_after_silence);
            #[cfg(test)]
            {
                pb.asked_after_silence = after_silence;
            }
            let request = TrackRequest { after_silence, ..self.request_for(&mut pb, &song, token, at) };
            (request, pb.playing)
        };
        self.retry_timer.stop();
        if playing { self.silence_samples(); }
        self.engine.load(client, request);
        self.engine.set_playing(playing);
        let player = self.ui.global::<ui::Player>();
        player.set_buffering(true);
        player.set_reconnecting(false);
        self.track_changed();
    }

    /// Loads the track at the cursor again, at `at`: after a seek the engine can't do in
    /// place, a changed setting, or a retry. It's the same listen carrying on, so what has
    /// been heard still counts and the song isn't reported as played a second time.
    fn restart_current(self: &Rc<Self>, at: f64) {
        let (listened, scrobbled) = {
            let pb = self.playback.borrow();
            (pb.listened, pb.scrobbled)
        };
        self.load_current(at, false, false);
        let mut pb = self.playback.borrow_mut();
        pb.listened = listened;
        pb.scrobbled = scrobbled;
    }

    /// A song downloaded or queued before it had the loudness figures the library has of it now:
    /// as the library has it. The set with more figures is used, whole (the contract, 2.4).
    pub(crate) fn tagged_since(&self, song: &Song) -> Option<Song> {
        let figures = |song: &Song| song.replay_gain.as_ref().map_or(0, |tags| [tags.track_gain, tags.album_gain].iter().flatten().count());
        let own = figures(song);
        if own == 2 {
            return None;
        }
        crate::search::current()?.song(&song.id).filter(|now| now.id == song.id && figures(now) > own).cloned()
    }

    fn request_for(&self, pb: &mut Playback, song: &Song, token: u64, at: f64) -> TrackRequest {
        let form = self.form(pb, song);
        pb.opening(token, form);
        let client = self.client().expect("signed in");
        let settings = self.settings.borrow();
        let suffix = song.suffix.to_lowercase();
        let native = NATIVE_SUFFIXES.contains(&suffix.as_str()) && !pb.needs_transcode.contains(&song.id);
        let cap = settings.max_bitrate();
        let album_run = pb.order.iter().position(|&i| pb.queue.get(i).is_some_and(|s| s.id == song.id)).is_some_and(|at| {
            let neighbour = |at: Option<usize>| at.and_then(|at| pb.order.get(at)).and_then(|&i| pb.queue.get(i));
            in_album_order(song, neighbour(at.checked_sub(1)), neighbour(Some(at + 1)), pb.shuffle)
        });
        let saved = self.saved_copy(pb, song);
        // Another album's file has a length and levelling of its own.
        let sounds = saved.as_ref().and_then(|saved| saved.stands_in.as_deref()).unwrap_or(song);
        let gain = level_gain(&settings, self.tagged_since(sounds).as_ref().unwrap_or(sounds), album_run);
        let duration_secs = sounds.duration as f64;
        if let Some(SavedCopy { path, suffix, .. }) = saved {
            journal::source(token, Sound::Download, token == pb.current_token);
            // A downloaded copy plays from disk, whatever the streaming quality is set to.
            return TrackRequest {
                token,
                local: Some(path),
                keep: None,
                url: String::new().into(),
                ranged: true,
                suffix,
                gain,
                start_secs: at,
                base_secs: 0.0,
                duration_secs,
                continues: false,
                after_silence: false,
            };
        }
        // A copy kept from an earlier play, or fetched ahead, plays from disk too.
        let (bitrate, kept_as) = stream_form(native, cap, song);
        let kept = (settings.cache_limit_mb > 0).then(|| self.song_cache.file(&song.id, bitrate, &kept_as));
        if let Some(path) = kept.as_ref().filter(|path| crate::songcache::ready(path)) {
            journal::source(token, Sound::KeptCopy, token == pb.current_token);
            crate::songcache::touch(path);
            return TrackRequest {
                token,
                local: Some(path.clone()),
                keep: None,
                url: String::new().into(),
                ranged: true,
                suffix: kept_as,
                gain,
                start_secs: at,
                base_secs: 0.0,
                duration_secs,
                continues: false,
                after_silence: false,
            };
        }
        journal::source(token, Sound::Streamed, token == pb.current_token);
        if bitrate == 0 {
            TrackRequest {
                token,
                local: None,
                // The server says how long the file is, so nothing shorter is kept.
                keep: kept.map(|path| (path, Least::default())),
                url: client.stream_url(&song.id, 0, 0).into(),
                ranged: true,
                suffix,
                gain,
                start_secs: at,
                base_secs: 0.0,
                duration_secs,
                continues: false,
                after_silence: false,
            }
        } else {
            // The server skips ahead for us; the stream then starts at `offset`.
            let offset = at.floor().max(0.0);
            TrackRequest {
                token,
                local: None,
                // Only a conversion that starts at the beginning is the whole song.
                keep: kept.filter(|_| offset == 0.0).map(|path| (path, least(song, bitrate))),
                url: client.stream_url(&song.id, bitrate, offset as u32).into(),
                ranged: false,
                suffix: "mp3".into(),
                gain,
                start_secs: 0.0,
                base_secs: offset,
                duration_secs,
                continues: false,
                after_silence: false,
            }
        }
    }

    /// Where a song would be kept, in the form it would be streamed in right now, and the
    /// bit rate to ask the server for (0 for the file as it is).
    fn kept_file(&self, pb: &Playback, song: &Song) -> (PathBuf, u32) {
        let suffix = song.suffix.to_lowercase();
        let native = NATIVE_SUFFIXES.contains(&suffix.as_str()) && !pb.needs_transcode.contains(&song.id);
        let (bitrate, kept_as) = stream_form(native, self.settings.borrow().max_bitrate(), song);
        (self.song_cache.file(&song.id, bitrate, &kept_as), bitrate)
    }

    /// The download `song` plays from as things are now: its own; or, with no server and no
    /// copy of its own kept either, that of the same recording on another album.
    fn saved_copy(&self, pb: &Playback, song: &Song) -> Option<SavedCopy> {
        let copy = |offline: bool| {
            let downloads = self.downloads.borrow();
            let id = downloads.plays_for(&song.id, offline).filter(|id| !pb.bad_downloads.contains(*id))?;
            let (path, entry) = (downloads.path_of(id)?, downloads.entry(id)?);
            Some(SavedCopy {
                suffix: path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default(),
                bytes: entry.bytes,
                stands_in: (id != song.id).then(|| Box::new(entry.song.clone())),
                path,
            })
        };
        copy(false).or_else(|| {
            let other = if self.is_offline() { copy(true) } else { None }?;
            let kept = self.settings.borrow().cache_limit_mb > 0 && crate::songcache::ready(&self.kept_file(pb, song).0);
            (!kept).then_some(other)
        })
    }

    /// Whether a song can play without the server: it's downloaded, here or on another album,
    /// or a copy has been kept.
    pub fn plays_offline(&self, song: &Song) -> bool {
        if self.downloads.borrow().plays_for(&song.id, true).is_some() {
            return true;
        }
        let settings = self.settings.borrow();
        if settings.cache_limit_mb == 0 || song.id.is_empty() {
            return false;
        }
        let cap = settings.max_bitrate();
        [true, false].into_iter().any(|native| {
            let (bitrate, kept_as) = stream_form(native, cap, song);
            self.song_cache.holds(&self.song_cache.file(&song.id, bitrate, &kept_as))
        })
    }

    /// There is no server to play it from, and it isn't here.
    pub(crate) fn cant_play_offline(&self, song: &Song) -> bool {
        self.is_offline() && !self.plays_offline(song)
    }

    /// Where the queue goes next under `kind`, passing over songs that cannot play while
    /// offline (WIN-OFFLINE-QUEUE).
    fn step_in_queue(&self, pb: &Playback, kind: QueueStep) -> StepOutcome {
        nexus_core::queue::step(pb.order.len(), pb.cursor, pb.repeat, self.is_offline(), kind, |at| {
            pb.order
                .get(at)
                .and_then(|&index| pb.queue.get(index))
                .is_some_and(|song| self.plays_offline(song))
        })
    }

    /// No remaining song in the direction of travel can play without the server:
    /// in Offline mode, pause with the offline sentence; when the server is only out of reach
    /// and playback was running, park on `target` waiting for the server to come back.
    fn blocked_offline(self: &Rc<Self>, target: usize, stop_current: bool) {
        let manual = self.settings.borrow().offline;
        if manual {
            let was_playing = {
                let mut pb = self.playback.borrow_mut();
                let was_playing = std::mem::replace(&mut pb.playing, false);
                pb.waiting_for_server = false;
                pb.passable_offline = false;
                if stop_current {
                    pb.current_token = 0;
                    pb.next_token = 0;
                    pb.position = 0.0;
                    pb.resume_at = 0.0;
                }
                was_playing
            };
            if was_playing && !stop_current {
                journal::pause(true);
            }
            self.retry_timer.stop();
            self.engine.set_playing(false);
            if stop_current {
                self.engine.stop();
            }
            let player = self.ui.global::<ui::Player>();
            player.set_buffering(false);
            player.set_reconnecting(false);
            if stop_current {
                self.track_changed();
            } else {
                self.sync_transport();
                self.save_queue();
            }
            self.not_while_offline();
            return;
        }
        let playing = self.playback.borrow().playing;
        if !playing {
            self.not_while_offline();
            return;
        }
        {
            let mut pb = self.playback.borrow_mut();
            if target == pb.cursor {
                pb.same_entry_again();
            }
            pb.cursor = target;
            let token = pb.new_token();
            pb.current_token = token;
            pb.turned();
            pb.link_sound.start(token);
            pb.next_token = 0;
            pb.position = 0.0;
            pb.resume_at = 0.0;
            pb.listened = 0.0;
            pb.last_tick = 0.0;
            pb.scrobbled = false;
            pb.reconnects = 0;
            pb.waiting_for_server = true;
            pb.passable_offline = false;
        }
        self.retry_timer.stop();
        self.engine.set_playing(false);
        self.engine.stop();
        let player = self.ui.global::<ui::Player>();
        player.set_buffering(false);
        player.set_reconnecting(false);
        self.track_changed();
        self.toast(self.unreached("Lost the connection to the server. The music will carry on when it's back."));
    }

    /// When the server is known to be away and the current unheard song came by itself or by Next
    /// (not pressed directly, not handed over from another device, not paused), move on to the
    /// next song on this PC — or, if nothing further on is here, stop reconnecting and pause (in
    /// Offline mode) or wait right here for the server (WIN-PASS-OVER-WHEN-JUST-GONE).
    fn try_pass_over_offline(self: &Rc<Self>, token: u64) -> bool {
        if !self.is_offline() {
            return false;
        }
        let check = {
            let pb = self.playback.borrow();
            if pb.current_token != token || !pb.passable_offline || !pb.playing {
                return false;
            }
            if pb.current().is_some_and(|song| self.plays_offline(song)) {
                return false;
            }
            (pb.cursor, self.step_in_queue(&pb, QueueStep::Auto))
        };
        let (cur, step) = check;
        let _way = self.way_in(Who::Nobody, What::Playing);
        match step {
            StepOutcome::Play(cursor) if cursor != cur => {
                {
                    let mut pb = self.playback.borrow_mut();
                    if pb.current_token != token {
                        return false;
                    }
                    pb.cursor = cursor;
                    pb.reconnects = 0;
                }
                self.start_current_passable(0.0);
                true
            }
            _ => {
                self.blocked_offline(cur, true);
                true
            }
        }
    }

    /// Has the next few songs fetched ahead of time, so the music carries on if the
    /// connection drops, and makes room among the kept songs when they outgrow their limit.
    /// Called every few seconds while something is playing.
    pub fn keep_ahead(self: &Rc<Self>) {
        self.fetch_lyrics_ahead();
        let (ahead, limit) = {
            let settings = self.settings.borrow();
            (settings.cache_ahead as usize, settings.cache_limit_mb as u64 * 1024 * 1024)
        };
        let Some(client) = self.client().filter(|_| limit > 0 && !self.is_offline()) else {
            self.fetch_ahead.want(Vec::new());
            if self.is_offline() {
                self.redraw_queue_unavailable();
            }
            return;
        };
        let mut wanted = Vec::new();
        let mut in_use = HashSet::new();
        // What may be a download that is about to get this id is not fetched for that.
        let mut left = Vec::new();
        {
            let pb = self.playback.borrow();
            let downloads = self.downloads.borrow();
            let upcoming = pb.order.iter().skip(pb.cursor).take(ahead + 1).filter_map(|&i| pb.queue.get(i));
            for (place, song) in upcoming.enumerate() {
                if song.id.is_empty() || downloads.has(&song.id) {
                    continue;
                }
                let (path, bitrate) = self.kept_file(&pb, song);
                in_use.insert(path.clone());
                // The one playing is already streaming, and is kept when it has all arrived.
                if place > 0 && !crate::songcache::ready(&path) {
                    if downloads.may_be_one(song) {
                        left.push(song.id.clone());
                        continue;
                    }
                    let least = if bitrate == 0 { Least::default() } else { least(song, bitrate) };
                    wanted.push(crate::songcache::Wanted { client: client.clone(), url: client.stream_url(&song.id, bitrate, 0), path, least });
                }
            }
        }
        self.fetch_ahead.want(wanted);
        let look = self.downloads.borrow_mut().leave_for_library(left);
        if look { self.load_library(); }
        // Now and then, make room. Off the main thread: it reads the whole folder.
        let rounds = self.keep_rounds.get() + 1;
        self.keep_rounds.set(rounds);
        if rounds % 8 == 1 {
            let cache = self.song_cache.clone();
            self.api_pool.spawn(move || cache.trim(limit, &in_use));
        }
    }

    /// Tells the engine which track to run into next, so the handover is gapless.
    pub(crate) fn arm_next(self: &Rc<Self>) {
        let Some(client) = self.client() else { return };
        let StepOutcome::Play(cursor) = ({
            let pb = self.playback.borrow();
            self.step_in_queue(&pb, QueueStep::Auto)
        }) else {
            return;
        };
        let request = {
            let mut pb = self.playback.borrow_mut();
            if pb.follows_left(cursor) {
                return;
            }
            let Some(song) = pb.order.get(cursor).and_then(|&i| pb.queue.get(i)).cloned() else {
                return;
            };
            let token = pb.new_token();
            pb.next_token = token;
            pb.next_cursor = cursor;
            // The next track of the album that's playing runs on as the album has it.
            let continues = pb.current().is_some_and(|now| {
                !now.album_id.is_empty()
                    && now.album_id == song.album_id
                    && now.disc_number == song.disc_number
                    && now.track > 0
                    && song.track == now.track + 1
            });
            let mut request = self.request_for(&mut pb, &song, token, 0.0);
            request.continues = continues;
            request
        };
        self.engine.set_next(Some((client, request)));
    }

    /// Call after anything that changes what should play next.
    pub(crate) fn next_changed(self: &Rc<Self>) {
        self.discard_queue_undo();
        self.what_follows_changed();
    }

    /// A guest's change to what comes next, which leaves an offered "Undo" of the person's own
    /// standing: the queue that would bring back has the change made to it too.
    pub(crate) fn guest_changes_next(self: &Rc<Self>, change: impl Fn(&mut Playback)) {
        {
            let mut pb = self.playback.borrow_mut();
            change(&mut pb);
            self.in_queue_undo(|before| {
                let now = pb.lineup();
                pb.restore_lineup(before.clone());
                change(&mut pb);
                *before = pb.lineup();
                pb.restore_lineup(now);
            });
        }
        self.what_follows_changed();
    }

    fn what_follows_changed(self: &Rc<Self>) {
        let (armed, next_token, position) = {
            let mut pb = self.playback.borrow_mut();
            pb.queue_revision += 1;
            // Editing what follows can renumber the current entry without replacing it.
            if let Some((queue, _)) = pb.seek_entry.filter(|(queue, _)| *queue == self.queue_number.get()) {
                pb.seek_entry = pb.order.get(pb.cursor).map(|&index| (queue, index));
            }
            (pb.next_token != 0, pb.next_token, pb.position)
        };
        if armed {
            if self.engine.decoding_token() == next_token {
                // The engine already ran on into the old next track; start this one over.
                self.restart_current(position);
            } else {
                self.playback.borrow_mut().next_token = 0;
                self.engine.set_next(None);
            }
        }
        self.sync_queue();
        self.jam_player();
        // Keeps an edited queue across a restart, and tells other devices about it.
        self.save_queue();
    }

    // ---- transport -----------------------------------------------------------------------------

    pub fn toggle_play(self: &Rc<Self>) {
        if !self.link_press(LinkPress::Toggle) {
            self.toggle_play_here();
        }
    }

    /// Play or pause on this PC's own player, whatever else this PC is steering. Each of the
    /// `_here` functions is the whole of what its press does on this PC: the press itself
    /// first asks whether it is meant for somewhere else (a jam this PC has joined, a device
    /// it is steering), and a command from another of the person's devices (see `link`)
    /// comes straight here, so that it is carried out exactly as the press would be and
    /// never goes on to anywhere else.
    pub fn toggle_play_here(self: &Rc<Self>) {
        self.toggle_play_here_from(None);
    }

    fn toggle_play_here_from(self: &Rc<Self>, began: Option<Began>) {
        // (With nothing in the player the press changes nothing, and takes no place.)
        if self.playback.borrow().current().is_none() {
            return;
        }
        let _way = self.way_in(Who::Here, What::Playing);
        let (loaded, resume_at) = {
            let mut pb = self.playback.borrow_mut();
            if pb.current().is_none() {
                return;
            }
            pb.playing = !pb.playing;
            let playing = pb.playing;
            let parked = playing.then(|| self.engine.sounding()).flatten()
                .filter(|(token, _)| *token == pb.current_token).map(|(_, seconds)| seconds);
            pb.link_sound.play_press(playing, parked);
            journal::pause(!pb.playing);
            if pb.playing && pb.current_token == 0 {
                journal::beginning(began.unwrap_or_else(|| self.journal_choice()));
            }
            (pb.current_token != 0, pb.resume_at)
        };
        if loaded {
            let playing = self.playback.borrow().playing;
            if playing { self.silence_samples(); }
            self.engine.set_playing(playing);
            self.sync_transport();
        } else {
            self.start_current(resume_at);
        }
        if !self.playback.borrow().playing {
            self.save_queue();
        }
    }

    /// Likes or unlikes the song that's playing. Used by the taskbar's like button.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn toggle_current_star(self: &Rc<Self>) {
        if self.guest_takes(Control::NotInAJam) {
            return;
        }
        let song = if self.link_steering() { self.link_song(-1) } else { self.playback.borrow().current().cloned() };
        if let Some(song) = song {
            self.toggle_song_star(&song);
        }
    }

    /// Used by the media keys and the sleep timer.
    pub fn set_playing(self: &Rc<Self>, playing: bool) {
        if !self.link_press(LinkPress::Play(playing)) {
            self.set_playing_here(playing);
        }
    }

    pub fn set_playing_here(self: &Rc<Self>, playing: bool) {
        if self.playback.borrow().playing != playing {
            self.toggle_play_here();
        } else if !playing {
            self.playback.borrow_mut().link_sound.play_press(false, None);
            // Paused already, for a preview: it is to stay so, and that is to stop too.
            self.silence_samples();
        }
    }

    pub fn next_track(self: &Rc<Self>) {
        if !self.link_press(LinkPress::Next) {
            self.next_track_here();
        }
    }

    pub fn next_track_here(self: &Rc<Self>) {
        // (With nothing to go to the press changes nothing, and takes no place.)
        if self.playback.borrow().order.is_empty() {
            return;
        }
        let _way = self.way_in(Who::Here, What::Playing);
        let step = {
            let pb = self.playback.borrow();
            if pb.order.is_empty() {
                return;
            }
            self.step_in_queue(&pb, QueueStep::Next)
        };
        match step {
            StepOutcome::Play(cursor) => {
                {
                    let mut pb = self.playback.borrow_mut();
                    journal::stop(Stopped::Next);
                    journal::beginning(self.journal_choice());
                    if cursor == pb.cursor {
                        pb.same_entry_again();
                    }
                    pb.cursor = cursor;
                }
                self.start_current_passable(0.0);
            }
            StepOutcome::WrapPaused(cursor) => {
                {
                    let mut pb = self.playback.borrow_mut();
                    journal::stop(Stopped::Next);
                    journal::beginning(self.journal_choice());
                    pb.cursor = cursor;
                    pb.playing = false;
                }
                self.start_current(0.0);
            }
            StepOutcome::Blocked(target) => {
                if self.playback.borrow().playing && !self.settings.borrow().offline {
                    journal::stop(Stopped::Next);
                    journal::beginning(self.journal_choice());
                }
                self.blocked_offline(target, false);
            }
            StepOutcome::End => {}
        }
    }

    /// Whether Next, pressed now, would change nothing here but say why (`next_track_here`).
    pub(crate) fn next_is_refused(&self) -> bool {
        let pb = self.playback.borrow();
        self.step_in_queue(&pb, QueueStep::Next).is_refused(pb.playing)
    }

    pub fn previous_track(self: &Rc<Self>) {
        if !self.link_press(LinkPress::Previous) {
            self.previous_track_here();
        }
    }

    pub fn previous_track_here(self: &Rc<Self>) {
        let step = {
            let pb = self.playback.borrow();
            if pb.order.is_empty() {
                return;
            }
            // Like a CD player: a few seconds in, "previous" restarts the track. That is a
            // seek, and takes a seek's way in: where there is nothing to go back to it changes nothing, and so takes no
            // place in the order of choices and claims nothing.
            if pb.position > 3.0 || pb.cursor == 0 {
                drop(pb);
                return self.seek_here(0.0);
            }
            self.step_in_queue(&pb, QueueStep::Previous)
        };
        let StepOutcome::Play(cursor) = step else {
            // Nothing behind can play: as at the first song, this one from its start.
            return self.seek_here(0.0);
        };
        let _way = self.way_in(Who::Here, What::Playing);
        {
            let mut pb = self.playback.borrow_mut();
            journal::stop(Stopped::Previous);
            journal::beginning(self.journal_choice());
            pb.cursor = cursor;
        }
        self.start_current(0.0);
    }

    pub fn seek(self: &Rc<Self>, seconds: f64) {
        if !self.link_press(LinkPress::Seek(seconds)) {
            self.seek_here(seconds);
        }
    }

    pub fn seek_here(self: &Rc<Self>, seconds: f64) {
        let (loaded, token, duration) = {
            let mut pb = self.playback.borrow_mut();
            let Some(duration) = pb.current().map(|s| s.duration as f64) else { return };
            let seconds = seconds.clamp(0.0, (duration - 1.0).max(0.0));
            self.came_in(Who::Here, What::Playing);
            journal::seek(pb.position, seconds);
            let before = self.engine.sounding().filter(|(token, _)| *token == pb.current_token).map(|(_, seconds)| seconds);
            pb.link_sound.seek(before);
            pb.position = seconds;
            pb.last_tick = seconds;
            pb.resume_at = seconds;
            pb.passable_offline = false;
            (pb.current_token != 0, pb.current_token, duration)
        };
        let seconds = seconds.clamp(0.0, (duration - 1.0).max(0.0));
        if !self.link_steering() {
            self.ui.global::<ui::Player>().set_position(seconds as f32);
        }
        if !loaded {
            return;
        }
        // The engine knows whether the track it has can be sought in where it is: a file, or
        // one the server sent as it is. A conversion is asked for again from there.
        if !self.engine.seeks_in_place(token) {
            self.restart_current(seconds);
        } else {
            self.engine.seek(token, seconds);
        }
    }

    pub fn stop_playback(self: &Rc<Self>) {
        journal::stop(Stopped::Stopped);
        let _way = self.way_in(Who::Nobody, What::Playing);
        {
            let mut pb = self.playback.borrow_mut();
            pb.queue.clear();
            pb.origins.clear();
            pb.source.clear();
            pb.source_list.clear();
            pb.source_list_emptied = false;
            pb.order.clear();
            pb.cursor = 0;
            pb.playing = false;
            pb.current_token = 0;
            pb.next_token = 0;
            pb.passable_offline = false;
            pb.position = 0.0;
            // Similar songs asked for to follow the queue that has just gone are for no
            // queue now: an answer still on its way must not add them to whatever is in
            // the player by then (the next sign-in's queue, put back).
            pb.autoplay_seed.clear();
            pb.journal_autoplay.clear();
            pb.journal_from = None;
            pb.autoplay_loading = false;
            pb.autoplay_resume = false;
        }
        self.link_host_player_discarded();
        self.whole_queue();
        self.engine.set_playing(false);
        self.engine.stop();
        self.track_changed();
    }

    /// Takes out the guest's request the player stands on without playing it, as it could not
    /// be begun: the player then stands on the next, and past the last on the first, as silent
    /// as it was. Nothing is done if it plays.
    pub(crate) fn take_unbegun(self: &Rc<Self>, mark: u64) -> bool {
        let empty = {
            let pb = self.playback.borrow();
            if pb.playing || mark == 0 || pb.current().is_none_or(|song| song.request != mark) {
                return false;
            }
            pb.order.len() == 1
        };
        if empty {
            self.stop_playback();
            return true;
        }
        self.came_in(Who::Guest, What::Playing);
        {
            let mut pb = self.playback.borrow_mut();
            let at = pb.cursor;
            pb.drop_at(at);
            if pb.cursor >= pb.order.len() {
                pb.cursor = 0;
            }
            pb.turned();
            pb.current_token = 0;
            pb.next_token = 0;
            pb.position = 0.0;
            pb.resume_at = 0.0;
        }
        self.engine.set_playing(false);
        self.engine.stop();
        self.track_changed();
        true
    }

    pub fn set_volume(self: &Rc<Self>, volume: f32) {
        if !self.link_slider_volume(volume) {
            self.set_volume_here(volume);
        }
    }

    pub fn set_volume_here(self: &Rc<Self>, volume: f32) {
        self.came_in(Who::Here, What::Manner);
        {
            let mut pb = self.playback.borrow_mut();
            pb.volume = volume.clamp(0.0, 1.0);
            pb.muted = false;
            let mut settings = self.settings.borrow_mut();
            settings.volume = pb.volume;
            settings.muted = false;
        }
        self.sync_transport();
    }

    pub fn toggle_shuffle(self: &Rc<Self>) {
        if self.link_press(LinkPress::Shuffle) {
            return;
        }
        let on = !self.playback.borrow().shuffle;
        self.set_shuffle(on);
    }

    /// Turns shuffle on or off for what's playing. The current song carries on: turning it
    /// on shuffles what follows; turning it off continues from this song in the list's order.
    pub fn set_shuffle(self: &Rc<Self>, on: bool) {
        self.shuffle_saving(on, Durable::Flushed);
    }

    fn shuffle_saving(self: &Rc<Self>, on: bool, durable: Durable) {
        if self.shared_enabled().is_some() {
            let source = self.playback.borrow().source.clone();
            if !source.is_empty() {
                let number = self.queue_number.get();
                let choice = nexus_core::step::Change::Shuffle { key: source.clone(), on };
                if self.choose_shared_then(&choice, move |ctl| {
                    if ctl.queue_number.get() == number && ctl.playback.borrow().source == source {
                        ctl.apply_shuffle(on, durable, false);
                    }
                }) {
                    return;
                }
            }
        }
        self.apply_shuffle(on, durable, true);
    }

    fn apply_shuffle(self: &Rc<Self>, on: bool, durable: Durable, remember: bool) {
        self.came_in(Who::Here, What::Playing);
        let source = {
            let mut pb = self.playback.borrow_mut();
            if pb.shuffle != on {
                pb.shuffle = on;
                if on {
                    pb.rearrange_keeping_queued(|pb| pb.shuffle_order());
                } else if let Some(&current) = pb.order.get(pb.cursor) {
                    pb.rearrange_keeping_queued(|pb| {
                        pb.order = (0..pb.queue.len()).collect();
                        pb.cursor = current;
                    });
                }
            }
            pb.source.clone()
        };
        self.settings.borrow_mut().shuffle = on;
        if !remember {
            self.save_settings_in_passing();
        } else if source.is_empty() {
            match durable {
                Durable::Flushed => self.save_settings(),
                Durable::InPassing => self.save_settings_in_passing(),
            }
        } else {
            // The list being played remembers the choice for next time: that writes the
            // settings, shuffle and all, once.
            self.choose_shuffle_saving(&source, on, durable);
        }
        self.sync_transport();
        self.next_changed();
        self.sync_page_shuffle();
    }

    /// The shuffle button on a page: sets whether that list plays shuffled, without starting
    /// it. If it's the list playing now, the queue changes to match.
    pub fn toggle_page_shuffle(self: &Rc<Self>) {
        let Some(key) = self.current_route().map(|route| route.cache_key()) else { return };
        let playing_this = self.playback.borrow().source == key;
        if playing_this && self.in_a_jam() {
            // This PC's own list, paused beside it: the Jam's order is not this page's.
            let on = !self.playback.borrow().shuffle;
            self.set_shuffle(on);
        } else if playing_this {
            self.toggle_shuffle();
        } else {
            let on = !self.list_prefs(&key).shuffle;
            self.choose_shuffle(&key, on);
            self.sync_page_shuffle();
        }
    }

    /// Shows whether the list on screen plays shuffled.
    pub fn sync_page_shuffle(&self) {
        let key = self.current_route().map(|route| route.cache_key()).unwrap_or_default();
        let on = {
            let pb = self.playback.borrow();
            if !key.is_empty() && pb.source == key { pb.shuffle } else { self.list_prefs(&key).shuffle }
        };
        self.ui.global::<ui::View>().set_shuffle(on);
    }

    fn cycle_repeat(self: &Rc<Self>) {
        if self.link_press(LinkPress::Repeat) {
            return;
        }
        let mode = (self.playback.borrow().repeat + 1) % 3;
        self.set_repeat(mode);
    }

    /// Sets repeat: 0 off, 1 the whole queue, 2 the current track.
    pub fn set_repeat(self: &Rc<Self>, mode: u8) {
        self.repeat_saving(mode, Durable::Flushed);
    }

    fn repeat_saving(self: &Rc<Self>, mode: u8, durable: Durable) {
        self.came_in(Who::Here, What::Manner);
        {
            let mut pb = self.playback.borrow_mut();
            pb.repeat = mode.min(2);
            self.settings.borrow_mut().repeat = pb.repeat;
        }
        match durable {
            Durable::Flushed => self.save_settings(),
            Durable::InPassing => self.save_settings_in_passing(),
        }
        self.sync_transport();
        self.next_changed();
    }

    // ---- queue editing -------------------------------------------------------------------------

    /// Queues songs by hand. They go into "Next in queue", which plays straight after the
    /// current track and ahead of the rest of whatever list is playing: at the top of it
    /// with `play_next`, otherwise at the bottom. A song that's already further down the
    /// list is queued all the same, and plays again when its turn in the list comes.
    pub fn enqueue(self: &Rc<Self>, songs: Vec<Song>, play_next: bool) {
        if self.link_add(&songs, play_next) {
            return;
        }
        if songs.is_empty() {
            return;
        }
        self.enqueue_here(songs, play_next);
    }

    pub fn enqueue_here(self: &Rc<Self>, songs: Vec<Song>, play_next: bool) {
        if songs.is_empty() {
            return;
        }
        self.came_in(Who::Here, What::Playing);
        let was_empty = self.playback.borrow().order.is_empty();
        if was_empty {
            // Nothing queued yet: this becomes the queue, ready to play.
            {
                let mut pb = self.playback.borrow_mut();
                pb.order = (0..songs.len()).collect();
                pb.origins = vec![None; songs.len()];
                pb.source.clear();
                pb.source_list.clear();
                pb.source_list_emptied = false;
                pb.queue = songs;
                for song in pb.queue.iter_mut() {
                    song.queued = false;
                    song.request = 0;
                }
                pb.cursor = 0;
                pb.context.clear();
                pb.playing = false;
                pb.current_token = 0;
                pb.resume_at = 0.0;
                pb.position = 0.0;
            }
            self.whole_queue();
            self.track_changed();
            return;
        }
        // A song queued by hand is the person's, wherever it was taken from, and a new entry.
        let songs = songs.into_iter().map(|song| Song { request: 0, entry: 0, ..song }).collect();
        self.playback.borrow_mut().queue_up(songs, play_next);
        self.next_changed();
    }

    /// Removes the entry `offset` places after the current track.
    pub fn remove_upcoming(self: &Rc<Self>, offset: usize) {
        if !self.link_press(LinkPress::Remove(offset)) {
            self.remove_upcoming_here(offset);
        }
    }

    pub fn remove_upcoming_here(self: &Rc<Self>, offset: usize) {
        {
            let mut pb = self.playback.borrow_mut();
            let at = pb.cursor + 1 + offset;
            if at >= pb.order.len() {
                return;
            }
            self.came_in(Who::Here, What::Playing);
            pb.drop_at(at);
        }
        self.next_changed();
    }

    /// Moves the entry `from` places after the current track to `to` places after it.
    /// `queued` says which part of the queue it lands in: "Next in queue" or the list.
    pub fn move_upcoming(self: &Rc<Self>, from: usize, to: usize, queued: bool) {
        if !self.link_press(LinkPress::Move(from, to, queued)) {
            self.move_upcoming_here(from, to, queued);
        }
    }

    pub fn move_upcoming_here(self: &Rc<Self>, from: usize, to: usize, queued: bool) {
        // An entry put down where it was, as what it was, changes nothing: it takes no
        // place in the order of choices and claims nothing.
        let moves = self.playback.borrow().moves_ahead(from, to, queued);
        if moves {
            self.came_in(Who::Here, What::Playing);
            self.playback.borrow_mut().move_ahead(from, to, queued);
        }
        self.next_changed();
    }

    fn clear_upcoming(self: &Rc<Self>, queued: bool, keyboard: bool) {
        if self.guest_takes(Control::NotInAJam) {
            return;
        }
        if !self.routes_clear_to_host() && !self.link_steering() {
            if !self.link_press(LinkPress::Clear(queued)) {
                self.clear_upcoming_here(queued, true, keyboard);
            }
            return;
        }
        // A linked player owns its queue. The wire can clear it, but cannot restore the
        // exact occurrences on the host without replacing playback, so ask before sending.
        let player = self.ui.global::<ui::Player>();
        let songs: Vec<_> = player.get_queue().iter().map(|song| song.id).collect();
        let hand = player.get_queued().max(0) as usize;
        let count = if queued { hand } else { songs.len().saturating_sub(hand + usize::from(player.get_queue_gap() >= 0)) };
        if count == 0 {
            return;
        }
        let Some((peer, _)) = self.link_queue_view() else { return };
        let linked = self.ui.global::<ui::Linked>();
        let device = if linked.get_one_host() { linked.get_host_name() } else { linked.get_chosen_device() };
        let revision = player.get_queue_revision();
        let current = player.get_track().id;
        let (title, button) = if queued { ("Clear the queue?", "Clear queue") }
            else { ("Clear what’s next?", "Clear") };
        self.confirm_action(
            title,
            &crate::confirmation::Message::ClearLinkedQueue { queued, songs: count }.text(),
            button,
            move |ctl| {
                let Some((answering, false)) = ctl.link_queue_view() else {
                    let device = if device.is_empty() { "The linked player" } else { device.as_str() };
                    return ctl.toast(format!("{device} isn't answering."));
                };
                let player = ctl.ui.global::<ui::Player>();
                let same_view = answering == peer && ctl.routes_clear_to_host()
                    && player.get_queue_revision() == revision && player.get_track().id == current
                    && player.get_queued().max(0) as usize == hand
                    && player.get_queue().iter().map(|song| song.id).eq(songs);
                if !same_view || !ctl.link_press(LinkPress::Clear(queued)) {
                    ctl.toast("The queue changed. Check it and try again.");
                }
            },
        );
    }

    pub(crate) fn clear_upcoming_here(self: &Rc<Self>, queued: bool, offer_undo: bool, keyboard: bool) {
        {
            let pb = self.playback.borrow();
            let hand = pb.queued_ahead();
            let has_songs = if queued { hand > 0 } else { pb.order.len() > pb.cursor + 1 + hand };
            if !has_songs || pb.current().is_none() {
                return;
            }
        }
        self.came_in(Who::Here, What::Playing);
        let before = {
            let mut pb = self.playback.borrow_mut();
            let before = offer_undo.then(|| pb.lineup());
            pb.clear_ahead(queued);
            before
        };
        self.next_changed();
        if let Some(before) = before {
            if keyboard {
                // Clearing can remove the focused link. The window handles Ctrl+Z.
                let app = self.ui.global::<ui::App>();
                app.set_main_focus(app.get_main_focus().wrapping_add(1));
            }
            self.offer_queue_undo(before);
        }
    }

    pub(crate) fn undo_queue_clear(self: &Rc<Self>, before: Lineup) {
        {
            let pb = self.playback.borrow();
            // The engine may have reached the next song before its event reached this thread.
            // Once that happens, replaying the old queue could interrupt the live transition.
            if pb.undo_too_late(before.cursor, self.engine.decoding_token()) {
                return self.toast("Too late to undo: the next song has started.");
            }
        }
        self.came_in(Who::Here, What::Playing);
        {
            let mut pb = self.playback.borrow_mut();
            let kept: HashSet<u64> = pb.queue.iter().map(|song| song.entry).collect();
            pb.restore_lineup(before);
            pb.renumber_returning(&kept);
        }
        self.next_changed();
    }

    /// Plays the entry `offset` places after the current track now.
    pub fn jump_to_upcoming(self: &Rc<Self>, offset: usize) {
        if self.link_press(LinkPress::Jump(offset)) {
            return;
        }
        if !self.upcoming_refused_offline(offset) {
            self.jump_to_upcoming_here(offset);
        }
    }

    /// With no server a song to come that isn't here can't play: that is said, and what plays
    /// goes on, as when it is pressed in a list. Asked for the person's own press, here and on
    /// another of their devices, and for a guest's in a Jam.
    pub(crate) fn upcoming_refused_offline(&self, offset: usize) -> bool {
        let chosen = {
            let pb = self.playback.borrow();
            pb.order.get(pb.cursor + 1 + offset).and_then(|&entry| pb.queue.get(entry)).cloned()
        };
        let refused = chosen.is_some_and(|song| self.cant_play_offline(&song));
        if refused {
            self.not_while_offline();
        }
        refused
    }

    pub fn jump_to_upcoming_here(self: &Rc<Self>, offset: usize) {
        {
            let mut pb = self.playback.borrow_mut();
            if !pb.jump_ahead(offset) {
                return;
            }
            pb.playing = true;
        }
        let _way = self.way_in(Who::Here, What::Playing);
        journal::stop(Stopped::AnotherChoice);
        journal::beginning(self.journal_choice());
        self.start_current(0.0);
    }

    // ---- engine events and the clock -----------------------------------------------------------

    pub fn on_engine_event(self: &Rc<Self>, event: Event) {
        match event {
            Event::Started(token) => {
                if token != 0 && self.link.caught.get() == token {
                    self.link.caught.set(0);
                    return;
                }
                let advanced = {
                    let mut pb = self.playback.borrow_mut();
                    (pb.failures, pb.gone) = (0, 0);
                    pb.reconnects = 0;
                    if token != 0 && token == pb.next_token {
                        // The engine rolled into the next track by itself.
                        journal::stop(Stopped::Finished);
                        self.came_in(Who::Nobody, What::Playing);
                        if pb.next_cursor == pb.cursor {
                            pb.same_entry_again();
                        }
                        pb.cursor = pb.next_cursor;
                        pb.turned();
                        pb.current_token = token;
                        pb.next_token = 0;
                        pb.position = 0.0;
                        pb.listened = 0.0;
                        pb.last_tick = 0.0;
                        pb.scrobbled = false;
                        pb.passable_offline = false;
                        true
                    } else if token == pb.current_token {
                        pb.passable_offline = false;
                        false
                    } else {
                        return;
                    }
                };
                {
                    let pb = self.playback.borrow();
                    if let Some(song) = pb.current() {
                        if advanced {
                            journal::beginning(pb.journal_next());
                        }
                        let from_source = pb.journal_generation == journal::generation()
                            && !song.queued && !pb.journal_autoplay.contains(&song.id);
                        let route = if from_source { &pb.source } else { "" };
                        let origin = pb.journal_from.as_ref().filter(|_| from_source);
                        let linked_route = (journal::recording_recap() && from_source)
                            .then(|| pb.link_source.as_ref().map(SourceList::route_key)).flatten();
                        let route = linked_route.as_deref().unwrap_or(route);
                        let facts = journal::recording_recap().then(|| journal::StartPlayer {
                            source_name: if from_source { &pb.context } else { "" },
                            source_route: route,
                            offline_mode: self.settings.borrow().offline,
                            shuffle: pb.shuffle,
                            repeat: pb.repeat,
                        });
                        journal::started(token, song, route, origin, pb.position, pb.listened, facts);
                        if !pb.playing {
                            // Output already advanced before this pause reached the window.
                            journal::pause(true);
                        }
                    }
                }
                let player = self.ui.global::<ui::Player>();
                player.set_buffering(false);
                player.set_reconnecting(false);
                if advanced {
                    self.track_changed();
                }
                self.record_played();
                self.report_now_playing();
                self.link_audio_started();
            }
            Event::Heard { token, heard, size } => {
                let now = {
                    let mut pb = self.playback.borrow_mut();
                    let Some(sounding) = pb.sounding.iter_mut().find(|sounding| sounding.token == token) else { return };
                    sounding.heard = Some((heard, size));
                    token == pb.current_token
                };
                if now { self.sound_changed(); }
            }
            Event::Finished => {
                if self.playback.borrow().current_token == 0 {
                    return;
                }
                let step = {
                    let pb = self.playback.borrow();
                    self.step_in_queue(&pb, QueueStep::Auto)
                };
                let park = if matches!(step, StepOutcome::End | StepOutcome::WrapPaused(_)) {
                    let pb = self.playback.borrow();
                    match self.step_in_queue(&pb, QueueStep::Next) {
                        StepOutcome::WrapPaused(at) => at,
                        _ => 0,
                    }
                } else {
                    0
                };
                let autoplay = !self.is_offline() && self.settings.borrow().autoplay;
                let outcome = {
                    let mut pb = self.playback.borrow_mut();
                    if pb.current_token == 0 {
                        return;
                    }
                    journal::stop(Stopped::Finished);
                    // The song is over: whatever comes of that, what a command from another
                    // device would act on has changed (see `link`).
                    self.came_in(Who::Nobody, What::Playing);
                    // The sleep timer asked to stop here: line up what's next, paused.
                    if self.sleep_after_song.replace(false) {
                        pb.playing = false;
                        match step {
                            StepOutcome::Play(cursor) => {
                                pb.cursor = cursor;
                                drop(pb);
                                self.sync_sleep();
                                self.toast("Sleep timer: paused");
                                return self.start_current(0.0);
                            }
                            StepOutcome::End | StepOutcome::Blocked(_) | StepOutcome::WrapPaused(_) => {
                                pb.current_token = 0;
                                pb.next_token = 0;
                                pb.position = 0.0;
                                pb.resume_at = 0.0;
                                drop(pb);
                                self.sync_sleep();
                                self.toast("Sleep timer: paused");
                                self.engine.set_playing(false);
                                self.engine.stop();
                                self.track_changed();
                                return;
                            }
                        }
                    }
                    match step {
                        StepOutcome::Play(cursor) => {
                            if cursor == pb.cursor {
                                pb.same_entry_again();
                            }
                            pb.cursor = cursor;
                            journal::beginning(pb.journal_next());
                            Some(Ok(()))
                        }
                        StepOutcome::Blocked(target) => Some(Err(target)),
                        StepOutcome::End | StepOutcome::WrapPaused(_) if autoplay => {
                            // Similar songs are on their way (or about to be asked for);
                            // carry on with them when they land.
                            pb.autoplay_resume = true;
                            drop(pb);
                            return self.load_autoplay();
                        }
                        StepOutcome::End | StepOutcome::WrapPaused(_) => {
                            // End of the queue: park on the first track that can play, ready to go again.
                            pb.cursor = park;
                            pb.turned();
                            pb.playing = false;
                            pb.current_token = 0;
                            pb.position = 0.0;
                            pb.resume_at = 0.0;
                            None
                        }
                    }
                };
                match outcome {
                    Some(Ok(())) => self.start_current_passable(0.0),
                    Some(Err(target)) => {
                        self.blocked_offline(target, true);
                        journal::beginning(self.playback.borrow().journal_next());
                    }
                    None => {
                        self.engine.set_playing(false);
                        self.engine.stop();
                        self.track_changed();
                    }
                }
            }
            Event::Output { status, exclusive, kind } => {
                diagnostics::note_sound_output(kind);
                match kind {
                    SoundOutput::ExclusiveRefused { .. } => diagnostics::fault(FaultPlace::AudioOutput, FaultShape::Refused),
                    SoundOutput::NoDevice => diagnostics::fault(FaultPlace::AudioOutput, FaultShape::NoSound),
                    _ => {}
                }
                self.ui.global::<ui::Settings>().set_output_status(status.into());
                self.output_exclusive.set(exclusive);
                self.show_format();
            }
            Event::NoDevice => {
                // Playing on with nothing to play through would count songs nobody heard.
                let was_playing = {
                    let mut pb = self.playback.borrow_mut();
                    let was_playing = std::mem::replace(&mut pb.playing, false);
                    if was_playing {
                        pb.link_sound.failed();
                    }
                    was_playing
                };
                if was_playing {
                    journal::pause(true);
                    self.came_in(Who::Nobody, What::Playing);
                    self.engine.set_playing(false);
                    self.sync_transport();
                    self.toast("No sound device found, so playback is paused.");
                }
            }
            Event::Failed { token, message, unsupported, network, silent, shape } => {
                let (retry, title, position) = {
                    let mut pb = self.playback.borrow_mut();
                    if token != pb.current_token {
                        return;
                    }
                    let Some(song) = pb.current().cloned() else { return };
                    diagnostics::fault(FaultPlace::Playback, shape);
                    if network {
                        // The stream stopped arriving. That's the connection, not the song.
                        let attempt = pb.reconnects;
                        pb.reconnects += 1;
                        pb.ended_silent = silent;
                        drop(pb);
                        return self.reconnect(token, attempt, &song, message, shape);
                    }
                    // A downloaded copy that won't play is left where it is (one failure may be
                    // nothing to do with the file), and the song is streamed for now.
                    let own = self.downloads.borrow().plays_for(&song.id, false).map(str::to_owned);
                    if own.is_some_and(|own| pb.bad_downloads.insert(own)) {
                        let position = pb.position;
                        drop(pb);
                        self.toast(format!(
                            "The downloaded copy of “{}” wouldn't play, so it's being streamed. If that keeps happening, remove the download and fetch it again.",
                            song.title
                        ));
                        return self.restart_current(position);
                    }
                    // Another album's in its place, with no server: there's nothing to stream.
                    let other = self.saved_copy(&pb, &song).and_then(|saved| saved.stands_in);
                    if let Some(other) = other && pb.opened_a_download() {
                        pb.bad_downloads.insert(other.id);
                        drop(pb);
                        return self.pass_over(&song.title, &message, shape, false);
                    }
                    // So is a copy kept from an earlier play (once: if the song still won't
                    // play after that, the copy wasn't what was wrong).
                    let (kept, _) = self.kept_file(&pb, &song);
                    if crate::songcache::ready(&kept) && pb.dropped_kept.insert(song.id.clone()) {
                        let position = pb.position;
                        drop(pb);
                        let _ = std::fs::remove_file(&kept);
                        return self.restart_current(position);
                    }
                    // First try having the server convert a file we can't decode.
                    let retry = unsupported && pb.needs_transcode.insert(song.id.clone());
                    (retry, song.title, pb.position)
                };
                if retry {
                    self.restart_current(position);
                    return;
                }
                self.pass_over(&title, &message, shape, false);
            }
        }
    }

    /// Says so when a song that's meant to be playing hasn't moved for a second and a half:
    /// it's waiting for more of its stream to arrive.
    fn notice_stall(&self, position: Option<(u64, f64)>) {
        let stalled = {
            let mut pb = self.playback.borrow_mut();
            let at = position.filter(|(token, _)| *token == pb.current_token).map(|(_, seconds)| seconds);
            if !pb.playing || pb.current_token == 0 || (at.is_some() && at != pb.seen_at) {
                pb.stuck_ticks = 0;
            } else {
                pb.stuck_ticks += 1;
            }
            pb.seen_at = at;
            pb.stuck_ticks >= 6
        };
        let player = self.ui.global::<ui::Player>();
        if player.get_stalled() != stalled {
            player.set_stalled(stalled);
        }
    }

    /// The current song's stream stopped arriving. It's asked for again from where it had
    /// got to, a few times and a little further apart each time. If that doesn't bring it
    /// back and the server can't be reached, the song waits where it is and carries on when
    /// the server returns; if the server is there, the song is what's wrong and is passed over.
    /// (A song the server says it no longer has isn't asked for again: only the server is.)
    fn reconnect(self: &Rc<Self>, token: u64, attempt: u32, song: &Song, message: String, shape: FaultShape) {
        const WAITS: [u64; 4] = [1, 2, 4, 8];
        if self.is_offline() && self.try_pass_over_offline(token) {
            return;
        }
        self.show_reconnecting();
        // Asked for too much at once (429): the server is there, and says how long it does nothing.
        if let Some(left) = self.client().and_then(|client| client.busy_for()) {
            return self.wait_for_the_server(left);
        }
        // Asked for under a login that has since been renewed (it missed the renewal's edge):
        // asked for again at once, once, under the current one (W7c item 4).
        if attempt == 0 && self.renewed_since(self.playback.borrow().opened_with) {
            return self.retry_current(token);
        }
        if shape != FaultShape::Unavailable && let Some(&wait) = WAITS.get(attempt as usize) {
            if attempt == 0 && !self.is_offline() {
                self.look_at_server();
            }
            self.retry_timer.start(slint::TimerMode::SingleShot, Duration::from_secs(wait), move || {
                with(|ctl| ctl.retry_current(token));
            });
            return;
        }
        let (id, title) = (song.id.clone(), song.title.clone());
        self.ping_music(
            move |ctl, answer| {
                if ctl.playback.borrow().current_token != token {
                    return;
                }
                match answer {
                    Ok(_) | Err(ApiError::Server { .. }) => {
                        let gone = shape == FaultShape::Unavailable;
                        if gone { ctl.library_lost(&id); }
                        ctl.pass_over(&title, &message, shape, gone);
                    }
                    Err(ApiError::Busy(seconds)) => ctl.wait_for_the_server(Duration::from_secs(seconds)),
                    Err(error) => {
                        diagnostics::music_connection_failed(&error);
                        ctl.playback.borrow_mut().waiting_for_server = true;
                        ctl.set_unreachable(true);
                        if ctl.saved_copy_now() {
                            // Downloaded on another album: it carries on from that.
                            return ctl.resume_waiting();
                        }
                        if ctl.try_pass_over_offline(token) {
                            return;
                        }
                        if let Some(words) = reconnect_lost_notice(ctl.playback.borrow().playing, error.not_accepted()) {
                            ctl.toast(words);
                        }
                    }
                }
            },
        );
    }

    /// The song waits where it is until the server's own wait is over (`resume_waiting`).
    fn wait_for_the_server(self: &Rc<Self>, left: Duration) {
        self.playback.borrow_mut().waiting_for_server = true;
        self.wait_while_busy();
        self.toast(crate::subsonic::song_waits(left.as_secs()));
    }

    #[cfg(test)]
    pub(crate) fn waits_for_server(&self) -> bool {
        self.playback.borrow().waiting_for_server
    }

    /// Asks for the current song's stream again, from where it had got to.
    fn retry_current(self: &Rc<Self>, token: u64) {
        if self.is_offline() && self.try_pass_over_offline(token) {
            return;
        }
        let position = {
            let mut pb = self.playback.borrow_mut();
            if pb.current_token != token {
                return;
            }
            // A try that went silent: its retry is asked for as one (PD1f).
            pb.retry_after_silence = std::mem::take(&mut pb.ended_silent);
            pb.position
        };
        self.restart_current(position);
        self.show_reconnecting();
    }

    /// Says that the song is asked for again, in the mini player on the same turn: opening it anew
    /// took the word away, and the artist would be there until the next tick.
    fn show_reconnecting(&self) {
        self.ui.global::<ui::Player>().set_reconnecting(true);
        self.sync_mini_link();
    }

    /// Whether the login in use now is another than the gate `then` (`Client::identity`), and
    /// may send.
    pub fn renewed_since(&self, then: u64) -> bool {
        self.client().is_some_and(|client| client.installed_since(then))
    }

    /// A renewed music login (design 6.3): the song that was waiting for the server, or
    /// between its tries at reconnecting, is tried once more now, under the new login. A
    /// stream that is still arriving is left to arrive.
    pub fn retry_current_now(self: &Rc<Self>) {
        let (token, waiting) = {
            let pb = self.playback.borrow();
            (pb.current_token, pb.waiting_for_server)
        };
        if token == 0 {
            return;
        }
        if waiting {
            return self.resume_waiting();
        }
        if self.retry_timer.running() {
            self.retry_timer.stop();
            self.retry_current(token);
        }
    }

    /// The server is back: carry on with a song that was waiting for it.
    pub fn resume_waiting(self: &Rc<Self>) {
        let position = {
            let mut pb = self.playback.borrow_mut();
            if !std::mem::take(&mut pb.waiting_for_server) || pb.current_token == 0 {
                return;
            }
            pb.reconnects = 0;
            pb.position
        };
        self.restart_current(position);
    }

    /// Gives up on the current song: says so, and moves to the next unless too many in a row
    /// have failed or there is no next. One that's `gone` (the server is there, and no longer has
    /// it) says nothing of the next: of those, only once round the queue ends it, or so many
    /// that it isn't the queue that is wrong (a server that has lost its music altogether).
    fn pass_over(self: &Rc<Self>, title: &str, message: &str, shape: FaultShape, gone: bool) {
        const GONE: usize = 100;
        journal::stop(Stopped::Error { fault: journal::Fault { place: journal::FaultPlace::Playback, shape } });
        let _way = self.way_in(Who::Nobody, What::Playing);
        self.ui.global::<ui::Player>().set_reconnecting(false);
        let step = {
            let pb = self.playback.borrow();
            self.step_in_queue(&pb, QueueStep::Auto)
        };
        let (give_up, carry_on, in_a_row) = {
            let mut pb = self.playback.borrow_mut();
            if gone { pb.gone += 1 } else { pb.failures += 1 }
            pb.reconnects = 0;
            let last = !matches!(step, StepOutcome::Play(_));
            // (The last song: as at the end of any queue, more like it follows with Autoplay on. And
            // whatever that says, a song whose radio was asked for waits for it if it's on its way.)
            let radio = pb.autoplay_loading && pb.current().is_some_and(|song| song.id == pb.autoplay_seed);
            let carry_on = gone && last && pb.gone < GONE && (radio || self.settings.borrow().autoplay);
            pb.autoplay_resume |= carry_on;
            (last || pb.failures >= 3 || pb.gone >= pb.order.len().min(GONE), carry_on, pb.gone)
        };
        // (They go by in moments: one sentence for each could not be read.)
        self.toast(match in_a_row {
            2.. if gone => format!("Couldn't play the last {in_a_row} songs. The server no longer has them."),
            _ => format!("Couldn't play “{title}”. {message}"),
        });
        if carry_on {
            self.load_autoplay();
        } else if give_up {
            let mut pb = self.playback.borrow_mut();
            pb.link_sound.failed();
            pb.playing = false;
            pb.current_token = 0;
            // (Play after this goes round once more.)
            pb.gone = 0;
            drop(pb);
            self.engine.set_playing(false);
            self.engine.stop();
            self.sync_transport();
        } else {
            self.next_track();
        }
    }

    /// Runs four times a second: moves the progress bar, counts listening time, queues up the
    /// next track and follows the lyrics.
    pub fn tick(self: &Rc<Self>) {
        self.check_sleep();
        self.tick_downloads();
        // Every few seconds while there's a queue, see that the next songs are on hand.
        let keep_ticks = self.keep_ticks.get() + 1;
        self.keep_ticks.set(keep_ticks);
        if keep_ticks % 16 == 0 && self.playback.borrow().current_token != 0 {
            self.keep_ahead();
        }
        // Once a minute while music plays, see that the server is still there, so a lost
        // connection shows before the songs kept on this PC run out.
        if keep_ticks % 240 == 0 && self.playback.borrow().playing {
            self.check_server();
        }
        self.tick_requests();
        self.tick_lyrics();
        if self.mini_open.get() {
            self.sync_mini();
        }
        // Keep the maximise button, and the title bar's sense of scale, in step with the window.
        let app = self.ui.global::<ui::App>();
        let maximized = self.ui.window().is_maximized();
        if app.get_maximized() != maximized {
            app.set_maximized(maximized);
        }
        #[cfg(windows)]
        crate::frame::set_scale(self.ui.window().scale_factor());
        // The title bar's takeover, while it isn't done (C68 R1, F2): nothing once it is.
        #[cfg(windows)]
        self.watch_once();
        let position = self.engine.position();
        self.notice_stall(position);
        self.link_tick();
        self.jam_tick();
        self.guest_tick();
        self.sampling_tick();
        let Some((token, seconds)) = position else { return };
        let offline = self.is_offline();
        let lookahead;
        let (arm, submit, checkpoint) = {
            let mut pb = self.playback.borrow_mut();
            if token != pb.current_token || !pb.playing {
                return;
            }
            let Some(song) = pb.current().cloned() else { return };
            let duration = song.duration as f64;
            pb.position = if duration > 0.0 { seconds.min(duration) } else { seconds };
            let delta = seconds - pb.last_tick;
            if delta > 0.0 && delta < 2.0 {
                pb.listened += delta;
            }
            pb.last_tick = seconds;
            // A play counts after half the track or four minutes, whichever comes first.
            let threshold = if duration > 0.0 { (duration / 2.0).min(240.0) } else { 240.0 };
            let submit = (!pb.scrobbled && pb.listened >= threshold).then(|| {
                pb.scrobbled = true;
                song.id.clone()
            });
            let near_end = duration > 0.0 && duration - seconds <= PRELOAD_SECONDS;
            let (seamless, autoplay) = {
                let settings = self.settings.borrow();
                (settings.gapless || settings.crossfade > 0.0, settings.autoplay)
            };
            let auto = if near_end { self.step_in_queue(&pb, QueueStep::Auto) } else { StepOutcome::End };
            // With gapless and crossfade both off, the next track simply loads when this one
            // has finished, which leaves a short natural pause.
            // (Nor does it run on when the sleep timer is waiting for this song to end.)
            let arm = pb.next_token == 0
                && near_end
                && seamless
                && matches!(auto, StepOutcome::Play(_))
                && !self.sleep_after_song.get();
            lookahead = near_end
                && autoplay
                && !offline
                && matches!(auto, StepOutcome::End)
                && pb.autoplay_asked != pb.current_token;
            if lookahead {
                pb.autoplay_asked = pb.current_token;
            }
            // Note the position now and then, so a crash or power cut loses little.
            let checkpoint = (seconds - pb.saved_at).abs() >= 20.0;
            if checkpoint {
                pb.saved_at = seconds;
            }
            (arm, submit, checkpoint)
        };
        let position = {
            let pb = self.playback.borrow();
            journal::sample(pb.position, pb.listened);
            pb.position
        };
        if !self.link_steering() {
            self.ui.global::<ui::Player>().set_position(position as f32);
        }
        if arm {
            self.arm_next();
        }
        if lookahead {
            // The last track is nearly over: line up what plays after it.
            self.load_autoplay();
        }
        if checkpoint {
            self.save_queue();
            journal::checkpoint();
        }
        if let Some(id) = submit {
            if self.settings.borrow().scrobble {
                // Sent now, or kept with its time and sent when the server is next reachable.
                let at = chrono::Utc::now().timestamp_millis();
                self.submit(crate::offline::Pending::Played { id, at }, |_, _| {});
            }
        }
        if !self.link_steering() {
            self.follow_lyrics(position);
        }
        #[cfg(windows)]
        self.media_position(position);
    }

    fn report_now_playing(self: &Rc<Self>) {
        if !self.settings.borrow().scrobble {
            return;
        }
        let id = self.playback.borrow().current().map(|s| s.id.clone());
        if let Some(id) = id {
            self.request(move |client| client.scrobble(&id, false), |_, _| {});
        }
    }

    // ---- autoplay -----------------------------------------------------------------------------

    /// Plays a song straight away and lines up songs like it to follow: its radio. The song
    /// doesn't wait for the others to be found.
    pub fn play_radio(self: &Rc<Self>, song: Song, search: &str) {
        let context = format!("{} radio", song.title);
        let from = journal::search_origin(search);
        let refused = self.cant_play_offline(&song);
        self.play_songs_from_origin(vec![song], 0, &context, Asked::Song, from);
        // (In a Jam it was for that: this PC's own queue is not added to. Nor is it where the song
        // didn't start.)
        if !self.in_a_jam() && !refused {
            self.load_autoplay();
        }
    }

    /// Extends the queue with music like its last song. Safe to call repeatedly.
    fn load_autoplay(self: &Rc<Self>) {
        let seed = {
            let mut pb = self.playback.borrow_mut();
            let Some(seed) = pb.order.last().and_then(|&i| pb.queue.get(i)).cloned() else { return };
            if pb.autoplay_loading && pb.autoplay_seed == seed.id {
                return;
            }
            pb.autoplay_loading = true;
            pb.autoplay_seed = seed.id.clone();
            seed
        };
        let known: HashSet<String> =
            self.playback.borrow().queue.iter().map(|s| crate::ids::recording(&s.id).into_owned()).collect();
        let asked_for = seed.id.clone();
        self.request(
            move |client| {
                // Best match first: songs the server considers similar, to the song or to its
                // artist. If it has next to none: the same genre's, then anything at all.
                let fresh = |songs: Vec<Song>| -> Vec<Song> {
                    songs.into_iter().filter(|s| !known.contains(&*crate::ids::recording(&s.id))).collect()
                };
                let mut songs = client.songs_like(&seed, 40, &known).unwrap_or_default();
                if songs.len() < 5 && !seed.genre.is_empty() {
                    songs.extend(fresh(client.random_songs(30, Some(&seed.genre)).unwrap_or_default()));
                }
                if songs.len() < 5 {
                    songs.extend(fresh(client.random_songs(30, None)?));
                }
                let mut songs = crate::ids::one_of_each(songs, |song| &song.id);
                songs.truncate(30);
                Ok(songs)
            },
            move |ctl, result| ctl.autoplay_loaded(&asked_for, result.unwrap_or_default()),
        );
    }

    fn autoplay_loaded(self: &Rc<Self>, seed: &str, songs: Vec<Song>) {
        let (resume, found) = {
            let mut pb = self.playback.borrow_mut();
            // Asked for a queue that has since been replaced, and asked again for the new one.
            if pb.autoplay_seed != seed {
                return;
            }
            pb.autoplay_loading = false;
            self.came_in(Who::Nobody, What::Playing);
            let resume = std::mem::take(&mut pb.autoplay_resume);
            // The queue may have been replaced while the request was out.
            let still_at_end = pb.following().is_none()
                && pb.order.last().and_then(|&i| pb.queue.get(i)).is_some_and(|last| last.id == seed);
            if !songs.is_empty() && still_at_end {
                for song in songs {
                    if journal::recording() {
                        pb.journal_autoplay.insert(song.id.clone());
                    }
                    pb.queue.push(song);
                    let index = pb.queue.len() - 1;
                    pb.order.push(index);
                }
                let entries = pb.queue.len();
                pb.origins.resize(entries, None);
                pb.queue_revision += 1;
                // What follows no longer comes from the album or playlist that was chosen. (A
                // radio stays a radio: more of the same is what it is.)
                if !pb.context.ends_with(" radio") {
                    pb.context.clear();
                }
                (resume, true)
            } else {
                (resume && still_at_end, false)
            }
        };
        if found {
            self.discard_queue_undo();
            let context = self.playback.borrow().context.clone();
            self.ui.global::<ui::Player>().set_context(context.as_str().into());
            self.sync_queue();
            if resume {
                self.playback.borrow_mut().cursor += 1;
                journal::beginning(Began::AddedByItself);
                self.start_current_passable(0.0);
            }
        } else if resume {
            // Nothing to continue with: stop, parked on the first track, in a turn of its own as
            // at the end of any queue (a Jam's guests know the song by it).
            {
                let mut pb = self.playback.borrow_mut();
                pb.cursor = 0;
                pb.turned();
                pb.playing = false;
                pb.current_token = 0;
                pb.position = 0.0;
                pb.resume_at = 0.0;
                pb.gone = 0;
            }
            self.engine.set_playing(false);
            self.engine.stop();
            self.track_changed();
        }
    }

    // ---- sleep timer ---------------------------------------------------------------------------

    /// Sets the sleep timer: a number of minutes, 0 for off, or `None` for "when this song ends".
    pub fn set_sleep(self: &Rc<Self>, minutes: Option<u32>) {
        self.came_in(Who::Here, What::Manner);
        self.sleep_after_song.set(minutes.is_none());
        self.sleep_at.set(
            minutes.filter(|m| *m > 0).map(|m| Instant::now() + Duration::from_secs(m as u64 * 60)),
        );
        if minutes.is_none() {
            // Don't let the engine run on into the next song.
            self.next_changed();
        }
        self.sync_sleep();
        self.toast(match minutes {
            None => "Music will pause when this song ends".to_string(),
            Some(0) => "Sleep timer off".to_string(),
            Some(m) => format!("Music will pause in {m} minutes"),
        });
    }

    fn check_sleep(self: &Rc<Self>) {
        let Some(at) = self.sleep_at.get() else { return };
        if Instant::now() >= at {
            self.sleep_at.set(None);
            let _way = self.way_in(Who::Nobody, What::Playing);
            self.set_playing(false);
            self.toast("Sleep timer: paused");
        }
        self.sync_sleep();
    }

    /// Shows how long the sleep timer has left.
    pub fn sync_sleep(&self) {
        let label = match (self.sleep_at.get(), self.sleep_after_song.get()) {
            (Some(at), _) => {
                let left = at.saturating_duration_since(Instant::now()).as_secs();
                format!("Sleep timer: {} min left", left.div_ceil(60).max(1))
            }
            (None, true) => "Sleep timer: pausing after this song".to_string(),
            (None, false) => String::new(),
        };
        let player = self.ui.global::<ui::Player>();
        if player.get_sleep() != label.as_str() {
            player.set_sleep(label.into());
        }
    }

    // ---- audio settings ------------------------------------------------------------------------

    /// Pushes the sound settings to the engine. They take effect on what's playing.
    pub fn apply_audio_settings(&self) {
        let settings = self.settings.borrow();
        self.engine.set_output(&settings.output_device, settings.exclusive);
        self.engine.set_crossfade(settings.crossfade);
        self.engine.set_mono(settings.mono);
        self.engine.set_equalizer(settings.equalizer, settings.eq_gains, settings.eq_preamp_now());
    }

    /// Restarts the current track where it is, to pick up a setting that's fixed when a
    /// track loads (streaming quality, loudness level).
    pub fn reload_current(self: &Rc<Self>) {
        let (loaded, position) = {
            let pb = self.playback.borrow();
            (pb.current_token != 0, pb.position)
        };
        if loaded {
            self.restart_current(position);
        }
        self.show_format();
    }

    /// What is opened for `song` as things are now: as `request_for` asks for it.
    pub(crate) fn form(&self, pb: &Playback, song: &Song) -> Form {
        if let Some(SavedCopy { suffix, bytes, .. }) = self.saved_copy(pb, song) {
            return Form::Saved { suffix, bytes };
        }
        let suffix = song.suffix.to_lowercase();
        let native = NATIVE_SUFFIXES.contains(&suffix.as_str()) && !pb.needs_transcode.contains(&song.id);
        let cap = self.settings.borrow().max_bitrate();
        match (stream_form(native, cap, song).0, cap) {
            (0, _) => Form::AsStored,
            (_, 0) => Form::Undecodable,
            _ => Form::Limited,
        }
    }

    /// Whether the current song would play from a download as things are now.
    fn saved_copy_now(&self) -> bool {
        let pb = self.playback.borrow();
        pb.current().is_some_and(|song| self.saved_copy(&pb, song).is_some())
    }

    /// The sound of `song`, which is the current one. It goes by what was opened, whatever was
    /// set, downloaded or removed since; with nothing open, by what would be.
    fn sounding(&self, song: &Song) -> Sounding {
        let pb = self.playback.borrow();
        let open = pb.sounding.iter().find(|of| pb.current_token != 0 && of.token == pb.current_token);
        open.cloned().unwrap_or_else(|| Sounding { token: 0, form: self.form(&pb, song), heard: None })
    }

    /// What is known of the server's file of a song. If that very file plays now, the player's
    /// own word goes beside the list.
    pub(crate) fn file_quality(&self, song: &Song) -> Option<Quality> {
        let listed = self.listed_quality(song, song.size);
        let plays = self.playback.borrow().current().is_some_and(|current| current.id == song.id);
        let sounding = plays.then(|| self.sounding(song)).filter(|sounding| sounding.is_the_servers(song));
        quality::facts(listed.as_ref(), sounding.as_ref().and_then(Sounding::heard), &song.suffix)
    }

    /// The line under the song, and the sentence in Settings.
    fn format_words(&self, song: &Song) -> (words::Line, String) {
        let sounding = self.sounding(song);
        let quality = self.file_quality(song);
        let file = File { suffix: &song.suffix, kbps: song.bit_rate, quality: quality.as_ref() };
        let (title, source) = (&song.title, file.details());
        if sounding.is_the_servers(song) {
            return (file.line(), format!("“{title}” is playing as stored: {source}."));
        }
        let size = sounding.size();
        // Another file than the server's now, and no MP3 made of it: of that one's own. (The song
        // has the ending of the server's: a copy kept from before can be of another kind.)
        let own = match &sounding.form {
            Form::Saved { suffix, .. } if suffix != "mp3" => Some(suffix.as_str()),
            Form::AsStored => Some(quality::ending_of_copy(sounding.heard(), &song.suffix)),
            _ => None,
        };
        if let Some(suffix) = own {
            let listed = self.listed_quality(song, size.unwrap_or_default());
            let quality = quality::facts(listed.as_ref(), sounding.heard(), suffix);
            let copy = File { suffix, kbps: 0, quality: quality.as_ref() };
            let held = if sounding.form == Form::AsStored { "kept on" } else { "downloaded to" };
            return (copy.line(), format!("“{title}” is {source}. The copy {held} this PC is {}, and that is what's playing.", copy.details()));
        }
        let kbps = quality::arriving(sounding.heard(), size.map(|bytes| (bytes, song.duration)));
        let mp3 = words::mp3(kbps);
        let said = match sounding.form {
            Form::Saved { .. } => {
                let one = if kbps > 0 { "a" } else { "an" };
                format!("“{title}” is {source}. The copy downloaded to this PC is {one} {mp3}, and that is what's playing.")
            }
            Form::Limited => format!("“{title}” is {source}, converted to {mp3} for streaming."),
            _ => format!("“{title}” is {source}. Nexus Music can't decode that format itself, so the server converts it to {mp3}."),
        };
        (words::converted(kbps), said)
    }

    /// Describes the audio being played: in short under the song in the player bar, and for
    /// Settings the file's own format and, when the server is converting it, what it's converted to.
    pub fn show_format(&self) {
        let current = self.playback.borrow().current().cloned();
        let player = self.ui.global::<ui::Player>();
        let said = match &current {
            Some(song) => {
                let (mut line, said) = self.format_words(song);
                // Exclusive output of an untouched lossless file is what reaches the DAC.
                if self.output_exclusive.get() && !line.text.is_empty() {
                    line.text.push_str(" · Exclusive");
                }
                player.set_format(line.text.into());
                player.set_lossless(line.lossless);
                said
            }
            None => {
                player.set_format("".into());
                String::new()
            }
        };
        self.ui.global::<ui::Settings>().set_now_format(said.into());
    }

    /// More is known of what sound is playing. (While another device is steered the line is
    /// empty, and it is drawn again on coming back.)
    pub(crate) fn sound_changed(&self) {
        if !self.link_steering() {
            self.show_format();
        }
    }

    // ---- pushing state to the interface --------------------------------------------------------

    /// The current track changed (or there no longer is one).
    pub fn track_changed(self: &Rc<Self>) {
        self.discard_queue_undo();
        {
            // The song that's playing has had its turn: it's no longer waiting in the queue.
            let mut pb = self.playback.borrow_mut();
            let entry = pb.order.get(pb.cursor).map(|&index| (pb.cursor, index));
            if entry != pb.revision_entry {
                pb.revision_entry = entry;
                pb.queue_revision += 1;
            }
            if let Some(&entry) = pb.order.get(pb.cursor) {
                if let Some(song) = pb.queue.get_mut(entry) {
                    song.queued = false;
                }
            }
        }
        let current = self.playback.borrow().current().cloned();
        if !self.link_steering() {
            self.show_local_track(current.as_ref(), false);
        }
        self.sync_transport();
        self.sync_queue();
        self.sync_history();
        self.sync_playing();
        self.save_queue();
        if !self.link_steering() {
            self.show_local_track_details(current.as_ref());
        }
    }

    pub(crate) fn show_local_player(self: &Rc<Self>) {
        let current = self.playback.borrow().current().cloned();
        self.show_local_track(current.as_ref(), true);
        self.sync_transport();
        self.sync_queue();
        self.sync_playing();
        self.show_local_track_details(current.as_ref());
    }

    pub(crate) fn invalidate_seek_gesture(&self) {
        let player = self.ui.global::<ui::Player>();
        player.set_seek_revision(player.get_seek_revision().wrapping_add(1));
    }

    fn show_local_track(&self, current: Option<&Song>, returning_from_link: bool) {
        let player = self.ui.global::<ui::Player>();
        let mut pb = self.playback.borrow_mut();
        let entry = current.and_then(|_| pb.order.get(pb.cursor))
            .map(|&index| (self.queue_number.get(), index));
        let entry_changed = std::mem::replace(&mut pb.seek_entry, entry) != entry;
        let position = pb.position;
        drop(pb);
        let song_changed = player.get_track_id().as_str() != current.map_or("", |song| song.id.as_str());
        let fresh_start = !returning_from_link && current.is_some() && position == 0.0;
        if returning_from_link || entry_changed || song_changed {
            self.invalidate_seek_gesture();
        }
        if song_changed {
            // The bar's heart: the new song is read from the server for it (C65).
            self.bar_heart_soon();
        }
        if song_changed || fresh_start {
            self.reset_lyrics_scroll();
        }
        match current {
            Some(song) => {
                player.set_track(self.track_row(song));
                player.set_track_id(song.id.as_str().into());
                player.set_duration(song.duration as f32);
                player.set_has_track(true);
            }
            None => {
                player.set_track(ui::Track::default());
                player.set_track_id("".into());
                player.set_duration(0.0);
                player.set_has_track(false);
                player.set_buffering(false);
            }
        }
        player.set_position(self.playback.borrow().position as f32);
        player.set_context(self.playback.borrow().context.as_str().into());
    }

    fn show_local_track_details(self: &Rc<Self>, current: Option<&Song>) {
        if matches!(self.current_route(), Some(Route::Lyrics | Route::NowPlaying)) {
            self.load_lyrics();
        }
        if let Some(song) = current { self.quality_wanted(song); }
        self.show_format();
        #[cfg(windows)]
        self.media_track(current);
        #[cfg(not(windows))]
        let _ = current;
    }

    pub fn sync_transport(self: &Rc<Self>) {
        let pb = self.playback.borrow();
        let player = self.ui.global::<ui::Player>();
        if !self.link_steering() {
            self.show_playing(pb.playing);
            player.set_volume(pb.volume);
            player.set_muted(pb.muted);
            player.set_shuffle(pb.shuffle);
            player.set_repeat(pb.repeat as i32);
        }
        // Slider travel is squared so the quiet end of the range has usable resolution.
        let volume = if pb.muted { 0.0 } else { pb.volume * pb.volume };
        self.engine.set_volume(volume);
        self.sample_volume(volume);
        let (playing, position) = (pb.playing, pb.position);
        drop(pb);
        self.sync_tray();
        #[cfg(windows)]
        if !self.link_steering() {
            self.media_playing(playing, position);
        }
        #[cfg(not(windows))]
        let _ = (playing, position);
        self.jam_player();
    }

    pub fn sync_queue(self: &Rc<Self>) {
        if self.link_steering() {
            return;
        }
        if self.is_offline() {
            let (disarm, pass_over) = {
                let pb = self.playback.borrow();
                let disarm = pb.next_token != 0
                    && self.engine.decoding_token() != pb.next_token
                    && pb
                        .order
                        .get(pb.next_cursor)
                        .and_then(|&index| pb.queue.get(index))
                        .is_some_and(|song| !self.plays_offline(song));
                let pass_over = (self.retry_timer.running()
                    && pb.current_token != 0
                    && pb.passable_offline
                    && pb.playing
                    && !pb.current().is_some_and(|song| self.plays_offline(song)))
                    .then_some(pb.current_token);
                (disarm, pass_over)
            };
            if disarm {
                self.playback.borrow_mut().next_token = 0;
                self.engine.set_next(None);
            }
            if let Some(token) = pass_over {
                crate::controller::post(move |ctl| {
                    ctl.try_pass_over_offline(token);
                });
            }
        } else {
            let rearm = {
                let pb = self.playback.borrow();
                pb.next_token != 0
                    && self.engine.decoding_token() != pb.next_token
                    && self.step_in_queue(&pb, QueueStep::Auto) != StepOutcome::Play(pb.next_cursor)
            };
            if rearm {
                self.playback.borrow_mut().next_token = 0;
                self.engine.set_next(None);
                let arm = {
                    let pb = self.playback.borrow();
                    let settings = self.settings.borrow();
                    pb.playing
                        && (settings.gapless || settings.crossfade > 0.0)
                        && !self.sleep_after_song.get()
                };
                if arm {
                    self.arm_next();
                }
            }
        }
        self.stamp_queue();
        let pb = self.playback.borrow();
        let ahead = pb.queued_ahead();
        let rows: Vec<ui::Track> = pb
            .order
            .iter()
            .skip(pb.cursor + 1)
            .take(QUEUE_ROWS)
            .filter_map(|&i| pb.queue.get(i))
            .map(|song| self.track_row(song))
            .collect();
        // Each entry by its own number, so that the keys know two copies of a song apart (J6).
        let songs = pb.order.iter().skip(pb.cursor).filter_map(|&i| pb.queue.get(i)).map(|song| song.entry).collect();
        drop(pb);
        self.show_queue(songs, rows, ahead);
    }

    /// Updates each queue and up-next row's dimmed state in place where it has changed,
    /// without rebuilding the models (for example when a kept song finishes arriving just
    /// after Offline mode went on).
    pub(crate) fn redraw_queue_unavailable(&self) {
        if self.link_steering() {
            return;
        }
        let offline = self.is_offline();
        let states: Vec<(String, bool)> = {
            let pb = self.playback.borrow();
            pb.order
                .iter()
                .skip(pb.cursor + 1)
                .take(QUEUE_ROWS)
                .filter_map(|&i| pb.queue.get(i))
                .map(|song| (song.id.clone(), crate::ids::not_in_library(song) || offline && !self.plays_offline(song)))
                .collect()
        };
        let gap = self.ui.global::<ui::Player>().get_queue_gap();
        for (place, (id, unavailable)) in states.iter().enumerate() {
            let queue_row = if gap >= 0 && place >= gap as usize { place + 1 } else { place };
            if let Some(mut track) = self.queue_model.row_data(queue_row) {
                if track.id == id.as_str() && std::mem::replace(&mut track.unavailable, *unavailable) != *unavailable {
                    self.queue_model.set_row_data(queue_row, track);
                }
            }
            if place < UP_NEXT_ROWS {
                if let Some(mut track) = self.up_next_model.row_data(place) {
                    if track.id == id.as_str() && std::mem::replace(&mut track.unavailable, *unavailable) != *unavailable {
                        self.up_next_model.set_row_data(place, track);
                    }
                }
            }
        }
    }

    /// Numbers the entries of the queue that have none (`Playback::stamp`), unless the queue is
    /// being looked at or changed just now, when that is left to the next look.
    pub(crate) fn stamp_queue(&self) {
        if let Ok(mut pb) = self.playback.try_borrow_mut() {
            pb.stamp();
        }
    }

    /// Shows what's to come in the queue panel. The first `ahead` rows were queued by hand
    /// and are listed as "Next in queue"; the rest are what's left of the list being played.
    /// `songs` is the whole of it, from the song that plays (`song_numbers`).
    pub fn show_queue(&self, songs: Vec<u64>, mut rows: Vec<ui::Track>, ahead: usize) {
        let place = self.queue_place(self.ui.global::<ui::Player>().get_queue_cursor());
        let was = self.queue_shown.replace(songs);
        let deleted = self.queue_deleted.take();
        let stands = place.map(|place| stands(&was, &self.queue_shown.borrow(), place, deleted.as_ref()));
        let shown = rows.len();
        self.up_next_model.set_vec(rows.iter().take(UP_NEXT_ROWS).cloned().collect::<Vec<_>>());
        // Where one part ends and the other begins there's a heading, which takes a row of
        // its own in the list (a row with no song in it).
        let gap = if ahead > 0 && ahead < rows.len() { ahead as i32 } else { -1 };
        if gap >= 0 {
            rows.insert(ahead, ui::Track::default());
        }
        let player = self.ui.global::<ui::Player>();
        player.set_queued(ahead.min(rows.len()) as i32);
        player.set_queue_gap(gap);
        // The keyboard's row in the queue panel can't be past the end of it, or on the heading.
        let cursor = player.get_queue_cursor().min(rows.len() as i32 - 1);
        // It stays on its song, though: a key is never for one that came under it unasked (C101).
        player.set_queue_cursor(match stands {
            Some(Stands::At(place)) if place < shown => row_of(place, ahead, shown) as i32,
            Some(Stands::Kept) if cursor == gap && gap >= 0 => cursor - 1,
            Some(Stands::Kept) => cursor,
            Some(Stands::At(_) | Stands::Gone) | None => -1,
        });
        self.queue_model.set_vec(rows);
    }

    /// Which entry after the current track a row of the queue panel shows; `None` for the
    /// heading between its two parts.
    fn queue_place(&self, row: i32) -> Option<usize> {
        let gap = self.ui.global::<ui::Player>().get_queue_gap();
        if row < 0 || row == gap {
            return None;
        }
        Some(if gap >= 0 && row > gap { row - 1 } else { row } as usize)
    }

    /// Delete, on a row of the queue panel: the next one may be for the song after it.
    pub(crate) fn delete_queue_row(self: &Rc<Self>, row: i32) {
        if let Some(place) = self.queue_place(row) {
            self.note_queue_delete(place);
            self.remove_upcoming(place);
        }
    }

    /// Delete is pressed on the song `place` entries after the one that plays: noted for the
    /// next drawing of the queue, for that song only (C101, C102).
    pub(crate) fn note_queue_delete(&self, place: usize) {
        self.queue_deleted.set(self.queue_shown.borrow().get(place + 1).copied());
    }

    /// A row of the queue panel was moved `delta` rows (by dragging, or with the keyboard).
    /// The heading counts as a row: a song moved above it joins "Next in queue", and one
    /// moved below it goes back among the rest.
    fn queue_row_moved(self: &Rc<Self>, row: i32, delta: i32) {
        let player = self.ui.global::<ui::Player>();
        let (gap, queued) = (player.get_queue_gap(), player.get_queued());
        let target = row + delta;
        if row < 0 || target < 0 || row == gap {
            return;
        }
        let (from, to, joins) = if gap < 0 {
            // No heading: everything shown is of one kind.
            (row, target, queued > 0)
        } else if row < gap {
            if target < gap { (row, target, true) } else { (row, target - 1, false) }
        } else if target <= gap {
            (row - 1, target, true)
        } else {
            (row - 1, target - 1, false)
        };
        self.move_upcoming(from as usize, to as usize, joins);
        self.keyboard_goes_along(to as usize);
    }

    /// The keyboard goes with a song moved to `to`, if it was on it. Another device's queue is
    /// shown moved when that device has moved it, and the keyboard goes along then
    /// (`show_queue`): until then the neighbour is at `to`, and a key would be for that.
    pub(crate) fn keyboard_goes_along(&self, to: usize) {
        if self.link_steering() { return; }
        let (app, player) = (self.ui.global::<ui::App>(), self.ui.global::<ui::Player>());
        let songs = self.queue_model.row_count() - usize::from(player.get_queue_gap() >= 0);
        if app.get_keys_in_queue() && to < songs {
            player.set_queue_cursor(row_of(to, player.get_queued().max(0) as usize, songs) as i32);
        }
    }

    /// Does `change` to every row showing this song: in the queue, Recently played and the
    /// song list on screen. `change` returns whether it altered the row.
    pub fn each_row_of(&self, id: &str, change: impl FnMut(&mut ui::Track) -> bool) {
        self.each_row(id, |track| track == id, change);
    }

    /// `each_row_of`, for every row showing the same recording, whichever album it is there on:
    /// they share one heart.
    pub fn each_row_like(&self, id: &str, change: impl FnMut(&mut ui::Track) -> bool) {
        self.each_row(id, |track| crate::ids::same(track, id), change);
    }

    fn each_row(&self, id: &str, wanted: impl Fn(&str) -> bool, mut change: impl FnMut(&mut ui::Track) -> bool) {
        let mut apply = |model: &VecModel<ui::Track>, row: usize| {
            if let Some(mut track) = model.row_data(row).filter(|track| wanted(&track.id)) {
                if change(&mut track) {
                    model.set_row_data(row, track);
                }
            }
        };
        // These three are short.
        for model in [&self.queue_model, &self.up_next_model, &self.history_model] {
            for row in 0..model.row_count() {
                apply(model, row);
            }
        }
        // The list on screen can be thousands of rows, so where each recording is in it is noted
        // the first time it's needed.
        let mut places = self.track_places.borrow_mut();
        if places.is_empty() && self.tracks_model.row_count() > 0 {
            for (row, track) in self.tracks_model.iter().enumerate() {
                places.entry(crate::ids::recording(&track.id).into_owned()).or_default().push(row);
            }
        }
        for &row in places.get(&*crate::ids::recording(id)).into_iter().flatten() {
            apply(&self.tracks_model, row);
        }
    }

    /// Applies a like or unlike to every copy of the song the player is showing.
    pub fn song_star_changed(self: &Rc<Self>, id: &str, starred: bool) {
        let player = self.ui.global::<ui::Player>();
        if crate::ids::same(&player.get_track_id(), id) {
            let mut track = player.get_track();
            track.starred = starred;
            player.set_track(track);
            // The like button on the taskbar thumbnail follows too.
            self.sync_tray();
        }
        self.each_row_like(id, |track| std::mem::replace(&mut track.starred, starred) != starred);
        self.suggestion_hearts(Some(id));
    }

    /// Shows, beside every heart of the song `id`, whether its like is still on its way to the
    /// server (C59): quiet, until the server has the newest press.
    pub fn song_like_sign(self: &Rc<Self>, id: &str) {
        let pending = self.like_pending(id);
        let player = self.ui.global::<ui::Player>();
        if crate::ids::same(&player.get_track_id(), id) {
            let mut track = player.get_track();
            if std::mem::replace(&mut track.star_pending, pending) != pending {
                player.set_track(track);
            }
        }
        self.each_row_like(id, |track| std::mem::replace(&mut track.star_pending, pending) != pending);
        self.sync_mini();
    }

    // ---- recently played -----------------------------------------------------------------------

    /// Notes that the current track has started playing.
    pub(crate) fn record_played(self: &Rc<Self>) {
        let Some(song) = self.playback.borrow().current().cloned() else { return };
        let at = chrono::Utc::now().timestamp();
        self.note_shared_recent(&song, at);
        {
            let mut history = self.history.borrow_mut();
            // Reloads of the same track (a seek, a quality change) aren't new plays.
            if history.first().is_some_and(|last| last.song.id == song.id) {
                return;
            }
            history.insert(0, crate::config::Played { song, at });
            history.truncate(HISTORY_LENGTH);
            if let Some((_, _, path)) = self.queue_files() {
                crate::config::save_history(&path, &history);
            }
        }
        self.sync_history();
        self.fetch_lyrics_ahead();
    }

    /// How many entries at the top of the history the panel leaves out: the song playing now
    /// is already shown in the player bar.
    fn history_hidden(&self, history: &[crate::config::Played]) -> usize {
        let pb = self.playback.borrow();
        match (pb.current(), history.first()) {
            (Some(current), Some(last)) if current.id == last.song.id => 1,
            _ => 0,
        }
    }

    pub fn sync_history(self: &Rc<Self>) {
        // The mixes on Home are built from this too.
        let rows: Vec<ui::Track> = self.with_recent(|history| {
            crate::mixes::set_plays(history.iter().map(|played| (played.song.id.clone(), played.at)).collect());
            history.iter().skip(self.history_hidden(history)).map(|played| self.track_row(&played.song)).collect()
        });
        self.history_model.set_vec(rows);
    }

    fn history_song(&self, row: usize) -> Option<Song> {
        self.with_recent(|history| history.get(row + self.history_hidden(history)).map(|played| played.song.clone()))
    }

    /// Plays one song from the history by itself, as if it had been picked on its own: what
    /// follows it is up to autoplay.
    fn play_history(self: &Rc<Self>, row: usize) {
        if let Some(song) = self.history_song(row) {
            self.play_songs(vec![song], 0, "", Asked::Song);
        }
    }

    // ---- remembering the queue between runs ----------------------------------------------------

    pub fn save_queue(&self) {
        // One-host mode: after a stop by the word only the "handed on" mark is written.
        if self.link_mark_pending() || self.link_host_fenced_save("queue files") {
            return;
        }
        let pb = self.playback.borrow();
        // Nobody's (nobody signed in yet, or the sign-in's owner not known): nothing is
        // written or cleared (W7c item 6).
        let Some((queue_file, place_file, _)) = self.queue_files() else { return };
        if pb.queue.is_empty() {
            // Nothing to come back to, unless the saved copy is being held on to (see `leave`).
            if !self.keep_saved_queue.get() {
                if self.queue_saved.replace(0) != 0 {
                    self.update_sharing_waiting();
                }
                self.saver.remove(queue_file);
                self.saver.remove(place_file);
            }
            return;
        }
        // The queue itself is thousands of songs and changes when you change it. Where
        // playback has got to changes all the time and is a few numbers. So they are kept
        // apart: the queue is written only when it's different, and both away from this
        // thread.
        let shape = crate::config::queue_shape(&pb.queue, &pb.order, &pb.context, &pb.source, &pb.origins, &pb.source_list);
        self.shared_queue_progress(shape, pb.cursor);
        let stamp = self.queue_stamp.get();
        let durable = self.shared_queue_needs_keep();
        let changed = self.queue_saved.replace(shape) != shape;
        if changed {
            self.update_sharing_waiting();
        }
        if changed || durable {
            let saved = SavedQueue {
                songs: pb.queue.clone(),
                order: pb.order.clone(),
                cursor: pb.cursor,
                position: pb.position,
                context: pb.context.clone(),
                source: pb.source.clone(),
                origins: pb.origins.clone(),
                stamp,
                source_list: pb.source_list.clone(),
                sharing_generation: self.shared_queue_place(),
            };
            let write = move || serde_json::to_vec(&saved).ok();
            if durable {
                self.saver.write_durable(queue_file.clone(), write);
            } else {
                self.saver.write(queue_file.clone(), write);
            }
        }
        let place = crate::config::QueuePlace {
            shape, cursor: pb.cursor, position: pb.position, stamp, taken: self.queue_owner.taken(),
            handed_mark: self.link_mark_stamp(),
            sharing_generation: self.shared_queue_place(),
        };
        let write = move || serde_json::to_vec(&place).ok();
        if durable {
            self.saver.write_durable(place_file.clone(), write);
            self.shared_queue_kept(queue_file, place_file, shape);
        } else {
            self.saver.write(place_file, write);
        }
    }

    /// Brings back the queue from the last run, paused where it stopped.
    pub fn restore_queue(self: &Rc<Self>) {
        // Anything still on its way to disk gets there first.
        self.saver.flush();
        let Some((queue_file, place_file, _)) = self.queue_files() else { return };
        let Some(mut saved) = SavedQueue::load(&queue_file) else { return };
        let shape =
            crate::config::queue_shape(&saved.songs, &saved.order, &saved.context, &saved.source, &saved.origins, &saved.source_list);
        // Where playback had got to, if that was noted for this same queue.
        let place = crate::config::QueuePlace::load(&place_file);
        let kept_place = place.filter(|place| {
            place.shape == shape && place.cursor < saved.order.len() && place.sharing_generation == saved.sharing_generation
        });
        let local = kept_place.as_ref().is_none_or(|place| place.taken.is_none());
        self.shared_queue_restored(kept_place.as_ref().and_then(|place| place.sharing_generation));
        if let Some(place) = kept_place {
            saved.cursor = place.cursor;
            saved.position = place.position;
            saved.stamp = saved.stamp.max(place.stamp);
            // A queue taken up from another device is still that device's after a restart.
            // (One marked as handed on by a run in which linking existed is this PC's own
            // in a run in which it does not: `nexus_core::handover::restored`.)
            self.queue_owner.restored(nexus_core::handover::restored(place.taken, self.shared_enabled().is_some()));
        }
        self.queue_saved.set(shape);
        {
            let mut pb = self.playback.borrow_mut();
            if !pb.queue.is_empty() {
                return;
            }
            pb.origins = saved.origins;
            pb.origins.resize(saved.songs.len(), None);
            pb.source = saved.source;
            pb.source_list = saved.source_list;
            pb.source_list_emptied = false;
            pb.queue = saved.songs;
            pb.order = saved.order;
            pb.cursor = saved.cursor;
            pb.context = saved.context;
            // (From a file: made safe as a queue from another device is.)
            let length = pb.order.get(pb.cursor).and_then(|&entry| pb.queue.get(entry)).map_or(0, |song| song.duration);
            pb.position = nexus_core::queue::place_in_song(saved.position, length);
            pb.resume_at = pb.position;
            pb.playing = false;
            pb.current_token = 0;
            if local && let Some(song) = pb.current() {
                journal::restore_local(song, pb.position);
            }
        }
        self.whole_queue();
        // A queue saved before changes were timed: the file's own date says when it was.
        let stamp = if saved.stamp > 0 {
            saved.stamp
        } else {
            std::fs::metadata(&queue_file)
                .and_then(|meta| meta.modified())
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|since| since.as_secs() as i64)
                .unwrap_or(0)
        };
        self.queue_stamp.set(stamp);
        // Putting it back isn't a change to pass on.
        self.queue_quiet.set(true);
        self.track_changed();
        self.queue_quiet.set(false);
    }

    pub(crate) fn link_facts(&self) -> nexus_core::link::device::LiveFacts {
        let pb = self.playback.borrow();
        let queue_number = self.queue_number.get();
        let sounding = pb.playing && pb.stuck_ticks < 6 && self.engine.sounding().is_some_and(|(token, _)|
            token != 0 && (token == pb.current_token || token == pb.next_token));
        nexus_core::link::device::LiveFacts {
            queue_number,
            playing: pb.playing,
            sounding_queue: sounding.then_some(queue_number),
            can_set_volume: true,
            accepts_control: self.client().is_some(),
        }
    }

    pub(crate) fn link_sound(&self, now_ms: u64) -> Option<nexus_core::link::message::SoundSample> {
        let mut pb = self.playback.borrow_mut();
        let output = self.engine.link_output_sample(pb.current_token);
        let tick = SoundTick {
            now_ms,
            has_entry: pb.current().is_some(),
            playing: pb.playing,
            current: pb.current_token,
            next: pb.next_token,
            decoder_finished: output.as_ref().is_some_and(|sample| sample.decoder_finished),
            output: output.map(|sample| sample.position),
            server_wait: pb.waiting_for_server,
        };
        let current = tick.current;
        pb.link_sound.observe(tick);
        pb.link_sound.sample(current)
    }

    /// Where the sound of the current song is, in milliseconds, and whether it is coming out.
    pub(crate) fn jam_sound(&self) -> (u64, bool) {
        let pb = self.playback.borrow();
        let heard = self.engine.sounding().filter(|(token, _)| *token != 0 && *token == pb.current_token);
        let seconds = heard.map_or(pb.position, |(_, seconds)| seconds);
        ((seconds.max(0.0) * 1_000.0) as u64, pb.playing && pb.stuck_ticks < 6 && heard.is_some())
    }

    /// One-host mode's view of the output: whether the player means to play, the tracks it
    /// means (current and the one run on into), and the output's place now.
    pub(crate) fn link_output(&self) -> (bool, [u64; 2], Option<Option<(u64, f64)>>) {
        let pb = self.playback.borrow();
        (pb.playing, [pb.current_token, pb.next_token], self.engine.output_sample())
    }

    pub(crate) fn link_catch_up(self: &Rc<Self>) -> bool {
        let Some((token, position)) = self.engine.sounding() else { return false };
        let advanced = token != 0 && self.playback.borrow().next_token == token;
        if advanced {
            let _choice = self.begin_player_action(Who::Nobody, true);
            self.on_engine_event(Event::Started(token));
            self.link.caught.set(token);
        }
        let mut pb = self.playback.borrow_mut();
        if pb.playing && pb.current_token == token {
            pb.position = nexus_core::queue::place_in_song(position, pb.current().map_or(0, |song| song.duration));
        }
        advanced
    }

    pub(crate) fn link_shuffle(self: &Rc<Self>, on: bool) {
        self.apply_shuffle(on, Durable::InPassing, false);
    }

    pub(crate) fn link_repeat(self: &Rc<Self>, mode: u8) {
        self.repeat_saving(mode, Durable::InPassing);
    }

    pub(crate) fn link_adopt(
        self: &Rc<Self>, songs: Vec<Song>, start: usize, queued: usize, position: f64, context: &str, play: bool,
        list: Option<SourceList>,
    ) {
        if songs.is_empty() || self.client().is_none() {
            return;
        }
        let _choice = self.way_in(Who::Here, What::Playing);
        if self.ways.whose() == Some(Who::Elsewhere) {
            self.queue_from_elsewhere();
        }
        self.replace_queue_at(songs, start, position, queued, context);
        self.playback.borrow_mut().link_source = list;
        self.sync_playing();
        if play {
            self.set_playing_here(true);
        } else {
            // Held paused: nothing of what was here before goes on sounding, nor does what was
            // heard by itself, after which the music would go on.
            self.silence_samples();
            self.engine.set_playing(false);
            self.engine.stop();
            self.sync_transport();
        }
    }

    pub(crate) fn shared_sounding(&self) -> bool {
        let player = self.playback.borrow();
        player.playing && self.engine.position().is_some_and(|(token, _)| token == player.current_token)
    }

    /// Puts a queue from another device in place of this one, paused at `position` seconds
    /// into the song at `cursor`.
    pub(crate) fn replace_queue_at(self: &Rc<Self>, mut songs: Vec<Song>, cursor: usize, position: f64, queued: usize, context: &str) {
        if songs.is_empty() {
            return;
        }
        journal::stop(Stopped::AnotherChoice);
        let _way = self.way_in(Who::Nobody, What::Playing);
        {
            let mut pb = self.playback.borrow_mut();
            pb.journal_autoplay.clear();
            pb.journal_from = None;
            pb.journal_generation = journal::generation();
            pb.origins = vec![None; songs.len()];
            pb.source.clear();
            pb.source_list.clear();
            pb.source_list_emptied = false;
            pb.order = (0..songs.len()).collect();
            pb.cursor = cursor.min(songs.len() - 1);
            // Where in the song: a number that came from another device, or from the
            // server's saved queue, and is made safe here, where every such queue comes in.
            let position = nexus_core::queue::place_in_song(position, songs[pb.cursor].duration);
            let manual = (pb.cursor + 1)..=(pb.cursor + queued);
            for (index, song) in songs.iter_mut().enumerate() {
                song.queued = manual.contains(&index);
            }
            pb.queue = songs;
            pb.carry_requests();
            pb.context = context.to_owned();
            pb.position = position;
            pb.resume_at = position;
            pb.playing = false;
            pb.current_token = 0;
            pb.next_token = 0;
            pb.passable_offline = false;
        }
        self.whole_queue();
        self.queue_quiet.set(true);
        self.track_changed();
        self.queue_quiet.set(false);
    }

    /// **A whole queue is in the player in place of what was there** (or the player has
    /// been emptied): it has a new number. The one place the number moves.
    fn whole_queue(&self) {
        {
            let mut pb = self.playback.borrow_mut();
            pb.link_source = None;
            pb.numbered_anew();
        }
        self.discard_queue_undo();
        self.link_clear_mark();
        self.queue_number.set(self.queue_number.get() + 1);
    }

    // ---- lyrics --------------------------------------------------------------------------------

    pub(crate) fn reset_lyrics_scroll(&self) {
        let lyrics = self.ui.global::<ui::Lyrics>();
        lyrics.set_top_rev(lyrics.get_top_rev().wrapping_add(1));
    }

    /// The song whose lyrics belong on screen: the followed host's song while following,
    /// else this PC's own playing song.
    fn lyrics_song_id(&self) -> Option<String> {
        if self.link_steering() {
            self.link_host_song()
        } else {
            self.playback.borrow().current().map(|song| song.id.clone()).filter(|id| !id.is_empty())
        }
    }

    pub fn load_lyrics(self: &Rc<Self>) {
        self.look_up_lyrics(0);
    }

    /// `again`: how many times the page has asked by itself since it was opened, with this one.
    /// Then what stands there stays until there is an answer.
    fn look_up_lyrics(self: &Rc<Self>, again: u32) {
        let lyrics = self.ui.global::<ui::Lyrics>();
        let Some(song_id) = self.lyrics_song_id() else {
            let had_song = !self.lyrics.borrow().song_id.is_empty();
            *self.lyrics.borrow_mut() = LyricsState::default();
            lyrics.set_lines(ModelRc::default());
            if had_song {
                self.reset_lyrics_scroll();
            }
            let status = if self.link_steering() && self.ui.global::<ui::Player>().get_has_track() {
                "Looking for lyrics…"
            } else {
                "Play a song to see its lyrics"
            };
            lyrics.set_status(status.into());
            lyrics.set_note("".into());
            return;
        };
        let same_song = {
            let state = self.lyrics.borrow();
            if state.song_id == song_id && !state.unasked {
                return;
            }
            state.song_id == song_id
        };
        *self.lyrics.borrow_mut() = LyricsState { song_id: song_id.clone(), again, ..Default::default() };
        if !same_song && self.ui.global::<ui::Player>().get_track_id().as_str() != song_id {
            self.reset_lyrics_scroll();
        }
        // What's kept from the last time the server was asked shows at once.
        let dir = self.lyrics_dir();
        let had = dir.as_ref().and_then(|dir| crate::lyrics::kept(dir, &song_id)).map(|kept| kept.lyrics);
        match &had {
            Some(kept) => self.show_lyrics(kept.clone()),
            None if again > 0 => {}
            None => {
                lyrics.set_lines(ModelRc::default());
                lyrics.set_status("Looking for lyrics…".into());
                lyrics.set_note("".into());
            }
        }
        // The server is asked all the same: for a first look, or in case they've changed.
        let id = song_id.clone();
        self.request(
            move |client| crate::lyrics::ask(client, dir.as_deref(), &id),
            move |ctl, result| {
                if ctl.lyrics.borrow().song_id != song_id {
                    return;
                }
                match result {
                    // Only redrawn if they differ, so the page isn't disturbed for nothing.
                    Ok(found) => {
                        if had.as_ref() != Some(&found) {
                            ctl.show_lyrics(found);
                        }
                    }
                    // The server couldn't be asked: what's kept stays. With nothing kept that is
                    // what is said, and nothing of what the server has. (Lines on screen are not
                    // drawn anew for another look.)
                    Err(_) => {
                        {
                            let mut state = ctl.lyrics.borrow_mut();
                            state.unasked = !matches!(had, Some(Some(_)));
                            state.again_ms = (state.unasked && again < LYRICS_AGAIN_MOST)
                                .then(|| ctl.list_now_ms() + (LYRICS_AGAIN_MS << again));
                        }
                        if had.is_none() {
                            ctl.no_lyrics(NO_LYRICS_HERE, if ctl.is_offline() { LYRICS_OFFLINE } else { LYRICS_UNASKED });
                        }
                    }
                }
            },
        );
    }

    /// Stops any in-flight `fetch_lyrics_ahead` job before its next song.
    pub(crate) fn stop_lyrics_ahead(&self) {
        let mut ahead = self.lyrics_ahead.lock().unwrap();
        ahead.latest = ahead.latest.wrapping_add(1);
    }

    /// Account entered or left: stop any older prefetch and forget which songs were asked.
    pub(crate) fn reset_lyrics_ahead(&self) {
        {
            let mut ahead = self.lyrics_ahead.lock().unwrap();
            ahead.latest = ahead.latest.wrapping_add(1);
            ahead.turn = self.turn.get();
            ahead.done.clear();
            ahead.rest_until = None;
        }
        self.lyrics_asked.borrow_mut().clear();
    }

    /// Fetches the lyrics of the song playing and the next few in the queue, so they're
    /// on hand before anyone opens them (called on queue changes and every 4 s by `keep_ahead`,
    /// also while paused). Each song is asked about once a session; opening its lyrics asks again.
    /// A server error for one song (`Server` or `NotSubsonic`) counts as asked and moves on; any
    /// other failure (no answer, proxy error, or rate limit) stops, leaves the song unasked, and
    /// rests for 60 s (or `busy_for()` if longer), cleared on sign-in. A newer queue or going
    /// offline stops an earlier job before its next song, leaving unasked songs free for later.
    pub fn fetch_lyrics_ahead(self: &Rc<Self>) {
        const AHEAD: usize = 5;
        const FRESH: Duration = Duration::from_secs(24 * 3600);
        const REST_AFTER_FAIL: Duration = Duration::from_secs(60);
        let turn = self.turn.get();
        let (job, in_flight, rest_until) = {
            let mut ahead = self.lyrics_ahead.lock().unwrap();
            ahead.latest = ahead.latest.wrapping_add(1);
            self.lyrics_asked.borrow_mut().extend(ahead.done.drain(..));
            (ahead.latest, ahead.in_flight.clone(), ahead.rest_until)
        };
        if self.is_offline() || rest_until.is_some_and(|until| Instant::now() < until) {
            return;
        }
        let (Some(client), Some(dir)) = (self.client(), self.lyrics_dir()) else { return };
        if client.busy_for().is_some() {
            return;
        }
        let wanted: Vec<String> = {
            let pb = self.playback.borrow();
            let asked = self.lyrics_asked.borrow();
            let mut seen = std::collections::HashSet::new();
            pb.order
                .iter()
                .skip(pb.cursor)
                .take(AHEAD + 1)
                .filter_map(|&i| pb.queue.get(i))
                .filter(|song| !song.id.is_empty())
                .filter(|song| !asked.contains(&song.id) && in_flight.as_deref() != Some(song.id.as_str()))
                .filter(|song| seen.insert(song.id.clone()))
                .map(|song| song.id.clone())
                .collect()
        };
        if wanted.is_empty() {
            return;
        }
        let ahead = std::sync::Arc::clone(&self.lyrics_ahead);
        // (Not among the pages: for a song without any the server may look elsewhere, for seconds.)
        self.lyrics_pool.spawn(move || {
            for id in wanted {
                if ahead.lock().unwrap().latest != job || client.is_offline() {
                    break;
                }
                // Asked lately and it had some: no need. One that had none is asked about
                // again, since lyrics get added to a library after the songs do.
                if crate::lyrics::kept(&dir, &id).is_some_and(|kept| kept.lyrics.is_some() && kept.age < FRESH) {
                    let mut state = ahead.lock().unwrap();
                    if state.turn == turn {
                        state.done.push(id);
                    }
                    continue;
                }
                {
                    let mut state = ahead.lock().unwrap();
                    if state.latest != job || client.is_offline() {
                        break;
                    }
                    state.in_flight = Some(id.clone());
                }
                let asked = crate::lyrics::ask(&client, Some(&dir), &id);
                let count_asked = match &asked {
                    Ok(_) | Err(ApiError::NotSubsonic(_)) => true,
                    Err(err @ ApiError::Server { .. }) => !err.sign_in_refused(),
                    Err(_) => false,
                };
                {
                    let mut state = ahead.lock().unwrap();
                    state.in_flight = None;
                    if state.turn == turn {
                        if count_asked {
                            state.done.push(id);
                        } else {
                            let wait = client.busy_for().map_or(REST_AFTER_FAIL, |left| left.max(REST_AFTER_FAIL));
                            let until = Instant::now() + wait;
                            state.rest_until = Some(state.rest_until.map_or(until, |had| had.max(until)));
                        }
                    }
                }
                if !count_asked {
                    break;
                }
            }
            crate::controller::post(move |ctl| {
                if ctl.turn.get() == turn {
                    let mut ahead = ctl.lyrics_ahead.lock().unwrap();
                    ctl.lyrics_asked.borrow_mut().extend(ahead.done.drain(..));
                }
            });
        });
    }

    fn show_lyrics(self: &Rc<Self>, found: Option<Lyrics>) {
        let lyrics = self.ui.global::<ui::Lyrics>();
        let Some(found) = found else {
            return self.no_lyrics(NO_LYRICS, "Your music server doesn't have any for it.");
        };
        let timed = found.synced && found.line.iter().all(|l| l.start.is_some());
        let rows: Vec<ui::LyricLine> = found
            .line
            .iter()
            .map(|line| ui::LyricLine {
                text: line.value.trim().into(),
                time: line.start.map(|ms| ms as f32 / 1000.0).unwrap_or(-1.0),
            })
            .collect();
        {
            let mut state = self.lyrics.borrow_mut();
            state.times = if timed {
                found.line.iter().map(|l| l.start.unwrap_or(0) as f64 / 1000.0).collect()
            } else {
                Vec::new()
            };
            state.active = -1;
        }
        lyrics.set_timed(timed);
        lyrics.set_active(-1);
        lyrics.set_lines(ModelRc::new(VecModel::from(rows)));
        lyrics.set_status("".into());
    }

    /// `heading`: what is known (`NO_LYRICS`, `NO_LYRICS_HERE`). `note`: why there are none.
    fn no_lyrics(&self, heading: &str, note: &str) {
        // Whatever was on screen belonged to another song: take it away.
        {
            let mut state = self.lyrics.borrow_mut();
            state.times.clear();
            state.active = -1;
        }
        let lyrics = self.ui.global::<ui::Lyrics>();
        lyrics.set_lines(ModelRc::default());
        lyrics.set_timed(false);
        lyrics.set_active(-1);
        lyrics.set_status(heading.into());
        lyrics.set_note(note.into());
    }

    /// The server can be asked again: about the lyrics on screen too, if it couldn't be before.
    pub(crate) fn ask_for_lyrics_again(self: &Rc<Self>) {
        if self.lyrics.borrow().unasked && matches!(self.current_route(), Some(Route::Lyrics | Route::NowPlaying)) {
            self.load_lyrics();
        }
    }

    /// The same, when nothing says that it can be asked again: the lyrics were all it gave no answer
    /// about. The open page asks a few times by itself. Not offline (its return is seen elsewhere,
    /// `came_online`), nor while the server refuses calls.
    fn tick_lyrics(self: &Rc<Self>) {
        let (due, again) = {
            let state = self.lyrics.borrow();
            (state.unasked && state.again_ms.is_some_and(|at| self.list_now_ms() >= at), state.again + 1)
        };
        if due && !self.is_offline() && matches!(self.current_route(), Some(Route::Lyrics | Route::NowPlaying))
            && self.client().is_some_and(|client| client.busy_for().is_none())
        {
            self.look_up_lyrics(again);
        }
    }

    pub(crate) fn follow_lyrics(&self, position: f64) {
        let mut state = self.lyrics.borrow_mut();
        if state.times.is_empty() {
            return;
        }
        // The last line whose start time has passed.
        let active = state.times.partition_point(|&t| t <= position + 0.15) as i32 - 1;
        if active != state.active {
            state.active = active;
            self.ui.global::<ui::Lyrics>().set_active(active);
        }
    }

    // ---- callbacks from the interface ----------------------------------------------------------

    pub fn wire_playback(self: &Rc<Self>) {
        let player = self.ui.global::<ui::Player>();
        player.on_toggle(|| {
            with(|ctl| ctl.toggle_play());
        });
        player.on_set_playing(|playing| {
            with(|ctl| ctl.set_playing(playing));
        });
        player.on_next(|| {
            with(|ctl| ctl.next_track());
        });
        player.on_previous(|| {
            with(|ctl| ctl.previous_track());
        });
        player.on_seek(|seconds| {
            with(|ctl| ctl.seek(seconds as f64));
        });
        player.on_set_volume(|volume| {
            with(|ctl| ctl.set_volume(volume));
        });
        player.on_change_volume(|delta| {
            with(|ctl| {
                if !ctl.link_change_volume(delta) {
                    let volume = if crate::link::one_host() {
                        ctl.playback.borrow().volume
                    } else {
                        ctl.ui.global::<ui::Player>().get_volume()
                    };
                    ctl.set_volume((volume + delta).clamp(0.0, 1.0));
                }
            });
        });
        player.on_seek_by(|seconds| {
            with(|ctl| {
                if ctl.guest_takes(Control::SeekBy { ms: (seconds * 1_000.0) as i64 }) {
                    return;
                }
                // C58 V2: in the window a seek takes no press, as the seek bar.
                if ctl.link_window() {
                    return;
                }
                if crate::link::one_host() && ctl.link_host_seek_by(f64::from(seconds)) {
                    return;
                }
                let (position, duration) = {
                    if !crate::link::one_host() && ctl.link_controls_remote() {
                        let player = ctl.ui.global::<ui::Player>();
                        (f64::from(player.get_position()), f64::from(player.get_duration()))
                    } else {
                        let local = ctl.playback.borrow();
                        (local.position, local.current().map_or(0.0, |song| f64::from(song.duration)))
                    }
                };
                // A song of unknown length has nowhere to move about in.
                if duration > 0.0 {
                    ctl.seek((position + seconds as f64).clamp(0.0, (duration - 1.0).max(0.0)));
                } else if crate::link::one_host() {
                    ctl.host_local_seek_unavailable();
                }
            });
        });
        player.on_queue_remove(|index| {
            with(|ctl| ctl.delete_queue_row(index));
        });
        player.on_toggle_mute(|| {
            with(|ctl| {
                if ctl.link_mute() {
                    return;
                }
                {
                    let mut pb = ctl.playback.borrow_mut();
                    ctl.came_in(Who::Here, What::Manner);
                    pb.muted = !pb.muted;
                    ctl.settings.borrow_mut().muted = pb.muted;
                }
                ctl.sync_transport();
            });
        });
        player.on_toggle_shuffle(|| {
            with(|ctl| ctl.toggle_shuffle());
        });
        player.on_cycle_repeat(|| {
            with(|ctl| ctl.cycle_repeat());
        });
        player.on_open_mini(|| {
            with(|ctl| ctl.open_mini());
        });
        player.on_toggle_star(|| {
            with(|ctl| ctl.toggle_current_star());
        });
        player.on_queue_activated(|index| {
            with(|ctl| {
                if let Some(place) = ctl.queue_place(index) {
                    ctl.jump_to_upcoming(place);
                }
            });
        });
        player.on_queue_menu(|index, x, y| {
            with(|ctl| {
                // -1 is the song that's playing.
                if index < 0 {
                    ctl.open_queue_menu(-1, x, y);
                } else if let Some(place) = ctl.queue_place(index) {
                    ctl.open_queue_menu(place as i32, x, y);
                }
            });
        });
        player.on_clear_queue(|queued, keyboard| {
            with(|ctl| ctl.clear_upcoming(queued, keyboard));
        });
        player.on_continue_here(|| {
            with(|ctl| {
                if !ctl.guest_takes_or(Control::List, |ctl| ctl.continue_here()) {
                    ctl.continue_here();
                }
            });
        });
        player.on_save_queue(|| {
            with(|ctl| {
                // What's playing and everything after it, in the order it will play.
                if ctl.guest_takes(Control::NotInAJam) || ctl.link_steering() {
                    return;
                }
                let songs: Vec<Song> = {
                    let pb = ctl.playback.borrow();
                    pb.order.iter().skip(pb.cursor).filter_map(|&i| pb.queue.get(i)).filter(|s| !s.id.is_empty()).cloned().collect()
                };
                if !songs.is_empty() {
                    ctl.prompt_new_playlist(songs);
                }
            });
        });
        player.on_queue_moved(|index, delta| {
            with(|ctl| ctl.queue_row_moved(index, delta));
        });
        player.on_queue_dragged(|index, delta, revision| {
            with(|ctl| {
                if revision == ctl.ui.global::<ui::Player>().get_queue_revision() {
                    ctl.queue_row_moved(index, delta);
                } else {
                    ctl.toast(nexus_core::link::words::STEERING_VIEW_CHANGED);
                }
            });
        });
        player.on_choose_sleep(|x, y| {
            with(|ctl| ctl.open_sleep_menu(x, y));
        });
        player.on_history_activated(|index| {
            with(|ctl| ctl.play_history(index as usize));
        });
        player.on_history_menu(|index, x, y| {
            with(|ctl| {
                if let Some(song) = ctl.history_song(index as usize) {
                    ctl.open_song_menu(song, x, y);
                }
            });
        });
    }

    // ---- playing from the page on screen -------------------------------------------------------

    /// `index` is the row that was chosen, in the order the page is showing.
    pub fn play_page_track(self: &Rc<Self>, index: usize) {
        if self.current_route() == Some(Route::Requests) {
            return self.open_request_row(index);
        }
        let songs = self.visible_songs();
        // A row that only names a song (one an import couldn't find) has nothing to play.
        if songs.get(index).is_some_and(|song| song.id.is_empty()) {
            if self.page.borrow().looked_up {
                self.toast(crate::ids::NOT_IN_LIBRARY);
                // It may have come in since this PC's copy of the library was read.
                self.library_wanted();
            }
            return;
        }
        // From a search, what's wanted is that song and then more like it, not whatever else
        // happened to match the words.
        if let Some(Route::Search(query)) = self.current_route() {
            if let Some(song) = songs.get(index).cloned() {
                return self.play_radio(song, &query);
            }
        }
        let context = self.page.borrow().context.clone();
        self.playing_from_page();
        if index < songs.len() {
            // Starting from a chosen song plays the list in order, even with shuffle on.
            self.play_songs_from(songs, index, &context);
        }
    }

    /// Notes that the next thing played is the page on screen, as it's shown, so its rows
    /// can be matched to the queue.
    fn playing_from_page(&self) {
        let key = self.current_route().map(|route| route.cache_key()).unwrap_or_default();
        let rows = (0..self.tracks_model.row_count()).filter_map(|row| self.song_index(row)).collect();
        let list = self.page.borrow().songs.iter().map(|song| song.id.clone()).collect();
        self.play_from.replace(Some(PlayFrom { key, rows, list }));
    }

    /// Marks the row that's playing, if the page on screen is where it was played from.
    pub fn sync_playing(&self) {
        let playing = {
            let pb = self.playback.borrow();
            let key = self.current_route().map(|route| route.cache_key()).unwrap_or_default();
            // Play buttons for the list the queue came from pause and resume it.
            let jam = self.in_a_jam();
            let remote = self.link_steering() && !jam;
            let source = if jam {
                String::new()
            } else if remote {
                self.link_source_key().unwrap_or_default()
            } else if pb.current().is_some() {
                pb.link_source.as_ref().map_or_else(|| pb.source.clone(), SourceList::route_key)
            } else {
                String::new()
            };
            let this_list = !source.is_empty() && source == key;
            self.ui.global::<ui::App>().set_playing_source(source.into());
            self.ui.global::<ui::View>().set_playing_here(this_list);
            let host_song = if remote { self.link_host_song() } else { None };
            let taken = taken_song(remote, pb.link_source.is_some(), pb.current_origin(), pb.current().map(|song| song.id.as_str()));
            row_to_mark(this_list, remote || taken.is_some(), pb.current_origin(), host_song.as_deref().or(taken), &self.page.borrow().songs)
        };
        for row in 0..self.tracks_model.row_count() {
            let Some(mut track) = self.tracks_model.row_data(row) else { continue };
            let is_playing = playing.is_some() && self.song_index(row) == playing;
            if track.playing != is_playing {
                track.playing = is_playing;
                self.tracks_model.set_row_data(row, track);
            }
        }
    }

    /// Tells the queue how the list `key` stands now. If that's the list the queue was
    /// started from and it has changed (songs added, removed or moved, here or on another
    /// device), the queue follows: see `follow_list`.
    pub fn source_list_now(self: &Rc<Self>, key: &str, songs: &[Song]) {
        // Aurral empties a flow before it fills it again: read just then, it says nothing, as for its
        // downloads (`Flows`). The queue follows once there are songs in it. One that stays empty
        // leaves the queue to play out, as a playlist that was deleted does.
        if songs.is_empty() && key.strip_prefix("playlist:").is_some_and(nexus_core::playlists::read_only) {
            return;
        }
        {
            let pb = self.playback.borrow();
            // (A queue from before lists were kept has nothing to compare with.)
            if key.is_empty() || pb.source != key || pb.queue.is_empty() || !pb.knows_its_list() {
                return;
            }
            if pb.source_list.len() == songs.len() && pb.source_list.iter().zip(songs).all(|(id, song)| *id == song.id) {
                return;
            }
        }
        let ids: Vec<String> = songs.iter().map(|song| song.id.clone()).collect();
        let view = self.order_for(key, songs);
        self.came_in(Who::Nobody, What::Playing);
        {
            let mut pb = self.playback.borrow_mut();
            let (moved, arrivals) = compare_lists(&pb.source_list, &ids);
            let lineup = Lineup {
                songs: std::mem::take(&mut pb.queue),
                origins: std::mem::take(&mut pb.origins),
                order: std::mem::take(&mut pb.order),
                cursor: pb.cursor,
            };
            let offline = self.is_offline();
            // Offline, a song that can't play can't join the queue; nor, ever, an entry
            // with no song of the library behind it.
            let song_at = |place: usize| songs.get(place).filter(|song| !crate::ids::not_in_library(song) && (!offline || self.plays_offline(song))).cloned();
            let turn = pb.turn;
            let lost = pb.lost_place.filter(|&(noted, _)| noted == turn).map(|(_, lost)| lost);
            let (lineup, lost) = follow_list(lineup, pb.shuffle, &pb.source_list, &moved, &arrivals, &view, lost, &song_at, &mut |n| fastrand::usize(..n.max(1)));
            pb.lost_place = lost.map(|lost| (turn, lost));
            pb.queue = lineup.songs;
            pb.origins = lineup.origins;
            pb.order = lineup.order;
            pb.cursor = lineup.cursor;
            pb.source_list_emptied = ids.is_empty();
            pb.source_list = ids;
        }
        // What plays next may have changed; this also redraws and saves the queue.
        self.next_changed();
        self.sync_playing();
    }

    /// Plays `songs` beginning with the one at `index`; with shuffle on, that song goes first.
    fn play_songs_from(self: &Rc<Self>, songs: Vec<Song>, index: usize, context: &str) {
        self.play_songs(songs, index, context, Asked::Song);
    }

    /// Whether the queue was started from the list with this route key.
    pub fn is_playing_from(&self, key: &str) -> bool {
        // A Jam plays from no list of this person's.
        if self.in_a_jam() {
            return false;
        }
        if self.link_steering() {
            return self.link_source_key().as_deref() == Some(key);
        }
        let pb = self.playback.borrow();
        !key.is_empty() && pb.current().is_some()
            && pb.link_source.as_ref().map_or_else(|| pb.source == key, |list| list.route_key() == key)
    }

    /// The page's play button: plays its list from the top, or shuffled if the list is set
    /// to shuffle. If the list is already what's playing, it pauses or resumes instead.
    pub fn play_page(self: &Rc<Self>, playing: bool) {
        // If this page's list is what's playing, the button pauses and resumes it.
        let key = self.current_route().map(|route| route.cache_key()).unwrap_or_default();
        // (In a Jam no page is the one that plays: a Pause here is of one drawn before it.)
        if self.in_a_jam() && !playing || self.link_controls_list(&key, playing) {
            return;
        }
        if !playing || self.is_playing_from(&key) {
            return self.set_playing(playing);
        }
        let (source, context, local_page) = {
            let page = self.page.borrow();
            (page.play.clone(), page.context.clone(), page.local)
        };
        // A sorted or filtered list plays as it's shown.
        let songs = self.visible_songs();
        match source {
            crate::pages::PlaySource::Songs => {
                self.playing_from_page();
                self.play_songs(songs, 0, &context, Asked::List)
            }
            crate::pages::PlaySource::Albums(ids) => {
                let key = self.current_route().map(|route| route.cache_key()).unwrap_or_default();
                let choice = self.link_choice();
                let use_local = local_page || self.settings.borrow().offline;
                let downloads = if use_local { self.downloads.borrow().songs() } else { Vec::new() };
                self.request(
                    move |client| {
                        if use_local {
                            return Ok(crate::pages::local_albums_songs(crate::search::current().as_deref(), &downloads, &ids));
                        }
                        let mut all = Vec::new();
                        for id in ids.iter().take(40) {
                            all.extend(client.album(id)?.songs);
                        }
                        Ok(all)
                    },
                    move |ctl, result| match result {
                        _ if !ctl.link_choice_done(choice) => {}
                        Ok(all) => {
                            // Played from this page, though its rows aren't these songs.
                            ctl.play_from.replace(Some(PlayFrom { key, rows: Vec::new(), list: Vec::new() }));
                            ctl.play_songs(all, 0, &context, Asked::List)
                        }
                        Err(e) => {
                            ctl.toast(e.to_string())
                        }
                    },
                );
            }
        }
    }
}

/// By what a whole conversion of it is known, asked for at this bit rate.
pub fn least(song: &Song, bitrate: u32) -> Least {
    Least { seconds: song.duration, kbps: if song.bit_rate > 0 { bitrate.min(song.bit_rate) } else { bitrate } }
}

/// Whether a song is asked for as the server has it: `native` (the app can play the file as it
/// is), and no limit, or a bit rate that is known and within it. Anything else is asked for as
/// an MP3 (the contract, 2.3; one rule for playing and downloading).
pub fn as_stored(native: bool, cap: u32, bit_rate: u32) -> bool {
    native && (cap == 0 || (bit_rate > 0 && bit_rate <= cap))
}

/// The form a song is streamed in: the bit rate to ask for (0 for the file as it is) and
/// the kind of file that comes back. `cap` is the bit rate limit in Settings, 0 for none.
fn stream_form(native: bool, cap: u32, song: &Song) -> (u32, String) {
    if as_stored(native, cap, song.bit_rate) {
        (0, song.suffix.to_lowercase())
    } else {
        (if cap == 0 { 320 } else { cap }, "mp3".into())
    }
}

/// The gain to apply to a song so it lands at the chosen loudness, from its ReplayGain tags.
/// `album_run` says the song is playing as part of its album (see `in_album_order`).
fn level_gain(settings: &Settings, song: &Song, album_run: bool) -> f32 {
    if !settings.normalize {
        return 1.0;
    }
    let (_, offset) = VOLUME_LEVELS[(settings.volume_level as usize).min(VOLUME_LEVELS.len() - 1)];
    // A song with no tags to go by is treated as if its tag said a set amount, about what a
    // typical song's does, so it doesn't jump out among tagged ones. Never turned up: nothing
    // says how much room its peaks leave. (0 leaves such songs exactly as they are.)
    let untagged = if settings.untagged_db < 0.0 { 10f32.powf((settings.untagged_db + offset) / 20.0).min(1.0) } else { 1.0 };
    let Some(tags) = song.replay_gain.as_ref() else { return untagged };
    // Album gain turns a whole album up or down by one amount, keeping its songs in
    // proportion; it falls back to the song's own value when the album one is missing.
    let by_album = match settings.level_mode {
        1 => false,
        2 => true,
        _ => album_run,
    };
    let (gain_db, peak) = match (by_album, tags.album_gain) {
        (true, Some(album_gain)) => (album_gain, tags.album_peak.or(tags.track_peak)),
        _ => match tags.track_gain {
            Some(track_gain) => (track_gain, tags.track_peak),
            None => return untagged,
        },
    };
    let gain = 10f32.powf((gain_db + offset) / 20.0);
    // Quiet and Normal never push a track's peaks past full scale. Loud may, by up to 3 dB,
    // and the limiter rounds those peaks off: that's the quality cost of the Loud setting.
    let peak = peak.filter(|p| *p > 0.0).unwrap_or(1.0);
    let headroom = if settings.volume_level >= 2 { 1.41 } else { 1.0 };
    gain.min(headroom / peak)
}

/// MARK 2b: the song `current` of a queue taken from another device (`taken_list`: the list it
/// came with), to be found on that list's page by id as the host's is. Such a queue has no
/// place in the list (`origin`) for its songs; following a host (`remote`), the host's song
/// decides instead.
fn taken_song<'a>(remote: bool, taken_list: bool, origin: Option<usize>, current: Option<&'a str>) -> Option<&'a str> {
    current.filter(|_| !remote && taken_list && origin.is_none())
}

/// Which song of the page's list `songs` is marked as playing (by its place in the list), if
/// the page is the list playing (`this_list`). Playing here, it is the place the queue's song
/// came from. Another device the host (`remote`), it is the host's song `host_song`, found by
/// its id: only if it is in the list once, since the host's state does not say which place a
/// song listed twice is playing from (MARK).
fn row_to_mark(this_list: bool, remote: bool, origin: Option<usize>, host_song: Option<&str>, songs: &[Song]) -> Option<usize> {
    if !this_list {
        return None;
    }
    if !remote {
        return origin;
    }
    let song = host_song?;
    let mut places = songs.iter().enumerate().filter(|(_, listed)| listed.id == song).map(|(place, _)| place);
    places.next().filter(|_| places.next().is_none())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::subsonic::ReplayGain;

    fn song(gain: f32, peak: f32) -> Song {
        Song {
            replay_gain: Some(ReplayGain {
                track_gain: Some(gain),
                album_gain: Some(gain - 5.0),
                track_peak: Some(peak),
                album_peak: Some(peak),
            }),
            ..Default::default()
        }
    }

    fn named(id: &str) -> Song {
        Song { id: id.to_string(), ..Default::default() }
    }

    /// "Your stats" names every song that was heard, also those this PC's copy of the library
    /// doesn't have (a flow's own songs never are): those are rows with no id. Playing from the
    /// list leaves them out, whichever song it begins with.
    #[test]
    fn rows_that_only_name_a_song_never_get_into_the_queue() {
        let _event_loop = crate::controller::test_loop::take();
        let dir = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-named-only")));
        let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
        ctl.set_test_client(crate::subsonic::Client::new("http://127.0.0.1:9", "walker", "made-up"));
        ctl.open_stats_fixture(0);
        let heard = |songs: &[&str]| {
            let songs = songs.iter().map(|id| Song { title: format!("Low tide {id}"), ..named(id) }).collect();
            ctl.apply_page(crate::pages::PageData { songs, local: true, ..Default::default() }, 0.0);
        };
        let queue = || {
            let pb = ctl.playback.borrow();
            let songs: Vec<_> = pb.queue.iter().map(|song| song.id.clone()).collect();
            (songs, pb.origins.clone(), pb.current().map(|song| song.id.clone()).unwrap_or_default())
        };
        let ids = |ids: &[&str]| ids.iter().map(|id| id.to_string()).collect::<Vec<_>>();
        heard(&["", "A", "", "", "B", ""]);
        // One of them pressed: nothing, as before.
        ctl.play_page_track(2);
        assert!(queue().0.is_empty());
        ctl.play_page_track(4);
        assert_eq!(queue(), (ids(&["A", "B"]), vec![Some(1), Some(4)], "B".to_string()));
        ctl.play_page_track(1);
        assert_eq!(queue(), (ids(&["A", "B"]), vec![Some(1), Some(4)], "A".to_string()));
        // The list itself, from its top.
        ctl.play_songs(ctl.visible_songs(), 0, "", Asked::List);
        assert_eq!((queue().0, queue().2), (ids(&["A", "B"]), "A".to_string()));
        // Nothing but such rows: what is in the queue stays.
        heard(&["", ""]);
        ctl.play_songs(ctl.visible_songs(), 0, "", Asked::List);
        assert_eq!(queue().0, ids(&["A", "B"]));
        ctl.release_test_window();
        drop(ctl);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// One rule for playing and downloading (the contract, 2.3): the file itself whenever its bit
    /// rate is known to be within the limit, whatever kind it is; else an MP3 at the limit.
    #[test]
    fn a_song_within_the_limit_is_asked_for_as_it_is() {
        let song = |suffix: &str, bit_rate| Song { suffix: suffix.into(), bit_rate, ..Song::default() };
        for (native, cap, suffix, bit_rate, form) in [
            (true, 0, "FLAC", 900, (0, "flac")),
            (true, 0, "flac", 0, (0, "flac")),
            (true, 320, "flac", 900, (320, "mp3")),
            (true, 320, "m4a", 256, (0, "m4a")),
            (true, 320, "mp3", 320, (0, "mp3")),
            (true, 192, "mp3", 320, (192, "mp3")),
            (true, 192, "mp3", 0, (192, "mp3")),
            (false, 0, "wma", 128, (320, "mp3")),
            (false, 192, "wma", 128, (192, "mp3")),
        ] {
            let (rate, kept_as) = stream_form(native, cap, &song(suffix, bit_rate));
            assert_eq!((rate, kept_as.as_str()), form, "{suffix} at {bit_rate}, limit {cap}");
        }
    }

    /// J6 round 2, finding 4: when more music was asked for at the end of the queue and none
    /// came, the player parks on the first song in a new turn, as at the end of any queue: what
    /// was pressed on the last song is never taken for the first.
    #[test]
    fn a_queue_that_ran_out_with_nothing_more_to_play_parks_in_a_new_turn() {
        let _event_loop = crate::controller::test_loop::take();
        let dir = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-autoplay-none")));
        let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
        ctl.set_test_client(crate::subsonic::Client::new("http://127.0.0.1:9", "made-up", "made-up"));
        ctl.play_songs(vec![named("A"), named("B")], 1, "", Asked::Song);
        let turn = {
            let mut pb = ctl.playback.borrow_mut();
            (pb.autoplay_seed, pb.autoplay_resume, pb.autoplay_loading) = ("B".into(), true, true);
            pb.turn
        };
        ctl.autoplay_loaded("B", Vec::new());
        let pb = ctl.playback.borrow();
        assert_eq!((pb.current().map(|song| song.id.as_str()), pb.playing), (Some("A"), false));
        assert_eq!(pb.turn, turn + 1, "a turn of its own");
        drop(pb);
        ctl.release_test_window();
        drop(ctl);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// C82 part 1, the stream's side: a song opened on a client that core's check then
    /// replaced with a fresh one for the SAME login (the same number and generation) missed
    /// the recovery, and a failure it reports late is asked for again at once; one opened on
    /// the client in use is not, and nor is anything while that client is set aside.
    #[test]
    fn a_stream_opened_before_the_same_login_recovered_is_asked_for_again_at_once() {
        let _event_loop = crate::controller::test_loop::take();
        let dir = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-c82-stream")));
        let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
        let address = crate::subsonic::fake::server(|_, _, stream| crate::subsonic::fake::ok(stream, ""));
        let login = crate::config::MusicLogin { server: address, username: "walker".into(), salt: "pinch".into(), token: "0123abcd".into(), count: 3 };
        let first = crate::subsonic::Client::from_pair(&login.server, &login.username, &login.salt, &login.token);
        first.handed_as((3, 1));
        ctl.set_test_client(first.clone());
        // What `start` records as the song is asked for.
        let opened = first.identity();
        assert!(!ctl.renewed_since(opened), "opened on the client in use");
        first.set_aside();
        assert_eq!(first.check_login(), Some(true));
        ctl.music_login_renewed(&login, (3, 1));
        let second = ctl.client().unwrap();
        assert!(!second.is(&first) && second.handed() == (3, 1));
        assert!(ctl.renewed_since(opened), "opened on the replaced client: it missed the recovery");
        assert!(!ctl.renewed_since(second.identity()), "opened on the client in use");
        second.set_aside();
        assert!(!ctl.renewed_since(opened), "nothing that may send");
        ctl.release_test_window();
        drop(ctl);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// PD1f: only a retry of the current song after a try that went silent is asked for as
    /// one (a conversion then gives up sooner on a connection that brings nothing). Its next
    /// retry after a drop, a seek, and another song all start again with the first try's wait.
    #[test]
    fn only_a_retry_after_silence_is_asked_for_as_one() {
        let _event_loop = crate::controller::test_loop::take();
        let dir = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-pd1f-retry")));
        let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
        let address = crate::subsonic::fake::server(|_, _, stream| crate::subsonic::fake::ok(stream, ""));
        ctl.set_test_client(crate::subsonic::Client::new(&address, "walker", "made-up"));
        let long = |id: &str| Song { id: id.to_string(), duration: 600, ..Default::default() };
        ctl.play_songs(vec![long("A"), long("B")], 0, "", Asked::Song);
        let asked = || ctl.playback.borrow().asked_after_silence;
        let fail = |silent: bool| {
            let token = ctl.playback.borrow().current_token;
            let message = "The connection to the server went quiet.".to_string();
            ctl.on_engine_event(Event::Failed { token, message, unsupported: false, network: true, silent, shape: FaultShape::Connection });
            ctl.retry_current(token);
        };
        assert!(!asked(), "a first try");
        fail(true);
        assert!(asked(), "a retry after a try that went silent");
        fail(true);
        assert!(asked(), "and the retry after that one");
        ctl.seek_here(300.0);
        assert!(!asked(), "a seek starts again");
        fail(true);
        assert!(asked());
        fail(false);
        assert!(!asked(), "a retry after a drop");
        fail(true);
        ctl.next_track_here();
        assert!(!asked(), "another song");
        ctl.release_test_window();
        drop(ctl);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The server answers, and no longer has the song: the next one plays as soon as the server
    /// is seen to be there, with none of the waits a lost connection has. With no server to be
    /// seen it waits, as ever: whoever answered wasn't the music server.
    #[test]
    fn a_song_the_server_no_longer_has_is_passed_over_at_once() {
        let events = crate::controller::test_loop::take();
        let dir = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-gone-song")));
        let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
        for there in [true, false] {
            // (No file to be had, so the player's own word for the song is the same as this test's.)
            let address = crate::subsonic::fake::server(move |target, _, stream| match there && !target.starts_with("/rest/stream") {
                true => crate::subsonic::fake::ok(stream, ""),
                false => crate::subsonic::fake::gone(stream),
            });
            ctl.unreachable.set(false);
            ctl.set_test_client(crate::subsonic::Client::new(&address, "walker", "made-up"));
            crate::search::set_current(Some(crate::search::Index::new(crate::search::Library { songs: vec![named("A")], ..Default::default() })));
            ctl.library_reads.set(Default::default());
            ctl.play_songs(vec![named("A"), named("B")], 0, "", Asked::Song);
            let token = ctl.playback.borrow().current_token;
            let message = "The server no longer has it.".to_string();
            ctl.on_engine_event(Event::Failed { token, message, unsupported: false, network: true, silent: false, shape: FaultShape::Unavailable });
            assert!(!ctl.retry_timer.running(), "not asked for again");
            while ctl.playback.borrow().current_token == token && !ctl.waits_for_server() {
                events.jobs.recv_timeout(Duration::from_secs(10)).expect("the server is asked whether it is there")();
            }
            let now = ctl.playback.borrow().current().map(|song| song.id.clone());
            assert_eq!((now.as_deref(), ctl.waits_for_server()), if there { (Some("B"), false) } else { (Some("A"), true) });
            assert_eq!(ctl.library_reads.get().wrong, there, "this PC's copy of the library lists it");
            if there {
                assert_eq!(ctl.ui.global::<ui::Toast>().get_text(), "Couldn't play “”. The server no longer has it.");
            }
        }
        ctl.release_test_window();
        drop(ctl);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A flow that has filled itself again leaves a queue of songs that are gone: they don't stop
    /// the music, however many come in a row. Songs that won't play do, at the third, as ever;
    /// and nothing goes round and round a list with nothing left in it.
    #[test]
    fn songs_that_are_gone_dont_stop_the_music() {
        let events = crate::controller::test_loop::take();
        let dir = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-gone-songs")));
        let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
        let address = crate::subsonic::fake::server(|target, _, stream| match target.starts_with("/rest/stream") {
            true => crate::subsonic::fake::gone(stream),
            false => crate::subsonic::fake::ok(stream, ""),
        });
        ctl.set_test_client(crate::subsonic::Client::new(&address, "walker", "made-up"));
        ctl.settings.borrow_mut().autoplay = false;
        let fail = |gone: bool| {
            let token = ctl.playback.borrow().current_token;
            let shape = if gone { FaultShape::Unavailable } else { FaultShape::Decode };
            ctl.on_engine_event(Event::Failed { token, message: "It's gone.".into(), unsupported: false, network: gone, silent: false, shape });
            while ctl.playback.borrow().current_token == token {
                events.jobs.recv_timeout(Duration::from_secs(10)).expect("passed over")();
            }
            let pb = ctl.playback.borrow();
            (pb.current().map(|song| song.id.clone()).unwrap_or_default(), pb.current_token != 0)
        };
        let play = || ctl.play_songs(["A", "B", "C", "D", "E"].map(named).to_vec(), 0, "", Asked::Song);
        play();
        for next in ["B", "C", "D", "E"] {
            assert_eq!(fail(true), (next.to_string(), true));
        }
        assert_eq!(fail(true), ("E".to_string(), false), "the last one: there is no next");
        assert_eq!(ctl.ui.global::<ui::Toast>().get_text(), "Couldn't play the last 5 songs. The server no longer has them.");
        play();
        ctl.set_repeat(1);
        for next in ["B", "C", "D", "E"] {
            assert_eq!(fail(true), (next.to_string(), true));
        }
        assert_eq!(fail(true), ("E".to_string(), false), "once round, all of it gone");
        ctl.toggle_play();
        assert_eq!(fail(true), ("A".to_string(), true), "Play goes round once more, not one song and no further");
        play();
        assert_eq!([fail(false), fail(false), fail(false)].map(|(_, on)| on), [true, true, false], "three that won't play");
        // The last song gone, with Autoplay on: like the end of any queue, more is asked for.
        ctl.set_repeat(0);
        ctl.settings.borrow_mut().autoplay = true;
        ctl.play_songs(vec![named("A")], 0, "", Asked::Song);
        let token = ctl.playback.borrow().current_token;
        ctl.on_engine_event(Event::Failed { token, message: "It's gone.".into(), unsupported: false, network: true, silent: false, shape: FaultShape::Unavailable });
        while !ctl.playback.borrow().autoplay_resume {
            assert_ne!(ctl.playback.borrow().current_token, 0, "stopped");
            events.jobs.recv_timeout(Duration::from_secs(10)).expect("more asked for")();
        }
        // Nothing found to follow: it stops at the first song, and Play goes round once more.
        ctl.play_songs(["A", "B", "C"].map(named).to_vec(), 0, "", Asked::Song);
        assert_eq!([fail(true), fail(true), fail(true)], [("B".to_string(), true), ("C".to_string(), true), ("A".to_string(), false)]);
        ctl.toggle_play();
        assert_eq!(fail(true), ("B".to_string(), true));
        ctl.release_test_window();
        drop(ctl);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A song pressed in a search is gone, and its radio is still on its way: with Autoplay off too, the
    /// music goes on with that once it is here, and stops if nothing was found. With no radio on its
    /// way a last song stops at once, as ever.
    #[test]
    fn a_radio_whose_first_song_is_gone_goes_on_once_it_is_here() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        let events = crate::controller::test_loop::take();
        let dir = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-gone-radio")));
        let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
        let (held, bare, asked) = (std::sync::Arc::new(AtomicBool::new(false)), std::sync::Arc::new(AtomicBool::new(false)), std::sync::Arc::new(AtomicUsize::new(0)));
        let (hold, nothing, count) = (held.clone(), bare.clone(), asked.clone());
        let address = crate::subsonic::fake::server(move |target, _, stream| {
            if target.starts_with("/rest/stream") {
                return crate::subsonic::fake::gone(stream);
            }
            if !target.contains("getSimilarSongs") {
                return crate::subsonic::fake::ok(stream, "");
            }
            count.fetch_add(1, Ordering::SeqCst);
            while hold.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(5));
            }
            let songs = (0..6).map(|n| format!(r#"{{"id":"song:recording:like{n}"}}"#)).collect::<Vec<_>>().join(",");
            let songs = if nothing.load(Ordering::SeqCst) { String::new() } else { songs };
            crate::subsonic::fake::ok(stream, &format!(r#""similarSongs":{{"song":[{songs}]}}"#));
        });
        ctl.set_test_client(crate::subsonic::Client::new(&address, "walker", "made-up"));
        ctl.settings.borrow_mut().autoplay = false;
        let gone = || {
            let token = ctl.playback.borrow().current_token;
            ctl.on_engine_event(Event::Failed { token, message: "It's gone.".into(), unsupported: false, network: true, silent: false, shape: FaultShape::Unavailable });
        };
        let step = |what: &str| events.jobs.recv_timeout(Duration::from_secs(10)).unwrap_or_else(|_| panic!("waited for: {what}"))();
        let stands = || {
            let pb = ctl.playback.borrow();
            (pb.current().map(|song| song.id.clone()).unwrap_or_default(), pb.playing, pb.current_token != 0)
        };
        for found in [true, false] {
            held.store(true, Ordering::SeqCst);
            bare.store(!found, Ordering::SeqCst);
            ctl.play_radio(named("A"), "");
            // (Where there is no device to play to, the player says so, and it is paused: that comes first.)
            ctl.engine.set_playing(false);
            ctl.engine.let_go(Duration::from_secs(10));
            while let Ok(job) = events.jobs.try_recv() { job(); }
            ctl.playback.borrow_mut().playing = true;
            gone();
            while !ctl.playback.borrow().autoplay_resume {
                assert_ne!(ctl.playback.borrow().current_token, 0, "stopped, with its radio on the way (found: {found})");
                step("the song passed over");
            }
            assert_eq!(stands(), ("A".to_string(), true, true));
            held.store(false, Ordering::SeqCst);
            while ctl.playback.borrow().autoplay_resume {
                step("its radio");
            }
            assert_eq!(stands(), if found { ("song:recording:like0".to_string(), true, true) } else { ("A".to_string(), false, false) });
        }
        // One song and no radio of it.
        let before = asked.load(Ordering::SeqCst);
        ctl.play_songs(vec![named("A")], 0, "", Asked::Song);
        gone();
        while ctl.playback.borrow().current_token != 0 {
            step("a stop");
        }
        assert_eq!((stands(), asked.load(Ordering::SeqCst)), (("A".to_string(), false, false), before));
        ctl.release_test_window();
        drop(ctl);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Aurral has nothing like a flow's own song: what follows it is like its artist, not
    /// anything at all. With nothing like the artist either, it isn't the artist's own songs over
    /// and over that follow, but anything (the contract, 2.1.1).
    #[test]
    fn what_follows_a_flows_song_is_like_its_artist() {
        let events = crate::controller::test_loop::take();
        let dir = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-autoplay-flow")));
        let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
        let address = crate::subsonic::fake::server(|target, _, stream| {
            let many = |name: &str| (0..6).map(|n| format!(r#"{{"id":"song:recording:{name}{n}"}}"#)).collect::<Vec<_>>().join(",");
            crate::subsonic::fake::ok(stream, &if ["getSimilarSongs", "artist", "lanterns"].iter().all(|part| target.contains(part)) {
                format!(r#""similarSongs":{{"song":[{}]}}"#, many("like"))
            } else if target.contains("getTopSongs") {
                format!(r#""topSongs":{{"song":[{}]}}"#, many("own"))
            } else if target.contains("getRandomSongs") {
                format!(r#""randomSongs":{{"song":[{}]}}"#, many("any"))
            } else {
                String::new()
            });
        });
        ctl.set_test_client(crate::subsonic::Client::new(&address, "walker", "made-up"));
        for (artist, follows) in [("lanterns", "like"), ("tallow", "any")] {
            let flow = Song { id: format!("flow-song:6f0d2f2e:{artist}"), title: "Low tide".into(), artist: artist.into(), artist_id: format!("artist:name:artist:{artist}"), ..Default::default() };
            ctl.play_radio(flow, "");
            while ctl.playback.borrow().queue.len() == 1 {
                events.jobs.recv_timeout(Duration::from_secs(10)).expect("songs to follow")();
            }
            let queue = ctl.playback.borrow().queue.iter().skip(1).map(|song| song.id.clone()).collect::<Vec<_>>();
            assert_eq!(queue, (0..6).map(|n| format!("song:recording:{follows}{n}")).collect::<Vec<_>>());
        }
        ctl.release_test_window();
        drop(ctl);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Tagged after it was downloaded or queued, a song is levelled by what the library says now;
    /// what it was saved with stands where it has figures of its own.
    #[test]
    fn a_song_saved_before_it_had_loudness_figures_is_levelled_by_the_librarys() {
        let _event_loop = crate::controller::test_loop::take();
        let dir = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-later-tags")));
        let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
        ctl.set_test_client(crate::subsonic::Client::new("http://127.0.0.1:9", "walker", "made-up"));
        ctl.settings.borrow_mut().normalize = true;
        let as_saved = |tags: Option<ReplayGain>| Song { id: "song:recording:low".into(), title: "Low tide".into(), suffix: "flac".into(), size: 5, duration: 200, replay_gain: tags, ..Default::default() };
        let now = as_saved(song(-9.0, 0.5).replay_gain);
        let level = |song: &Song| level_gain(&ctl.settings.borrow(), song, false);
        let played = |song: &Song| ctl.request_for(&mut ctl.playback.borrow_mut(), song, 7, 0.0).gain;
        let (untagged, empty) = (as_saved(None), as_saved(Some(ReplayGain::default())));
        crate::search::set_current(None);
        assert_eq!(played(&untagged), level(&untagged));
        let library = crate::search::Library { songs: vec![now.clone()], ..Default::default() };
        crate::search::set_current(Some(crate::search::Index::new(library)));
        assert_ne!(level(&now), level(&untagged));
        for downloaded in [false, true] {
            if downloaded {
                ctl.downloads.borrow_mut().add(crate::downloads::Entry { song: untagged.clone(), file: "low.flac".into(), bytes: 5, at: 1 });
            }
            assert_eq!((played(&untagged), played(&empty)), (level(&now), level(&now)), "downloaded: {downloaded}");
        }
        let own = as_saved(song(-2.0, 0.5).replay_gain);
        assert_eq!(played(&own), level(&own));
        // A song measured by itself first, with its album since: the library's set has more
        // figures (the contract, 2.4). One with as many keeps its own.
        let alone = as_saved(Some(ReplayGain { track_gain: Some(-3.0), ..Default::default() }));
        assert_ne!(level(&alone), level(&now));
        assert_eq!(played(&alone), level(&now));
        crate::search::set_current(Some(crate::search::Index::new(crate::search::Library { songs: vec![alone.clone()], ..Default::default() })));
        assert_eq!([played(&own), played(&untagged)], [level(&own), level(&alone)]);
        crate::search::set_current(None);
        ctl.release_test_window();
        drop(ctl);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The contract, 1.2.2: with no server a song with nothing of its own on this PC plays from
    /// the download of the same recording on another album, by that file's own length and
    /// levelling; its own kept copy goes first; and it is not a downloaded song for that.
    #[test]
    fn with_no_server_another_albums_download_plays() {
        const COPY: &str = "song:recording:0f3b1c2d-4e5f-4a6b-8c7d-9e0f1a2b3c4d";
        let _event_loop = crate::controller::test_loop::take();
        let dir = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-stand-in")));
        let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
        ctl.set_test_client(crate::subsonic::Client::new("http://127.0.0.1:9", "walker", "made-up"));
        ctl.settings.borrow_mut().normalize = true;
        let of = |id: &str, size: u64, duration: u32, gain: f32| Song {
            id: id.into(), title: "Low tide".into(), suffix: "flac".into(), size, duration, ..song(gain, 0.5)
        };
        let pressed = of("album-song:4:recording:0f3b1c2d-4e5f-4a6b-8c7d-9e0f1a2b3c4d", 905_851, 200, -3.0);
        let copy = of(COPY, 873_495, 203, -9.0);
        ctl.downloads.borrow_mut().add(crate::downloads::Entry { song: copy.clone(), file: "copy.flac".into(), bytes: 873_495, at: 1 });
        let file = ctl.downloads.borrow().path_of(COPY).unwrap();
        let opened = || {
            let mut pb = ctl.playback.borrow_mut();
            let request = ctl.request_for(&mut pb, &pressed, 7, 0.0);
            (request.local, request.duration_secs, request.gain)
        };
        let level = |song: &Song| level_gain(&ctl.settings.borrow(), song, false);
        let form = || ctl.form(&ctl.playback.borrow(), &pressed);

        assert_eq!(opened(), (None, 200.0, level(&pressed)), "the server is there: the song itself is streamed");
        assert_eq!(form(), Form::AsStored);
        ctl.settings.borrow_mut().offline = true;
        assert_eq!(opened(), (Some(file.clone()), 203.0, level(&copy)));
        assert_ne!(level(&copy), level(&pressed));
        assert_eq!(form(), Form::Saved { suffix: "flac".into(), bytes: 873_495 });
        let row = ctl.track_row(&pressed);
        assert!(!row.unavailable && !row.downloaded, "it plays, and has no mark of its own");
        ctl.play_songs(vec![named("elsewhere"), pressed.clone()], 1, "", Asked::Song);
        assert_eq!(ctl.playback.borrow().queue.iter().map(|song| song.id.clone()).collect::<Vec<_>>(), [pressed.id.clone()], "queued as what it is");

        let (kept, _) = ctl.kept_file(&ctl.playback.borrow(), &pressed);
        std::fs::create_dir_all(kept.parent().unwrap()).unwrap();
        std::fs::write(&kept, b"music").unwrap();
        assert_eq!(opened(), (Some(kept.clone()), 200.0, level(&pressed)), "its own kept copy first");
        std::fs::remove_file(&kept).unwrap();

        // One that won't play is not tried again, and nothing is said of streaming.
        let token = ctl.playback.borrow().current_token;
        let shape = FaultShape::Unavailable;
        ctl.on_engine_event(Event::Failed { token, message: "It wouldn't play.".into(), unsupported: false, network: false, silent: false, shape });
        assert!(ctl.playback.borrow().bad_downloads.contains(COPY));
        assert_eq!((opened().0, ctl.playback.borrow().current_token), (None, 0), "passed over");
        ctl.playback.borrow_mut().bad_downloads.clear();

        // The copy goes: so does what stood on it.
        ctl.tracks_model.push(row);
        assert!(ctl.remove_downloads(&[COPY.to_string()]));
        assert!(ctl.tracks_model.row_data(0).unwrap().unavailable && !ctl.plays_offline(&pressed));
        ctl.release_test_window();
        drop(ctl);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// OF2: with no server, a song that isn't on this PC was pressed on its album, where others
    /// are. It says so, no other starts in its place, and what was here stays as it was. (What
    /// isn't here is still left out behind a pressed song that is.)
    #[test]
    fn a_pressed_song_that_is_not_here_starts_no_other() {
        const SAID: &str = "That isn't downloaded, so it can't play while you're offline";
        let _event_loop = crate::controller::test_loop::take();
        for by_choice in [true, false] {
            let dir = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-pressed-not-here")));
            let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
            ctl.set_test_client(crate::subsonic::Client::new("http://127.0.0.1:9", "walker", "made-up"));
            for id in ["one", "four"] {
                ctl.downloads.borrow_mut().add(crate::downloads::Entry { song: named(id), file: format!("{id}.flac"), bytes: 5, at: 1 });
            }
            ctl.open_stats_fixture(0);
            let album = ["one", "two", "three", "four"].map(named).to_vec();
            ctl.apply_page(crate::pages::PageData { songs: album, local: true, ..Default::default() }, 0.0);
            // Offline mode, or a server that is out of reach.
            if by_choice { ctl.settings.borrow_mut().offline = true } else { ctl.unreachable.set(true) }
            let toast = ctl.ui.global::<ui::Toast>();
            let said = || {
                let said = if toast.get_visible() { toast.get_text().to_string() } else { String::new() };
                toast.set_visible(false);
                said
            };
            let songs = || ctl.playback.borrow().queue.iter().map(|song| song.id.clone()).collect::<Vec<_>>();
            let current = || ctl.playback.borrow().current().map(|song| song.id.clone()).unwrap_or_default();
            let stands = || {
                let pb = ctl.playback.borrow();
                let queue: Vec<_> = pb.queue.iter().map(|song| (song.entry, song.queued)).collect();
                ((queue, pb.origins.clone(), pb.order.clone(), pb.cursor, pb.source.clone(), pb.context.clone()),
                    (pb.playing, pb.current_token, pb.position, pb.turn, pb.autoplay_loading, ctl.queue_number.get()))
            };

            // With nothing in the player, nothing comes into it.
            ctl.play_page_track(1);
            assert_eq!((said().as_str(), songs()), (SAID, vec![]), "by choice: {by_choice}");

            ctl.play_page_track(0);
            assert_eq!((said().as_str(), songs(), current()), ("", vec!["one".to_string(), "four".into()], "one".to_string()));
            for playing in [true, false] {
                {
                    let mut pb = ctl.playback.borrow_mut();
                    (pb.playing, pb.position) = (playing, 42.0);
                }
                let before = stands();
                for row in [1, 2] {
                    ctl.play_page_track(row);
                    assert_eq!((said().as_str(), stands()), (SAID, before.clone()), "row {row}, playing: {playing}, by choice: {by_choice}");
                }
                // The same from a search, where more like it would follow.
                ctl.play_radio(named("two"), "");
                assert_eq!((said().as_str(), stands()), (SAID, before), "from a search, playing: {playing}, by choice: {by_choice}");
            }

            // One that is here starts, without those between that aren't.
            ctl.play_page_track(3);
            assert_eq!((said().as_str(), songs(), current()), ("", vec!["one".to_string(), "four".into()], "four".to_string()));
            // The list itself was pressed, and no song of it: it begins with the first that is here.
            ctl.play_songs(["two", "four", "one"].map(named).to_vec(), 0, "", Asked::List);
            assert_eq!((said().as_str(), songs(), current()), ("", vec!["four".to_string(), "one".into()], "four".to_string()));
            ctl.release_test_window();
            drop(toast);
            drop(ctl);
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// OF2, in the queue: with no server, a song to come that isn't on this PC was pressed. It
    /// says so, and what plays, or is paused, stays as it was. The app goes on asking for the
    /// server by itself, and once that is back the same press plays the song.
    #[test]
    fn a_song_of_the_queue_pressed_offline_that_is_not_here_stops_nothing() {
        const SAID: &str = "That isn't downloaded, so it can't play while you're offline";
        let _event_loop = crate::controller::test_loop::take();
        let dir = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-queue-not-here")));
        let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
        ctl.set_test_client(crate::subsonic::Client::new("http://127.0.0.1:9", "walker", "made-up"));
        for id in ["one", "four"] {
            ctl.downloads.borrow_mut().add(crate::downloads::Entry { song: named(id), file: format!("{id}.flac"), bytes: 5, at: 1 });
        }
        let toast = ctl.ui.global::<ui::Toast>();
        let said = || {
            let said = if toast.get_visible() { toast.get_text().to_string() } else { String::new() };
            toast.set_visible(false);
            said
        };
        let stands = || {
            let pb = ctl.playback.borrow();
            let queue: Vec<_> = pb.queue.iter().map(|song| (song.id.clone(), song.entry, song.queued)).collect();
            ((queue, pb.origins.clone(), pb.order.clone(), pb.cursor), (pb.playing, pb.current_token, pb.position, pb.turn, ctl.queue_number.get()))
        };

        // The queue was made with the server there: all four are in it, and one queued by hand.
        ctl.play_songs(["one", "two", "three", "four"].map(named).to_vec(), 0, "", Asked::List);
        ctl.playback.borrow_mut().queue_up(vec![named("five")], false);
        ctl.stamp_queue();
        assert_eq!(coming(&ctl.playback.borrow()), "one | five* two three four");
        said();

        // Offline mode, or a server that is out of reach.
        for (by_choice, playing) in [(true, true), (true, false), (false, true), (false, false)] {
            ctl.settings.borrow_mut().offline = by_choice;
            ctl.set_unreachable(!by_choice);
            {
                let mut pb = ctl.playback.borrow_mut();
                (pb.playing, pb.position) = (playing, 42.0);
            }
            let before = stands();
            for place in [0, 1, 2] {
                ctl.jump_to_upcoming(place);
                assert_eq!((said().as_str(), stands()), (SAID, before.clone()), "place {place}, playing: {playing}, by choice: {by_choice}");
            }
            assert_eq!(ctl.reconnect_timer.running(), !by_choice, "the server is asked for as before");
        }

        // One that is here plays.
        ctl.jump_to_upcoming(3);
        assert_eq!((said().as_str(), coming(&ctl.playback.borrow()).as_str()), ("", "four | five*"));
        assert!(ctl.playback.borrow().playing);

        // The server is back, and the app knows it: the song that was refused is gone to.
        ctl.unreachable.set(false);
        ctl.jump_to_upcoming(0);
        assert_eq!((said().as_str(), coming(&ctl.playback.borrow()).as_str()), ("", "five | "));
        ctl.release_test_window();
        drop(toast);
        drop(ctl);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Its download is removed with no server: the row is dim only if no copy is kept either.
    #[test]
    fn a_row_isnt_dimmed_with_its_download_while_a_kept_copy_plays() {
        let _event_loop = crate::controller::test_loop::take();
        let dir = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-kept-row")));
        let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
        ctl.settings.borrow_mut().offline = true;
        let low = Song { suffix: "flac".into(), duration: 200, ..named("song:recording:low") };
        let (kept, _) = ctl.kept_file(&ctl.playback.borrow(), &low);
        std::fs::create_dir_all(kept.parent().unwrap()).unwrap();
        std::fs::write(&kept, b"music").unwrap();
        ctl.page.borrow_mut().songs.push(low.clone());
        ctl.tracks_model.push(ctl.track_row(&low));
        let removed = || {
            ctl.downloads.borrow_mut().add(crate::downloads::Entry { song: low.clone(), file: "low.flac".into(), bytes: 5, at: 1 });
            assert!(ctl.remove_downloads(std::slice::from_ref(&low.id)));
            let row = ctl.tracks_model.row_data(0).unwrap();
            (row.downloaded, row.unavailable)
        };
        assert_eq!(removed(), (false, false));
        ctl.settings.borrow_mut().cache_limit_mb = 0;
        assert_eq!(removed(), (false, true));
        ctl.release_test_window();
        drop(ctl);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A kept copy that finishes arriving after Offline mode went on undims its queue and up-next
    /// rows at the next `keep_ahead` check, in place (without resetting the queue cursor), both
    /// before and after the "Next in queue" heading.
    #[test]
    fn a_kept_song_arriving_offline_undims_its_queue_row_in_place() {
        let _event_loop = crate::controller::test_loop::take();
        let dir = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-queue-arrived-offline")));
        let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
        ctl.set_test_client(crate::subsonic::Client::new("http://127.0.0.1:9", "walker", "made-up"));
        let flac = |id: &str| Song { suffix: "flac".into(), duration: 200, ..named(id) };
        let (one, two, three, five) = (flac("one"), flac("two"), flac("three"), flac("five"));
        ctl.downloads.borrow_mut().add(crate::downloads::Entry { song: one.clone(), file: "one.flac".into(), bytes: 5, at: 1 });

        ctl.play_songs(vec![one, two.clone(), three.clone()], 0, "", Asked::List);
        ctl.playback.borrow_mut().queue_up(vec![five.clone()], false);
        ctl.sync_queue();

        ctl.settings.borrow_mut().offline = true;
        ctl.sync_offline();

        // Row 0 is hand-queued ("five"), row 1 is the heading gap, rows 2 and 3 are "two" and "three".
        assert_eq!(ctl.ui.global::<ui::Player>().get_queue_gap(), 1);
        assert!(ctl.queue_model.row_data(1).unwrap().id.is_empty());
        assert_eq!(
            [0, 2, 3].map(|row| ctl.queue_model.row_data(row).unwrap().unavailable),
            [true, true, true],
        );
        assert_eq!(
            [0, 1, 2].map(|row| ctl.up_next_model.row_data(row).unwrap().unavailable),
            [true, true, true],
        );
        ctl.ui.global::<ui::Player>().set_queue_cursor(2);

        // Kept copies for "five" (before the heading) and "two" (after it) finish arriving.
        for song in [&five, &two] {
            let (kept, _) = ctl.kept_file(&ctl.playback.borrow(), song);
            std::fs::create_dir_all(kept.parent().unwrap()).unwrap();
            std::fs::write(&kept, b"music").unwrap();
        }
        ctl.song_cache.forget_listing();
        assert!(ctl.plays_offline(&five));
        assert!(ctl.plays_offline(&two));
        assert!(!ctl.plays_offline(&three));

        // The next keep_ahead tick updates the dimmed state in place without moving the cursor.
        ctl.keep_ahead();
        assert_eq!(
            [0, 2, 3].map(|row| ctl.queue_model.row_data(row).unwrap().unavailable),
            [false, false, true],
        );
        assert!(ctl.queue_model.row_data(1).unwrap().id.is_empty());
        assert_eq!(
            [0, 1, 2].map(|row| ctl.up_next_model.row_data(row).unwrap().unavailable),
            [false, false, true],
        );
        assert_eq!(ctl.ui.global::<ui::Player>().get_queue_cursor(), 2);

        // Turning keeping off while still offline dims them again in place.
        ctl.settings.borrow_mut().cache_limit_mb = 0;
        ctl.keep_ahead();
        assert_eq!(
            [0, 2, 3].map(|row| ctl.queue_model.row_data(row).unwrap().unavailable),
            [true, true, true],
        );
        assert_eq!(
            [0, 1, 2].map(|row| ctl.up_next_model.row_data(row).unwrap().unavailable),
            [true, true, true],
        );
        assert_eq!(ctl.ui.global::<ui::Player>().get_queue_cursor(), 2);

        ctl.release_test_window();
        drop(ctl);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The same, the server going away as a song is streamed: it goes on from the download of
    /// another album. One with nothing on this PC waits for the server, as ever.
    #[test]
    fn a_song_cut_off_goes_on_from_another_albums_download() {
        let events = crate::controller::test_loop::take();
        let dir = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-stand-in-cut")));
        let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
        ctl.set_test_client(crate::subsonic::Client::new("http://127.0.0.1:9", "walker", "made-up"));
        let long = |id: &str| Song { id: id.into(), duration: 600, suffix: "flac".into(), ..Default::default() };
        ctl.downloads.borrow_mut().add(crate::downloads::Entry { song: long("song:recording:low"), file: "low.flac".into(), bytes: 5, at: 1 });
        for (id, waits) in [("album-song:4:recording:low", false), ("song:recording:high", true)] {
            ctl.unreachable.set(false);
            ctl.play_songs(vec![long(id)], 0, "", Asked::Song);
            let token = {
                let mut pb = ctl.playback.borrow_mut();
                (pb.reconnects, pb.position) = (4, 90.0);
                pb.current_token
            };
            let message = "The connection to the server went quiet.".to_string();
            ctl.on_engine_event(Event::Failed { token, message, unsupported: false, network: true, silent: false, shape: FaultShape::Connection });
            while !ctl.is_offline() {
                events.jobs.recv_timeout(Duration::from_secs(10)).expect("the server is found gone")();
            }
            let pb = ctl.playback.borrow();
            assert_eq!((pb.waiting_for_server, pb.current_token == token, pb.position), (waits, waits, 90.0), "{id}");
            assert_eq!(pb.opened_a_download(), !waits, "{id}");
        }
        ctl.release_test_window();
        drop(ctl);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// WIN-OFFLINE-QUEUE: in Offline mode or when the server is out of reach, a queue begun
    /// online skips songs that are not on this PC on Finished, Next, Previous and arm_next
    /// without setting "Reconnecting…", keeps passed-over songs in the queue, keeps paused
    /// paused, keeps repeat-one on its song, and wraps repeat-all once to a playable song.
    #[test]
    fn offline_queue_skips_unplayable_songs_on_finish_next_previous_and_arm_next() {
        let _event_loop = crate::controller::test_loop::take();
        for by_choice in [true, false] {
            let dir = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-offline-queue-skip")));
            let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
            ctl.set_test_client(crate::subsonic::Client::new("http://127.0.0.1:9", "walker", "made-up"));
            ctl.settings.borrow_mut().cache_limit_mb = 0;
            for id in ["here1", "here2"] {
                ctl.downloads.borrow_mut().add(crate::downloads::Entry { song: named(id), file: format!("{id}.flac"), bytes: 5, at: 1 });
            }

            // Begin online with [here1, away, here2], arming `away` for gapless handover.
            ctl.play_songs(["here1", "away", "here2"].map(named).to_vec(), 0, "", Asked::List);
            ctl.arm_next();
            assert_eq!(ctl.playback.borrow().next_cursor, 1, "online arm_next arms away (by_choice: {by_choice})");
            assert_ne!(ctl.playback.borrow().next_token, 0);

            // Switch to Offline mode or unreachable: stale armed `away` is disarmed, and arm_next
            // now arms `here2` instead.
            ctl.settings.borrow_mut().offline = by_choice;
            ctl.set_unreachable(!by_choice);
            ctl.sync_offline();
            assert_eq!(ctl.playback.borrow().next_token, 0, "stale unplayable armed track must be disarmed (by_choice: {by_choice})");
            ctl.arm_next();
            assert_eq!(ctl.playback.borrow().next_cursor, 2, "offline arm_next must skip away to here2 (by_choice: {by_choice})");
            assert_ne!(ctl.playback.borrow().next_token, 0);

            let current = || ctl.playback.borrow().current().map(|song| song.id.clone()).unwrap_or_default();
            let queue_ids = || ctl.playback.borrow().queue.iter().map(|song| song.id.clone()).collect::<Vec<_>>();
            let reconnecting = || ctl.ui.global::<ui::Player>().get_reconnecting();

            // Event::Finished skips `away` straight to `here2`, leaving `away` in the queue.
            ctl.on_engine_event(Event::Finished);
            assert_eq!(current(), "here2", "Finished must skip away to here2 (by_choice: {by_choice})");
            assert!(ctl.playback.borrow().playing);
            assert!(!reconnecting(), "Reconnecting must never be set on Finished (by_choice: {by_choice})");
            assert!(!ctl.waits_for_server());
            assert_eq!(queue_ids(), vec!["here1", "away", "here2"], "passed-over song stays in the queue");

            // Previous from `here2` (at 0 s) skips `away` back to `here1`.
            ctl.playback.borrow_mut().position = 0.0;
            ctl.previous_track_here();
            assert_eq!(current(), "here1", "Previous must skip away back to here1 (by_choice: {by_choice})");
            assert!(ctl.playback.borrow().playing);
            assert!(!reconnecting());

            // Next from `here1` skips `away` straight to `here2`.
            ctl.next_track_here();
            assert_eq!(current(), "here2", "Next must skip away to here2 (by_choice: {by_choice})");
            assert!(ctl.playback.borrow().playing);
            assert!(!reconnecting());
            assert_eq!(queue_ids(), vec!["here1", "away", "here2"]);

            // Paused stays paused across Next.
            ctl.playback.borrow_mut().cursor = 0;
            ctl.playback.borrow_mut().playing = false;
            ctl.next_track_here();
            assert_eq!(current(), "here2", "paused Next must skip away to here2 (by_choice: {by_choice})");
            assert!(!ctl.playback.borrow().playing, "paused must stay paused (by_choice: {by_choice})");
            assert!(!reconnecting());

            // Repeat one stays on its song on Finished.
            {
                let mut pb = ctl.playback.borrow_mut();
                pb.cursor = 0;
                pb.playing = true;
                pb.repeat = 2;
            }
            ctl.on_engine_event(Event::Finished);
            assert_eq!(current(), "here1", "repeat-one must stay on here1 (by_choice: {by_choice})");
            assert!(ctl.playback.borrow().playing);
            assert!(!reconnecting());

            // Repeat all on [here1, away] wraps round once to here1.
            ctl.settings.borrow_mut().offline = false;
            ctl.set_unreachable(false);
            ctl.play_songs(["here1", "away"].map(named).to_vec(), 0, "", Asked::List);
            ctl.playback.borrow_mut().repeat = 1;
            ctl.settings.borrow_mut().offline = by_choice;
            ctl.set_unreachable(!by_choice);
            ctl.sync_offline();
            ctl.on_engine_event(Event::Finished);
            assert_eq!(current(), "here1", "repeat-all must wrap past away to here1 (by_choice: {by_choice})");
            assert!(ctl.playback.borrow().playing);
            assert!(!reconnecting());

            ctl.set_unreachable(false);
            ctl.release_test_window();
            drop(ctl);
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// WIN-OFFLINE-QUEUE: with [here1, away] (or repeat-all with nothing playable), reaching the
    /// end of what is on this PC pauses with the offline sentence in Offline mode, and waits for
    /// the server when only unreachable (carrying on when it returns). Ordinary end of queue
    /// pauses cleanly without an offline or connection-lost toast.
    #[test]
    fn offline_queue_with_nothing_playable_left_pauses_offline_and_waits_when_unreachable() {
        const OFFLINE_SAID: &str = "That isn't downloaded, so it can't play while you're offline";
        const LOST_SAID: &str = "Lost the connection to the server. The music will carry on when it's back.";
        let _event_loop = crate::controller::test_loop::take();
        for by_choice in [true, false] {
            let dir = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-offline-queue-end")));
            let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
            ctl.set_test_client(crate::subsonic::Client::new("http://127.0.0.1:9", "walker", "made-up"));
            ctl.settings.borrow_mut().cache_limit_mb = 0;
            ctl.downloads.borrow_mut().add(crate::downloads::Entry { song: named("here1"), file: "here1.flac".into(), bytes: 5, at: 1 });

            let toast = ctl.ui.global::<ui::Toast>();
            let said = || {
                let text = if toast.get_visible() { toast.get_text().to_string() } else { String::new() };
                toast.set_visible(false);
                text
            };
            let current = || ctl.playback.borrow().current().map(|song| song.id.clone()).unwrap_or_default();
            let reconnecting = || ctl.ui.global::<ui::Player>().get_reconnecting();

            // 1. Finished on [here1, away].
            ctl.play_songs(["here1", "away"].map(named).to_vec(), 0, "", Asked::List);
            ctl.settings.borrow_mut().offline = by_choice;
            ctl.set_unreachable(!by_choice);
            ctl.sync_offline();
            said();

            ctl.on_engine_event(Event::Finished);
            assert!(!reconnecting(), "Reconnecting must not be set (by_choice: {by_choice})");
            if by_choice {
                assert!(!ctl.playback.borrow().playing, "Offline mode must pause when nothing playable remains");
                assert!(!ctl.waits_for_server());
                assert_eq!(said(), OFFLINE_SAID);
            } else {
                assert_eq!(current(), "away", "unreachable must park waiting on away");
                assert!(ctl.waits_for_server(), "unreachable must wait for the server");
                assert!(ctl.playback.borrow().playing, "waiting for server keeps playing intent");
                assert_eq!(said(), LOST_SAID);
                // Server returns: carries on with `away`.
                ctl.set_unreachable(false);
                ctl.resume_waiting();
                assert!(!ctl.waits_for_server());
                assert_eq!(current(), "away");
                assert!(ctl.playback.borrow().playing);
            }

            // 2. Next on [here1, away].
            ctl.settings.borrow_mut().offline = false;
            ctl.set_unreachable(false);
            ctl.play_songs(["here1", "away"].map(named).to_vec(), 0, "", Asked::List);
            ctl.settings.borrow_mut().offline = by_choice;
            ctl.set_unreachable(!by_choice);
            ctl.sync_offline();
            said();

            ctl.next_track_here();
            assert!(!reconnecting());
            if by_choice {
                assert!(!ctl.playback.borrow().playing, "Offline mode Next must pause when nothing playable remains");
                assert!(!ctl.waits_for_server());
                assert_eq!(said(), OFFLINE_SAID);
            } else {
                assert_eq!(current(), "away");
                assert!(ctl.waits_for_server());
                assert!(ctl.playback.borrow().playing);
                assert_eq!(said(), LOST_SAID);
            }

            // 2b. Previous within 3 s on [away1, here1] at cursor 1 (SHOULD 1): restarts here1
            // cleanly without pausing, waiting, or showing a toast.
            ctl.settings.borrow_mut().offline = false;
            ctl.unreachable.set(false);
            ctl.reconnect_timer.stop();
            ctl.play_songs(["away1", "here1"].map(named).to_vec(), 1, "", Asked::List);
            ctl.settings.borrow_mut().offline = by_choice;
            ctl.set_unreachable(!by_choice);
            ctl.sync_offline();
            said();
            ctl.playback.borrow_mut().position = 1.0;

            ctl.previous_track_here();
            assert_eq!(current(), "here1", "Previous with only grey songs behind must stay on here1 (by_choice: {by_choice})");
            assert!(ctl.playback.borrow().playing, "Previous with only grey songs behind must keep playing (by_choice: {by_choice})");
            assert_eq!(ctl.playback.borrow().position, 0.0, "Previous must restart here1 at 0.0 (by_choice: {by_choice})");
            assert!(!ctl.waits_for_server());
            assert_eq!(said(), "", "Previous restarting here1 must say nothing (by_choice: {by_choice})");

            // 3. Repeat all on [away1, away2]: goes round once at most, never forever.
            ctl.settings.borrow_mut().offline = false;
            ctl.set_unreachable(false);
            ctl.play_songs(["away1", "away2"].map(named).to_vec(), 0, "", Asked::List);
            ctl.playback.borrow_mut().repeat = 1;
            ctl.settings.borrow_mut().offline = by_choice;
            ctl.set_unreachable(!by_choice);
            ctl.sync_offline();
            said();

            ctl.on_engine_event(Event::Finished);
            assert!(!reconnecting());
            if by_choice {
                assert!(!ctl.playback.borrow().playing);
                assert!(!ctl.waits_for_server());
                assert_eq!(said(), OFFLINE_SAID);
            } else {
                assert_eq!(current(), "away2");
                assert!(ctl.waits_for_server());
                assert_eq!(said(), LOST_SAID);
            }

            // 4. Ordinary end of queue ([here1] at cursor 0, repeat off): pauses with no error toast.
            ctl.settings.borrow_mut().offline = false;
            ctl.set_unreachable(false);
            ctl.play_songs(["here1"].map(named).to_vec(), 0, "", Asked::List);
            ctl.playback.borrow_mut().repeat = 0;
            ctl.settings.borrow_mut().offline = by_choice;
            ctl.set_unreachable(!by_choice);
            ctl.sync_offline();
            said();

            ctl.on_engine_event(Event::Finished);
            assert!(!ctl.playback.borrow().playing);
            assert!(!ctl.waits_for_server());
            assert_eq!(said(), "", "ordinary end of queue must not show an offline or lost toast (by_choice: {by_choice})");

            // 4b. Ordinary end of queue on [away, here1] at cursor 1 (SHOULD 4): parks on here1,
            // not grey song 1, so Play afterwards doesn't bring Reconnecting back.
            ctl.settings.borrow_mut().offline = false;
            ctl.unreachable.set(false);
            ctl.reconnect_timer.stop();
            ctl.play_songs(["away", "here1"].map(named).to_vec(), 1, "", Asked::List);
            ctl.playback.borrow_mut().repeat = 0;
            ctl.settings.borrow_mut().offline = by_choice;
            ctl.set_unreachable(!by_choice);
            ctl.sync_offline();
            said();

            ctl.on_engine_event(Event::Finished);
            assert_eq!(current(), "here1", "end of queue offline must park on first playable song (by_choice: {by_choice})");
            assert!(!ctl.playback.borrow().playing);
            assert!(!ctl.waits_for_server());
            assert_eq!(said(), "", "parking on first playable song must say nothing (by_choice: {by_choice})");

            ctl.set_unreachable(false);
            ctl.release_test_window();
            drop(toast);
            drop(ctl);
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// WIN-OFFLINE-QUEUE (O10 SHOULD 3): a song that parked waiting for an unreachable server and
    /// later starts via `resume_waiting` records its own play-log cause (`next_in_queue` after
    /// `Event::Finished`, `pressed_here` after `next_track_here`), not the cause of the song
    /// before it.
    #[test]
    fn offline_queue_waited_song_records_its_own_journal_cause() {
        let _event_loop = crate::controller::test_loop::take();
        let dir = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-offline-queue-journal")));
        let root = dir.join("listening-journal");
        let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
        let probe = crate::journal::tests::JournalProbe::active();
        ctl.set_test_client(crate::subsonic::Client::new("http://127.0.0.1:9", "walker", "made-up"));
        ctl.settings.borrow_mut().cache_limit_mb = 0;
        ctl.downloads.borrow_mut().add(crate::downloads::Entry { song: named("here1"), file: "here1.flac".into(), bytes: 5, at: 1 });

        // 1. Auto-advance from here1 (pressed_here) to away while unreachable -> away must record
        //    next_in_queue when it starts after the server returns.
        ctl.play_songs(["here1", "away"].map(named).to_vec(), 0, "", Asked::List);
        let t1 = ctl.playback.borrow().current_token;
        ctl.on_engine_event(Event::Started(t1));
        ctl.set_unreachable(true);
        ctl.on_engine_event(Event::Finished);
        assert!(ctl.waits_for_server());
        ctl.unreachable.set(false);
        ctl.reconnect_timer.stop();
        ctl.resume_waiting();
        let t2 = ctl.playback.borrow().current_token;
        ctl.on_engine_event(Event::Started(t2));

        // 2. Manual Next from here1 (next_in_queue) to away2 while unreachable -> away2 must
        //    record pressed_here when it starts after the server returns.
        ctl.play_songs(["here1", "away2"].map(named).to_vec(), 0, "", Asked::List);
        journal::beginning(Began::NextInQueue);
        let t3 = ctl.playback.borrow().current_token;
        ctl.on_engine_event(Event::Started(t3));
        ctl.set_unreachable(true);
        ctl.next_track_here();
        assert!(ctl.waits_for_server());
        ctl.unreachable.set(false);
        ctl.reconnect_timer.stop();
        ctl.resume_waiting();
        let t4 = ctl.playback.borrow().current_token;
        ctl.on_engine_event(Event::Started(t4));

        probe.write(&root);
        let starts: Vec<(String, String)> = probe
            .recap_files(&root)
            .into_values()
            .flat_map(|text| text.lines().map(str::to_owned).collect::<Vec<_>>())
            // Each recap row is kept as a JSON string (core `journal_line`); the header is an object and falls out.
            .filter_map(|line| serde_json::from_str::<String>(&line).ok())
            .filter_map(|row| serde_json::from_str::<serde_json::Value>(&row).ok())
            .filter(|row| row["event"]["kind"] == "start")
            .filter_map(|row| {
                Some((
                    row["event"]["song_id"].as_str()?.to_owned(),
                    row["event"]["began"].as_str()?.to_owned(),
                ))
            })
            .collect();
        assert_eq!(
            starts,
            vec![
                ("here1".into(), "pressed_here".into()),
                ("away".into(), "next_in_queue".into()),
                ("here1".into(), "next_in_queue".into()),
                ("away2".into(), "pressed_here".into()),
            ],
        );

        ctl.release_test_window();
        drop(ctl);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// WIN-PASS-OVER-WHEN-JUST-GONE (T1-1, T1-2, T1-3): when the music server has just stopped
    /// unnoticed, reaching an unplayable song by Next or Finished asks the server on the first
    /// failed try and passes over to a later downloaded song as soon as the server is found gone;
    /// if nothing further on is on this PC, it stops reconnecting and waits on that song.
    #[test]
    fn pass_over_when_server_just_gone_advances_on_next_and_finished_and_waits_when_none_left() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        const LOST_SAID: &str = "Lost the connection to the server. The music will carry on when it's back.";
        let events = crate::controller::test_loop::take();
        let dir = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-pass-over-just-gone")));
        let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
        ctl.engine.silence_for_test();
        let alive = Arc::new(AtomicBool::new(true));
        let served = alive.clone();
        let (address, _server) = crate::subsonic::fake::stoppable_server(move |target, _, stream| {
            if served.load(Ordering::SeqCst) && target.starts_with("/rest/ping") {
                crate::subsonic::fake::ok(stream, "");
            }
        });
        ctl.set_test_client(crate::subsonic::Client::new(&address, "walker", "made-up"));
        ctl.settings.borrow_mut().cache_limit_mb = 0;
        for id in ["here1", "here2"] {
            ctl.downloads.borrow_mut().add(crate::downloads::Entry {
                song: named(id),
                file: format!("{id}.flac"),
                bytes: 5,
                at: 1,
            });
        }

        let current = || ctl.playback.borrow().current().map(|song| song.id.clone()).unwrap_or_default();
        let queue_ids = || ctl.playback.borrow().queue.iter().map(|song| song.id.clone()).collect::<Vec<_>>();
        let reconnecting = || ctl.ui.global::<ui::Player>().get_reconnecting();
        let fail = |token: u64| {
            ctl.on_engine_event(Event::Failed {
                token,
                message: "The connection to the server went quiet.".into(),
                unsupported: false,
                network: true,
                silent: false,
                shape: FaultShape::Connection,
            });
        };
        let wait_for = |what: &str, done: &dyn Fn() -> bool| {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !done() {
                let left = deadline.saturating_duration_since(Instant::now());
                assert!(!left.is_zero(), "timed out waiting for: {what}");
                let job = events.jobs.recv_timeout(left).unwrap_or_else(|_| panic!("no event while waiting for: {what}"));
                job();
            }
        };

        // 1. T1-1 (Next): queue [here1, away, here2], server stops unnoticed, Next lands on away
        //    and its first failed stream asks the server and passes over straight to here2.
        ctl.play_songs(["here1", "away", "here2"].map(named).to_vec(), 0, "", Asked::List);
        alive.store(false, Ordering::SeqCst);
        assert!(!ctl.is_offline());
        ctl.next_track_here();
        assert_eq!(current(), "away");
        let tok = ctl.playback.borrow().current_token;
        fail(tok);
        wait_for("Next passes over away to here2 once server is found gone", &|| current() == "here2");
        assert!(ctl.is_offline(), "server must be marked unreachable");
        assert!(ctl.playback.borrow().playing);
        assert!(!reconnecting(), "Reconnecting must clear once here2 starts");
        assert!(!ctl.waits_for_server());
        assert_eq!(queue_ids(), vec!["here1", "away", "here2"], "away stays in the queue");

        // 2. T1-2 (Finished): same queue, song 1 finishes by itself just after server stops.
        ctl.unreachable.set(false);
        ctl.reconnect_timer.stop();
        ctl.play_songs(["here1", "away", "here2"].map(named).to_vec(), 0, "", Asked::List);
        ctl.on_engine_event(Event::Finished);
        assert_eq!(current(), "away");
        let tok = ctl.playback.borrow().current_token;
        fail(tok);
        wait_for("Finished passes over away to here2 once server is found gone", &|| current() == "here2");
        assert!(ctl.is_offline());
        assert!(ctl.playback.borrow().playing);
        assert!(!reconnecting());
        assert!(!ctl.waits_for_server());

        // 3. T1-3 (nothing further on here): [here1, away], server stops unnoticed, Next waits on
        //    away with today's sentence and clears Reconnecting.
        ctl.unreachable.set(false);
        ctl.reconnect_timer.stop();
        ctl.play_songs(["here1", "away"].map(named).to_vec(), 0, "", Asked::List);
        ctl.ui.global::<ui::Toast>().set_visible(false);
        ctl.next_track_here();
        assert_eq!(current(), "away");
        let tok = ctl.playback.borrow().current_token;
        fail(tok);
        wait_for("nothing further on here waits on away", &|| ctl.waits_for_server());
        assert_eq!(current(), "away");
        assert!(ctl.playback.borrow().playing);
        assert!(!reconnecting());
        assert_eq!(ctl.ui.global::<ui::Toast>().get_text().as_str(), LOST_SAID);

        ctl.unreachable.set(false);
        ctl.reconnect_timer.stop();
        ctl.release_test_window();
        drop(ctl);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// WIN-PASS-OVER-WHEN-JUST-GONE guards: a song the person pressed directly (Q1/T1-6), a song
    /// that was already sounding (T1-4), a paused queue, a single dropped stream while the server
    /// still answers pings (T1-5), and a song handed over from another device are never passed
    /// over.
    #[test]
    fn pass_over_when_server_just_gone_guards_pressed_sounding_paused_live_server_and_handover() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        let events = crate::controller::test_loop::take();
        let dir = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-pass-over-guards")));
        let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
        ctl.engine.silence_for_test();
        let alive = Arc::new(AtomicBool::new(false));
        let pings = Arc::new(AtomicUsize::new(0));
        let (served, counted) = (alive.clone(), pings.clone());
        let (address, _server) = crate::subsonic::fake::stoppable_server(move |target, _, stream| {
            if target.starts_with("/rest/ping") {
                counted.fetch_add(1, Ordering::SeqCst);
                if served.load(Ordering::SeqCst) {
                    crate::subsonic::fake::ok(stream, "");
                }
            }
        });
        ctl.set_test_client(crate::subsonic::Client::new(&address, "walker", "made-up"));
        ctl.settings.borrow_mut().cache_limit_mb = 0;
        for id in ["here1", "here2"] {
            ctl.downloads.borrow_mut().add(crate::downloads::Entry {
                song: named(id),
                file: format!("{id}.flac"),
                bytes: 5,
                at: 1,
            });
        }

        let current = || ctl.playback.borrow().current().map(|song| song.id.clone()).unwrap_or_default();
        let fail = |token: u64| {
            ctl.on_engine_event(Event::Failed {
                token,
                message: "The connection to the server went quiet.".into(),
                unsupported: false,
                network: true,
                silent: false,
                shape: FaultShape::Connection,
            });
        };
        let drain_ping = |want_offline: bool| {
            let deadline = Instant::now() + Duration::from_secs(5);
            while (want_offline && !ctl.is_offline())
                || Arc::strong_count(&ctl.server_checks.borrow()) > 1
            {
                let left = deadline.saturating_duration_since(Instant::now());
                assert!(!left.is_zero(), "timed out waiting for server check (want_offline: {want_offline})");
                if let Ok(job) = events.jobs.recv_timeout(left.min(Duration::from_millis(50))) {
                    job();
                }
            }
            while let Ok(job) = events.jobs.recv_timeout(Duration::from_millis(30)) {
                job();
            }
        };

        // Guard 1 (Q1 / T1-6): a song pressed directly by the person stays on that song.
        alive.store(false, Ordering::SeqCst);
        ctl.unreachable.set(false);
        ctl.reconnect_timer.stop();
        ctl.play_songs(["away", "here2"].map(named).to_vec(), 0, "", Asked::Song);
        let tok = ctl.playback.borrow().current_token;
        fail(tok);
        drain_ping(true);
        assert_eq!(current(), "away", "a directly pressed song must not be passed over");

        // Guard 2 (T1-4): a song reached by Next that has already sounded stays where it is.
        ctl.unreachable.set(false);
        ctl.reconnect_timer.stop();
        ctl.play_songs(["here1", "away", "here2"].map(named).to_vec(), 0, "", Asked::List);
        ctl.next_track_here();
        let tok = ctl.playback.borrow().current_token;
        ctl.on_engine_event(Event::Started(tok));
        ctl.playback.borrow_mut().position = 45.0;
        fail(tok);
        drain_ping(true);
        assert_eq!(current(), "away", "a song that was already sounding must not be passed over");
        assert_eq!(ctl.playback.borrow().position, 45.0);

        // Guard 3: paused stays paused and is never passed over.
        ctl.unreachable.set(false);
        ctl.reconnect_timer.stop();
        ctl.play_songs(["here1", "away", "here2"].map(named).to_vec(), 0, "", Asked::List);
        ctl.playback.borrow_mut().playing = false;
        ctl.next_track_here();
        let tok = ctl.playback.borrow().current_token;
        fail(tok);
        drain_ping(true);
        assert_eq!(current(), "away", "paused Next must not pass over");
        assert!(!ctl.playback.borrow().playing, "paused must stay paused");

        // Guard 4 (T1-5): one dropped stream while the server answers pings is retried, not passed over.
        alive.store(true, Ordering::SeqCst);
        ctl.unreachable.set(false);
        ctl.reconnect_timer.stop();
        let before = pings.load(Ordering::SeqCst);
        ctl.play_songs(["here1", "away", "here2"].map(named).to_vec(), 0, "", Asked::List);
        ctl.next_track_here();
        let tok = ctl.playback.borrow().current_token;
        fail(tok);
        let deadline = Instant::now() + Duration::from_secs(5);
        while pings.load(Ordering::SeqCst) == before || Arc::strong_count(&ctl.server_checks.borrow()) > 1 {
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(!left.is_zero(), "timed out waiting for live ping");
            if let Ok(job) = events.jobs.recv_timeout(left.min(Duration::from_millis(50))) {
                job();
            }
        }
        assert!(!ctl.is_offline(), "live server ping must keep app online");
        assert!(ctl.retry_timer.running(), "live server failure must schedule retry");
        assert_eq!(current(), "away");
        ctl.retry_current(tok);
        assert_eq!(current(), "away", "retry against live server must stay on away");
        assert_ne!(ctl.playback.borrow().current_token, tok, "retry must reload away");
        assert!(!ctl.waits_for_server());

        // Guard 5: a song handed over from another device (`link_adopt`) is never replaced.
        alive.store(false, Ordering::SeqCst);
        ctl.unreachable.set(false);
        ctl.reconnect_timer.stop();
        ctl.link_adopt(["away", "here2"].map(named).to_vec(), 0, 0, 0.0, "", true, None);
        let tok = ctl.playback.borrow().current_token;
        fail(tok);
        drain_ping(true);
        assert_eq!(current(), "away", "a song handed over from another device must not be passed over");

        // Guard 6 (SHOULD 2): a song resuming from its saved middle (`take_left`) is not unheard
        // and must wait at its saved place rather than being passed over or reset to 0:00.
        alive.store(false, Ordering::SeqCst);
        ctl.unreachable.set(false);
        ctl.reconnect_timer.stop();
        ctl.play_songs(["here1", "away", "here2"].map(named).to_vec(), 0, "", Asked::List);
        {
            let mut pb = ctl.playback.borrow_mut();
            let entry = pb.queue[1].entry;
            pb.left.push((entry, 30.0));
        }
        ctl.next_track_here();
        let tok = ctl.playback.borrow().current_token;
        fail(tok);
        drain_ping(true);
        assert_eq!(current(), "away", "a song resuming from its saved middle must not be passed over");
        assert_eq!(ctl.playback.borrow().position, 30.0);

        ctl.unreachable.set(false);
        ctl.reconnect_timer.stop();
        ctl.release_test_window();
        drop(ctl);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// WIN-PASS-OVER-WHEN-JUST-GONE: after one song fails to connect (without ever sounding),
    /// pressing Next to another missing song starts a fresh reconnect count so the second song's
    /// first failure still asks the server and passes over to a later downloaded song.
    #[test]
    fn pass_over_when_server_just_gone_resets_reconnect_count_for_next_song() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        let events = crate::controller::test_loop::take();
        let dir = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-pass-over-reconnects")));
        let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
        ctl.engine.silence_for_test();
        let alive = Arc::new(AtomicBool::new(true));
        let pings = Arc::new(AtomicUsize::new(0));
        let (served, counted) = (alive.clone(), pings.clone());
        let (address, _server) = crate::subsonic::fake::stoppable_server(move |target, _, stream| {
            if target.starts_with("/rest/ping") {
                counted.fetch_add(1, Ordering::SeqCst);
                if served.load(Ordering::SeqCst) {
                    crate::subsonic::fake::ok(stream, "");
                }
            }
        });
        ctl.set_test_client(crate::subsonic::Client::new(&address, "walker", "made-up"));
        ctl.settings.borrow_mut().cache_limit_mb = 0;
        ctl.downloads.borrow_mut().add(crate::downloads::Entry {
            song: named("here2"),
            file: "here2.flac".into(),
            bytes: 5,
            at: 1,
        });

        let current = || ctl.playback.borrow().current().map(|song| song.id.clone()).unwrap_or_default();
        let fail = |token: u64| {
            ctl.on_engine_event(Event::Failed {
                token,
                message: "The connection to the server went quiet.".into(),
                unsupported: false,
                network: true,
                silent: false,
                shape: FaultShape::Connection,
            });
        };

        // Song 1 fails once while the server still answers pings, and never starts sounding.
        ctl.play_songs(["away1", "away2", "here2"].map(named).to_vec(), 0, "", Asked::Song);
        let tok1 = ctl.playback.borrow().current_token;
        fail(tok1);
        let deadline = Instant::now() + Duration::from_secs(5);
        while pings.load(Ordering::SeqCst) == 0 || Arc::strong_count(&ctl.server_checks.borrow()) > 1 {
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(!left.is_zero(), "timed out waiting for first song's server check");
            if let Ok(job) = events.jobs.recv_timeout(left.min(Duration::from_millis(50))) {
                job();
            }
        }
        assert!(!ctl.is_offline());
        assert_eq!(current(), "away1");

        // Now the server stops and the person presses Next to song 2 before song 1 ever played.
        alive.store(false, Ordering::SeqCst);
        ctl.next_track_here();
        assert_eq!(current(), "away2");
        let tok2 = ctl.playback.borrow().current_token;
        fail(tok2);
        assert!(
            Arc::strong_count(&ctl.server_checks.borrow()) > 1,
            "the second song's first failure must still ask the server"
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        while current() != "here2" {
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(!left.is_zero(), "timed out waiting for second song to pass over to here2");
            let job = events.jobs.recv_timeout(left).expect("no event while waiting for pass-over");
            job();
        }
        assert!(ctl.is_offline());
        assert!(ctl.playback.borrow().playing);
        assert!(!ctl.waits_for_server());

        ctl.unreachable.set(false);
        ctl.reconnect_timer.stop();
        ctl.release_test_window();
        drop(ctl);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// WIN-BACK-ONLINE-LINEUP: when the app comes back online (server returns or Offline mode
    /// turns off) during the last 25 s of a song after an offline-skipped song was already lined
    /// up, the stale next song is replaced at once with the very next song in the queue; when the
    /// next song did not change, the already-armed gapless handover is left untouched.
    #[test]
    fn back_online_in_last_25s_rearms_the_very_next_song_without_disturbing_unchanged_handover() {
        let _events = crate::controller::test_loop::take();
        let dir = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-back-online-lineup")));
        let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
        ctl.engine.silence_for_test();
        let address = crate::subsonic::fake::server(|_, _, stream| crate::subsonic::fake::ok(stream, ""));
        ctl.set_test_client(crate::subsonic::Client::new(&address, "walker", "made-up"));
        ctl.settings.borrow_mut().cache_limit_mb = 0;
        ctl.settings.borrow_mut().gapless = true;
        ctl.settings.borrow_mut().crossfade = 0.0;
        for id in ["here1", "here2"] {
            ctl.downloads.borrow_mut().add(crate::downloads::Entry {
                song: named(id),
                file: format!("{id}.flac"),
                bytes: 5,
                at: 1,
            });
        }

        let current = || ctl.playback.borrow().current().map(|song| song.id.clone()).unwrap_or_default();

        // 1. Server unreachable -> Back online (`set_unreachable(false)`): offline armed here2
        //    (skipping away); Back online must replace it with away so away plays next.
        ctl.play_songs(["here1", "away", "here2"].map(named).to_vec(), 0, "", Asked::List);
        ctl.set_unreachable(true);
        ctl.arm_next();
        let armed_offline = ctl.playback.borrow().next_token;
        assert_ne!(armed_offline, 0);
        assert_eq!(ctl.playback.borrow().next_cursor, 2, "offline arms here2 past away");

        ctl.set_unreachable(false);
        let armed_online = ctl.playback.borrow().next_token;
        assert_ne!(armed_online, 0, "Back online must re-arm the next song");
        assert_ne!(armed_online, armed_offline, "Back online must replace the stale offline-armed token");
        assert_eq!(ctl.playback.borrow().next_cursor, 1, "Back online must line up away, not here2");
        ctl.on_engine_event(Event::Started(armed_online));
        assert_eq!(current(), "away", "the very next song must play once Back online arrived");

        // 2. Offline mode on -> Offline mode off (`set_offline_mode(false)`): same re-arming.
        ctl.play_songs(["here1", "away", "here2"].map(named).to_vec(), 0, "", Asked::List);
        ctl.set_offline_mode(true);
        ctl.arm_next();
        let armed_offline = ctl.playback.borrow().next_token;
        assert_ne!(armed_offline, 0);
        assert_eq!(ctl.playback.borrow().next_cursor, 2);

        ctl.set_offline_mode(false);
        let armed_online = ctl.playback.borrow().next_token;
        assert_ne!(armed_online, 0, "turning Offline mode off must re-arm the next song");
        assert_ne!(armed_online, armed_offline);
        assert_eq!(ctl.playback.borrow().next_cursor, 1, "turning Offline mode off must line up away");
        ctl.on_engine_event(Event::Started(armed_online));
        assert_eq!(current(), "away");

        // 3. Repeat all wrapping past an unplayable song: [away, here1] at cursor 1.
        ctl.play_songs(["away", "here1"].map(named).to_vec(), 1, "", Asked::List);
        ctl.set_repeat(1);
        ctl.set_unreachable(true);
        ctl.arm_next();
        assert_eq!(ctl.playback.borrow().next_cursor, 1, "offline repeat-all wraps back to here1");
        ctl.set_unreachable(false);
        assert_eq!(ctl.playback.borrow().next_cursor, 0, "Back online repeat-all lines up away");
        assert_ne!(ctl.playback.borrow().next_token, 0);
        ctl.set_repeat(0);

        // 4. Guard — nothing changed: [here1, here2], here2 is already the very next song.
        //    Back online must leave the already-armed gapless handover untouched (same token).
        ctl.play_songs(["here1", "here2"].map(named).to_vec(), 0, "", Asked::List);
        ctl.set_unreachable(true);
        ctl.arm_next();
        let keep_token = ctl.playback.borrow().next_token;
        assert_ne!(keep_token, 0);
        assert_eq!(ctl.playback.borrow().next_cursor, 1);
        ctl.set_unreachable(false);
        assert_eq!(ctl.playback.borrow().next_token, keep_token, "unchanged next song must stay armed");
        assert_eq!(ctl.playback.borrow().next_cursor, 1);

        // 5. Guard — crossfade on with gapless off still re-arms on Back online.
        ctl.settings.borrow_mut().gapless = false;
        ctl.settings.borrow_mut().crossfade = 4.0;
        ctl.play_songs(["here1", "away", "here2"].map(named).to_vec(), 0, "", Asked::List);
        ctl.set_unreachable(true);
        ctl.arm_next();
        assert_eq!(ctl.playback.borrow().next_cursor, 2);
        ctl.set_unreachable(false);
        assert_eq!(ctl.playback.borrow().next_cursor, 1, "crossfade-only must still re-arm away");
        assert_ne!(ctl.playback.borrow().next_token, 0);
        ctl.settings.borrow_mut().gapless = true;
        ctl.settings.borrow_mut().crossfade = 0.0;

        // 6. Guard — paused when Back online arrives: stale skipped track is disarmed and not
        //    re-armed while paused.
        ctl.play_songs(["here1", "away", "here2"].map(named).to_vec(), 0, "", Asked::List);
        ctl.set_unreachable(true);
        ctl.arm_next();
        assert_eq!(ctl.playback.borrow().next_cursor, 2);
        ctl.playback.borrow_mut().playing = false;
        ctl.set_unreachable(false);
        assert_eq!(ctl.playback.borrow().next_token, 0, "paused Back online disarms stale next without re-arming");

        ctl.unreachable.set(false);
        ctl.reconnect_timer.stop();
        ctl.release_test_window();
        drop(ctl);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reconnect_lost_notice_is_omitted_while_paused() {
        assert_eq!(reconnect_lost_notice(false, false), None);
        assert_eq!(reconnect_lost_notice(false, true), None);
        assert_eq!(
            reconnect_lost_notice(true, false),
            Some("Lost the connection to the server. The music will carry on when it's back.")
        );
        assert_eq!(reconnect_lost_notice(true, true), Some(crate::subsonic::REFUSED));
    }

    /// WIN-PAUSED-NO-RECONNECTING (PR-3): when reconnect tries end while the song is paused, the
    /// app must not show "Lost the connection to the server. The music will carry on when it's
    /// back.", and when the server returns the song is reopened and stays paused until Play is
    /// pressed. While playing, that sentence still shows as before.
    #[test]
    fn paused_song_omits_will_carry_on_toast_and_reopens_paused_when_server_returns() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        const LOST_SAID: &str = "Lost the connection to the server. The music will carry on when it's back.";
        let events = crate::controller::test_loop::take();
        let dir = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-paused-no-carry-on")));
        let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
        ctl.engine.silence_for_test();
        let alive = Arc::new(AtomicBool::new(false));
        let served = alive.clone();
        let (address, _server) = crate::subsonic::fake::stoppable_server(move |target, _, stream| {
            if served.load(Ordering::SeqCst) && target.starts_with("/rest/ping") {
                crate::subsonic::fake::ok(stream, "");
            }
        });
        ctl.set_test_client(crate::subsonic::Client::new(&address, "walker", "made-up"));
        ctl.settings.borrow_mut().cache_limit_mb = 0;
        for id in ["here1", "here2"] {
            ctl.downloads.borrow_mut().add(crate::downloads::Entry {
                song: named(id),
                file: format!("{id}.flac"),
                bytes: 5,
                at: 1,
            });
        }

        let current = || ctl.playback.borrow().current().map(|song| song.id.clone()).unwrap_or_default();
        let fail = |token: u64| {
            ctl.on_engine_event(Event::Failed {
                token,
                message: "The connection to the server went quiet.".into(),
                unsupported: false,
                network: true,
                silent: false,
                shape: FaultShape::Connection,
            });
        };
        let wait_for = |what: &str, done: &dyn Fn() -> bool| {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !done() {
                let left = deadline.saturating_duration_since(Instant::now());
                assert!(!left.is_zero(), "timed out waiting for: {what}");
                let job = events.jobs.recv_timeout(left).unwrap_or_else(|_| panic!("no event while waiting for: {what}"));
                job();
            }
        };

        // PR-3 part 1: Next to away, Pause at once, tries end while paused -> no "will carry on" toast.
        ctl.play_songs(["here1", "away", "here2"].map(named).to_vec(), 0, "", Asked::List);
        ctl.next_track_here();
        ctl.set_playing_here(false);
        ctl.ui.global::<ui::Toast>().set_visible(false);
        ctl.ui.global::<ui::Toast>().set_text("".into());
        let tok = {
            let mut pb = ctl.playback.borrow_mut();
            pb.reconnects = 4;
            pb.current_token
        };
        fail(tok);
        wait_for("paused song waits for server after tries end", &|| ctl.waits_for_server());
        assert!(ctl.is_offline());
        assert_eq!(current(), "away", "paused song must not be passed over");
        assert!(!ctl.playback.borrow().playing, "must stay paused");
        assert!(!ctl.ui.global::<ui::Toast>().get_visible(), "PR-3: no toast while paused");
        assert_ne!(ctl.ui.global::<ui::Toast>().get_text().as_str(), LOST_SAID, "PR-3: no 'will carry on' while paused");

        // PR-3 part 2: server returns while still paused -> song reopens, stays paused, Play plays it.
        alive.store(true, Ordering::SeqCst);
        ctl.check_connection();
        wait_for("server returns and reopens paused song", &|| !ctl.is_offline() && !ctl.waits_for_server());
        assert_eq!(current(), "away");
        assert_ne!(ctl.playback.borrow().current_token, tok, "song is opened again when server returns");
        assert!(!ctl.playback.borrow().playing, "PR-3: stays paused after server returns");
        assert!(!ctl.ui.global::<ui::Player>().get_reconnecting(), "reconnecting clears once reopened");
        ctl.set_playing_here(true);
        assert!(ctl.playback.borrow().playing, "PR-3: Play plays the song");

        // Guard: while playing, exhausting tries still shows "will carry on".
        alive.store(false, Ordering::SeqCst);
        ctl.play_songs(["away"].map(named).to_vec(), 0, "", Asked::Song);
        ctl.ui.global::<ui::Toast>().set_visible(false);
        ctl.ui.global::<ui::Toast>().set_text("".into());
        let tok = {
            let mut pb = ctl.playback.borrow_mut();
            pb.reconnects = 4;
            pb.current_token
        };
        fail(tok);
        wait_for("playing song waits for server after tries end", &|| ctl.waits_for_server());
        assert!(ctl.playback.borrow().playing);
        assert!(ctl.ui.global::<ui::Toast>().get_visible());
        assert_eq!(ctl.ui.global::<ui::Toast>().get_text().as_str(), LOST_SAID);

        ctl.unreachable.set(false);
        ctl.reconnect_timer.stop();
        ctl.release_test_window();
        drop(ctl);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// MARK: with another device the host, the row of its song is marked on the page of the list
    /// it names, found by id; not when the song is listed twice, not on another list's page, not
    /// once the host has no song; it moves with the host's song. Playing here, the place the
    /// queue's song came from is marked, as before.
    #[test]
    fn the_hosts_song_is_marked_once_on_its_lists_page() {
        let list: Vec<Song> = ["A", "B", "C"].into_iter().map(named).collect();
        assert_eq!(row_to_mark(true, true, None, Some("B"), &list), Some(1), "marked");
        assert_eq!(row_to_mark(true, true, None, Some("C"), &list), Some(2), "moves on Next from the host");
        let twice: Vec<Song> = ["A", "B", "C", "B"].into_iter().map(named).collect();
        assert_eq!(row_to_mark(true, true, None, Some("B"), &twice), None, "listed twice: no row");
        assert_eq!(row_to_mark(true, true, None, Some("A"), &twice), Some(0), "the others still are");
        assert_eq!(row_to_mark(false, true, None, Some("B"), &list), None, "another list's page");
        assert_eq!(row_to_mark(true, true, None, None, &list), None, "the host stopped");
        assert_eq!(row_to_mark(true, true, None, Some("Z"), &list), None, "not in the list");
        assert_eq!(row_to_mark(true, true, Some(0), Some("B"), &list), Some(1), "a queue here left behind does not count");
        // This PC the host (or the host left): the queue's own place, even for a song listed twice.
        assert_eq!(row_to_mark(true, false, Some(3), None, &twice), Some(3), "playing here");
        assert_eq!(row_to_mark(true, false, Some(3), Some("A"), &twice), Some(3), "playing here");
        assert_eq!(row_to_mark(false, false, Some(1), None, &list), None, "playing here, another page");
    }

    /// MARK 2b: a queue taken from another device (its list named, no place in it known here)
    /// is marked on that list's page by its song's id, when listed once, as the host's is. A song
    /// listed twice is not marked, and stays so as the queue goes on: an adopted queue never
    /// learns its places. A queue started here, or a song queued here by hand, is as before.
    #[test]
    fn a_taken_queues_song_is_marked_once_on_its_lists_page() {
        fn mark(taken_list: bool, origin: Option<usize>, current: &str, songs: &[Song]) -> Option<usize> {
            let found = taken_song(false, taken_list, origin, Some(current));
            row_to_mark(true, found.is_some(), origin, found, songs)
        }
        let list: Vec<Song> = ["A", "B", "C"].into_iter().map(named).collect();
        let twice: Vec<Song> = ["A", "B", "C", "B"].into_iter().map(named).collect();
        assert_eq!(mark(true, None, "B", &list), Some(1), "marked at once");
        assert_eq!(mark(true, None, "C", &list), Some(2), "moves on Next");
        assert_eq!(mark(true, None, "B", &twice), None, "listed twice: no row");
        assert_eq!(mark(true, None, "C", &twice), Some(2), "the others still are");
        assert_eq!(mark(true, Some(3), "B", &twice), Some(3), "a place known here is kept");
        assert_eq!(mark(false, Some(1), "B", &list), Some(1), "started here: its place");
        assert_eq!(mark(false, None, "B", &list), None, "queued here by hand: as before");
        assert_eq!(taken_song(true, true, None, Some("B")), None, "following a host: the host's song decides");
    }

    #[test]
    fn turns_down_songs_that_have_no_levelling_tags() {
        let level = |settings: &Settings| level_gain(settings, &named("untagged"), false);
        let decibels = |gain: f32| 20.0 * gain.log10();
        // Treated as tagged "6 dB down" unless told otherwise: at the Quiet level (1 dB under
        // the tags' own reference) that's 7 dB down, at Normal (4 dB over it) 2 dB down.
        let mut settings = Settings { normalize: true, volume_level: 0, ..Default::default() };
        assert!((decibels(level(&settings)) + 7.0).abs() < 0.01);
        settings.volume_level = 1;
        assert!((decibels(level(&settings)) + 2.0).abs() < 0.01);
        settings.untagged_db = -9.0;
        assert!((decibels(level(&settings)) + 5.0).abs() < 0.01);
        // Never up: nothing says how much room the song's peaks leave.
        settings.untagged_db = -3.0;
        assert_eq!(level(&settings), 1.0);
        // "Leave" leaves them exactly as they are, at every level.
        settings.untagged_db = 0.0;
        settings.volume_level = 0;
        assert_eq!(level(&settings), 1.0);
        // With levelling off, nothing is touched.
        settings = Settings { normalize: false, untagged_db: -9.0, ..Default::default() };
        assert_eq!(level(&settings), 1.0);
        // A song with tags that say nothing about the track goes the same way as one without.
        let empty = Song { replay_gain: Some(ReplayGain { track_gain: None, album_gain: None, track_peak: None, album_peak: None }), ..Default::default() };
        let settings = Settings { normalize: true, volume_level: 1, ..Default::default() };
        assert!((decibels(level_gain(&settings, &empty, false)) + 2.0).abs() < 0.01);
    }

    /// A queue of these songs in this order, with the first one playing.
    fn queue_of(ids: &[&str]) -> Playback {
        let mut pb = Playback::new(&Settings::default());
        pb.queue = ids.iter().map(|id| named(id)).collect();
        pb.order = (0..ids.len()).collect();
        pb.origins = vec![None; ids.len()];
        pb
    }

    /// What's playing, then what's to come, with a star on the songs queued by hand.
    fn coming(pb: &Playback) -> String {
        let name = |&entry: &usize| format!("{}{}", pb.queue[entry].id, if pb.queue[entry].queued { "*" } else { "" });
        format!("{} | {}", pb.queue[pb.order[pb.cursor]].id, pb.order.iter().skip(pb.cursor + 1).map(name).collect::<Vec<_>>().join(" "))
    }

    #[test]
    fn songs_queued_by_hand_play_before_the_rest_of_the_list() {
        let mut pb = queue_of(&["a", "b", "c"]);
        pb.queue_up(vec![named("x")], false);
        assert_eq!(coming(&pb), "a | x* b c");
        // The next one queued goes behind the first, not in front of it...
        pb.queue_up(vec![named("y")], false);
        assert_eq!(coming(&pb), "a | x* y* b c");
        // ...unless it's to play next. A song that's already in the list is queued all the
        // same, and stays in the list too.
        pb.queue_up(vec![named("c")], true);
        assert_eq!(coming(&pb), "a | c* x* y* b c");
        assert_eq!(pb.queued_ahead(), 3);
        // Once the first of them is playing, two are left waiting.
        pb.cursor += 1;
        assert_eq!(pb.queued_ahead(), 2);
    }

    #[test]
    fn jumping_ahead_keeps_what_was_queued_by_hand() {
        let mut pb = queue_of(&["a", "b", "c", "d"]);
        pb.queue_up(vec![named("x"), named("y")], false);
        // To a song of the list: the queued songs wait behind it.
        assert!(pb.jump_ahead(3));
        assert_eq!(coming(&pb), "c | x* y* d");
        // To one of the queued songs: the others stay where they were.
        assert!(pb.jump_ahead(1));
        assert_eq!(coming(&pb), "y | x* d");
        assert!(!pb.jump_ahead(9));
    }

    #[test]
    fn moving_a_song_takes_it_into_the_queued_part_or_out_of_it() {
        let mut pb = queue_of(&["a", "b", "c"]);
        pb.queue_up(vec![named("x"), named("y")], false);
        pb.move_ahead(2, 0, true);
        assert_eq!(coming(&pb), "a | b* x* y* c");
        pb.move_ahead(1, 3, false);
        assert_eq!(coming(&pb), "a | b* y* c x");
        // Out of range: nothing happens.
        pb.move_ahead(1, 9, true);
        assert_eq!(coming(&pb), "a | b* y* c x");
    }

    /// A move that would change nothing is known to be one before anything is counted for
    /// it: an entry put down where it was, as what it was, or one that is not there.
    #[test]
    fn a_move_to_the_same_place_as_the_same_thing_changes_nothing() {
        let mut pb = queue_of(&["a", "b", "c"]);
        pb.queue_up(vec![named("x"), named("y")], false);
        assert_eq!(coming(&pb), "a | x* y* b c");
        for (from, to, queued) in [(0, 0, true), (1, 1, true), (2, 2, false), (3, 3, false), (1, 9, true), (9, 1, false), (9, 9, true)] {
            assert!(!pb.moves_ahead(from, to, queued), "{from} to {to}, queued {queued}");
            let before = coming(&pb);
            pb.move_ahead(from, to, queued);
            assert_eq!(coming(&pb), before, "{from} to {to}, queued {queued}");
        }
        // Another place; or the same place, into the queued part or out of it.
        for (from, to, queued) in [(0, 1, true), (2, 0, false), (1, 1, false), (2, 2, true)] {
            assert!(pb.moves_ahead(from, to, queued), "{from} to {to}, queued {queued}");
        }
        pb.move_ahead(1, 1, false);
        assert_eq!(coming(&pb), "a | x* y b c");
    }

    #[test]
    fn clears_one_part_of_the_queue_and_leaves_the_other() {
        let mut pb = queue_of(&["a", "b", "c"]);
        pb.cursor = 1;
        pb.queue_up(vec![named("x"), named("y")], false);
        assert_eq!(coming(&pb), "b | x* y* c");
        let mut list = queue_of(&["a", "b", "c"]);
        list.cursor = 1;
        list.queue_up(vec![named("x"), named("y")], false);
        list.clear_ahead(false);
        assert_eq!(coming(&list), "b | x* y*");
        pb.clear_ahead(true);
        assert_eq!(coming(&pb), "b | c");
        // What was played before is still there to go back to.
        assert_eq!(pb.queue[pb.order[0]].id, "a");
    }

    #[test]
    fn queue_undo_detects_the_next_song_before_the_window_hears_about_it() {
        let mut pb = queue_of(&["current", "next"]);
        assert!(!pb.undo_too_late(0, 0));
        pb.next_token = 8;
        assert!(!pb.undo_too_late(0, 7));
        assert!(pb.undo_too_late(0, 8));
        pb.cursor = 1;
        assert!(pb.undo_too_late(0, 7));
    }

    #[test]
    fn undoing_either_clear_restores_exact_occurrences_without_rewinding() {
        for queued in [true, false] {
            let mut pb = queue_of(&["repeat", "playing", "repeat", "last"]);
            pb.order = vec![0, 1, 3, 2];
            pb.cursor = 1;
            pb.origins = vec![Some(0), Some(1), Some(2), Some(3)];
            pb.queue_up(vec![named("repeat"), named("manual")], false);
            pb.position = 12.0;
            pb.current_token = 42;
            let before = pb.lineup();
            let expected = before.clone();
            pb.clear_ahead(queued);
            assert_ne!(pb.order.len(), expected.order.len());
            pb.position = 15.0;
            pb.restore_lineup(before);
            assert_eq!(pb.queue, expected.songs);
            assert_eq!(pb.origins, expected.origins);
            assert_eq!(pb.order, expected.order);
            assert_eq!(pb.cursor, expected.cursor);
            assert_eq!(pb.position, 15.0);
            assert_eq!(pb.current_token, 42);
        }
    }

    #[test]
    fn shuffling_leaves_what_was_queued_by_hand_next() {
        let mut pb = queue_of(&["a", "b", "c", "d", "e", "f"]);
        pb.cursor = 2;
        pb.queue_up(vec![named("x"), named("y")], false);
        pb.rearrange_keeping_queued(|pb| pb.shuffle_order());
        assert!(coming(&pb).starts_with("c | x* y* "), "{}", coming(&pb));
        assert_eq!(pb.order.len(), 8);
        // And turning shuffle off again puts the list back in order around them.
        let current = pb.order[pb.cursor];
        pb.rearrange_keeping_queued(|pb| {
            pb.order = (0..pb.queue.len()).collect();
            pb.cursor = current;
        });
        assert_eq!(coming(&pb), "c | x* y* d e f");
    }

    #[test]
    fn dropping_an_entry_keeps_the_place_in_the_queue() {
        let mut pb = queue_of(&["a", "b", "c", "d"]);
        pb.cursor = 2;
        pb.drop_at(0);
        assert_eq!(coming(&pb), "c | d");
        pb.drop_at(2);
        assert_eq!(coming(&pb), "c | ");
        assert_eq!(pb.queue.len(), 2);
    }

    #[test]
    fn loudness_levels_respect_peaks() {
        let mut settings = Settings { normalize: true, volume_level: 1, ..Default::default() };
        // A loud modern master is turned down: -8 dB of ReplayGain plus Normal's +4 dB.
        assert!((level_gain(&settings, &song(-8.0, 1.0), false) - 10f32.powf(-4.0 / 20.0)).abs() < 0.001);
        // A quiet track with full-scale peaks can't be raised without clipping.
        assert_eq!(level_gain(&settings, &song(3.0, 1.0), false), 1.0);
        // Unless Loud is chosen, which allows a little and leans on the limiter.
        settings.volume_level = 2;
        assert!((level_gain(&settings, &song(3.0, 1.0), false) - 1.41).abs() < 0.001);
        // Off means untouched, as does a file with no ReplayGain tag.
        settings.normalize = false;
        assert_eq!(level_gain(&settings, &song(-8.0, 1.0), false), 1.0);
        settings.normalize = true;
        assert_eq!(level_gain(&settings, &Song::default(), false), 1.0);
        // Playing through an album, Auto uses the album's value (5 dB lower in this fixture);
        // "Song" never does, and "Album" always does.
        settings.volume_level = 1;
        let album = 10f32.powf((-8.0 - 5.0 + 4.0) / 20.0);
        assert!((level_gain(&settings, &song(-8.0, 1.0), true) - album).abs() < 0.001);
        settings.level_mode = 1;
        assert!((level_gain(&settings, &song(-8.0, 1.0), true) - 10f32.powf(-4.0 / 20.0)).abs() < 0.001);
        settings.level_mode = 2;
        assert!((level_gain(&settings, &song(-8.0, 1.0), false) - album).abs() < 0.001);
    }
}

/// J6: every entry of the queue has a number of its own, which moves with it and is never given
/// again, Jam or no Jam: by it the queue's menus and keys, and a Jam's guests, know which entry is
/// which.
#[cfg(test)]
mod entries {
    use super::*;

    fn queue(ids: &str) -> Playback {
        let mut pb = Playback::new(&Settings::default());
        pb.queue = ids.chars().map(|id| Song { id: id.to_string(), ..Default::default() }).collect();
        pb.order = (0..pb.queue.len()).collect();
        pb.stamp();
        pb
    }

    fn numbers(pb: &Playback) -> Vec<u64> {
        pb.order.iter().map(|&at| pb.queue[at].entry).collect()
    }

    fn ahead(pb: &Playback) -> String {
        pb.order.iter().skip(pb.cursor + 1).map(|&at| pb.queue[at].id.as_str()).collect()
    }

    #[test]
    fn each_entry_has_a_number_of_its_own() {
        let mut pb = queue("PAB");
        assert_eq!(numbers(&pb), [1, 2, 3]);
        // A copy of an entry taken from the queue itself (as "Play next" from the queue's menu
        // would, were the number not cleared) is a new entry.
        let copy = pb.queue[1].clone();
        pb.queue.push(copy);
        pb.order.push(3);
        pb.stamp();
        assert_eq!(numbers(&pb), [1, 2, 3, 4]);
        // Queued by hand: always a new one.
        let copy = pb.queue[2].clone();
        pb.queue_up(vec![copy], true);
        pb.stamp();
        assert_eq!((ahead(&pb).as_str(), numbers(&pb)), ("BABA", vec![1, 5, 2, 3, 4]));
        assert_eq!(pb.newest(), 5);
    }

    #[test]
    fn a_whole_queue_is_all_new_entries() {
        let mut pb = queue("PAB");
        pb.queue.swap(1, 2);
        pb.numbered_anew();
        assert_eq!((numbers(&pb), pb.newest()), (vec![4, 5, 6], 6));
        assert_eq!(pb.place_of(2), None, "a number of the queue before is nobody's");
    }

    #[test]
    fn what_an_undo_brings_back_is_new() {
        let mut pb = queue("PABC");
        let before = pb.lineup();
        pb.clear_ahead(false);
        let kept = pb.queue.iter().map(|song| song.entry).collect();
        pb.restore_lineup(before);
        pb.renumber_returning(&kept);
        assert_eq!(numbers(&pb), [1, 5, 6, 7], "the one that stayed keeps its number");
    }

    #[test]
    fn a_clear_takes_what_was_there_and_what_it_names() {
        let mut pb = queue("PABCD");
        pb.queue_up(vec![Song { id: "X".into(), ..Default::default() }], false);
        pb.stamp();
        assert_eq!((ahead(&pb).as_str(), numbers(&pb)), ("XABCD", vec![1, 6, 2, 3, 4, 5]));
        // Up to C's number, and D named: what came after (X) stays, and so does what plays.
        assert_eq!(pb.clear_upto(4, &[5]), 4);
        assert_eq!((ahead(&pb).as_str(), pb.current().map(|song| song.id.as_str())), ("X", Some("P")));
    }

    #[test]
    fn an_entry_is_found_only_ahead() {
        let mut pb = queue("PABA");
        assert_eq!((pb.place_of(2), pb.place_of(4), pb.place_of(1), pb.place_of(0), pb.place_of(9)), (Some(0), Some(2), None, None, None));
        pb.cursor = 2;
        assert_eq!((pb.place_of(2), pb.place_of(4)), (None, Some(0)));
    }
}
