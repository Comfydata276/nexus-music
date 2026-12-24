//! The separately negotiated recap journal and upload protocol.

use super::*;
use super::continuation::Continuation;
use std::collections::BTreeMap;
use wire::Value as _;
use serde_json::value::to_raw_value;

mod action;
pub mod off_hold;
mod start;
pub use action::{ActionRow, LikeTarget, PlaylistChange, SongsChange, action_label, action_row, download, like,
    offline_switched, playlist, playlist_songs, row_id};
pub use start::{Credit, LocalTime, StartFacts};

pub const CAPABILITY: &str = "recap_events_v1";
pub const NOTICE_CAPABILITY: &str = "recording_notice_4";
pub const NOTICE_VERSION: u64 = 4;
pub const EVENT_LIMIT: usize = 12 * 1024;
pub const ROW_CHARGE: u64 = 128;
pub const ALLOWANCE_DEFAULT: u64 = 512 * 1024 * 1024;
pub const PATH: &str = "/nexus/api/events/send/recap";
pub const NOTICE_PATH: &str = "/nexus/api/events/recap/notice";

/// A sibling of the legacy journal root. A shipped app never scans it.
pub const JOURNAL_DIRECTORY: &str = "listening-recap";
pub const JOURNAL_FORMAT: u64 = 2;

#[derive(Clone)]
pub struct Row {
    original: Box<RawValue>,
    id: EventId,
    at_ms: u64,
    sequence: u64,
    ordinary: Option<Placed>,
    play: Option<PlayMark>,
}

impl fmt::Debug for Row {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("recap::Row(..)")
    }
}

impl Row {
    pub fn read(bytes: &[u8]) -> Result<Self, Wrong> {
        wire::read_value(bytes, EVENT_LIMIT).map_err(Into::into)
    }

    fn parse(raw: &RawValue) -> Result<Self, Wrong> {
        if raw.get().len() > EVENT_LIMIT { return Err(Wrong::Size); }
        let fields = Fields::read(raw)?;
        let id = fields.get("id")?;
        let at_ms = fields.get("at_ms")?;
        let sequence = fields.get("sequence")?;
        if at_ms > TIME_MAX_MS || sequence == 0 { return Err(Wrong::Field); }
        if let Some(local) = fields.0.get("local") {
            let fields = Fields::read(local)?;
            optional(&fields, "offset_min", |raw| wire::plain_json::<i64>(raw.get()).map(|_| ()).map_err(Into::into))?;
            optional(&fields, "zone", string)?;
        }
        let payload = Fields::read(raw_field(&fields, "event")?)?;
        let kind = text(&payload, "kind")?;
        if kind.len() > 64 || !kind.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
            || !kind.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
        {
            return Err(Wrong::Field);
        }
        let (ordinary, play) = match kind.as_str() {
            "start" | "stop" | "pause" | "resume" | "seek" | "search" | "open" | "fault" => {
                let (mut kind, usable, ended) = project(&kind, payload)?;
                let play = PlayMark::of(id, &kind).map(|mark| match mark {
                    PlayMark::Stop(start, _) => PlayMark::Stop(start, ended),
                    mark => mark,
                });
                kind.clean_display(clean_display_text);
                let mut placed = Placed { record: Record { id, at_ms, kind }, sequence };
                let ordinary = if usable && placed.record.check().is_ok() {
                    let over = placed.encoded_len()?.saturating_sub(EVENT_BYTES);
                    (over == 0 || trim_start(&mut placed.record.kind, over).is_ok()).then_some(placed)
                } else {
                    None
                };
                (ordinary, play)
            }
            "like" | "unlike" | "playlist_created" | "playlist_renamed" | "playlist_deleted"
            | "playlist_songs_added" | "playlist_songs_removed" | "download_added" | "download_removed"
            | "offline_switched" => {
                validate_action(kind.as_str(), &payload)?;
                (None, None)
            }
            _ => (None, None),
        };
        Ok(Self { original: raw.to_owned(), id, at_ms, sequence, ordinary, play })
    }

    pub fn id(&self) -> EventId { self.id }
    pub fn at_ms(&self) -> u64 { self.at_ms }
    pub fn sequence(&self) -> u64 { self.sequence }
    pub fn original(&self) -> &str { self.original.get() }
    pub fn ordinary(&self) -> Option<&Placed> { self.ordinary.as_ref() }

    /// Keep the shipped continuation closed when a legacy Start ends after
    /// the switch. Recap Starts and Resumes never enter that continuation.
    pub fn close_legacy_play(&self, legacy: &mut Continuation) -> bool {
        match self.play {
            Some(PlayMark::Stop(start, ended)) => legacy.close(start, ended),
            _ => false,
        }
    }
}

impl wire::Value for Row {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        Self::parse(raw).map_err(bad_message)
    }
}

// Only the projection is normalized. A new string in a closed field is a
// well-typed fact. Keep its raw bytes even when form 1 cannot express it.
fn project(kind: &str, mut event: Fields<'_>) -> Result<(Kind, bool, bool), Wrong> {
    let mut changes = Vec::new();
    let mut usable = true;
    let mut omit = Vec::new();
    let mut ended = false;
    match kind {
        "start" => {
            validate_play(&event)?;
            if let Some(from) = event.0.get("from") {
                let from = Fields::read(from)?;
                match text(&from, "kind")?.as_str() {
                    "album" | "playlist" | "artist" | "radio" | "mix" => string(raw_field(&from, "id")?)?,
                    "search" => string(raw_field(&from, "words")?)?,
                    "downloads" => {
                        optional(&from, "id", string)?;
                        changes.push(("from", r#"{"kind":"queue"}"#));
                    }
                    "queue" | "liked_songs" => {}
                    _ => omit.push("from"),
                }
            }
            if let Some(began) = event.0.get("began") && !recognized::<Began>(began)? {
                omit.push("began");
            }
            if let Some(sound) = event.0.get("sound") && !recognized::<Sound>(sound)? {
                omit.push("sound");
            }
        }
        "stop" => {
            let why = Fields::read(raw_field(&event, "why")?)?;
            let reason = text(&why, "kind")?;
            let known = match reason.as_str() {
                "finished" | "next" | "previous" | "another_choice" | "stopped" | "unknown" => true,
                "error" => known_fault(raw_field(&why, "fault")?)?,
                _ => false,
            };
            ended = known && reason != "unknown";
            if !known || raw_field(&event, "duration_ms")?.get() == "null" {
                changes.push(("why", r#"{"kind":"unknown"}"#));
            }
        }
        "search" if !recognized::<SearchedIn>(raw_field(&event, "where")?)? => {
            usable = false;
            changes.push(("where", r#""library""#));
        }
        "open" if !matches!(text(&event, "device")?.as_str(), "pc" | "phone") => {
            usable = false;
            changes.push(("device", r#""pc""#));
        }
        "fault" if !known_fault(raw_field(&event, "fault")?)? => {
            usable = false;
            changes.push(("fault", r#"{"place":"app","shape":"other"}"#));
        }
        _ => {}
    }
    for (key, replacement) in changes {
        event.0.insert(key.to_owned(), wire::plain_json(replacement)?);
    }
    for key in omit {
        event.0.remove(key);
    }
    let kind = Kind::read_kind(&to_raw_value(&event.0).map_err(|_| Wrong::Form)?, true)?;
    Ok((kind, usable, ended))
}

fn recognized<T: serde::de::DeserializeOwned>(raw: &RawValue) -> Result<bool, Wrong> {
    string(raw)?;
    Ok(wire::plain_json::<T>(raw.get()).is_ok())
}

fn known_fault(raw: &RawValue) -> Result<bool, Wrong> {
    let fault = Fields::read(raw)?;
    let place = recognized::<FaultPlace>(raw_field(&fault, "place")?)?;
    let shape = recognized::<FaultShape>(raw_field(&fault, "shape")?)?;
    Ok(place && shape)
}

fn string(raw: &RawValue) -> Result<(), Wrong> {
    wire::json_string(raw).map(|_| ()).map_err(Into::into)
}

fn number(raw: &RawValue) -> Result<(), Wrong> {
    u64::read(raw).map(|_| ()).map_err(Into::into)
}

fn optional(fields: &Fields<'_>, key: &str, check: impl FnOnce(&RawValue) -> Result<(), Wrong>) -> Result<(), Wrong> {
    fields.0.get(key).copied().map_or(Ok(()), check)
}

fn boolean(raw: &RawValue) -> Result<(), Wrong> {
    bool::read(raw).map(|_| ()).map_err(Into::into)
}

fn strings(raw: &RawValue) -> Result<(), Wrong> {
    for value in wire::plain_json::<Vec<&RawValue>>(raw.get())? {
        string(value)?;
    }
    Ok(())
}

fn validate_play(value: &Fields<'_>) -> Result<(), Wrong> {
    for key in ["artists", "album_artists"] {
        optional(value, key, |raw| {
            for raw in wire::plain_json::<Vec<&RawValue>>(raw.get())? {
                let credit = Fields::read(raw)?;
                for field in ["id", "name", "mbid"] {
                    optional(&credit, field, string)?;
                }
            }
            Ok(())
        })?;
    }
    for key in ["recording_mbid", "album_mbid", "album_id", "repeat"] { optional(value, key, string)?; }
    for key in ["artists_total", "album_artists_total", "release_year", "track_length_ms", "track_number", "disc_number"] {
        optional(value, key, number)?;
    }
    for key in ["car_connected", "offline_mode", "shuffle"] { optional(value, key, boolean)?; }
    optional(value, "genres", strings)?;
    optional(value, "from", |raw| optional(&Fields::read(raw)?, "name", string))
}

fn validate_action(kind: &str, value: &Fields<'_>) -> Result<(), Wrong> {
    match kind {
        "like" | "unlike" => {
            string(raw_field(value, "target_kind")?)?;
            string(raw_field(value, "target_id")?)
        }
        "download_added" | "download_removed" => string(raw_field(value, "song_id")?),
        "offline_switched" => boolean(raw_field(value, "offline_mode")?),
        _ => {
            string(raw_field(value, "playlist_id")?)?;
            optional(value, "playlist_name", string)?;
            optional(value, "previous_name", string)?;
            if matches!(kind, "playlist_songs_added" | "playlist_songs_removed") {
                strings(raw_field(value, "song_ids")?)?;
                optional(value, "action_id", string)?;
                optional(value, "part_count", number)?;
                optional(value, "part", number)?;
            }
            Ok(())
        }
    }
}

pub struct Incoming {
    pub head: RequestHead,
    pub life: u64,
    pub notice_version: u64,
    pub events: Vec<(EventId, Result<Row, Wrong>)>,
}

impl Incoming {
    pub fn read(bytes: &[u8]) -> Result<Self, Wrong> {
        // An enclosed row needs room for the batch object and events array.
        Self::parse(wire::read_raw_at_depth(bytes, BATCH_BYTES, super::super::proto::HELLO_MAX_DEPTH + 2)?)
    }

    fn parse(raw: &RawValue) -> Result<Self, Wrong> {
        let fields = Fields::read(raw)?;
        let head = fields.get("head")?;
        let life = fields.get("life")?;
        let notice_version = fields.get("notice_version")?;
        if notice_version < NOTICE_VERSION { return Err(Wrong::Field); }
        let rows: Vec<&RawValue> = wire::plain_json(raw_field(&fields, "events")?.get())?;
        if rows.is_empty() || rows.len() > BATCH_EVENTS { return Err(Wrong::Count); }
        let mut events = Vec::with_capacity(rows.len());
        let mut seen = BTreeSet::new();
        for raw in rows {
            let id = Fields::read(raw)?.get("id")?;
            if !seen.insert(id) { return Err(Wrong::RepeatedId); }
            events.push((id, Row::read(raw.get().as_bytes())));
        }
        Ok(Self { head, life, notice_version, events })
    }
}

impl wire::Value for Incoming {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> { Self::parse(raw).map_err(bad_message) }
}

#[derive(Serialize)]
pub struct Upload {
    head: RequestHead,
    life: u64,
    notice_version: u64,
    events: Vec<Box<RawValue>>,
    #[serde(skip)]
    ids: BTreeSet<EventId>,
    #[serde(skip)]
    through: u64,
}

impl Upload {
    pub fn prefix(head: RequestHead, life: u64, rows: &[Row]) -> Result<Self, Wrong> {
        let mut upload = Self {
            head, life, notice_version: NOTICE_VERSION, events: Vec::new(), ids: BTreeSet::new(), through: 0,
        };
        let mut size = serde_json::to_vec(&upload).map_err(|_| Wrong::Form)?.len();
        for row in rows {
            if upload.ids.contains(&row.id) { continue; }
            size += row.original.get().len() + usize::from(!upload.events.is_empty());
            if size > BATCH_BYTES || upload.events.len() == BATCH_EVENTS { break; }
            upload.ids.insert(row.id);
            upload.events.push(row.original.clone());
            upload.through = upload.through.max(row.sequence);
        }
        if upload.events.is_empty() { return Err(Wrong::Count); }
        Ok(upload)
    }
    pub fn life(&self) -> u64 { self.life }
    pub fn next(&self) -> u64 { self.through.saturating_add(1) }
    pub fn write(&self) -> Result<WireBody, Wrong> {
        wire::encode(self).map_err(Into::into)
    }
    pub fn matches(&self, answer: &BatchAnswer) -> bool {
        self.ids.len() == answer.answers().len() && answer.answers().iter().all(|event| self.ids.contains(&event.id))
    }
}

impl wire::Value for Upload {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let incoming = Incoming::parse(raw).map_err(bad_message)?;
        let rows = incoming.events.into_iter().map(|(_, row)| row.map_err(bad_message))
            .collect::<Result<Vec<_>, _>>()?;
        let mut upload = Self::prefix(incoming.head, incoming.life, &rows).map_err(bad_message)?;
        upload.notice_version = incoming.notice_version;
        Ok(upload)
    }
}
impl wire::Message for Upload {
    const MAX_BYTES: usize = BATCH_BYTES;
}

wire::object! { NoticeRequest { head: RequestHead, version: Option<u64> } }
impl wire::Message for NoticeRequest {}
wire::object! { NoticeStatus { version: u64, account_full: bool } }
impl ReplyResult for NoticeStatus {}

/// A2 (`briefs/a2-contract.md`): recap recording on by default. A server that says
/// `CHOICE_CAPABILITY` takes `RecapChoice` at `CHOICE_PATH`; an app sends nothing new to one
/// that does not.
pub const CHOICE_CAPABILITY: &str = "recap_choice_1";
pub const CHOICE_PATH: &str = "/nexus/api/events/recap/choice";

/// What the person chose. Each is safe to repeat. `Shown` is sent when the one-time notice's OK
/// was pressed, `Off` when Switch off was.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Choice { Shown, Off, On, LeaveComparisons, RejoinComparisons }

impl wire::Value for Choice {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        wire::read_text(raw, |word| Some(match word {
            "shown" => Self::Shown,
            "off" => Self::Off,
            "on" => Self::On,
            "leave_comparisons" => Self::LeaveComparisons,
            "rejoin_comparisons" => Self::RejoinComparisons,
            _ => return None,
        }))
    }
}

/// The account's recap recording: `Accepted` (Accept pressed, not off since), `On` (told it is on
/// by default, not off), `Off`, or `NotTold` (held until told, as before A2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Recording { Accepted, On, Off, NotTold }

impl wire::Value for Recording {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        wire::read_text(raw, |word| Some(match word {
            "accepted" => Self::Accepted,
            "on" => Self::On,
            "off" => Self::Off,
            "not_told" => Self::NotTold,
            _ => return None,
        }))
    }
}

wire::object! {
    /// `choice: null` only reads the state.
    RecapChoice { head: RequestHead, choice: Option<Choice> } }
impl wire::Message for RecapChoice {}
wire::object! {
    /// The state after the call. `version` is what the old notice path answers: 4 only when `Accepted`.
    RecapState { version: u64, account_full: bool, recording: Recording, in_comparisons: bool } }
impl ReplyResult for RecapState {}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ResultOfUpload {
    Events { result: BatchAnswer },
    NoticeNeeded { version: u64 },
    AccountFull,
    DataFull,
}

impl wire::Value for ResultOfUpload {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let fields = Fields::read(raw)?;
        match text(&fields, "kind")?.as_str() {
            "events" => Ok(Self::Events { result: fields.get("result")? }),
            "notice_needed" => Ok(Self::NoticeNeeded { version: fields.get("version")? }),
            "account_full" => Ok(Self::AccountFull),
            "data_full" => Ok(Self::DataFull),
            _ => Err(BadMessage::Form),
        }
    }
}

impl ReplyResult for ResultOfUpload {
    const MAX_DONE_BYTES: usize = BATCH_REPLY_BYTES;
}

/// A local recap file encodes each object as a JSON string under its own format
/// marker. This retains the exact object, including whitespace and escapes.
pub fn journal_header(life: u64) -> Result<Vec<u8>, Wrong> {
    json_line(&Header { format: JOURNAL_FORMAT, life })
}

pub fn journal_line(row: &Row) -> Result<Vec<u8>, Wrong> {
    json_line(&row.original())
}

pub struct JournalFile {
    pub life: u64,
    pub rows: Vec<Row>,
    pub skipped_lines: usize,
}

pub fn read_journal(bytes: &[u8]) -> Result<JournalFile, Wrong> {
    if bytes.len() > FILE_BYTES { return Err(Wrong::Size); }
    let mut lines = bytes.split_inclusive(|byte| *byte == b'\n');
    let header = lines.next().and_then(|line| line.strip_suffix(b"\n")).ok_or(Wrong::Form)?;
    let header: Header = wire::read(header)?;
    if header.format != JOURNAL_FORMAT { return Err(Wrong::Form); }
    let mut file = JournalFile { life: header.life, rows: Vec::new(), skipped_lines: 0 };
    for line in lines {
        match line.strip_suffix(b"\n").and_then(|line| serde_json::from_slice::<String>(line).ok())
            .and_then(|line| Row::read(line.as_bytes()).ok())
        {
            Some(row) => file.rows.push(row),
            None => file.skipped_lines += 1,
        }
    }
    Ok(file)
}

pub fn next_journal_sequence(old: Option<u64>, recap: Option<u64>) -> Option<u64> {
    super::next_sequence(old.into_iter().chain(recap).max().unwrap_or(0))
}

/// A file's oldest row and the information used by the journal's retention rule.
pub struct JournalSegment {
    pub oldest_at_ms: u64,
    pub file: KeptFile,
    /// The open append target counts toward the cap and cannot be removed.
    pub active: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Retention {
    /// Indices into the legacy and recap input slices.
    pub legacy: Vec<usize>,
    pub recap: Vec<usize>,
    pub dropped: u64,
}

/// Plan both journals together, with one unsent and one settled allowance.
/// For equal timestamps, preserve input order within a journal.
pub fn retention(legacy: &[JournalSegment], recap: &[JournalSegment], life: u64, now_ms: u64) -> Retention {
    let mut segments: Vec<_> = [legacy, recap].into_iter().enumerate()
        .flat_map(|(lane, files)| files.iter().enumerate().map(move |(index, file)| (lane, index, file)))
        .collect();
    segments.sort_by_key(|(_, _, segment)| segment.oldest_at_ms);
    let files: Vec<_> = segments.iter().map(|(_, _, segment)| segment.file).collect();
    let plan = remove_files_except(&files, life, now_ms, |index| segments[index].2.active);
    let mut retained = Retention { legacy: Vec::new(), recap: Vec::new(), dropped: plan.dropped };
    for index in plan.remove {
        let (lane, index, _) = segments[index];
        if lane == 0 { retained.legacy.push(index); } else { retained.recap.push(index); }
    }
    retained
}

#[derive(Clone, Copy)]
enum PlayMark {
    Start(EventId),
    Resume(EventId),
    Stop(EventId, bool),
}

impl PlayMark {
    fn of(id: EventId, kind: &Kind) -> Option<Self> {
        match kind {
            Kind::Start { .. } => Some(Self::Start(id)),
            Kind::Resume { start, .. } => Some(Self::Resume(*start)),
            Kind::Stop { start, why, .. } => Some(Self::Stop(*start, !matches!(why, Stopped::Unknown))),
            _ => None,
        }
    }
}

/// Find starts to close at launch from retained rows of both formats in the same
/// account life. The saved continuation can supply a pruned start, but cannot
/// reopen a start that either journal has already stopped. A Resume after an
/// interrupted run opens that start again.
pub fn open_starts<'a>(
    legacy: impl IntoIterator<Item = &'a Placed>,
    recap: impl IntoIterator<Item = &'a Row>,
    saved: Option<&Continuation>,
) -> Vec<EventId> {
    open_starts_with_snapshots(legacy, recap, [saved, None])
}

/// One snapshot per journal can preserve an identity whose segment was pruned.
pub fn open_starts_with_snapshots<'a>(
    legacy: impl IntoIterator<Item = &'a Placed>,
    recap: impl IntoIterator<Item = &'a Row>,
    saved: [Option<&Continuation>; 2],
) -> Vec<EventId> {
    open_intervals(legacy, recap, saved).into_iter().map(|(start, _)| start).collect()
}

/// Open intervals in device order. The opening sequence fences a position
/// checkpoint from a prior run of the same Start. An old snapshot may only
/// know the identity of its Start.
pub fn open_intervals<'a>(
    legacy: impl IntoIterator<Item = &'a Placed>,
    recap: impl IntoIterator<Item = &'a Row>,
    saved: [Option<&Continuation>; 2],
) -> Vec<(EventId, Option<u64>)> {
    let mut legacy: Vec<_> = legacy.into_iter().filter_map(|row| {
        let record = row.record();
        Some((row.sequence(), record.at_ms(), record.id(), PlayMark::of(record.id(), record.kind())?))
    }).collect();
    let mut recap: Vec<_> = recap.into_iter().filter_map(|row|
        Some((row.sequence, row.at_ms, row.id, row.play?))
    ).collect();
    legacy.sort_by_key(|(sequence, _, id, _)| (*sequence, *id));
    recap.sort_by_key(|(sequence, _, id, _)| (*sequence, *id));
    let mut legacy = legacy.into_iter().peekable();
    let mut recap = recap.into_iter().peekable();

    let mut plays = BTreeMap::new();
    for snapshot in saved.into_iter().flatten() {
        if let Some(start) = snapshot.latest() {
            plays.insert(start, (0, snapshot.open().is_some(), snapshot.resumable().is_none(), snapshot.opened_at()));
        }
    }
    // Each journal has its own device order. At the boundary use the event
    // time because the shipped writer may have reused numbers while downgraded.
    let mut order = 0;
    while legacy.peek().is_some() || recap.peek().is_some() {
        let take_legacy = match (legacy.peek(), recap.peek()) {
            (Some((legacy_sequence, legacy_at, ..)), Some((recap_sequence, recap_at, ..))) =>
                (legacy_at, legacy_sequence) <= (recap_at, recap_sequence),
            (None, _) => false,
            (_, None) => true,
        };
        let (sequence, _, _, mark) = if take_legacy { legacy.next() } else { recap.next() }.unwrap();
        let (id, open, ended) = match mark {
            PlayMark::Start(id) | PlayMark::Resume(id) => (id, true, false),
            PlayMark::Stop(id, ended) => (id, false, ended),
        };
        order += 1;
        let opened_at = open.then_some(sequence);
        let state = plays.entry(id).or_insert((order, open, ended, opened_at));
        let saved_start = matches!(mark, PlayMark::Start(_))
            && saved.into_iter().flatten().any(|snapshot| snapshot.latest() == Some(id));
        if saved_start {
            if state.1 && state.3.is_none() {
                state.3 = opened_at;
            }
        } else if !state.2 {
            *state = (order, open, ended, opened_at);
        }
    }
    let mut open: Vec<_> = plays.into_iter().filter_map(|(id, (order, open, _, sequence))|
        open.then_some((order, id, sequence))).collect();
    open.sort_unstable();
    open.into_iter().map(|(_, id, sequence)| (id, sequence)).collect()
}

/// A recovery measurement is for one open interval, never for a Stop already committed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Checkpoint {
    pub start: EventId,
    pub life: u64,
    pub opened: u64,
    pub position_ms: u32,
    pub heard_ms: Option<u32>,
}

impl Checkpoint {
    /// A missing or torn checkpoint has no measurement to contribute.
    pub fn read(bytes: &[u8]) -> Option<Self> {
        let saved: Self = serde_json::from_slice(bytes).ok()?;
        saved.valid().then_some(saved)
    }

    fn valid(&self) -> bool {
        self.opened != 0 && self.position_ms <= super::PLAY_MAX_MS
            && self.heard_ms.is_none_or(|heard| heard <= super::PLAY_MAX_MS)
    }
}

pub fn recovered_stop(
    start: EventId, life: u64, opened: u64, checkpoint: Option<Checkpoint>,
    id: EventId, at_ms: u64,
) -> Result<Record, Wrong> {
    let matching = checkpoint.filter(|saved| saved.valid() && (saved.start, saved.life, saved.opened) == (start, life, opened));
    Record::new(id, at_ms, Kind::Stop {
        start, position_ms: matching.map(|saved| saved.position_ms), duration_ms: None,
        heard_ms: matching.and_then(|saved| saved.heard_ms), why: Stopped::Unknown,
    })
}

/// The switch file belongs to the recap journal directory of one account.
/// Adapters install it atomically before committing that life's first recap row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Switch {
    pub life: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordingForm {
    Legacy,
    InstallSwitch(Switch),
    Recap,
}

/// A confirmed account can switch once per life. A downgrade or lost server
/// capability cannot switch it back. Read both journals by their actual format.
pub fn recording_form(life: u64, kept: Option<Switch>, confirmed: bool) -> RecordingForm {
    if kept.is_some_and(|switch| switch.life == life) {
        RecordingForm::Recap
    } else if confirmed {
        RecordingForm::InstallSwitch(Switch { life })
    } else {
        RecordingForm::Legacy
    }
}

/// A2: the switch file's name in the recap journal directory of one account.
pub const SWITCH_FILE: &str = "switch.json";

/// A2: the off marker's name, beside [`SWITCH_FILE`].
pub const OFF_FILE: &str = "off.json";

/// A2: the off marker, kept beside the switch file in the recap journal directory of one
/// account (`off.json`, `{"life": n}`): the server answered `off` or `not_told` for this life.
/// While it is there for a life, nothing of that life is recorded in the recap form, whatever
/// the switch file, the recap files on disk or a confirmation say; only
/// [`crate::nexus::client::RecapJournalDo::SwitchOn`] lifts it. A marker that cannot be read
/// counts as there (records less): [`OffMarker::Unreadable`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwitchedOff {
    pub life: u64,
}

/// A2: the off marker as a journal read it (`off.json` beside the switch file).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum OffMarker {
    /// No marker.
    #[default]
    Absent,
    /// The marker, for its life.
    Kept(SwitchedOff),
    /// There and not readable: counts as off for every life (records less); the next
    /// [`crate::nexus::client::RecapJournalDo::SwitchOn`] rewrites the files.
    Unreadable,
}

/// A2: what one account's recap journal directory holds that decides the form, as a journal
/// reads it at its start (and keeps it up to date as it writes): both apps' writers hand this
/// to [`recap_form`] and decide nothing themselves.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OnDisk {
    /// The switch file ([`SWITCH_FILE`]); `None` when absent or not readable (C53: not
    /// switched).
    pub switch: Option<Switch>,
    /// The off marker ([`OFF_FILE`]).
    pub off: OffMarker,
    /// A recap journal file whose header names the life asked about is on disk (one is
    /// written only after the switch was installed for that life).
    pub recap_file_of_life: bool,
}

/// A2: the one decision both journals make for a play of `life`, from what is on disk and
/// core's confirmation ([`crate::nexus::client::RecapStatus::confirmed`]): the off marker of
/// this life (or one that cannot be read) is the old form whatever else says; otherwise as
/// before A2: switched (the switch file of this life, or a recap file of the life) is the
/// recap form, a confirmation installs the switch, and nothing else is the old form.
pub fn recap_form(life: u64, disk: OnDisk, confirmed: bool) -> RecordingForm {
    let off = match disk.off {
        OffMarker::Absent => false,
        OffMarker::Kept(marker) => marker.life == life,
        OffMarker::Unreadable => true,
    };
    if off {
        return RecordingForm::Legacy;
    }
    if disk.recap_file_of_life {
        return RecordingForm::Recap;
    }
    recording_form(life, disk.switch, confirmed)
}

/// Append without crossing the segment size or reusing a torn or older-life file.
/// Tail must be from a recap segment whose header the adapter has read.
pub fn append_journal(life: u64, tail: Option<FileTail>, row: &Row) -> Result<Append, Wrong> {
    let line = journal_line(row)?;
    if tail.is_some_and(|tail| tail.life == life && tail.last_byte == b'\n'
        && tail.bytes > 0 && tail.bytes <= FILE_BYTES - line.len())
    {
        return Ok(Append { new_file: false, bytes: line });
    }
    let mut bytes = journal_header(life)?;
    if bytes.len() > FILE_BYTES - line.len() { return Err(Wrong::Size); }
    bytes.extend(line);
    Ok(Append { new_file: true, bytes })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recap_files_keep_exact_objects_and_do_not_read_as_legacy() {
        let raw = b"{\"id\":\"00000000000000000000000000000001\",\n\"at_ms\":10,\"sequence\":3,\"event\":{\"kind\":\"future\",\"x\":1e999}}";
        let row = Row::read(raw).unwrap();
        let append = append_journal(1, None, &row).unwrap();
        assert!(append.new_file);
        assert!(super::super::read_file(&append.bytes).is_err());
        let read = read_journal(&append.bytes).unwrap();
        assert_eq!(read.rows[0].original().as_bytes(), raw);
        let torn = &append.bytes[..append.bytes.len() - 1];
        assert_eq!(read_journal(torn).unwrap().skipped_lines, 1);
        assert_eq!(next_journal_sequence(Some(3), Some(3)), Some(4));
        assert_eq!(next_journal_sequence(Some(7), Some(3)), Some(8));
        assert_eq!(recording_form(1, Some(Switch { life: 1 }), false), RecordingForm::Recap);
        assert_eq!(recording_form(2, Some(Switch { life: 1 }), false), RecordingForm::Legacy);
    }

    #[test]
    fn recap_recovery_uses_only_the_unsettled_interval() {
        let start = EventId::from_bytes([1; 16]);
        let stop = EventId::from_bytes([2; 16]);
        let checkpoint = Checkpoint { start, life: 1, opened: 4, position_ms: 30, heard_ms: Some(25) };
        let recovery = recovered_stop(start, 1, 4, Some(checkpoint), stop, 100).unwrap();
        assert!(matches!(recovery.kind(), Kind::Stop { position_ms: Some(30), heard_ms: Some(25), .. }));
        let next = recovered_stop(start, 1, 9, Some(checkpoint), stop, 100).unwrap();
        assert!(matches!(next.kind(), Kind::Stop { heard_ms: None, .. }));
    }

    #[test]
    fn a_row_at_the_journal_depth_limit_fits_inside_an_upload() {
        let nesting = super::super::super::proto::HELLO_MAX_DEPTH - 1;
        let raw = format!(r#"{{"id":"00000000000000000000000000000001","at_ms":10,"sequence":1,"extra":{}0{},"event":{{"kind":"future"}}}}"#,
            "[".repeat(nesting), "]".repeat(nesting));
        let row = Row::read(raw.as_bytes()).unwrap();
        let head = RequestHead { speaks: super::super::super::proto::SPEAKS, restore: 1 };
        let upload = Upload::prefix(head, 1, &[row]).unwrap().write().unwrap();
        let incoming = Incoming::read(upload.bytes()).unwrap();
        assert_eq!(incoming.events[0].1.as_ref().unwrap().original(), raw);
    }

    fn base_start() -> Placed {
        Record::new(EventId::from_bytes([1; 16]), 100, Kind::Start {
            song_id: "song-1".into(), title: "First song".into(), artist: "An artist".into(),
            album: "An album".into(), genres: vec!["Rock".into()],
            from: PlayedFrom::Playlist { id: "list-1".into() },
            began: Began::NextInQueue, sound: Sound::KeptCopy, position_ms: 0,
        }).unwrap().place(1).unwrap()
    }

    #[test]
    fn a_start_still_appends_when_library_facts_are_dirty_or_over_the_cap() {
        let base = base_start();
        let mut artists = vec![
            Credit { id: None, name: "Missing id".into(), mbid: None },
            Credit { id: Some("long".into()), name: "x".repeat(201), mbid: None },
            Credit { id: Some("first".into()), name: "First\tcredit".into(), mbid: Some("not a UUID".into()) },
        ];
        artists.extend((0..40).map(|i| Credit {
            id: Some(i.to_string()), name: i.to_string(), mbid: None,
        }));
        let album_artists = (0..30).map(|i| Credit {
            id: Some(i.to_string()), name: "é".repeat(100), mbid: None,
        }).collect();
        let row = Row::start(&base, StartFacts {
            local: LocalTime { offset_min: Some(900), zone: Some("Australia/Brisbane".into()) },
            artists, album_artists, source_name: Some("x".repeat(201)),
            album_id: Some("bad\nID".into()), track_number: Some(0), car_connected: Some(false),
            ..StartFacts::default()
        }).unwrap();
        assert!(append_journal(1, None, &row).is_ok());
        assert_eq!(row.ordinary(), Some(&base));
        let value: serde_json::Value = serde_json::from_str(row.original()).unwrap();
        let event = &value["event"];
        let kept = event["artists"].as_array().unwrap();
        assert_eq!(kept.len(), 32);
        assert_eq!(event["artists_total"], 43);
        assert_eq!(kept[0], serde_json::json!({"id":"first","name":"First credit"}));
        assert_eq!(kept[31]["id"], "30");
        assert_eq!(event["album_artists_total"], 30);
        assert_eq!(event["album_artists"].as_array().unwrap().len(), 16);
        assert_eq!(event["car_connected"], false);
        assert!(event["from"].get("name").is_none() && event.get("album_id").is_none());
        assert!(event.get("track_number").is_none() && value["local"].get("offset_min").is_none());

        let album_artists = (0..16).map(|i| Credit {
            id: Some(format!("{i}{}", "x".repeat(190))), name: "é".repeat(100), mbid: None,
        }).collect();
        let artists = (0..32).map(|i| Credit {
            id: Some(format!("{i}{}", "x".repeat(190))), name: "é".repeat(100), mbid: None,
        }).collect();
        let big = Row::start(&base, StartFacts { artists, album_artists, ..StartFacts::default() }).unwrap();
        let event = &serde_json::from_str::<serde_json::Value>(big.original()).unwrap()["event"];
        assert!(big.original().len() <= EVENT_LIMIT && big.ordinary() == Some(&base));
        assert_eq!(event["artists_total"], 32);
        assert_eq!(event["album_artists_total"], 16);
    }

    #[test]
    fn journal_retention_removes_the_oldest_pending_file_across_both_formats() {
        let segment = |life, oldest_at_ms, bytes, pending| JournalSegment {
            oldest_at_ms, active: false, file: KeptFile { life, bytes, events: 2, pending, final_at_ms: Some(oldest_at_ms) },
        };
        let legacy = [segment(2, 20, WAITING_BYTES / 2, 2), segment(1, 40, 10, 2)];
        let recap = [segment(2, 10, WAITING_BYTES / 2, 2), segment(2, 30, 1, 1)];
        assert_eq!(retention(&legacy, &recap, 2, 40), Retention {
            legacy: vec![1], recap: vec![0], dropped: 2,
        });
    }

    #[test]
    fn retention_counts_active_segments_without_removing_them() {
        let make = |oldest_at_ms, bytes, active| JournalSegment {
            oldest_at_ms, active,
            file: KeptFile { life: 1, bytes, events: 1, pending: 1, final_at_ms: None },
        };
        let legacy = [make(20, WAITING_BYTES - 1, false)];
        let recap = [make(10, 2, true)];
        assert_eq!(retention(&legacy, &recap, 1, 30), Retention { legacy: vec![0], recap: vec![], dropped: 1 });
    }

    #[test]
    fn a_recap_stop_closes_a_legacy_start_even_with_a_stale_restore_snapshot() {
        let start = base_start();
        let id = start.record().id();
        let mut saved = Continuation::default();
        saved.observe(&start);
        assert_eq!(open_starts([&start], [], Some(&saved)), [id]);
        let stop = recovered_stop(id, 1, 1, None, EventId::from_bytes([2; 16]), 200)
            .unwrap().place(1).unwrap();
        let stop = Row::read(&stop.line().unwrap()).unwrap();
        assert!(open_starts([&start], [&stop], Some(&saved)).is_empty());
        assert!(open_starts([], [&stop], Some(&saved)).is_empty());

        let resume = Record::new(EventId::from_bytes([3; 16]), 300, Kind::Resume { start: id, position_ms: 50 })
            .unwrap().place(2).unwrap();
        let resume = Row::read(&resume.line().unwrap()).unwrap();
        assert_eq!(open_starts([&start], [&stop, &resume], Some(&saved)), [id]);
        let closed = recovered_stop(id, 1, 1, None, EventId::from_bytes([4; 16]), 400)
            .unwrap().place(3).unwrap();
        saved.observe(&closed);
        assert!(open_starts([&start], [], Some(&saved)).is_empty());

        // A real end with length unknown still ends playback even though
        // the compact record must say the reason is Unknown.
        let raw = stop.original().replace(r#""kind":"unknown""#, r#""kind":"next""#);
        let terminal = Row::read(raw.as_bytes()).unwrap();
        assert!(open_starts([&start], [&terminal, &resume], None).is_empty());
    }
    #[test]
    fn cross_journal_recovery_uses_time_despite_reused_and_lower_sequences() {
        let start = base_start();
        let id = start.record().id();
        let legacy_resume = Record::new(EventId::from_bytes([2; 16]), 400,
            Kind::Resume { start: id, position_ms: 40 }).unwrap().place(2).unwrap();
        let recap_start = Row::read(&start.line().unwrap()).unwrap();
        let recap_stop = recovered_stop(id, 1, 1, None, EventId::from_bytes([3; 16]), 300)
            .unwrap().place(50).unwrap();
        let recap_stop = Row::read(&recap_stop.line().unwrap()).unwrap();
        assert_eq!(open_starts([&legacy_resume], [&recap_start, &recap_stop], None), [id]);

        let start = start.record().clone().place(50).unwrap();
        let old_snapshot = {
            let mut continuation = Continuation::default();
            continuation.observe(&start);
            continuation
        };
        let lower_stop = recovered_stop(id, 1, 1, None, EventId::from_bytes([4; 16]), 500)
            .unwrap().place(3).unwrap();
        let lower_stop = Row::read(&lower_stop.line().unwrap()).unwrap();
        assert!(open_starts([&start], [&lower_stop], None).is_empty());
        assert!(open_starts([&start], [&lower_stop], Some(&old_snapshot)).is_empty());
    }

    #[test]
    fn a_recap_stop_can_close_the_legacy_continuation_but_a_start_cannot_enter_it() {
        let legacy = base_start();
        let mut continuation = Continuation::default();
        continuation.observe(&legacy);
        let row = Row::start(&legacy, StartFacts::default()).unwrap();
        assert!(!row.close_legacy_play(&mut continuation));
        let id = legacy.record().id();
        let stop = recovered_stop(id, 1, 1, None, EventId::from_bytes([2; 16]), 300)
            .unwrap().place(2).unwrap();
        let stop = Row::read(&stop.line().unwrap()).unwrap();
        assert!(stop.close_legacy_play(&mut continuation));
        assert_eq!(continuation.open(), None);
        assert_eq!(continuation.through(), 1);
    }

}
