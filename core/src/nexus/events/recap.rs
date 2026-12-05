//! The separately negotiated recap journal and upload protocol.

use super::*;
use wire::Value as _;
use serde_json::value::to_raw_value;

pub const CAPABILITY: &str = "recap_events_v1";
pub const NOTICE_CAPABILITY: &str = "recording_notice_4";
pub const NOTICE_VERSION: u64 = 4;
pub const EVENT_LIMIT: usize = 8 * 1024;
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
            if let Some(raw) = fields.0.get("offset_min") {
                let offset: i16 = wire::plain_json(raw.get())?;
                if !(-840..=840).contains(&offset) { return Err(Wrong::Field); }
            }
            if let Some(raw) = fields.0.get("zone") {
                bounded(&wire::plain_json::<String>(raw.get())?, 128)?;
            }
        }
        let payload = Fields::read(raw_field(&fields, "event")?)?;
        let kind = text(&payload, "kind")?;
        if kind.len() > 64 || !kind.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
            || !kind.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
        {
            return Err(Wrong::Field);
        }
        let ordinary = match kind.as_str() {
            "start" | "stop" | "pause" | "resume" | "seek" | "search" | "open" | "fault" => {
                validate_play(kind.as_str(), &payload)?;
                let mut ordinary_fields = payload.0;
                let queue = RawValue::from_string(r#"{"kind":"queue"}"#.to_owned()).map_err(|_| Wrong::Form)?;
                let unknown = RawValue::from_string(r#"{"kind":"unknown"}"#.to_owned()).map_err(|_| Wrong::Form)?;
                if kind == "start" {
                    let from = Fields::read(ordinary_fields.get("from").ok_or(Wrong::Field)?)?;
                    if text(&from, "kind")? == "downloads" {
                        ordinary_fields.insert("from".to_owned(), &queue);
                    }
                }
                if kind == "stop" && ordinary_fields.get("duration_ms").is_some_and(|raw| raw.get() == "null") {
                    let why = ordinary_fields.get("why").ok_or(Wrong::Field)?;
                    if !matches!(Stopped::read(why)?, Stopped::Unknown) {
                        for key in ["position_ms", "heard_ms"] {
                            number(ordinary_fields.get(key).ok_or(Wrong::Field)?, 0, u64::from(PLAY_MAX_MS))?;
                        }
                        ordinary_fields.insert("why".to_owned(), &unknown);
                    }
                }
                let mut kind = Kind::read(&to_raw_value(&ordinary_fields).map_err(|_| Wrong::Form)?)?;
                kind.clean_display(clean_display_text);
                let mut placed = Placed { record: Record { id, at_ms, kind }, sequence };
                placed.record.check()?;
                let over = placed.encoded_len()?.saturating_sub(EVENT_BYTES);
                if over > 0 { trim_start(&mut placed.record.kind, over)?; }
                placed.check()?;
                Some(placed)
            }
            "like" | "unlike" | "playlist_created" | "playlist_renamed" | "playlist_deleted"
            | "playlist_songs_added" | "playlist_songs_removed" | "download_added" | "download_removed"
            | "offline_switched" => {
                validate_action(kind.as_str(), &payload)?;
                None
            }
            _ => None,
        };
        Ok(Self { original: raw.to_owned(), id, at_ms, sequence, ordinary })
    }

    pub fn id(&self) -> EventId { self.id }
    pub fn at_ms(&self) -> u64 { self.at_ms }
    pub fn sequence(&self) -> u64 { self.sequence }
    pub fn original(&self) -> &str { self.original.get() }
    pub fn ordinary(&self) -> Option<&Placed> { self.ordinary.as_ref() }
}

impl wire::Value for Row {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        Self::parse(raw).map_err(bad_message)
    }
}

fn bounded(s: &str, max: usize) -> Result<(), Wrong> {
    if s.is_empty() || s.len() > max || s.chars().any(char::is_control) { Err(Wrong::Field) } else { Ok(()) }
}

fn string(raw: &RawValue, max: usize) -> Result<(), Wrong> {
    bounded(&wire::json_string(raw)?, max)
}

fn number(raw: &RawValue, min: u64, max: u64) -> Result<(), Wrong> {
    if (min..=max).contains(&u64::read(raw)?) { Ok(()) } else { Err(Wrong::Field) }
}

fn uuid(raw: &RawValue) -> Result<(), Wrong> {
    let s = wire::json_string(raw)?;
    if s.len() == 36 && s.bytes().enumerate().all(|(i, b)| {
        if [8, 13, 18, 23].contains(&i) { b == b'-' } else { b.is_ascii_hexdigit() }
    }) { Ok(()) } else { Err(Wrong::Field) }
}

fn optional(fields: &Fields<'_>, key: &str, check: impl FnOnce(&RawValue) -> Result<(), Wrong>) -> Result<(), Wrong> {
    fields.0.get(key).copied().map_or(Ok(()), check)
}

fn word(raw: &RawValue, words: &[&str]) -> Result<(), Wrong> {
    if words.contains(&wire::json_string(raw)?.as_str()) { Ok(()) } else { Err(Wrong::Field) }
}

fn boolean(raw: &RawValue) -> Result<(), Wrong> {
    bool::read(raw).map(|_| ()).map_err(Into::into)
}

fn validate_play(kind: &str, value: &Fields<'_>) -> Result<(), Wrong> {
    if kind != "start" { return Ok(()); }
    for (key, max, count) in [("artists", 32, "artists_total"), ("album_artists", 16, "album_artists_total")] {
        let mut len = 0;
        optional(value, key, |raw| {
            let credits: Vec<&RawValue> = wire::plain_json(raw.get())?;
            len = credits.len();
            if len > max { return Err(Wrong::Field); }
            for credit in credits {
                let credit = Fields::read(credit)?;
                string(raw_field(&credit, "id")?, 200)?;
                string(raw_field(&credit, "name")?, 200)?;
                optional(&credit, "mbid", uuid)?;
            }
            Ok(())
        })?;
        optional(value, count, |n| number(n, len as u64, u32::MAX.into()))?;
    }
    for key in ["recording_mbid", "album_mbid"] { optional(value, key, uuid)?; }
    optional(value, "album_id", |id| string(id, 200))?;
    optional(value, "release_year", |n| number(n, 1, 9999))?;
    optional(value, "track_length_ms", |n| number(n, 1, u64::from(PLAY_MAX_MS)))?;
    for key in ["track_number", "disc_number"] { optional(value, key, |n| number(n, 1, 65_535))?; }
    for key in ["car_connected", "offline_mode", "shuffle"] { optional(value, key, boolean)?; }
    optional(value, "repeat", |s| word(s, &["off", "all", "one"]))?;
    let from = Fields::read(raw_field(value, "from")?)?;
    optional(&from, "name", |s| string(s, 200))?;
    if text(&from, "kind")? == "downloads" { optional(&from, "id", |s| string(s, 200))?; }
    Ok(())
}

fn validate_action(kind: &str, value: &Fields<'_>) -> Result<(), Wrong> {
    match kind {
        "like" | "unlike" => {
            word(raw_field(value, "target_kind")?, &["song", "album"])?;
            string(raw_field(value, "target_id")?, 200)
        }
        "download_added" | "download_removed" => string(raw_field(value, "song_id")?, 200),
        "offline_switched" => boolean(raw_field(value, "offline_mode")?),
        _ => {
            string(raw_field(value, "playlist_id")?, 200)?;
            string(raw_field(value, "playlist_name")?, 200)?;
            optional(value, "previous_name", |name| string(name, 200))?;
            if matches!(kind, "playlist_songs_added" | "playlist_songs_removed") {
                let ids: Vec<&RawValue> = wire::plain_json(raw_field(value, "song_ids")?.get())?;
                if !(1..=24).contains(&ids.len()) { return Err(Wrong::Field); }
                for id in ids { string(id, 200)?; }
                if let Some(action) = value.0.get("action_id") {
                    EventId::read(action)?;
                    let count: u64 = value.get("part_count")?;
                    if !(1..=u64::from(u32::MAX)).contains(&count) { return Err(Wrong::Field); }
                    number(raw_field(value, "part")?, 1, count)?;
                } else if value.0.contains_key("part") || value.0.contains_key("part_count") {
                    return Err(Wrong::Field);
                }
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
        wire::read_value(bytes, BATCH_BYTES).map_err(Into::into)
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
            events.push((id, Row::parse(raw)));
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

/// A recovery measurement is for one open interval, never for a Stop already committed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Checkpoint {
    pub start: EventId,
    pub life: u64,
    pub opened: u64,
    pub position_ms: u32,
    pub heard_ms: Option<u32>,
}

pub fn recovered_stop(
    start: EventId, life: u64, opened: u64, checkpoint: Option<Checkpoint>,
    id: EventId, at_ms: u64,
) -> Result<Record, Wrong> {
    let matching = checkpoint.filter(|saved| (saved.start, saved.life, saved.opened) == (start, life, opened));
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
}
