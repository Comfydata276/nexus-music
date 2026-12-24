//! Pure play assembly over stored listening rows in both the recap and compact forms.
//!
//! No I/O, no clock, no threads: feed stored rows from `listening_events` in any order
//! and receive one [`Play`] per Start with its Stops, Pauses, Resumes, and Seeks merged.

use std::collections::{BTreeMap, HashMap};
use std::fmt;

use chrono::{DateTime, FixedOffset, NaiveDate, Timelike};
use serde_json::value::RawValue;

use super::wire::{self, Fields, Value as _};
use super::{
    Began, DeviceId, EventId, Fault, Kind, PLAY_MAX_MS, Placed, PlayedFrom, Sound, Stopped,
    TIME_MAX_MS, clean_display_text, clean_text, disallowed_display_char, raw_field,
    read_genres, recap, text, typed,
};

/// A Start claiming a device time more than five minutes after server arrival is flagged
/// as `clock_ahead`, matching [`crate::time::CLOCK_SLACK`].
pub const CLOCK_AHEAD_SLACK_MS: u64 = 5 * 60 * 1000;

const LABEL_BYTES: usize = 200;
const ZONE_BYTES: usize = 128;
const MAX_ARTIST_CREDITS: usize = 32;
const MAX_ALBUM_ARTIST_CREDITS: usize = 16;
const OFFSET_MIN_BOUND: i16 = 840;

/// One row read from `listening_events`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StoredRow<'a> {
    pub device: DeviceId,
    pub line: &'a str,
    pub raw_event: Option<&'a str>,
    pub received_ms: Option<u64>,
}

impl<'a> StoredRow<'a> {
    /// A row stored only in the old compact form (`raw_event IS NULL`).
    pub fn compact(device: DeviceId, line: &'a str) -> Self {
        Self { device, line, raw_event: None, received_ms: None }
    }

    /// A row stored in recap form (`raw_event IS NOT NULL`).
    pub fn recap(device: DeviceId, raw_event: &'a str, received_ms: Option<u64>) -> Self {
        Self { device, line: "{}", raw_event: Some(raw_event), received_ms }
    }
}

/// Which stored representation supplied an event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum SourceForm {
    Compact,
    Recap,
}

/// Result of feeding one stored row into [`PlayReader`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowOutcome {
    /// A play event (Start, Stop, Pause, Resume, or Seek) was accepted.
    Accepted,
    /// The same event was already seen with equal or richer detail.
    Duplicate,
    /// A non-play event (search, open, fault, action, or unknown kind) was skipped.
    Ignored,
    /// The row could not be decoded or failed structural validation.
    Invalid,
}

/// One credited artist on a song or album.
#[derive(Clone, PartialEq, Eq)]
pub struct ArtistCredit {
    pub id: String,
    pub name: String,
    pub mbid: Option<String>,
}

impl fmt::Debug for ArtistCredit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ArtistCredit(..)")
    }
}

/// Local calendar date and clock hour/minute derived from a UTC instant and an offset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalMoment {
    pub offset_min: i16,
    pub date: NaiveDate,
    pub hour: u8,
    pub minute: u8,
}

impl LocalMoment {
    /// Convert a UTC millisecond timestamp into a local date, hour, and minute using the
    /// given UTC offset in minutes (`-840..=840`).
    pub fn from_utc(utc_ms: u64, offset_min: i16) -> Option<Self> {
        if utc_ms > TIME_MAX_MS || !(-OFFSET_MIN_BOUND..=OFFSET_MIN_BOUND).contains(&offset_min) {
            return None;
        }
        let offset_secs = i32::from(offset_min).checked_mul(60)?;
        let zone = FixedOffset::east_opt(offset_secs)?;
        let utc = DateTime::from_timestamp_millis(i64::try_from(utc_ms).ok()?)?;
        let local = utc.with_timezone(&zone);
        Some(Self {
            offset_min,
            date: local.date_naive(),
            hour: local.hour() as u8,
            minute: local.minute() as u8,
        })
    }
}

/// Where a play was started from (category).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SourceKind {
    Album,
    Playlist,
    Artist,
    Radio,
    Mix,
    Search,
    Queue,
    LikedSongs,
    Downloads,
}

/// Where a play was started from, with its ID, copied name, or search words where kept.
#[derive(Clone, PartialEq, Eq)]
pub enum Source {
    Album { id: String, name: Option<String> },
    Playlist { id: String, name: Option<String> },
    Artist { id: String, name: Option<String> },
    Radio { id: String, name: Option<String> },
    Mix { id: String, name: Option<String> },
    Search { words: String },
    Queue,
    LikedSongs,
    Downloads { id: Option<String>, name: Option<String> },
}

impl fmt::Debug for Source {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Source(..)")
    }
}

impl Source {
    pub fn kind(&self) -> SourceKind {
        match self {
            Self::Album { .. } => SourceKind::Album,
            Self::Playlist { .. } => SourceKind::Playlist,
            Self::Artist { .. } => SourceKind::Artist,
            Self::Radio { .. } => SourceKind::Radio,
            Self::Mix { .. } => SourceKind::Mix,
            Self::Search { .. } => SourceKind::Search,
            Self::Queue => SourceKind::Queue,
            Self::LikedSongs => SourceKind::LikedSongs,
            Self::Downloads { .. } => SourceKind::Downloads,
        }
    }

    pub fn id(&self) -> Option<&str> {
        match self {
            Self::Album { id, .. }
            | Self::Playlist { id, .. }
            | Self::Artist { id, .. }
            | Self::Radio { id, .. }
            | Self::Mix { id, .. } => Some(id.as_str()),
            Self::Downloads { id, .. } => id.as_deref(),
            Self::Search { .. } | Self::Queue | Self::LikedSongs => None,
        }
    }

    pub fn name(&self) -> Option<&str> {
        match self {
            Self::Album { name, .. }
            | Self::Playlist { name, .. }
            | Self::Artist { name, .. }
            | Self::Radio { name, .. }
            | Self::Mix { name, .. }
            | Self::Downloads { name, .. } => name.as_deref(),
            Self::Search { .. } | Self::Queue | Self::LikedSongs => None,
        }
    }
}

/// How playback of a song began.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StartTrigger {
    PressedHere,
    NextInQueue,
    AddedByItself,
    AnotherDevice,
    Car,
    Jam,
}

/// Where the audio bytes came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AudioSource {
    Streamed,
    KeptCopy,
    Download,
}

/// Queue repeat mode at Start.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RepeatMode {
    Off,
    All,
    One,
}

/// One seek within a play.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Seek {
    pub at_ms: u64,
    pub from_ms: u32,
    pub to_ms: u32,
}

/// Song identity key: recording MusicBrainz ID when tagged, otherwise the song ID, the same
/// one whichever of its albums it was played from.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum SongKey<'a> {
    RecordingMbid(&'a str),
    SongId(std::borrow::Cow<'a, str>),
}

/// One listening play assembled from its Start and any matching Stops, Pauses, Resumes, and Seeks.
#[derive(Clone, PartialEq, Eq)]
pub struct Play {
    pub id: EventId,
    pub device: DeviceId,
    pub sequence: u64,
    pub form: SourceForm,

    pub song_id: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub genres: Vec<String>,

    pub artists: Vec<ArtistCredit>,
    pub artists_total: Option<usize>,
    pub album_artists: Vec<ArtistCredit>,
    pub album_artists_total: Option<usize>,
    pub album_id: Option<String>,
    pub release_year: Option<u16>,
    pub track_length_ms: Option<u32>,
    pub track_number: Option<u16>,
    pub disc_number: Option<u16>,
    pub recording_mbid: Option<String>,
    pub album_mbid: Option<String>,
    pub start_position_ms: u32,

    pub started_at_ms: u64,
    pub started_local: Option<LocalMoment>,
    pub local_zone: Option<String>,
    pub received_ms: Option<u64>,
    pub clock_ahead: bool,

    pub from: Option<Source>,
    pub began: Option<StartTrigger>,
    pub sound: Option<AudioSource>,
    pub car_connected: Option<bool>,
    pub offline_mode: Option<bool>,
    pub shuffle: Option<bool>,
    pub repeat: Option<RepeatMode>,

    pub heard_ms: Option<u32>,
    pub why: Option<Stopped>,
    pub end_position_ms: Option<u32>,
    pub stop_duration_ms: Option<u32>,
    pub ended_at_ms: Option<u64>,
    pub ended_local: Option<LocalMoment>,
    pub stop_count: u32,

    pub pauses: u32,
    pub resumes: u32,
    pub seeks: Vec<Seek>,
}

impl fmt::Debug for Play {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Play(..)")
    }
}

impl Play {
    /// Merge key for counting songs: recording MusicBrainz ID when present, else song ID.
    pub fn song_key(&self) -> SongKey<'_> {
        match self.recording_mbid.as_deref() {
            Some(mbid) => SongKey::RecordingMbid(mbid),
            None => SongKey::SongId(crate::ids::recording(&self.song_id)),
        }
    }

    /// The play's own local start moment when recorded, otherwise computed from a
    /// caller-supplied fallback offset without mutating the play.
    pub fn local_with_fallback(&self, fallback_offset_min: i16) -> Option<LocalMoment> {
        self.started_local
            .or_else(|| LocalMoment::from_utc(self.started_at_ms, fallback_offset_min))
    }
}

/// The time zone name recorded most often across `plays`, breaking ties lexicographically.
pub fn most_recorded_zone(plays: &[Play]) -> Option<&str> {
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for zone in plays.iter().filter_map(|play| play.local_zone.as_deref()) {
        *counts.entry(zone).or_default() += 1;
    }
    let mut best: Option<(&str, usize)> = None;
    for (zone, count) in counts {
        if best.is_none_or(|(_, best_count)| count > best_count) {
            best = Some((zone, count));
        }
    }
    best.map(|(zone, _)| zone)
}

/// The UTC offset (in minutes) recorded most often across `plays`, breaking ties by smaller offset.
pub fn most_recorded_offset_min(plays: &[Play]) -> Option<i16> {
    let mut counts: BTreeMap<i16, usize> = BTreeMap::new();
    for offset in plays
        .iter()
        .filter_map(|play| play.started_local.map(|local| local.offset_min))
    {
        *counts.entry(offset).or_default() += 1;
    }
    let mut best: Option<(i16, usize)> = None;
    for (offset, count) in counts {
        if best.is_none_or(|(_, best_count)| count > best_count) {
            best = Some((offset, count));
        }
    }
    best.map(|(offset, _)| offset)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EventTag {
    Start,
    Stop,
    Pause,
    Resume,
    Seek,
}

#[derive(Clone, Copy)]
struct SeenEvent {
    form: SourceForm,
    target_start: EventId,
    tag: EventTag,
}

struct StartData {
    id: EventId,
    at_ms: u64,
    sequence: u64,
    form: SourceForm,

    song_id: String,
    title: String,
    artist: String,
    album: String,
    genres: Vec<String>,

    artists: Vec<ArtistCredit>,
    artists_total: Option<usize>,
    album_artists: Vec<ArtistCredit>,
    album_artists_total: Option<usize>,
    album_id: Option<String>,
    release_year: Option<u16>,
    track_length_ms: Option<u32>,
    track_number: Option<u16>,
    disc_number: Option<u16>,
    recording_mbid: Option<String>,
    album_mbid: Option<String>,
    start_position_ms: u32,

    started_local: Option<LocalMoment>,
    local_zone: Option<String>,
    received_ms: Option<u64>,
    clock_ahead: bool,

    from: Option<Source>,
    began: Option<StartTrigger>,
    sound: Option<AudioSource>,
    car_connected: Option<bool>,
    offline_mode: Option<bool>,
    shuffle: Option<bool>,
    repeat: Option<RepeatMode>,
}

struct StopEntry {
    id: EventId,
    at_ms: u64,
    sequence: u64,
    position_ms: Option<u32>,
    duration_ms: Option<u32>,
    heard_ms: Option<u32>,
    why: Stopped,
    local: Option<LocalMoment>,
}

struct SeekEntry {
    id: EventId,
    at_ms: u64,
    sequence: u64,
    from_ms: u32,
    to_ms: u32,
}

#[derive(Default)]
struct PlayBucket {
    start: Option<StartData>,
    stops: Vec<StopEntry>,
    pauses: u32,
    resumes: u32,
    seeks: Vec<SeekEntry>,
}

enum PlayEventKind {
    Start(Box<StartData>),
    Stop { start: EventId, entry: StopEntry },
    Pause { start: EventId },
    Resume { start: EventId },
    Seek { start: EventId, entry: SeekEntry },
}

struct PlayEvent {
    id: EventId,
    form: SourceForm,
    kind: PlayEventKind,
}

enum Parsed {
    Event(PlayEvent),
    Ignored,
    Invalid,
}

/// Accumulates stored listening rows in any order and folds them into plays.
#[derive(Default)]
pub struct PlayReader {
    seen: HashMap<(DeviceId, EventId), SeenEvent>,
    buckets: HashMap<(DeviceId, EventId), PlayBucket>,
    starts: usize,
}

impl PlayReader {
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether at least one Start row has been accepted so far.
    pub fn has_starts(&self) -> bool {
        self.starts > 0
    }

    /// Observe one stored row. Rows may arrive in any order, with duplicates, and in either
    /// compact or recap form.
    pub fn observe(&mut self, row: StoredRow<'_>) -> RowOutcome {
        self.observe_inner(row, false)
    }

    /// Observe a follow-up row (Stop, Pause, Resume, Seek) only when its Start is already
    /// present in this reader. Unreadable rows still return [`RowOutcome::Invalid`]; follow-up
    /// rows for Starts outside the reader are skipped without allocating orphan buckets.
    pub fn observe_for_started(&mut self, row: StoredRow<'_>) -> RowOutcome {
        self.observe_inner(row, true)
    }

    fn observe_inner(&mut self, row: StoredRow<'_>, only_known_starts: bool) -> RowOutcome {
        let parsed = match row.raw_event {
            Some(raw) => parse_recap(raw, row.received_ms),
            None => parse_compact(row.line, row.received_ms),
        };
        let event = match parsed {
            Parsed::Event(event) => event,
            Parsed::Ignored => return RowOutcome::Ignored,
            Parsed::Invalid => return RowOutcome::Invalid,
        };
        let (target_start, tag) = match &event.kind {
            PlayEventKind::Start(_) => (event.id, EventTag::Start),
            PlayEventKind::Stop { start, .. } => (*start, EventTag::Stop),
            PlayEventKind::Pause { start } => (*start, EventTag::Pause),
            PlayEventKind::Resume { start } => (*start, EventTag::Resume),
            PlayEventKind::Seek { start, .. } => (*start, EventTag::Seek),
        };
        if only_known_starts && tag != EventTag::Start {
            let known = self
                .buckets
                .get(&(row.device, target_start))
                .is_some_and(|bucket| bucket.start.is_some());
            if !known {
                return RowOutcome::Ignored;
            }
        }
        let key = (row.device, event.id);
        let upgraded = if let Some(existing) = self.seen.get(&key) {
            if existing.form >= event.form
                || existing.target_start != target_start
                || existing.tag != tag
            {
                return RowOutcome::Duplicate;
            }
            true
        } else {
            false
        };
        self.seen.insert(
            key,
            SeenEvent { form: event.form, target_start, tag },
        );
        let bucket = self.buckets.entry((row.device, target_start)).or_default();
        match event.kind {
            PlayEventKind::Start(start) => {
                if bucket.start.is_none() {
                    self.starts += 1;
                }
                bucket.start = Some(*start);
            }
            PlayEventKind::Stop { entry, .. } => {
                if let Some(slot) = bucket.stops.iter_mut().find(|s| s.id == entry.id) {
                    *slot = entry;
                } else {
                    bucket.stops.push(entry);
                }
            }
            PlayEventKind::Pause { .. } => {
                if !upgraded {
                    bucket.pauses = bucket.pauses.saturating_add(1);
                }
            }
            PlayEventKind::Resume { .. } => {
                if !upgraded {
                    bucket.resumes = bucket.resumes.saturating_add(1);
                }
            }
            PlayEventKind::Seek { entry, .. } => {
                if let Some(slot) = bucket.seeks.iter_mut().find(|s| s.id == entry.id) {
                    *slot = entry;
                } else {
                    bucket.seeks.push(entry);
                }
            }
        }
        RowOutcome::Accepted
    }

    /// Finish reading and produce one [`Play`] per Start, sorted deterministically by
    /// `(started_at_ms, device, sequence, id)`.
    pub fn finish(self) -> Vec<Play> {
        drop(self.seen);
        let mut plays = Vec::with_capacity(self.starts);
        for ((device, _), mut bucket) in self.buckets {
            let Some(start) = bucket.start else { continue };
            let end = merge_stops(bucket.stops);
            bucket.seeks.sort_by_key(|seek| (seek.at_ms, seek.sequence, seek.id));
            let seeks = bucket
                .seeks
                .into_iter()
                .map(|seek| Seek {
                    at_ms: seek.at_ms,
                    from_ms: seek.from_ms,
                    to_ms: seek.to_ms,
                })
                .collect();
            plays.push(Play {
                id: start.id,
                device,
                sequence: start.sequence,
                form: start.form,
                song_id: start.song_id,
                title: start.title,
                artist: start.artist,
                album: start.album,
                genres: start.genres,
                artists: start.artists,
                artists_total: start.artists_total,
                album_artists: start.album_artists,
                album_artists_total: start.album_artists_total,
                album_id: start.album_id,
                release_year: start.release_year,
                track_length_ms: start.track_length_ms,
                track_number: start.track_number,
                disc_number: start.disc_number,
                recording_mbid: start.recording_mbid,
                album_mbid: start.album_mbid,
                start_position_ms: start.start_position_ms,
                started_at_ms: start.at_ms,
                started_local: start.started_local,
                local_zone: start.local_zone,
                received_ms: start.received_ms,
                clock_ahead: start.clock_ahead,
                from: start.from,
                began: start.began,
                sound: start.sound,
                car_connected: start.car_connected,
                offline_mode: start.offline_mode,
                shuffle: start.shuffle,
                repeat: start.repeat,
                heard_ms: end.heard_ms,
                why: end.why,
                end_position_ms: end.end_position_ms,
                stop_duration_ms: end.stop_duration_ms,
                ended_at_ms: end.ended_at_ms,
                ended_local: end.ended_local,
                stop_count: end.stop_count,
                pauses: bucket.pauses,
                resumes: bucket.resumes,
                seeks,
            });
        }
        plays.sort_by_key(|play| (play.started_at_ms, play.device, play.sequence, play.id));
        plays
    }
}

/// Read stored listening rows in any order and return one [`Play`] per Start, sorted
/// deterministically by start time, device, sequence, and event ID.
pub fn read<'a>(rows: impl IntoIterator<Item = StoredRow<'a>>) -> Vec<Play> {
    let mut reader = PlayReader::new();
    for row in rows {
        reader.observe(row);
    }
    reader.finish()
}

struct MergedStop {
    heard_ms: Option<u32>,
    why: Option<Stopped>,
    end_position_ms: Option<u32>,
    stop_duration_ms: Option<u32>,
    ended_at_ms: Option<u64>,
    ended_local: Option<LocalMoment>,
    stop_count: u32,
}

fn is_unmeasured_unknown(stop: &StopEntry) -> bool {
    matches!(stop.why, Stopped::Unknown) && stop.heard_ms.is_none()
}

fn merge_stops(mut stops: Vec<StopEntry>) -> MergedStop {
    let empty = || MergedStop {
        heard_ms: None,
        why: None,
        end_position_ms: None,
        stop_duration_ms: None,
        ended_at_ms: None,
        ended_local: None,
        stop_count: 0,
    };
    if stops.is_empty() {
        return empty();
    }
    stops.sort_by_key(|stop| (stop.at_ms, stop.sequence, stop.id));
    let kept: Vec<&StopEntry> = stops
        .iter()
        .filter(|stop| !is_unmeasured_unknown(stop))
        .collect();
    if let Some(decisive) = kept
        .iter()
        .rev()
        .find(|stop| !matches!(stop.why, Stopped::Unknown))
        .or_else(|| kept.last())
        .copied()
    {
        let mut heard_total: Option<u32> = None;
        for stop in &kept {
            if let Some(ms) = stop.heard_ms {
                let sum = heard_total.unwrap_or(0).saturating_add(ms).min(PLAY_MAX_MS);
                heard_total = Some(sum);
            }
        }
        let stop_duration_ms = decisive
            .duration_ms
            .or_else(|| kept.iter().rev().find_map(|stop| stop.duration_ms));
        MergedStop {
            heard_ms: heard_total,
            why: Some(decisive.why),
            end_position_ms: decisive.position_ms,
            stop_duration_ms,
            ended_at_ms: Some(decisive.at_ms),
            ended_local: decisive.local,
            stop_count: u32::try_from(kept.len()).unwrap_or(u32::MAX),
        }
    } else if let Some(chosen) = stops
        .iter()
        .rev()
        .find(|stop| stop.position_ms.is_some())
        .or_else(|| stops.first())
    {
        // Only unmeasured unknown Stop(s) exist (e.g. kill with end never seen).
        // Prefer one that preserved a saved position over a bare downgrade Stop.
        MergedStop {
            heard_ms: None,
            why: Some(Stopped::Unknown),
            end_position_ms: chosen.position_ms,
            stop_duration_ms: chosen.duration_ms,
            ended_at_ms: Some(chosen.at_ms),
            ended_local: chosen.local,
            stop_count: 1,
        }
    } else {
        empty()
    }
}

fn parse_compact(line: &str, received_ms: Option<u64>) -> Parsed {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed == "{}" {
        return Parsed::Ignored;
    }
    let Ok(placed) = Placed::read_stored(trimmed.as_bytes()) else {
        return Parsed::Invalid;
    };
    let record = placed.record();
    let id = record.id();
    let at_ms = record.at_ms();
    let sequence = placed.sequence();
    let kind = match record.kind() {
        Kind::Start {
            song_id,
            title,
            artist,
            album,
            genres,
            from,
            began,
            sound,
            position_ms,
        } => PlayEventKind::Start(Box::new(StartData {
            id,
            at_ms,
            sequence,
            form: SourceForm::Compact,
            song_id: song_id.clone(),
            title: clean_text(title),
            artist: clean_text(artist),
            album: clean_text(album),
            genres: genres.clone(),
            artists: Vec::new(),
            artists_total: None,
            album_artists: Vec::new(),
            album_artists_total: None,
            album_id: None,
            release_year: None,
            track_length_ms: None,
            track_number: None,
            disc_number: None,
            recording_mbid: None,
            album_mbid: None,
            start_position_ms: *position_ms,
            started_local: None,
            local_zone: None,
            received_ms,
            clock_ahead: is_clock_ahead(at_ms, received_ms),
            from: map_compact_source(from),
            began: map_compact_began(*began),
            sound: map_compact_sound(*sound),
            car_connected: None,
            offline_mode: None,
            shuffle: None,
            repeat: None,
        })),
        Kind::Stop {
            start,
            position_ms,
            duration_ms,
            heard_ms,
            why,
        } => PlayEventKind::Stop {
            start: *start,
            entry: StopEntry {
                id,
                at_ms,
                sequence,
                position_ms: *position_ms,
                duration_ms: *duration_ms,
                heard_ms: *heard_ms,
                why: *why,
                local: None,
            },
        },
        Kind::Pause { start, .. } => PlayEventKind::Pause { start: *start },
        Kind::Resume { start, .. } => PlayEventKind::Resume { start: *start },
        Kind::Seek {
            start,
            from_ms,
            to_ms,
        } => PlayEventKind::Seek {
            start: *start,
            entry: SeekEntry {
                id,
                at_ms,
                sequence,
                from_ms: *from_ms,
                to_ms: *to_ms,
            },
        },
        Kind::Search { .. } | Kind::Open { .. } | Kind::Fault { .. } => {
            return Parsed::Ignored;
        }
    };
    Parsed::Event(PlayEvent {
        id,
        form: SourceForm::Compact,
        kind,
    })
}

fn parse_recap(raw: &str, received_ms: Option<u64>) -> Parsed {
    let Ok(raw_value) = wire::read_raw(raw.as_bytes(), recap::EVENT_LIMIT) else {
        return Parsed::Invalid;
    };
    let Ok(fields) = Fields::read(raw_value) else {
        return Parsed::Invalid;
    };
    let Ok(id) = fields.get::<EventId>("id") else {
        return Parsed::Invalid;
    };
    let Ok(at_ms) = fields.get::<u64>("at_ms") else {
        return Parsed::Invalid;
    };
    let Ok(sequence) = fields.get::<u64>("sequence") else {
        return Parsed::Invalid;
    };
    if at_ms > TIME_MAX_MS || sequence == 0 {
        return Parsed::Invalid;
    }
    let (local_offset_min, local_zone) = parse_local(fields.0.get("local").copied());
    let Ok(event_raw) = raw_field(&fields, "event") else {
        return Parsed::Invalid;
    };
    let Ok(event) = Fields::read(event_raw) else {
        return Parsed::Invalid;
    };
    let Ok(kind) = text(&event, "kind") else {
        return Parsed::Invalid;
    };
    if kind.len() > 64
        || !kind.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        || !kind
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
    {
        return Parsed::Invalid;
    }

    let event_kind = match kind.as_str() {
        "start" => {
            let Ok(song_id) = text(&event, "song_id") else {
                return Parsed::Invalid;
            };
            if !crate::ids::ok(&song_id) {
                return Parsed::Invalid;
            }
            let Ok(title) = text(&event, "title") else {
                return Parsed::Invalid;
            };
            let Ok(artist) = text(&event, "artist") else {
                return Parsed::Invalid;
            };
            let Ok(album) = text(&event, "album") else {
                return Parsed::Invalid;
            };
            let Ok(position_ms) = typed::<u32>(&event, "position_ms") else {
                return Parsed::Invalid;
            };
            if position_ms > PLAY_MAX_MS {
                return Parsed::Invalid;
            }
            let artists = parse_credits(event.0.get("artists").copied(), MAX_ARTIST_CREDITS);
            let artists_total = opt_u64(&event, "artists_total")
                .and_then(|n| usize::try_from(n).ok())
                .filter(|&n| n >= artists.len());
            let album_artists =
                parse_credits(event.0.get("album_artists").copied(), MAX_ALBUM_ARTIST_CREDITS);
            let album_artists_total = opt_u64(&event, "album_artists_total")
                .and_then(|n| usize::try_from(n).ok())
                .filter(|&n| n >= album_artists.len());
            let started_local =
                local_offset_min.and_then(|offset| LocalMoment::from_utc(at_ms, offset));
            PlayEventKind::Start(Box::new(StartData {
                id,
                at_ms,
                sequence,
                form: SourceForm::Recap,
                song_id,
                title: clean_text(&title),
                artist: clean_text(&artist),
                album: clean_text(&album),
                genres: read_genres(event.0.get("genres").copied()),
                artists,
                artists_total,
                album_artists,
                album_artists_total,
                album_id: opt_opaque_id(&event, "album_id"),
                release_year: opt_u64(&event, "release_year")
                    .and_then(|n| u16::try_from(n).ok())
                    .filter(|year| (1..=9999).contains(year)),
                track_length_ms: opt_u64(&event, "track_length_ms")
                    .and_then(|n| u32::try_from(n).ok())
                    .filter(|ms| (1..=PLAY_MAX_MS).contains(ms)),
                track_number: opt_u64(&event, "track_number")
                    .and_then(|n| u16::try_from(n).ok())
                    .filter(|n| *n > 0),
                disc_number: opt_u64(&event, "disc_number")
                    .and_then(|n| u16::try_from(n).ok())
                    .filter(|n| *n > 0),
                recording_mbid: opt_uuid(&event, "recording_mbid"),
                album_mbid: opt_uuid(&event, "album_mbid"),
                start_position_ms: position_ms,
                started_local,
                local_zone,
                received_ms,
                clock_ahead: is_clock_ahead(at_ms, received_ms),
                from: event.0.get("from").copied().and_then(parse_recap_source),
                began: event
                    .0
                    .get("began")
                    .and_then(|raw| wire::json_string(raw).ok())
                    .and_then(|s| parse_began(&s)),
                sound: event
                    .0
                    .get("sound")
                    .and_then(|raw| wire::json_string(raw).ok())
                    .and_then(|s| parse_sound(&s)),
                car_connected: opt_bool(&event, "car_connected"),
                offline_mode: opt_bool(&event, "offline_mode"),
                shuffle: opt_bool(&event, "shuffle"),
                repeat: event
                    .0
                    .get("repeat")
                    .and_then(|raw| wire::json_string(raw).ok())
                    .and_then(|s| parse_repeat(&s)),
            }))
        }
        "stop" => {
            let Ok(start) = event.get::<EventId>("start") else {
                return Parsed::Invalid;
            };
            if start == id {
                return Parsed::Invalid;
            }
            let local = local_offset_min.and_then(|offset| LocalMoment::from_utc(at_ms, offset));
            PlayEventKind::Stop {
                start,
                entry: StopEntry {
                    id,
                    at_ms,
                    sequence,
                    position_ms: opt_play_ms(&event, "position_ms"),
                    duration_ms: opt_play_ms(&event, "duration_ms"),
                    heard_ms: opt_play_ms(&event, "heard_ms"),
                    why: parse_recap_stopped(event.0.get("why").copied()),
                    local,
                },
            }
        }
        "pause" => {
            let Ok(start) = event.get::<EventId>("start") else {
                return Parsed::Invalid;
            };
            let Ok(position_ms) = typed::<u32>(&event, "position_ms") else {
                return Parsed::Invalid;
            };
            if start == id || position_ms > PLAY_MAX_MS {
                return Parsed::Invalid;
            }
            PlayEventKind::Pause { start }
        }
        "resume" => {
            let Ok(start) = event.get::<EventId>("start") else {
                return Parsed::Invalid;
            };
            let Ok(position_ms) = typed::<u32>(&event, "position_ms") else {
                return Parsed::Invalid;
            };
            if start == id || position_ms > PLAY_MAX_MS {
                return Parsed::Invalid;
            }
            PlayEventKind::Resume { start }
        }
        "seek" => {
            let Ok(start) = event.get::<EventId>("start") else {
                return Parsed::Invalid;
            };
            let Ok(from_ms) = typed::<u32>(&event, "from_ms") else {
                return Parsed::Invalid;
            };
            let Ok(to_ms) = typed::<u32>(&event, "to_ms") else {
                return Parsed::Invalid;
            };
            if start == id || from_ms > PLAY_MAX_MS || to_ms > PLAY_MAX_MS {
                return Parsed::Invalid;
            }
            PlayEventKind::Seek {
                start,
                entry: SeekEntry {
                    id,
                    at_ms,
                    sequence,
                    from_ms,
                    to_ms,
                },
            }
        }
        _ => return Parsed::Ignored,
    };

    Parsed::Event(PlayEvent {
        id,
        form: SourceForm::Recap,
        kind: event_kind,
    })
}

fn is_clock_ahead(started_at_ms: u64, received_ms: Option<u64>) -> bool {
    received_ms.is_some_and(|received| started_at_ms > received.saturating_add(CLOCK_AHEAD_SLACK_MS))
}

/// Extract a validated `(zone, offset_min)` pair from a raw recap JSON event, if present.
pub fn read_local_hint(raw: &str) -> Option<(Option<String>, Option<i16>)> {
    let raw_value = wire::read_raw(raw.as_bytes(), recap::EVENT_LIMIT).ok()?;
    let fields = Fields::read(raw_value).ok()?;
    let (offset_min, zone) = parse_local(fields.0.get("local").copied());
    (zone.is_some() || offset_min.is_some()).then_some((zone, offset_min))
}

fn parse_local(raw: Option<&RawValue>) -> (Option<i16>, Option<String>) {
    let Some(fields) = raw.and_then(|value| Fields::read(value).ok()) else {
        return (None, None);
    };
    let offset_min = fields
        .0
        .get("offset_min")
        .and_then(|raw| wire::plain_json::<i64>(raw.get()).ok())
        .and_then(|value| i16::try_from(value).ok())
        .filter(|offset| (-OFFSET_MIN_BOUND..=OFFSET_MIN_BOUND).contains(offset));
    let zone = fields
        .0
        .get("zone")
        .and_then(|raw| wire::json_string(raw).ok())
        .and_then(|zone| clean_label(&zone, ZONE_BYTES));
    (offset_min, zone)
}

fn parse_recap_source(raw: &RawValue) -> Option<Source> {
    let from = Fields::read(raw).ok()?;
    let kind = text(&from, "kind").ok()?;
    let name = from
        .0
        .get("name")
        .and_then(|raw| wire::json_string(raw).ok())
        .and_then(|s| clean_label(&s, LABEL_BYTES));
    match kind.as_str() {
        "album" => Some(Source::Album {
            id: opt_opaque_id(&from, "id")?,
            name,
        }),
        "playlist" => Some(Source::Playlist {
            id: opt_opaque_id(&from, "id")?,
            name,
        }),
        "artist" => Some(Source::Artist {
            id: opt_opaque_id(&from, "id")?,
            name,
        }),
        "radio" => Some(Source::Radio {
            id: opt_opaque_id(&from, "id")?,
            name,
        }),
        "mix" => Some(Source::Mix {
            id: opt_own_id(&from, super::nonempty)?,
            name,
        }),
        "search" => {
            let words = text(&from, "words").ok()?;
            Some(Source::Search {
                words: clean_search_words(&words),
            })
        }
        "queue" => Some(Source::Queue),
        "liked_songs" => Some(Source::LikedSongs),
        "downloads" => Some(Source::Downloads {
            id: opt_own_id(&from, super::downloads_id_ok),
            name,
        }),
        _ => None,
    }
}

fn clean_search_words(words: &str) -> String {
    let cleaned = clean_text(words);
    if cleaned.trim().is_empty() && words.chars().any(disallowed_display_char) {
        String::new()
    } else {
        cleaned
    }
}

fn parse_began(raw: &str) -> Option<StartTrigger> {
    match raw {
        "pressed_here" => Some(StartTrigger::PressedHere),
        "next_in_queue" => Some(StartTrigger::NextInQueue),
        "added_by_itself" => Some(StartTrigger::AddedByItself),
        "another_device" => Some(StartTrigger::AnotherDevice),
        "car" => Some(StartTrigger::Car),
        "jam" => Some(StartTrigger::Jam),
        _ => None,
    }
}

fn parse_sound(raw: &str) -> Option<AudioSource> {
    match raw {
        "streamed" => Some(AudioSource::Streamed),
        "kept_copy" => Some(AudioSource::KeptCopy),
        "download" => Some(AudioSource::Download),
        _ => None,
    }
}

fn parse_repeat(raw: &str) -> Option<RepeatMode> {
    match raw {
        "off" => Some(RepeatMode::Off),
        "all" => Some(RepeatMode::All),
        "one" => Some(RepeatMode::One),
        _ => None,
    }
}

fn parse_recap_stopped(raw: Option<&RawValue>) -> Stopped {
    let Some(fields) = raw.and_then(|value| Fields::read(value).ok()) else {
        return Stopped::Unknown;
    };
    let Ok(kind) = text(&fields, "kind") else {
        return Stopped::Unknown;
    };
    match kind.as_str() {
        "finished" => Stopped::Finished,
        "next" => Stopped::Next,
        "previous" => Stopped::Previous,
        "another_choice" => Stopped::AnotherChoice,
        "stopped" => Stopped::Stopped,
        "unknown" => Stopped::Unknown,
        "error" => fields
            .0
            .get("fault")
            .and_then(|raw| Fault::read(raw).ok())
            .map_or(Stopped::Unknown, |fault| Stopped::Error { fault }),
        _ => Stopped::Unknown,
    }
}

fn parse_credits(raw: Option<&RawValue>, cap: usize) -> Vec<ArtistCredit> {
    let Some(items) = raw.and_then(|value| wire::plain_json::<Vec<&RawValue>>(value.get()).ok())
    else {
        return Vec::new();
    };
    let mut credits = Vec::new();
    for item in items {
        let Ok(fields) = Fields::read(item) else {
            continue;
        };
        let Some(id) = opt_opaque_id(&fields, "id") else {
            continue;
        };
        let Some(name) = fields
            .0
            .get("name")
            .and_then(|raw| wire::json_string(raw).ok())
            .and_then(|s| clean_label(&s, LABEL_BYTES))
        else {
            continue;
        };
        let mbid = opt_uuid(&fields, "mbid");
        credits.push(ArtistCredit { id, name, mbid });
        if credits.len() == cap {
            break;
        }
    }
    credits
}

/// The id of a list that an app may have made itself.
fn opt_own_id(from: &Fields<'_>, ok: impl Fn(&str) -> bool) -> Option<String> {
    wire::json_string(from.0.get("id")?).ok().filter(|id| ok(id)).map(|id| id.to_string())
}

fn opt_opaque_id(fields: &Fields<'_>, key: &str) -> Option<String> {
    crate::ids::read(fields.0.get(key)?).ok()
}

fn clean_label(raw: &str, max_bytes: usize) -> Option<String> {
    let cleaned = clean_display_text(raw);
    (!cleaned.is_empty() && cleaned.len() <= max_bytes).then_some(cleaned)
}

fn opt_uuid(fields: &Fields<'_>, key: &str) -> Option<String> {
    let raw = wire::json_string(fields.0.get(key)?).ok()?;
    let valid = raw.len() == 36
        && raw.bytes().enumerate().all(|(offset, byte)| {
            if matches!(offset, 8 | 13 | 18 | 23) {
                byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        });
    valid.then(|| raw.to_ascii_lowercase())
}

fn opt_u64(fields: &Fields<'_>, key: &str) -> Option<u64> {
    u64::read(fields.0.get(key)?).ok()
}

fn opt_bool(fields: &Fields<'_>, key: &str) -> Option<bool> {
    bool::read(fields.0.get(key)?).ok()
}

fn opt_play_ms(fields: &Fields<'_>, key: &str) -> Option<u32> {
    let raw = fields.0.get(key)?;
    if raw.get() == "null" {
        return None;
    }
    wire::plain_json::<u32>(raw.get())
        .ok()
        .filter(|ms| *ms <= PLAY_MAX_MS)
}

fn map_compact_source(from: &PlayedFrom) -> Option<Source> {
    match from {
        PlayedFrom::Album { id } => Some(Source::Album {
            id: id.clone(),
            name: None,
        }),
        PlayedFrom::Playlist { id } => Some(Source::Playlist {
            id: id.clone(),
            name: None,
        }),
        PlayedFrom::Artist { id } => Some(Source::Artist {
            id: id.clone(),
            name: None,
        }),
        PlayedFrom::Radio { id } => Some(Source::Radio {
            id: id.clone(),
            name: None,
        }),
        PlayedFrom::Mix { id } => Some(Source::Mix {
            id: id.clone(),
            name: None,
        }),
        PlayedFrom::Search { words } => Some(Source::Search {
            words: words.clone(),
        }),
        PlayedFrom::Queue => Some(Source::Queue),
        PlayedFrom::LikedSongs => Some(Source::LikedSongs),
        PlayedFrom::Unknown => None,
    }
}

fn map_compact_began(began: Began) -> Option<StartTrigger> {
    match began {
        Began::PressedHere => Some(StartTrigger::PressedHere),
        Began::NextInQueue => Some(StartTrigger::NextInQueue),
        Began::AddedByItself => Some(StartTrigger::AddedByItself),
        Began::AnotherDevice => Some(StartTrigger::AnotherDevice),
        Began::Car => Some(StartTrigger::Car),
        Began::Jam => Some(StartTrigger::Jam),
        Began::Unknown => None,
    }
}

fn map_compact_sound(sound: Sound) -> Option<AudioSource> {
    match sound {
        Sound::Streamed => Some(AudioSource::Streamed),
        Sound::KeptCopy => Some(AudioSource::KeptCopy),
        Sound::Download => Some(AudioSource::Download),
        Sound::Unknown => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nexus::events::recap::{self, Credit, LocalTime, StartFacts};
    use crate::nexus::events::{
        Began, Fault, FaultPlace, FaultShape, Kind, PLAY_MAX_MS, PlayedFrom, Record, Sound,
        end_open_start,
    };
    use serde_json::{Value, json};

    fn dev(n: u64) -> DeviceId {
        DeviceId::new(n).unwrap()
    }

    fn eid(n: u8) -> EventId {
        EventId::from_bytes([n; 16])
    }

    fn compact_line(id: u8, at_ms: u64, seq: u64, kind: Kind) -> String {
        let placed = Record::new(eid(id), at_ms, kind).unwrap().place(seq).unwrap();
        String::from_utf8(placed.line().unwrap()).unwrap()
    }

    fn recap_start_json(
        id: u8,
        at_ms: u64,
        seq: u64,
        kind: Kind,
        facts: StartFacts,
    ) -> (String, String) {
        let placed = Record::new(eid(id), at_ms, kind).unwrap().place(seq).unwrap();
        let row = recap::Row::start(&placed, facts).unwrap();
        let compact = row
            .ordinary()
            .map(|p| String::from_utf8(p.line().unwrap()).unwrap())
            .unwrap_or_else(|| "{}".to_owned());
        (compact, row.original().to_owned())
    }

    fn recap_event_json(
        id: u8,
        at_ms: u64,
        seq: u64,
        kind: Kind,
        local: Option<(i16, &str)>,
    ) -> (String, String) {
        let placed = Record::new(eid(id), at_ms, kind).unwrap().place(seq).unwrap();
        let mut value = serde_json::to_value(&placed).unwrap();
        if let Some((offset_min, zone)) = local {
            value["local"] = json!({ "offset_min": offset_min, "zone": zone });
        }
        let raw = serde_json::to_string(&value).unwrap();
        let row = recap::Row::read(raw.as_bytes()).unwrap();
        let compact = row
            .ordinary()
            .map(|p| String::from_utf8(p.line().unwrap()).unwrap())
            .unwrap_or_else(|| "{}".to_owned());
        (compact, row.original().to_owned())
    }

    fn sample_start_kind() -> Kind {
        Kind::Start {
            song_id: "song-harbour-1".into(),
            title: "Harbour Lights".into(),
            artist: "Kestrel Trio feat. Guest Voice".into(),
            album: "Northern Crossing".into(),
            genres: vec!["Indie Folk".into(), "Acoustic".into()],
            from: PlayedFrom::Playlist { id: "pl-sunday".into() },
            began: Began::PressedHere,
            sound: Sound::Streamed,
            position_ms: 0,
        }
    }

    fn sample_facts() -> StartFacts {
        StartFacts {
            local: LocalTime {
                offset_min: Some(600),
                zone: Some("Australia/Brisbane".into()),
            },
            artists: vec![
                Credit {
                    id: Some("art-kestrel".into()),
                    name: "Kestrel Trio".into(),
                    mbid: Some("11111111-2222-3333-4444-555555555555".into()),
                },
                Credit {
                    id: Some("art-guest".into()),
                    name: "Guest Voice".into(),
                    mbid: None,
                },
            ],
            album_artists: vec![Credit {
                id: Some("art-kestrel".into()),
                name: "Kestrel Trio".into(),
                mbid: Some("11111111-2222-3333-4444-555555555555".into()),
            }],
            album_id: Some("alb-crossing".into()),
            release_year: Some(2024),
            track_length_ms: Some(215_000),
            track_number: Some(3),
            disc_number: Some(1),
            recording_mbid: Some("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee".into()),
            album_mbid: Some("99999999-8888-7777-6666-555555555555".into()),
            source_name: Some("Sunday Drive".into()),
            from_downloads: false,
            downloads_id: None,
            car_connected: Some(true),
            offline_mode: Some(false),
            shuffle: Some(true),
            repeat: Some("all".into()),
        }
    }

    // 1. A plain play (full recap form)
    #[test]
    fn plain_recap_play_keeps_every_fact() {
        // 2026-07-15T04:30:00Z -> 2026-07-15 14:30 +10:00
        let start_ms = 1_784_089_800_000;
        let stop_ms = start_ms + 215_000;
        let (s_line, s_raw) = recap_start_json(1, start_ms, 1, sample_start_kind(), sample_facts());
        let (e_line, e_raw) = recap_event_json(
            2,
            stop_ms,
            2,
            Kind::Stop {
                start: eid(1),
                position_ms: Some(215_000),
                duration_ms: Some(215_000),
                heard_ms: Some(215_000),
                why: Stopped::Finished,
            },
            Some((600, "Australia/Brisbane")),
        );

        let plays = read([
            StoredRow {
                device: dev(10),
                line: &s_line,
                raw_event: Some(&s_raw),
                received_ms: Some(start_ms + 2_000),
            },
            StoredRow {
                device: dev(10),
                line: &e_line,
                raw_event: Some(&e_raw),
                received_ms: Some(stop_ms + 2_000),
            },
        ]);

        assert_eq!(plays.len(), 1);
        let p = &plays[0];
        assert_eq!(p.id, eid(1));
        assert_eq!(p.device, dev(10));
        assert_eq!(p.sequence, 1);
        assert_eq!(p.form, SourceForm::Recap);
        assert_eq!(p.song_id, "song-harbour-1");
        assert_eq!(p.title, "Harbour Lights");
        assert_eq!(p.artist, "Kestrel Trio feat. Guest Voice");
        assert_eq!(p.album, "Northern Crossing");
        assert_eq!(p.genres, vec!["Indie Folk", "Acoustic"]);
        assert_eq!(p.artists.len(), 2);
        assert_eq!(p.artists[0].id, "art-kestrel");
        assert_eq!(p.artists[0].name, "Kestrel Trio");
        assert_eq!(
            p.artists[0].mbid.as_deref(),
            Some("11111111-2222-3333-4444-555555555555")
        );
        assert_eq!(p.artists[1].id, "art-guest");
        assert_eq!(p.artists[1].mbid, None);
        assert_eq!(p.artists_total, None);
        assert_eq!(p.album_artists.len(), 1);
        assert_eq!(p.album_id.as_deref(), Some("alb-crossing"));
        assert_eq!(p.release_year, Some(2024));
        assert_eq!(p.track_length_ms, Some(215_000));
        assert_eq!(p.track_number, Some(3));
        assert_eq!(p.disc_number, Some(1));
        assert_eq!(
            p.recording_mbid.as_deref(),
            Some("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee")
        );
        assert_eq!(
            p.album_mbid.as_deref(),
            Some("99999999-8888-7777-6666-555555555555")
        );
        assert_eq!(
            p.song_key(),
            SongKey::RecordingMbid("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee")
        );
        assert_eq!(p.started_at_ms, start_ms);
        assert_eq!(
            p.started_local,
            Some(LocalMoment {
                offset_min: 600,
                date: NaiveDate::from_ymd_opt(2026, 7, 15).unwrap(),
                hour: 14,
                minute: 30,
            })
        );
        assert_eq!(p.local_zone.as_deref(), Some("Australia/Brisbane"));
        assert_eq!(p.received_ms, Some(start_ms + 2_000));
        assert!(!p.clock_ahead);
        assert_eq!(
            p.from,
            Some(Source::Playlist {
                id: "pl-sunday".into(),
                name: Some("Sunday Drive".into()),
            })
        );
        assert_eq!(p.from.as_ref().unwrap().kind(), SourceKind::Playlist);
        assert_eq!(p.from.as_ref().unwrap().id(), Some("pl-sunday"));
        assert_eq!(p.from.as_ref().unwrap().name(), Some("Sunday Drive"));
        assert_eq!(p.began, Some(StartTrigger::PressedHere));
        assert_eq!(p.sound, Some(AudioSource::Streamed));
        assert_eq!(p.car_connected, Some(true));
        assert_eq!(p.offline_mode, Some(false));
        assert_eq!(p.shuffle, Some(true));
        assert_eq!(p.repeat, Some(RepeatMode::All));
        assert_eq!(p.heard_ms, Some(215_000));
        assert_eq!(p.why, Some(Stopped::Finished));
        assert_eq!(p.end_position_ms, Some(215_000));
        assert_eq!(p.stop_duration_ms, Some(215_000));
        assert_eq!(p.ended_at_ms, Some(stop_ms));
        assert_eq!(
            p.ended_local,
            Some(LocalMoment {
                offset_min: 600,
                date: NaiveDate::from_ymd_opt(2026, 7, 15).unwrap(),
                hour: 14,
                minute: 33,
            })
        );
        assert_eq!(p.stop_count, 1);
        assert_eq!(p.pauses, 0);
        assert_eq!(p.resumes, 0);
        assert!(p.seeks.is_empty());
    }

    // 2. A skipped play (both normal and recap Stop with missing duration_ms)
    #[test]
    fn skipped_play_keeps_reason_and_heard_time_even_without_duration() {
        let start_ms = 1_784_090_000_000;
        let (_, s_raw) = recap_start_json(1, start_ms, 1, sample_start_kind(), StartFacts::default());
        let skip_raw = serde_json::to_string(&json!({
            "id": eid(2).to_hex(),
            "at_ms": start_ms + 12_000,
            "sequence": 2,
            "event": {
                "kind": "stop",
                "start": eid(1).to_hex(),
                "position_ms": 12_000,
                "duration_ms": null,
                "heard_ms": 12_000,
                "why": { "kind": "next" }
            }
        }))
        .unwrap();
        let checked = recap::Row::read(skip_raw.as_bytes()).unwrap();
        let compact_stop = String::from_utf8(checked.ordinary().unwrap().line().unwrap()).unwrap();
        assert!(compact_stop.contains(r#""kind":"unknown""#));

        let plays = read([
            StoredRow::recap(dev(1), &s_raw, Some(start_ms + 1_000)),
            StoredRow {
                device: dev(1),
                line: &compact_stop,
                raw_event: Some(checked.original()),
                received_ms: Some(start_ms + 13_000),
            },
        ]);
        assert_eq!(plays.len(), 1);
        assert_eq!(plays[0].why, Some(Stopped::Next));
        assert_eq!(plays[0].heard_ms, Some(12_000));
        assert_eq!(plays[0].end_position_ms, Some(12_000));
        assert_eq!(plays[0].stop_duration_ms, None);
    }

    // 3. Pause, resume, and seek folded in
    #[test]
    fn pauses_resumes_and_seeks_are_folded_in_chronological_order() {
        let t0 = 1_784_100_000_000;
        let start = compact_line(1, t0, 1, sample_start_kind());
        let pause1 = compact_line(2, t0 + 30_000, 2, Kind::Pause { start: eid(1), position_ms: 30_000 });
        let resume1 = compact_line(3, t0 + 60_000, 3, Kind::Resume { start: eid(1), position_ms: 30_000 });
        let seek1 = compact_line(
            4,
            t0 + 80_000,
            4,
            Kind::Seek { start: eid(1), from_ms: 50_000, to_ms: 90_000 },
        );
        let seek2 = compact_line(
            5,
            t0 + 95_000,
            5,
            Kind::Seek { start: eid(1), from_ms: 105_000, to_ms: 85_000 },
        );
        let pause2 = compact_line(6, t0 + 110_000, 6, Kind::Pause { start: eid(1), position_ms: 100_000 });
        let resume2 = compact_line(7, t0 + 120_000, 7, Kind::Resume { start: eid(1), position_ms: 100_000 });
        let stop = compact_line(
            8,
            t0 + 235_000,
            8,
            Kind::Stop {
                start: eid(1),
                position_ms: Some(215_000),
                duration_ms: Some(215_000),
                heard_ms: Some(195_000),
                why: Stopped::Finished,
            },
        );

        let plays = read([
            StoredRow::compact(dev(2), &stop),
            StoredRow::compact(dev(2), &seek2),
            StoredRow::compact(dev(2), &pause1),
            StoredRow::compact(dev(2), &start),
            StoredRow::compact(dev(2), &resume2),
            StoredRow::compact(dev(2), &seek1),
            StoredRow::compact(dev(2), &pause2),
            StoredRow::compact(dev(2), &resume1),
        ]);
        assert_eq!(plays.len(), 1);
        let p = &plays[0];
        assert_eq!(p.pauses, 2);
        assert_eq!(p.resumes, 2);
        assert_eq!(
            p.seeks,
            vec![
                Seek { at_ms: t0 + 80_000, from_ms: 50_000, to_ms: 90_000 },
                Seek { at_ms: t0 + 95_000, from_ms: 105_000, to_ms: 85_000 },
            ]
        );
        assert_eq!(p.heard_ms, Some(195_000));
        assert_eq!(p.why, Some(Stopped::Finished));
    }

    // 4. A restart that resumes the same play (two measured Stops separated by Resume)
    #[test]
    fn restart_resuming_same_play_sums_disjoint_measured_stops() {
        let t0 = 1_784_200_000_000;
        let (_, start_raw) = recap_start_json(1, t0, 1, sample_start_kind(), StartFacts::default());
        let (_, stop1_raw) = recap_event_json(
            2,
            t0 + 50_000,
            2,
            Kind::Stop {
                start: eid(1),
                position_ms: Some(40_000),
                duration_ms: None,
                heard_ms: Some(40_000),
                why: Stopped::Unknown,
            },
            None,
        );
        let (_, resume_raw) = recap_event_json(
            3,
            t0 + 60_000,
            3,
            Kind::Resume { start: eid(1), position_ms: 40_000 },
            None,
        );
        let (_, stop2_raw) = recap_event_json(
            4,
            t0 + 235_000,
            4,
            Kind::Stop {
                start: eid(1),
                position_ms: Some(215_000),
                duration_ms: Some(215_000),
                heard_ms: Some(175_000),
                why: Stopped::Finished,
            },
            None,
        );

        let plays = read([
            StoredRow::recap(dev(3), &start_raw, None),
            StoredRow::recap(dev(3), &stop1_raw, None),
            StoredRow::recap(dev(3), &resume_raw, None),
            StoredRow::recap(dev(3), &stop2_raw, None),
        ]);
        assert_eq!(plays.len(), 1);
        let p = &plays[0];
        assert_eq!(p.heard_ms, Some(215_000));
        assert_eq!(p.why, Some(Stopped::Finished));
        assert_eq!(p.end_position_ms, Some(215_000));
        assert_eq!(p.stop_duration_ms, Some(215_000));
        assert_eq!(p.ended_at_ms, Some(t0 + 235_000));
        assert_eq!(p.stop_count, 2);
        assert_eq!(p.resumes, 1);
    }

    // 5. A kill with the end never seen ("unknown", no time heard)
    #[test]
    fn kill_with_end_never_seen_leaves_heard_ms_absent_and_why_unknown() {
        let t0 = 1_784_300_000_000;
        let start = compact_line(1, t0, 1, sample_start_kind());
        let recovered = end_open_start(eid(1), Some((eid(1), 42_000)), eid(2), t0 + 90_000)
            .unwrap()
            .place(2)
            .unwrap();
        let stop = String::from_utf8(recovered.line().unwrap()).unwrap();

        let plays = read([
            StoredRow::compact(dev(4), &start),
            StoredRow::compact(dev(4), &stop),
        ]);
        assert_eq!(plays.len(), 1);
        let p = &plays[0];
        assert_eq!(p.why, Some(Stopped::Unknown));
        assert_eq!(p.heard_ms, None);
        assert_eq!(p.end_position_ms, Some(42_000));
        assert_eq!(p.stop_duration_ms, None);
        assert_eq!(p.ended_at_ms, Some(t0 + 90_000));
        assert_eq!(p.stop_count, 1);
    }

    // 6. The extra Stop after a downgrade (R1 section 2)
    #[test]
    fn extra_unmeasured_unknown_stop_after_downgrade_is_ignored() {
        let t0 = 1_784_400_000_000;
        let start = compact_line(1, t0, 1, sample_start_kind());
        let (_, measured_stop) = recap_event_json(
            2,
            t0 + 215_000,
            2,
            Kind::Stop {
                start: eid(1),
                position_ms: Some(215_000),
                duration_ms: Some(215_000),
                heard_ms: Some(215_000),
                why: Stopped::Finished,
            },
            Some((600, "Australia/Brisbane")),
        );
        let extra = end_open_start(eid(1), None, eid(3), t0 + 900_000)
            .unwrap()
            .place(2)
            .unwrap();
        let extra_stop = String::from_utf8(extra.line().unwrap()).unwrap();

        let plays = read([
            StoredRow::compact(dev(5), &start),
            StoredRow::recap(dev(5), &measured_stop, Some(t0 + 216_000)),
            StoredRow::compact(dev(5), &extra_stop),
        ]);
        assert_eq!(plays.len(), 1);
        let p = &plays[0];
        assert_eq!(p.why, Some(Stopped::Finished));
        assert_eq!(p.heard_ms, Some(215_000));
        assert_eq!(p.end_position_ms, Some(215_000));
        assert_eq!(p.stop_duration_ms, Some(215_000));
        assert_eq!(p.ended_at_ms, Some(t0 + 215_000));
        assert_eq!(p.stop_count, 1);

        let (_, checkpoint_stop) = recap_event_json(
            12,
            t0 + 50_000,
            2,
            Kind::Stop {
                start: eid(11),
                position_ms: Some(45_000),
                duration_ms: None,
                heard_ms: Some(45_000),
                why: Stopped::Unknown,
            },
            None,
        );
        let start2 = compact_line(11, t0, 1, sample_start_kind());
        let extra2 = String::from_utf8(
            end_open_start(eid(11), None, eid(13), t0 + 999_000)
                .unwrap()
                .place(2)
                .unwrap()
                .line()
                .unwrap(),
        )
        .unwrap();
        let plays2 = read([
            StoredRow::compact(dev(5), &extra2),
            StoredRow::recap(dev(5), &checkpoint_stop, None),
            StoredRow::compact(dev(5), &start2),
        ]);
        assert_eq!(plays2.len(), 1);
        assert_eq!(plays2[0].why, Some(Stopped::Unknown));
        assert_eq!(plays2[0].heard_ms, Some(45_000));
        assert_eq!(plays2[0].end_position_ms, Some(45_000));
        assert_eq!(plays2[0].ended_at_ms, Some(t0 + 50_000));
        assert_eq!(plays2[0].stop_count, 1);
    }

    // 7. Rows out of order and duplicated produce identical deterministic output
    #[test]
    fn out_of_order_and_duplicated_rows_produce_identical_plays() {
        let t0 = 1_784_500_000_000;
        let (_, s1) = recap_start_json(1, t0, 1, sample_start_kind(), sample_facts());
        let (_, e1) = recap_event_json(
            2,
            t0 + 60_000,
            2,
            Kind::Stop {
                start: eid(1),
                position_ms: Some(60_000),
                duration_ms: Some(215_000),
                heard_ms: Some(60_000),
                why: Stopped::Next,
            },
            Some((600, "Australia/Brisbane")),
        );
        let (_, p1) = recap_event_json(
            3,
            t0 + 20_000,
            3,
            Kind::Pause { start: eid(1), position_ms: 20_000 },
            None,
        );
        let s2 = compact_line(4, t0 + 100_000, 4, sample_start_kind());
        let e2 = compact_line(
            5,
            t0 + 200_000,
            5,
            Kind::Stop {
                start: eid(4),
                position_ms: Some(100_000),
                duration_ms: Some(215_000),
                heard_ms: Some(100_000),
                why: Stopped::Stopped,
            },
        );

        let ordered = read([
            StoredRow::recap(dev(1), &s1, Some(t0 + 500)),
            StoredRow::recap(dev(1), &p1, Some(t0 + 20_500)),
            StoredRow::recap(dev(1), &e1, Some(t0 + 60_500)),
            StoredRow::compact(dev(1), &s2),
            StoredRow::compact(dev(1), &e2),
        ]);

        let mut reader = PlayReader::new();
        assert_eq!(reader.observe(StoredRow::compact(dev(1), &e2)), RowOutcome::Accepted);
        assert_eq!(reader.observe(StoredRow::recap(dev(1), &e1, Some(t0 + 60_500))), RowOutcome::Accepted);
        assert_eq!(reader.observe(StoredRow::recap(dev(1), &e1, Some(t0 + 60_500))), RowOutcome::Duplicate);
        assert_eq!(reader.observe(StoredRow::recap(dev(1), &p1, Some(t0 + 20_500))), RowOutcome::Accepted);
        assert_eq!(reader.observe(StoredRow::recap(dev(1), &p1, Some(t0 + 20_500))), RowOutcome::Duplicate);
        assert_eq!(reader.observe(StoredRow::compact(dev(1), &s2)), RowOutcome::Accepted);
        assert_eq!(reader.observe(StoredRow::compact(dev(1), &s2)), RowOutcome::Duplicate);
        assert_eq!(reader.observe(StoredRow::recap(dev(1), &s1, Some(t0 + 500))), RowOutcome::Accepted);
        assert_eq!(reader.observe(StoredRow::recap(dev(1), &s1, Some(t0 + 500))), RowOutcome::Duplicate);
        let scrambled = reader.finish();

        assert_eq!(scrambled, ordered);
        assert_eq!(scrambled.len(), 2);
        assert_eq!(scrambled[0].id, eid(1));
        assert_eq!(scrambled[0].heard_ms, Some(60_000));
        assert_eq!(scrambled[0].pauses, 1);
        assert_eq!(scrambled[1].id, eid(4));
        assert_eq!(scrambled[1].heard_ms, Some(100_000));
    }

    // 8. A play across local midnight and across a daylight-saving change
    #[test]
    fn play_across_local_midnight_and_daylight_saving_transitions() {
        let midnight_start_ms = 1_798_725_480_000;
        let midnight_stop_ms = midnight_start_ms + 240_000;
        let mut facts = StartFacts::default();
        facts.local = LocalTime { offset_min: Some(600), zone: Some("Australia/Brisbane".into()) };
        let (_, ms_start) = recap_start_json(1, midnight_start_ms, 1, sample_start_kind(), facts);
        let (_, ms_stop) = recap_event_json(
            2,
            midnight_stop_ms,
            2,
            Kind::Stop {
                start: eid(1),
                position_ms: Some(240_000),
                duration_ms: Some(240_000),
                heard_ms: Some(240_000),
                why: Stopped::Finished,
            },
            Some((600, "Australia/Brisbane")),
        );

        let spring_start_ms = 1_791_043_080_000;
        let spring_stop_ms = spring_start_ms + 240_000;
        let mut spring_facts = StartFacts::default();
        spring_facts.local = LocalTime { offset_min: Some(600), zone: Some("Australia/Sydney".into()) };
        let (_, sp_start) = recap_start_json(3, spring_start_ms, 3, sample_start_kind(), spring_facts);
        let (_, sp_stop) = recap_event_json(
            4,
            spring_stop_ms,
            4,
            Kind::Stop {
                start: eid(3),
                position_ms: Some(240_000),
                duration_ms: Some(240_000),
                heard_ms: Some(240_000),
                why: Stopped::Finished,
            },
            Some((660, "Australia/Sydney")),
        );

        let fall_start_ms = 1_775_318_280_000;
        let fall_stop_ms = fall_start_ms + 240_000;
        let mut fall_facts = StartFacts::default();
        fall_facts.local = LocalTime { offset_min: Some(660), zone: Some("Australia/Sydney".into()) };
        let (_, fb_start) = recap_start_json(5, fall_start_ms, 5, sample_start_kind(), fall_facts);
        let (_, fb_stop) = recap_event_json(
            6,
            fall_stop_ms,
            6,
            Kind::Stop {
                start: eid(5),
                position_ms: Some(240_000),
                duration_ms: Some(240_000),
                heard_ms: Some(240_000),
                why: Stopped::Finished,
            },
            Some((600, "Australia/Sydney")),
        );

        let plays = read([
            StoredRow::recap(dev(6), &ms_start, None),
            StoredRow::recap(dev(6), &ms_stop, None),
            StoredRow::recap(dev(6), &sp_start, None),
            StoredRow::recap(dev(6), &sp_stop, None),
            StoredRow::recap(dev(6), &fb_start, None),
            StoredRow::recap(dev(6), &fb_stop, None),
        ]);
        assert_eq!(plays.len(), 3);

        assert_eq!(
            plays[0].started_local,
            Some(LocalMoment {
                offset_min: 660,
                date: NaiveDate::from_ymd_opt(2026, 4, 5).unwrap(),
                hour: 2,
                minute: 58,
            })
        );
        assert_eq!(
            plays[0].ended_local,
            Some(LocalMoment {
                offset_min: 600,
                date: NaiveDate::from_ymd_opt(2026, 4, 5).unwrap(),
                hour: 2,
                minute: 2,
            })
        );
        assert_eq!(plays[0].heard_ms, Some(240_000));

        assert_eq!(
            plays[1].started_local,
            Some(LocalMoment {
                offset_min: 600,
                date: NaiveDate::from_ymd_opt(2026, 10, 4).unwrap(),
                hour: 1,
                minute: 58,
            })
        );
        assert_eq!(
            plays[1].ended_local,
            Some(LocalMoment {
                offset_min: 660,
                date: NaiveDate::from_ymd_opt(2026, 10, 4).unwrap(),
                hour: 3,
                minute: 2,
            })
        );
        assert_eq!(plays[1].heard_ms, Some(240_000));

        assert_eq!(
            plays[2].started_local,
            Some(LocalMoment {
                offset_min: 600,
                date: NaiveDate::from_ymd_opt(2026, 12, 31).unwrap(),
                hour: 23,
                minute: 58,
            })
        );
        assert_eq!(
            plays[2].ended_local,
            Some(LocalMoment {
                offset_min: 600,
                date: NaiveDate::from_ymd_opt(2027, 1, 1).unwrap(),
                hour: 0,
                minute: 2,
            })
        );
        assert_eq!(plays[2].heard_ms, Some(240_000));
    }

    // 9. An old-form row beside a recap-form row of the same play (both mixed events and duplicate same-ID)
    #[test]
    fn old_form_row_beside_recap_form_row_of_same_play() {
        let t0 = 1_784_600_000_000;
        let compact_start = compact_line(1, t0, 1, sample_start_kind());
        let (_, recap_stop) = recap_event_json(
            2,
            t0 + 180_000,
            2,
            Kind::Stop {
                start: eid(1),
                position_ms: Some(180_000),
                duration_ms: Some(215_000),
                heard_ms: Some(180_000),
                why: Stopped::Stopped,
            },
            Some((600, "Australia/Brisbane")),
        );
        let mixed = read([
            StoredRow::compact(dev(7), &compact_start),
            StoredRow::recap(dev(7), &recap_stop, Some(t0 + 181_000)),
        ]);
        assert_eq!(mixed.len(), 1);
        let p = &mixed[0];
        assert_eq!(p.form, SourceForm::Compact);
        assert!(p.artists.is_empty());
        assert_eq!(p.album_id, None);
        assert_eq!(p.release_year, None);
        assert_eq!(p.started_local, None);
        assert_eq!(p.local_zone, None);
        assert_eq!(p.car_connected, None);
        assert_eq!(p.offline_mode, None);
        assert_eq!(p.shuffle, None);
        assert_eq!(p.repeat, None);
        assert_eq!(
            p.from,
            Some(Source::Playlist { id: "pl-sunday".into(), name: None })
        );
        assert_eq!(p.heard_ms, Some(180_000));
        assert_eq!(p.why, Some(Stopped::Stopped));
        assert!(p.ended_local.is_some());

        let (dup_compact, dup_recap) =
            recap_start_json(10, t0, 1, sample_start_kind(), sample_facts());
        let compact_first = read([
            StoredRow::compact(dev(8), &dup_compact),
            StoredRow::recap(dev(8), &dup_recap, Some(t0 + 1_000)),
        ]);
        let recap_first = read([
            StoredRow::recap(dev(8), &dup_recap, Some(t0 + 1_000)),
            StoredRow::compact(dev(8), &dup_compact),
        ]);
        assert_eq!(compact_first, recap_first);
        assert_eq!(compact_first.len(), 1);
        assert_eq!(compact_first[0].form, SourceForm::Recap);
        assert_eq!(compact_first[0].artists.len(), 2);
        assert_eq!(compact_first[0].album_id.as_deref(), Some("alb-crossing"));
        assert_eq!(compact_first[0].release_year, Some(2024));
    }

    // 10. Unknown future fields, unfamiliar enum strings, and unknown future event kinds ignored
    #[test]
    fn unknown_future_fields_and_events_are_ignored_safely() {
        let t0: u64 = 1_784_700_000_000;
        let future_start = serde_json::to_string(&json!({
            "id": eid(1).to_hex(),
            "at_ms": t0,
            "sequence": 1,
            "future_envelope_flag": true,
            "local": {
                "offset_min": -300,
                "zone": "America/New_York",
                "future_dst_hint": "standard"
            },
            "event": {
                "kind": "start",
                "song_id": "song-future-1",
                "title": "Future Echo",
                "artist": "Quiet Pines",
                "album": "Open Sky",
                "genres": ["Ambient"],
                "from": { "kind": "smart_radio_v2", "id": "sr-9", "extra": 42 },
                "began": "voice_assistant",
                "sound": "holographic_cache",
                "repeat": "smart_shuffle",
                "position_ms": 0,
                "artists": [
                    { "id": "art-pines", "name": "Quiet Pines", "role": "primary", "future": [1, 2] }
                ],
                "future_nested": { "a": "b" }
            }
        }))
        .unwrap();

        let future_stop = serde_json::to_string(&json!({
            "id": eid(2).to_hex(),
            "at_ms": t0 + 90_000,
            "sequence": 2,
            "event": {
                "kind": "stop",
                "start": eid(1).to_hex(),
                "position_ms": 90_000,
                "duration_ms": 200_000,
                "heard_ms": 90_000,
                "why": { "kind": "sleep_timer", "minutes": 15 },
                "future_metric": 99
            }
        }))
        .unwrap();

        let unknown_kind = serde_json::to_string(&json!({
            "id": eid(3).to_hex(),
            "at_ms": t0 + 10_000,
            "sequence": 3,
            "event": { "kind": "lyrics_opened", "song_id": "song-future-1" }
        }))
        .unwrap();

        let mut reader = PlayReader::new();
        assert_eq!(reader.observe(StoredRow::recap(dev(9), &future_start, None)), RowOutcome::Accepted);
        assert_eq!(reader.observe(StoredRow::recap(dev(9), &unknown_kind, None)), RowOutcome::Ignored);
        assert_eq!(reader.observe(StoredRow::recap(dev(9), &future_stop, None)), RowOutcome::Accepted);
        let plays = reader.finish();

        assert_eq!(plays.len(), 1);
        let p = &plays[0];
        assert_eq!(p.song_id, "song-future-1");
        assert_eq!(p.artists.len(), 1);
        assert_eq!(p.artists[0].id, "art-pines");
        assert_eq!(p.from, None);
        assert_eq!(p.began, None);
        assert_eq!(p.sound, None);
        assert_eq!(p.repeat, None);
        assert_eq!(p.why, Some(Stopped::Unknown));
        assert_eq!(p.heard_ms, Some(90_000));
    }

    // 11. A play with no credits (and compact play with no credits)
    #[test]
    fn play_with_no_credits_keeps_display_artist_and_empty_credits() {
        let t0 = 1_784_800_000_000;
        let kind = Kind::Start {
            song_id: "song-nocred".into(),
            title: "Untagged Melody".into(),
            artist: "Campfire Strings".into(),
            album: String::new(),
            genres: Vec::new(),
            from: PlayedFrom::Queue,
            began: Began::NextInQueue,
            sound: Sound::Download,
            position_ms: 0,
        };
        let (_, recap_raw) = recap_start_json(1, t0, 1, kind.clone(), StartFacts::default());
        let compact = compact_line(2, t0 + 10_000, 2, kind);

        let plays = read([
            StoredRow::recap(dev(1), &recap_raw, None),
            StoredRow::compact(dev(1), &compact),
        ]);
        assert_eq!(plays.len(), 2);
        for p in &plays {
            assert_eq!(p.artist, "Campfire Strings");
            assert!(p.artists.is_empty());
            assert_eq!(p.artists_total, None);
            assert!(p.album_artists.is_empty());
            assert_eq!(p.album_artists_total, None);
            assert_eq!(p.album_id, None);
            assert_eq!(p.song_key(), SongKey::SongId("song-nocred".into()));
        }
    }

    // 12. Downloads source with optional id and name, plus car_connected absent vs false vs true
    #[test]
    fn downloads_source_and_car_connected_absent_never_guessed() {
        let t0 = 1_784_900_000_000;
        let mut facts_dl = StartFacts::default();
        facts_dl.from_downloads = true;
        facts_dl.downloads_id = Some("genre:Road Songs".into());
        facts_dl.source_name = Some("Road Mix".into());
        facts_dl.car_connected = None;
        facts_dl.offline_mode = Some(true);

        let mut facts_home = StartFacts::default();
        facts_home.car_connected = Some(false);
        facts_home.repeat = Some("one".into());

        let (_, dl_raw) = recap_start_json(1, t0, 1, sample_start_kind(), facts_dl);
        let (_, home_raw) = recap_start_json(2, t0 + 1_000, 2, sample_start_kind(), facts_home);

        let plays = read([
            StoredRow::recap(dev(1), &dl_raw, None),
            StoredRow::recap(dev(1), &home_raw, None),
        ]);
        assert_eq!(plays.len(), 2);
        assert_eq!(
            plays[0].from,
            Some(Source::Downloads {
                id: Some("genre:Road Songs".into()),
                name: Some("Road Mix".into()),
            })
        );
        assert_eq!(plays[0].car_connected, None);
        assert_eq!(plays[0].offline_mode, Some(true));
        assert_eq!(plays[1].car_connected, Some(false));
        assert_eq!(plays[1].repeat, Some(RepeatMode::One));
    }

    // 13. Clock-ahead flagging vs legitimate late offline upload
    #[test]
    fn clock_ahead_is_flagged_only_when_start_is_far_after_receipt() {
        let receipt = 1_785_000_000_000;
        let (_, offline_raw) = recap_start_json(
            1,
            receipt - 3 * 86_400_000,
            1,
            sample_start_kind(),
            StartFacts::default(),
        );
        let (_, slack_raw) = recap_start_json(
            2,
            receipt + CLOCK_AHEAD_SLACK_MS,
            2,
            sample_start_kind(),
            StartFacts::default(),
        );
        let ahead_ms = receipt + CLOCK_AHEAD_SLACK_MS + 1;
        let (_, ahead_raw) = recap_start_json(3, ahead_ms, 3, sample_start_kind(), StartFacts::default());

        let plays = read([
            StoredRow::recap(dev(1), &offline_raw, Some(receipt)),
            StoredRow::recap(dev(1), &slack_raw, Some(receipt)),
            StoredRow::recap(dev(1), &ahead_raw, Some(receipt)),
        ]);
        assert_eq!(plays.len(), 3);
        assert!(!plays[0].clock_ahead);
        assert!(!plays[1].clock_ahead);
        assert!(plays[2].clock_ahead);
        assert_eq!(plays[2].started_at_ms, ahead_ms);
    }

    // 14. Orphan events, non-play actions, malformed rows, device isolation, and PLAY_MAX_MS cap
    #[test]
    fn orphans_actions_bad_rows_and_device_isolation_are_handled_cleanly() {
        let t0 = 1_785_100_000_000;
        let start_d1 = compact_line(1, t0, 1, sample_start_kind());
        let stop_d2 = compact_line(
            2,
            t0 + 30_000,
            1,
            Kind::Stop {
                start: eid(1),
                position_ms: Some(30_000),
                duration_ms: Some(215_000),
                heard_ms: Some(30_000),
                why: Stopped::Next,
            },
        );
        let like = recap::like(eid(3), recap::LikeTarget::Song, "song-harbour-1", true);
        let like_row = recap::action_row(like.id, 2, t0 + 5_000, &LocalTime::default(), &like.event).unwrap();
        let search = compact_line(
            4,
            t0 + 6_000,
            3,
            Kind::Search {
                words: "harbour".into(),
                found: 2,
                where_: crate::nexus::events::SearchedIn::Library,
            },
        );
        let stop_big1 = compact_line(
            5,
            t0 + 100_000,
            2,
            Kind::Stop {
                start: eid(1),
                position_ms: Some(PLAY_MAX_MS),
                duration_ms: Some(PLAY_MAX_MS),
                heard_ms: Some(PLAY_MAX_MS),
                why: Stopped::Unknown,
            },
        );
        let stop_big2 = compact_line(
            6,
            t0 + 200_000,
            3,
            Kind::Stop {
                start: eid(1),
                position_ms: Some(PLAY_MAX_MS),
                duration_ms: Some(PLAY_MAX_MS),
                heard_ms: Some(50_000),
                why: Stopped::Error {
                    fault: Fault { place: FaultPlace::Playback, shape: FaultShape::Decode },
                },
            },
        );

        let mut reader = PlayReader::new();
        assert_eq!(reader.observe(StoredRow::compact(dev(1), &start_d1)), RowOutcome::Accepted);
        assert_eq!(reader.observe(StoredRow::compact(dev(2), &stop_d2)), RowOutcome::Accepted);
        assert_eq!(reader.observe(StoredRow::recap(dev(1), like_row.original(), None)), RowOutcome::Ignored);
        assert_eq!(reader.observe(StoredRow::compact(dev(1), &search)), RowOutcome::Ignored);
        assert_eq!(reader.observe(StoredRow::compact(dev(1), "{}")), RowOutcome::Ignored);
        assert_eq!(reader.observe(StoredRow::compact(dev(1), "not json")), RowOutcome::Invalid);
        assert_eq!(reader.observe(StoredRow::recap(dev(1), "{bad", None)), RowOutcome::Invalid);
        assert_eq!(reader.observe(StoredRow::compact(dev(1), &stop_big1)), RowOutcome::Accepted);
        assert_eq!(reader.observe(StoredRow::compact(dev(1), &stop_big2)), RowOutcome::Accepted);

        let plays = reader.finish();
        assert_eq!(plays.len(), 1);
        assert_eq!(plays[0].device, dev(1));
        assert_eq!(plays[0].heard_ms, Some(PLAY_MAX_MS));
        assert_eq!(
            plays[0].why,
            Some(Stopped::Error {
                fault: Fault { place: FaultPlace::Playback, shape: FaultShape::Decode }
            })
        );
    }

    // 15. Truncated credit totals, invalid optional fields, fallback helpers, and private Debug
    #[test]
    fn truncated_credits_bad_optional_fields_fallback_helpers_and_private_debug() {
        let t0: u64 = 1_785_200_000_000;
        let raw = serde_json::to_string(&json!({
            "id": eid(1).to_hex(),
            "at_ms": t0,
            "sequence": 1,
            "local": { "offset_min": 999, "zone": "Australia/Perth" },
            "event": {
                "kind": "start",
                "song_id": "song-tr-1",
                "title": "Secret Title Words",
                "artist": "Secret Artist Name",
                "album": "Secret Album Name",
                "from": { "kind": "search", "words": "secret search phrase" },
                "position_ms": 0,
                "artists": [
                    { "id": "a1", "name": "Alpha", "mbid": "not-a-uuid" },
                    { "name": "Missing Id" }
                ],
                "artists_total": 40,
                "release_year": 0,
                "track_length_ms": 0,
                "track_number": 0,
                "disc_number": 0,
                "recording_mbid": "bad-uuid"
            }
        }))
        .unwrap();

        let mut f2 = StartFacts::default();
        f2.local = LocalTime { offset_min: Some(480), zone: Some("Australia/Perth".into()) };
        let (_, raw2) = recap_start_json(2, t0 + 1_000, 2, sample_start_kind(), f2);

        let plays = read([
            StoredRow::recap(dev(1), &raw, None),
            StoredRow::recap(dev(1), &raw2, None),
        ]);
        assert_eq!(plays.len(), 2);
        let p0 = &plays[0];
        assert_eq!(p0.started_local, None);
        assert_eq!(p0.local_zone.as_deref(), Some("Australia/Perth"));
        assert_eq!(p0.artists.len(), 1);
        assert_eq!(p0.artists[0].mbid, None);
        assert_eq!(p0.artists_total, Some(40));
        assert_eq!(p0.release_year, None);
        assert_eq!(p0.track_length_ms, None);
        assert_eq!(p0.track_number, None);
        assert_eq!(p0.disc_number, None);
        assert_eq!(p0.recording_mbid, None);

        assert_eq!(most_recorded_zone(&plays), Some("Australia/Perth"));
        assert_eq!(most_recorded_offset_min(&plays), Some(480));
        let fallback = p0.local_with_fallback(480).unwrap();
        assert_eq!(fallback.offset_min, 480);
        let debug = format!("{:?} {:?} {:?}", p0, p0.from, p0.artists);
        assert!(!debug.contains("Secret"));
        assert!(!debug.contains("secret"));
        assert!(!debug.contains("Alpha"));

        let _: Value = serde_json::from_str(&raw).unwrap();
    }

    // 16. Start with no Stop leaves all end fields absent
    #[test]
    fn start_without_stop_leaves_end_fields_absent() {
        let t0 = 1_785_300_000_000;
        let start = compact_line(1, t0, 1, sample_start_kind());
        let plays = read([StoredRow::compact(dev(1), &start)]);
        assert_eq!(plays.len(), 1);
        let p = &plays[0];
        assert_eq!(p.why, None);
        assert_eq!(p.heard_ms, None);
        assert_eq!(p.end_position_ms, None);
        assert_eq!(p.stop_duration_ms, None);
        assert_eq!(p.ended_at_ms, None);
        assert_eq!(p.ended_local, None);
        assert_eq!(p.stop_count, 0);
    }

    // 17. Immediate 0 ms skip still beats a later downgrade unmeasured unknown Stop
    #[test]
    fn immediate_zero_ms_skip_beats_extra_downgrade_stop() {
        let t0 = 1_785_400_000_000;
        let start = compact_line(1, t0, 1, sample_start_kind());
        let (_, skip) = recap_event_json(
            2,
            t0 + 200,
            2,
            Kind::Stop {
                start: eid(1),
                position_ms: Some(0),
                duration_ms: Some(180_000),
                heard_ms: Some(0),
                why: Stopped::Next,
            },
            None,
        );
        let extra = String::from_utf8(
            end_open_start(eid(1), None, eid(3), t0 + 600_000)
                .unwrap()
                .place(2)
                .unwrap()
                .line()
                .unwrap(),
        )
        .unwrap();

        let plays = read([
            StoredRow::compact(dev(1), &start),
            StoredRow::recap(dev(1), &skip, None),
            StoredRow::compact(dev(1), &extra),
        ]);
        assert_eq!(plays.len(), 1);
        assert_eq!(plays[0].why, Some(Stopped::Next));
        assert_eq!(plays[0].heard_ms, Some(0));
        assert_eq!(plays[0].stop_count, 1);
    }

    // 18. Unmeasured crash -> Resume -> Finished -> Downgrade extra Stop
    #[test]
    fn unmeasured_crash_then_resume_then_finish_and_downgrade_stop() {
        let t0 = 1_785_500_000_000;
        let start = compact_line(1, t0, 1, sample_start_kind());
        let crash = String::from_utf8(
            end_open_start(eid(1), Some((eid(1), 35_000)), eid(2), t0 + 40_000)
                .unwrap()
                .place(2)
                .unwrap()
                .line()
                .unwrap(),
        )
        .unwrap();
        let resume = compact_line(3, t0 + 50_000, 3, Kind::Resume { start: eid(1), position_ms: 35_000 });
        let (_, finish) = recap_event_json(
            4,
            t0 + 230_000,
            4,
            Kind::Stop {
                start: eid(1),
                position_ms: Some(215_000),
                duration_ms: Some(215_000),
                heard_ms: Some(180_000),
                why: Stopped::Finished,
            },
            None,
        );
        let extra = String::from_utf8(
            end_open_start(eid(1), None, eid(5), t0 + 800_000)
                .unwrap()
                .place(2)
                .unwrap()
                .line()
                .unwrap(),
        )
        .unwrap();

        let plays = read([
            StoredRow::compact(dev(1), &start),
            StoredRow::compact(dev(1), &crash),
            StoredRow::compact(dev(1), &resume),
            StoredRow::recap(dev(1), &finish, None),
            StoredRow::compact(dev(1), &extra),
        ]);
        assert_eq!(plays.len(), 1);
        assert_eq!(plays[0].why, Some(Stopped::Finished));
        assert_eq!(plays[0].heard_ms, Some(180_000));
        assert_eq!(plays[0].resumes, 1);
        assert_eq!(plays[0].stop_count, 1);
    }

    // 19. Two unmeasured unknown Stops prefer the one with a saved position
    #[test]
    fn two_unmeasured_unknown_stops_prefer_saved_position() {
        let t0 = 1_785_600_000_000;
        let start = compact_line(1, t0, 1, sample_start_kind());
        let with_pos = String::from_utf8(
            end_open_start(eid(1), Some((eid(1), 77_000)), eid(2), t0 + 80_000)
                .unwrap()
                .place(2)
                .unwrap()
                .line()
                .unwrap(),
        )
        .unwrap();
        let bare = String::from_utf8(
            end_open_start(eid(1), None, eid(3), t0 + 500_000)
                .unwrap()
                .place(2)
                .unwrap()
                .line()
                .unwrap(),
        )
        .unwrap();

        let plays = read([
            StoredRow::compact(dev(1), &start),
            StoredRow::compact(dev(1), &with_pos),
            StoredRow::compact(dev(1), &bare),
        ]);
        assert_eq!(plays.len(), 1);
        assert_eq!(plays[0].why, Some(Stopped::Unknown));
        assert_eq!(plays[0].heard_ms, None);
        assert_eq!(plays[0].end_position_ms, Some(77_000));
        assert_eq!(plays[0].ended_at_ms, Some(t0 + 80_000));
        assert_eq!(plays[0].stop_count, 1);
    }

    // 20. Uppercase MBIDs normalize to lowercase and every source kind round-trips
    #[test]
    fn mbids_normalize_to_lowercase_and_all_source_kinds_round_trip() {
        let t0 = 1_785_700_000_000;
        let cases: Vec<(u8, PlayedFrom, Option<&str>, Source)> = vec![
            (
                1,
                PlayedFrom::Album { id: "al-1".into() },
                Some("Winter Tape"),
                Source::Album { id: "al-1".into(), name: Some("Winter Tape".into()) },
            ),
            (
                2,
                PlayedFrom::Artist { id: "ar-1".into() },
                Some("Kestrel Trio"),
                Source::Artist { id: "ar-1".into(), name: Some("Kestrel Trio".into()) },
            ),
            (
                3,
                PlayedFrom::Radio { id: "rd-1".into() },
                Some("Evening Radio"),
                Source::Radio { id: "rd-1".into(), name: Some("Evening Radio".into()) },
            ),
            (
                4,
                PlayedFrom::Mix { id: "genre:Post Rock".into() },
                Some("Morning Mix"),
                Source::Mix { id: "genre:Post Rock".into(), name: Some("Morning Mix".into()) },
            ),
            (
                5,
                PlayedFrom::Search { words: "harbour lights".into() },
                None,
                Source::Search { words: "harbour lights".into() },
            ),
            (6, PlayedFrom::LikedSongs, None, Source::LikedSongs),
            (7, PlayedFrom::Queue, None, Source::Queue),
        ];

        let mut rows_owned = Vec::new();
        for (idx, from, name, _) in &cases {
            let mut facts = StartFacts::default();
            facts.source_name = name.map(str::to_owned);
            facts.recording_mbid = Some("AAAAAAAA-BBBB-CCCC-DDDD-EEEEEEEEEEEE".into());
            let kind = Kind::Start {
                song_id: format!("song-{idx}"),
                title: format!("Track {idx}"),
                artist: "Kestrel Trio".into(),
                album: "Winter Tape".into(),
                genres: Vec::new(),
                from: from.clone(),
                began: Began::Car,
                sound: Sound::KeptCopy,
                position_ms: 0,
            };
            let (_, raw) = recap_start_json(*idx, t0 + u64::from(*idx) * 1_000, u64::from(*idx), kind, facts);
            rows_owned.push(raw);
        }

        let plays = read(
            rows_owned
                .iter()
                .map(|raw| StoredRow::recap(dev(1), raw, None)),
        );
        assert_eq!(plays.len(), cases.len());
        for (play, (_, _, _, expected_source)) in plays.iter().zip(cases.iter()) {
            assert_eq!(play.from.as_ref(), Some(expected_source));
            assert_eq!(play.began, Some(StartTrigger::Car));
            assert_eq!(play.sound, Some(AudioSource::KeptCopy));
            assert_eq!(
                play.recording_mbid.as_deref(),
                Some("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee")
            );
        }
    }
}
