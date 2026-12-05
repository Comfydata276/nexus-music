//! Build a Start without letting optional library facts cost the play.

use serde_json::{Value, json};

use super::{EVENT_LIMIT, Kind, Placed, Row, Wrong, clean_display_text};

const LABEL_BYTES: usize = 200;

#[derive(Clone)]
pub struct Credit {
    pub id: Option<String>,
    pub name: String,
    pub mbid: Option<String>,
}

#[derive(Debug, Clone, Default, serde::Deserialize, serde::Serialize)]
pub struct LocalTime {
    pub offset_min: Option<i16>,
    pub zone: Option<String>,
}

#[derive(Clone, Default)]
pub struct StartFacts {
    pub local: LocalTime,
    pub artists: Vec<Credit>,
    pub album_artists: Vec<Credit>,
    pub album_id: Option<String>,
    pub release_year: Option<u16>,
    pub track_length_ms: Option<u32>,
    pub track_number: Option<u16>,
    pub disc_number: Option<u16>,
    pub recording_mbid: Option<String>,
    pub album_mbid: Option<String>,
    pub source_name: Option<String>,
    pub from_downloads: bool,
    pub downloads_id: Option<String>,
    pub car_connected: Option<bool>,
    pub offline_mode: Option<bool>,
    pub shuffle: Option<bool>,
    pub repeat: Option<String>,
}

impl Row {
    /// The ordinary Start is already placed with its id, time and sequence.
    /// Invalid optional facts are omitted before recording. Credit counts
    /// preserve how many credits the library supplied when any are omitted.
    pub fn start(placed: &Placed, facts: StartFacts) -> Result<Self, Wrong> {
        if !matches!(placed.record().kind(), Kind::Start { .. }) { return Err(Wrong::Field); }
        let mut value = serde_json::to_value(placed).map_err(|_| Wrong::Form)?;
        let source = start_source(&value["event"]["from"], &facts);
        if !source.is_null() { value["event"]["from"] = source; }
        let event = &mut value["event"];
        put(event, "album_id", facts.album_id.and_then(opaque_id));
        put(event, "release_year", facts.release_year.filter(|year| (1..=9999).contains(year)));
        put(event, "track_length_ms", facts.track_length_ms.filter(|ms| (1..=604_800_000).contains(ms)));
        put(event, "track_number", facts.track_number.filter(|n| *n > 0));
        put(event, "disc_number", facts.disc_number.filter(|n| *n > 0));
        put(event, "recording_mbid", facts.recording_mbid.and_then(uuid));
        put(event, "album_mbid", facts.album_mbid.and_then(uuid));
        put(event, "car_connected", facts.car_connected);
        put(event, "offline_mode", facts.offline_mode);
        put(event, "shuffle", facts.shuffle);
        put(event, "repeat", facts.repeat.filter(|mode| matches!(mode.as_str(), "off" | "all" | "one")));

        let mut local = json!({});
        put(&mut local, "offset_min", facts.local.offset_min.filter(|offset| (-840..=840).contains(offset)));
        put(&mut local, "zone", facts.local.zone.and_then(|zone| label(zone, 128)));
        if local != json!({}) { value["local"] = local; }

        let choices = [
            ("artists", "artists_total", 32, facts.artists),
            ("album_artists", "album_artists_total", 16, facts.album_artists),
        ];
        // Reserve room for both list envelopes and totals before fitting credits.
        for (list, total, _, supplied) in &choices {
            if !supplied.is_empty() {
                value["event"][list] = json!([]);
                value["event"][total] = json!(supplied.len());
            }
        }
        for (list, total, cap, supplied) in choices {
            let count = supplied.len();
            if count == 0 { continue; }
            let mut kept = 0;
            for credit in supplied.into_iter().filter_map(credit).take(cap) {
                value["event"][list].as_array_mut().unwrap().push(credit);
                if encode(&value)?.len() > EVENT_LIMIT {
                    value["event"][list].as_array_mut().unwrap().pop();
                    break;
                }
                kept += 1;
            }
            let event = value["event"].as_object_mut().unwrap();
            if kept == 0 { event.remove(list); }
            if kept == count { event.remove(total); }
        }
        let bytes = encode(&value)?;
        Row::read(&bytes).or_else(|_| {
            let base = serde_json::to_vec(placed).map_err(|_| Wrong::Form)?;
            Row::read(&base)
        })
    }
}

fn start_source(existing: &Value, facts: &StartFacts) -> Value {
    let mut source = existing.clone();
    if facts.from_downloads {
        source = json!({"kind": "downloads"});
        put(&mut source, "id", facts.downloads_id.clone().and_then(opaque_id));
    }
    if source.is_object() {
        put(&mut source, "name", facts.source_name.clone().and_then(|name| label(name, LABEL_BYTES)));
    }
    source
}

fn credit(credit: Credit) -> Option<Value> {
    let mut credit_value = json!({
        "id": opaque_id(credit.id?)?,
        "name": label(credit.name, LABEL_BYTES)?,
    });
    put(&mut credit_value, "mbid", credit.mbid.and_then(uuid));
    Some(credit_value)
}

fn opaque_id(id: String) -> Option<String> {
    (!id.is_empty() && id.len() <= LABEL_BYTES && !id.chars().any(char::is_control)).then_some(id)
}

fn label(raw: String, max_bytes: usize) -> Option<String> {
    let text = clean_display_text(&raw);
    (!text.is_empty() && text.len() <= max_bytes).then_some(text)
}

fn uuid(raw: String) -> Option<String> {
    (raw.len() == 36 && raw.bytes().enumerate().all(|(offset, byte)| {
        if matches!(offset, 8 | 13 | 18 | 23) { byte == b'-' } else { byte.is_ascii_hexdigit() }
    })).then_some(raw)
}

fn put(value: &mut Value, key: &str, fact: Option<impl serde::Serialize>) {
    if let Some(fact) = fact { value[key] = json!(fact); }
}

fn encode(value: &Value) -> Result<Vec<u8>, Wrong> {
    serde_json::to_vec(value).map_err(|_| Wrong::Form)
}
