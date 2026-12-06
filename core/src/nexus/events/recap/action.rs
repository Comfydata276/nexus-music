//! The person's own actions in recap form: likes, playlist edits, downloads and
//! the Offline switch. Both apps build these rows here, so one press gives the
//! same row ids, parts and labels on every device and in every retry.

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use super::{EventId, LocalTime, Row, Wrong, clean_display_text};

const LABEL_BYTES: usize = 200;
const SONG_ID_BYTES: usize = 200;
const PART_SONGS: usize = 24;
const PART_BYTES: usize = 6400;

/// One row of an action: the id fixed by the press and the event object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionRow {
    pub id: EventId,
    pub event: Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LikeTarget {
    Song,
    Album,
}

impl LikeTarget {
    /// The music server's star and unstar take the target as `id` or `albumId`.
    /// Other targets are not recorded.
    pub fn from_subsonic(param: &str) -> Option<Self> {
        match param {
            "id" => Some(Self::Song),
            "albumId" => Some(Self::Album),
            _ => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Song => "song",
            Self::Album => "album",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaylistChange {
    Created,
    Renamed,
    Deleted,
}

impl PlaylistChange {
    fn kind(self) -> &'static str {
        match self {
            Self::Created => "playlist_created",
            Self::Renamed => "playlist_renamed",
            Self::Deleted => "playlist_deleted",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SongsChange {
    Added,
    Removed,
}

impl SongsChange {
    fn kind(self) -> &'static str {
        match self {
            Self::Added => "playlist_songs_added",
            Self::Removed => "playlist_songs_removed",
        }
    }
}

/// A like or unlike keeps the press id itself. A pending like carries that id
/// through restarts, so its replay can be recognised.
pub fn like(press: EventId, target: LikeTarget, target_id: &str, liked: bool) -> ActionRow {
    ActionRow {
        id: press,
        event: json!({
            "kind": if liked { "like" } else { "unlike" }, "target_kind": target.name(), "target_id": target_id,
        }),
    }
}

/// Create, rename or delete. Names are cleaned and cut; an empty name is omitted.
pub fn playlist(press: EventId, change: PlaylistChange, playlist_id: &str, name: Option<&str>, previous: Option<&str>) -> ActionRow {
    let mut event = json!({ "kind": change.kind(), "playlist_id": playlist_id });
    if let Some(name) = name.and_then(action_label) { event["playlist_name"] = name.into(); }
    if let Some(previous) = previous.and_then(action_label) { event["previous_name"] = previous.into(); }
    fixed(press, event)
}

/// Songs added to or removed from a playlist, in order and with duplicates.
/// Song ids that are empty, over 200 bytes or hold control characters are
/// dropped. Parts hold at most 24 songs and about 6,400 bytes of ids, and share
/// one `action_id`. No usable song gives no rows.
pub fn playlist_songs<'a>(
    press: EventId, change: SongsChange, playlist_id: &str, name: Option<&str>, songs: impl IntoIterator<Item = &'a str>,
) -> Vec<ActionRow> {
    let kind = change.kind();
    let action_id = row_id(press, &json!([kind, playlist_id])).to_hex();
    let mut chunks = Vec::new();
    let mut chunk = Vec::new();
    let mut bytes = 0;
    for song in songs {
        if song.is_empty() || song.len() > SONG_ID_BYTES || song.chars().any(char::is_control) { continue; }
        let size = song.len() + song.bytes().filter(|b| matches!(b, b'"' | b'\\')).count() + 3;
        if chunk.len() == PART_SONGS || bytes + size > PART_BYTES {
            chunks.push(std::mem::take(&mut chunk));
            bytes = 0;
        }
        chunk.push(song);
        bytes += size;
    }
    if !chunk.is_empty() { chunks.push(chunk); }
    let part_count = chunks.len();
    let name = name.and_then(action_label);
    chunks.into_iter().enumerate().map(|(index, songs)| {
        let mut event = json!({
            "kind": kind, "playlist_id": playlist_id, "song_ids": songs,
            "action_id": action_id, "part": index + 1, "part_count": part_count,
        });
        if let Some(name) = &name { event["playlist_name"] = name.as_str().into(); }
        fixed(press, event)
    }).collect()
}

/// A download that completed, or one the person removed.
pub fn download(press: EventId, added: bool, song_id: &str) -> ActionRow {
    fixed(press, json!({"kind": if added { "download_added" } else { "download_removed" }, "song_id": song_id}))
}

/// The person turned Offline on or off.
pub fn offline_switched(press: EventId, on: bool) -> ActionRow {
    fixed(press, json!({"kind": "offline_switched", "offline_mode": on}))
}

fn fixed(press: EventId, event: Value) -> ActionRow {
    ActionRow { id: row_id(press, &event), event }
}

/// A row's id within its press: the first 16 bytes of SHA-256 over the press
/// id's hex followed by the row's JSON, with object keys in sorted order.
pub fn row_id(press: EventId, row: &Value) -> EventId {
    let mut hash = Sha256::new();
    hash.update(press.to_hex());
    hash.update(sorted(row).to_string());
    let bytes = hash.finalize();
    let mut id = [0; 16];
    id.copy_from_slice(&bytes[..16]);
    EventId::from_bytes(id)
}

// The same text whether or not serde_json keeps insertion order in this build.
fn sorted(value: &Value) -> Value {
    match value {
        Value::Object(fields) => {
            let mut keys: Vec<_> = fields.keys().collect();
            keys.sort();
            let mut map = Map::new();
            for key in keys { map.insert(key.clone(), sorted(&fields[key])); }
            Value::Object(map)
        }
        Value::Array(items) => Value::Array(items.iter().map(sorted).collect()),
        other => other.clone(),
    }
}

/// A playlist name for an action row: cleaned, then cut to 200 bytes on a
/// character boundary. Nothing left gives no name.
pub fn action_label(label: &str) -> Option<String> {
    let label = clean_display_text(label);
    let end = label.char_indices().take_while(|(at, _)| *at < LABEL_BYTES)
        .last().map_or(0, |(at, ch)| if at + ch.len_utf8() <= LABEL_BYTES { at + ch.len_utf8() } else { at });
    (end != 0).then(|| label[..end].to_owned())
}

/// Place an action row with its sequence, press time and the local time
/// sampled at the press, and read it back as a journal row.
pub fn action_row(id: EventId, sequence: u64, at_ms: u64, local: &LocalTime, event: &Value) -> Result<Row, Wrong> {
    let mut value = json!({ "id": id, "sequence": sequence, "at_ms": at_ms, "event": event });
    let mut fields = Map::new();
    if let Some(offset) = local.offset_min { fields.insert("offset_min".into(), offset.into()); }
    if let Some(zone) = &local.zone { fields.insert("zone".into(), zone.as_str().into()); }
    if !fields.is_empty() { value["local"] = fields.into(); }
    Row::read(&serde_json::to_vec(&value).map_err(|_| Wrong::Form)?)
}

#[cfg(test)]
mod tests {
    //! Fixed vectors. The Windows and phone tests assert the same ids, parts and
    //! rows for the same press, so a change here must change all three.
    use super::*;

    const PRESS: &str = "00112233445566778899aabbccddeeff";

    fn press() -> EventId { EventId::from_hex(PRESS).unwrap() }

    fn hex(rows: &[ActionRow]) -> Vec<String> { rows.iter().map(|row| row.id.to_hex()).collect() }

    #[test]
    fn single_rows_have_fixed_ids_and_shapes() {
        let p = press();
        let cases = [
            (like(p, LikeTarget::Song, "song-1", true), PRESS,
                r#"{"kind":"like","target_id":"song-1","target_kind":"song"}"#),
            (like(p, LikeTarget::Album, "al-1", false), PRESS,
                r#"{"kind":"unlike","target_id":"al-1","target_kind":"album"}"#),
            (playlist(p, PlaylistChange::Created, "pl-1", Some("Road  Trip\u{7}"), None), "f00b1647157616849ec529d3c752cb49",
                r#"{"kind":"playlist_created","playlist_id":"pl-1","playlist_name":"Road Trip"}"#),
            (playlist(p, PlaylistChange::Renamed, "pl-1", Some("New"), Some("Old")), "ecc1aa8b564b74f50a0eff0748a4764e",
                r#"{"kind":"playlist_renamed","playlist_id":"pl-1","playlist_name":"New","previous_name":"Old"}"#),
            (playlist(p, PlaylistChange::Deleted, "pl-1", None, None), "e9f0d91c352bbb47c076d8ae7571f965",
                r#"{"kind":"playlist_deleted","playlist_id":"pl-1"}"#),
            (download(p, true, "song-1"), "1d1e7701e50bae1e441353cc26c77713",
                r#"{"kind":"download_added","song_id":"song-1"}"#),
            (download(p, false, "song-1"), "27fa8dde9d0e33fadce007b06463bce5",
                r#"{"kind":"download_removed","song_id":"song-1"}"#),
            (offline_switched(p, true), "243f835459d64fe65a33515b0a5c6177",
                r#"{"kind":"offline_switched","offline_mode":true}"#),
            (offline_switched(p, false), "4eb276b53ec3a776ec0d870eec0e5663",
                r#"{"kind":"offline_switched","offline_mode":false}"#),
        ];
        for (row, id, event) in cases {
            assert_eq!((row.id.to_hex().as_str(), sorted(&row.event).to_string().as_str()), (id, event));
        }
    }

    #[test]
    fn many_songs_split_into_parts_of_twenty_four_with_one_action_id() {
        let songs: Vec<String> = (0..30).map(|n| format!("song-{n}")).collect();
        let rows = playlist_songs(press(), SongsChange::Added, "pl-1", Some("Mix"), songs.iter().map(String::as_str));
        assert_eq!(hex(&rows), ["624973c9098646528ee2bc9dba76616b", "2d2cd393d93b19d626904ecba2aadc40"]);
        let first: Vec<String> = (0..24).map(|n| format!("song-{n}")).collect();
        let second: Vec<String> = (24..30).map(|n| format!("song-{n}")).collect();
        for (row, (part, songs)) in rows.iter().zip([(1, first), (2, second)]) {
            assert_eq!(row.event, json!({
                "kind": "playlist_songs_added", "playlist_id": "pl-1", "playlist_name": "Mix", "song_ids": songs,
                "action_id": "5d2868045d32cd3cf73d4f35642ccdb9", "part": part, "part_count": 2,
            }));
        }
    }

    #[test]
    fn unusable_song_ids_are_dropped_and_duplicates_kept() {
        let long = "x".repeat(201);
        let rows = playlist_songs(press(), SongsChange::Removed, "pl-1", None, ["a", "", "b\nc", &long, "a"]);
        assert_eq!(hex(&rows), ["75d678dc5214e73a6a06c216b2369b03"]);
        assert_eq!(rows[0].event, json!({
            "kind": "playlist_songs_removed", "playlist_id": "pl-1", "song_ids": ["a", "a"],
            "action_id": "d24a5b6ccc6e0213ff3bf997c90c4af6", "part": 1, "part_count": 1,
        }));
        assert!(playlist_songs(press(), SongsChange::Added, "pl-1", Some("Mix"), ["", "\u{1}"]).is_empty());
    }

    #[test]
    fn a_part_closes_before_its_escaped_ids_pass_the_byte_bound() {
        // 152-byte ids with 150 quotes: 305 bytes each once escaped, so 20 per part.
        let songs: Vec<String> = (0..22).map(|n| format!("{n:0>2}{}", "\"".repeat(150))).collect();
        let rows = playlist_songs(press(), SongsChange::Added, "pl-2", None, songs.iter().map(String::as_str));
        let sizes: Vec<_> = rows.iter().map(|row| row.event["song_ids"].as_array().unwrap().len()).collect();
        assert_eq!(sizes, [20, 2]);
        for row in &rows {
            let placed = action_row(row.id, 1, 1, &LocalTime::default(), &row.event).unwrap();
            assert!(placed.original().len() <= super::super::EVENT_LIMIT);
        }
    }

    #[test]
    fn names_are_cleaned_and_cut_on_a_character_boundary() {
        assert_eq!(action_label("  \u{7}  "), None);
        assert_eq!(action_label("a\tb"), Some("a b".to_owned()));
        let name = format!("{}é", "a".repeat(199));
        assert_eq!(action_label(&name), Some("a".repeat(199)));
        assert_eq!(action_label(&"b".repeat(300)), Some("b".repeat(200)));
    }

    #[test]
    fn only_song_and_album_likes_are_recorded() {
        assert_eq!(LikeTarget::from_subsonic("id"), Some(LikeTarget::Song));
        assert_eq!(LikeTarget::from_subsonic("albumId"), Some(LikeTarget::Album));
        assert_eq!(LikeTarget::from_subsonic("artistId"), None);
    }

    #[test]
    fn an_action_row_reads_back_with_its_press_time_and_zone() {
        let local = LocalTime { offset_min: Some(600), zone: Some("Australia/Brisbane".into()) };
        let like = like(press(), LikeTarget::Album, "al-1", false);
        let row = action_row(like.id, 7, 1_700_000_000_000, &local, &like.event).unwrap();
        assert_eq!(row.original(), concat!(r#"{"at_ms":1700000000000,"event":{"kind":"unlike","target_id":"al-1","#,
            r#""target_kind":"album"},"id":"00112233445566778899aabbccddeeff","#,
            r#""local":{"offset_min":600,"zone":"Australia/Brisbane"},"sequence":7}"#));
        assert_eq!((row.id(), row.sequence(), row.at_ms()), (press(), 7, 1_700_000_000_000));
        assert!(row.ordinary().is_none());
        let bare = action_row(like.id, 8, 1, &LocalTime::default(), &like.event).unwrap();
        assert!(!bare.original().contains("local"));
        assert!(action_row(like.id, 0, 1, &local, &like.event).is_err());
    }
}
