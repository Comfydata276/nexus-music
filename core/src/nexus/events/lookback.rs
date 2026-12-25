//! Look-back listening figures for any local-date period, counted from [`super::plays::Play`].
//!
//! Pure counting rules, wire types, and client request/reply codecs shared by the server and
//! both apps. No I/O, no clock, no threads.

use std::collections::{BTreeMap, HashMap};
use std::fmt;

use chrono::{DateTime, Datelike, Days, Months, NaiveDate, Offset, TimeZone};
use serde::Serialize;
use serde_json::value::RawValue;

use super::plays::{ArtistCredit, LocalMoment, Play, Source};
use super::{
    GENRES_MAX, GENRE_CHARS, PLAY_MAX_MS, TEXT_CHARS, TIME_MAX_MS, clean_text,
    disallowed_display_char,
};
use crate::nexus::account::{self, Reply, ReplyResult, RequestHead, WireBody};
use crate::nexus::wire::{self, BadMessage, Fields, Value};

pub const PATH: &str = "/nexus/api/events/lookback";
pub const CAPABILITY: &str = "stats_lookback";
pub const REPLY_BYTES: usize = 512 * 1024;
pub const TOP_SONGS: usize = 25;
pub const TOP_GROUPS: usize = 10;
pub const HEARD_THRESHOLD_MS: u32 = 30_000;

const FIRST_YEAR: i32 = 1000;
const LAST_YEAR: i32 = 9999;
pub(super) const OFFSET_MIN_BOUND: i16 = 840;
const MAX_OFFSET_MS: u64 = (OFFSET_MIN_BOUND as u64) * 60 * 1_000;
const DAY_MS: u64 = 24 * 60 * 60 * 1_000;

/// A local calendar date serialized as `YYYY-MM-DD` (years 1000–9999).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LocalDate(NaiveDate);

impl LocalDate {
    pub fn new(date: NaiveDate) -> Option<Self> {
        (FIRST_YEAR..=LAST_YEAR).contains(&date.year()).then_some(Self(date))
    }

    pub fn from_ymd(year: i32, month: u32, day: u32) -> Option<Self> {
        NaiveDate::from_ymd_opt(year, month, day).and_then(Self::new)
    }

    pub fn parse(text: &str) -> Option<Self> {
        let bytes = text.as_bytes();
        if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
            return None;
        }
        let year: i32 = text[0..4].parse().ok()?;
        let month: u32 = text[5..7].parse().ok()?;
        let day: u32 = text[8..10].parse().ok()?;
        Self::from_ymd(year, month, day)
    }

    pub fn date(self) -> NaiveDate {
        self.0
    }
}

impl fmt::Display for LocalDate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04}-{:02}-{:02}", self.0.year(), self.0.month(), self.0.day())
    }
}

impl Serialize for LocalDate {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl Value for LocalDate {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        wire::read_text(raw, Self::parse)
    }
}

/// Which plays count toward the figures in this look-back.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
pub enum CountRule {
    /// "Your stats": every song started in the period counts.
    #[serde(rename = "all_starts")]
    AllStarts,
    /// Yearly recap & "first song": only plays with measured `heard_ms >= 30_000` count.
    /// Plays whose heard time is unknown (`None`) are excluded and reported in `unknown_heard`.
    #[serde(rename = "heard_30s")]
    Heard30s,
}

impl Value for CountRule {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        wire::read_text(raw, |word| match word {
            "all_starts" => Some(Self::AllStarts),
            "heard_30s" => Some(Self::Heard30s),
            _ => None,
        })
    }
}

/// Inclusive local-date range, counting rule, and asker's fallback UTC offset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
pub struct Query {
    pub from_date: Option<LocalDate>,
    pub through_date: Option<LocalDate>,
    pub rule: CountRule,
    pub fallback_offset_min: i16,
}

impl Query {
    /// Conservative UTC millisecond bounds `[from_ms, before_ms)` covering every possible
    /// timezone (`-14:00` to `+14:00`) for the requested local-date range.
    pub fn utc_bounds(&self) -> (u64, u64) {
        let from_ms = self
            .from_date
            .and_then(|d| d.0.and_hms_opt(0, 0, 0))
            .map(|dt| {
                let utc = dt.and_utc().timestamp_millis();
                if utc <= 0 {
                    0
                } else {
                    (utc as u64).saturating_sub(MAX_OFFSET_MS)
                }
            })
            .unwrap_or(0);
        let before_ms = self
            .through_date
            .and_then(|d| d.0.and_hms_opt(0, 0, 0))
            .map(|dt| {
                let utc = dt.and_utc().timestamp_millis();
                let next_day = if utc <= 0 {
                    DAY_MS
                } else {
                    (utc as u64).saturating_add(DAY_MS)
                };
                next_day.saturating_add(MAX_OFFSET_MS).min(TIME_MAX_MS + 1)
            })
            .unwrap_or(TIME_MAX_MS + 1);
        (from_ms, before_ms)
    }
}

impl Value for Query {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let fields = Fields::read(raw)?;
        let offset_raw = fields.0.get("fallback_offset_min").ok_or(BadMessage::Form)?;
        let fallback_offset_min: i16 = wire::plain_json(offset_raw.get())?;
        let query = Self {
            from_date: fields.get("from_date")?,
            through_date: fields.get("through_date")?,
            rule: fields.get("rule")?,
            fallback_offset_min,
        };
        query.check()?;
        Ok(query)
    }

    fn check(&self) -> Result<(), BadMessage> {
        if !(-OFFSET_MIN_BOUND..=OFFSET_MIN_BOUND).contains(&self.fallback_offset_min) {
            return Err(BadMessage::Form);
        }
        if let (Some(from), Some(through)) = (self.from_date, self.through_date) {
            if from > through {
                return Err(BadMessage::Form);
            }
        }
        Ok(())
    }
}

wire::object! {
    Request { head: RequestHead, query: Query }
    check(request) { request.query.check() }
}

impl wire::Message for Request {
    const MAX_BYTES: usize = account::SMALL_REQUEST_MAX_BYTES;
}

/// Encode a look-back request for the authenticated app session.
pub fn write_request(head: RequestHead, query: Query) -> Result<WireBody, BadMessage> {
    account::encode(&Request { head, query })
}

/// Decode a stamped look-back answer from the server.
pub fn read_reply(status: u16, body: &[u8]) -> Result<Reply<Lookback>, BadMessage> {
    account::read_reply(status, body)
}

/// One ranked entry (song, artist, album, playlist, or genre).
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct Rank {
    pub key: String,
    pub name: String,
    pub detail: String,
    pub album: String,
    pub plays: u64,
    pub heard_ms: u64,
}

impl fmt::Debug for Rank {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Rank(..)")
    }
}

pub(super) fn read_text_field(fields: &Fields<'_>, key: &str, max_chars: usize) -> Result<String, BadMessage> {
    let raw = fields.0.get(key).ok_or(BadMessage::Form)?;
    wire::read_text(raw, |value| {
        (value.chars().take(max_chars + 1).count() <= max_chars
            && !value.chars().any(disallowed_display_char))
        .then(|| value.to_string())
    })
}

impl Value for Rank {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let fields = Fields::read(raw)?;
        Ok(Self {
            key: crate::ids::read_or_none(fields.0.get("key").ok_or(BadMessage::Form)?)?,
            name: read_text_field(&fields, "name", TEXT_CHARS)?,
            detail: read_text_field(&fields, "detail", TEXT_CHARS)?,
            album: read_text_field(&fields, "album", TEXT_CHARS)?,
            plays: fields.get("plays")?,
            heard_ms: fields.get("heard_ms")?,
        })
    }
}

/// The earliest counted play in the requested period.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct FirstPlay {
    pub song_id: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub started_at_ms: u64,
    pub local_date: LocalDate,
    pub local_hour: u8,
    pub local_minute: u8,
    pub local_estimated: bool,
}

impl fmt::Debug for FirstPlay {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("FirstPlay(..)")
    }
}

impl Value for FirstPlay {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let fields = Fields::read(raw)?;
        let local_hour: u8 =
            wire::plain_json(fields.0.get("local_hour").ok_or(BadMessage::Form)?.get())?;
        let local_minute: u8 =
            wire::plain_json(fields.0.get("local_minute").ok_or(BadMessage::Form)?.get())?;
        let first = Self {
            song_id: crate::ids::read(fields.0.get("song_id").ok_or(BadMessage::Form)?)?,
            title: read_text_field(&fields, "title", TEXT_CHARS)?,
            artist: read_text_field(&fields, "artist", TEXT_CHARS)?,
            album: read_text_field(&fields, "album", TEXT_CHARS)?,
            started_at_ms: fields.get("started_at_ms")?,
            local_date: fields.get("local_date")?,
            local_hour,
            local_minute,
            local_estimated: fields.get("local_estimated")?,
        };
        first.check()?;
        Ok(first)
    }

    fn check(&self) -> Result<(), BadMessage> {
        if !crate::ids::ok(&self.song_id)
            || self.started_at_ms > TIME_MAX_MS
            || self.local_hour >= 24
            || self.local_minute >= 60
        {
            return Err(BadMessage::Form);
        }
        Ok(())
    }
}

/// One local day's listening totals (non-zero days only, sorted ascending by date).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct DayTotal {
    pub date: LocalDate,
    pub plays: u64,
    pub heard_ms: u64,
}

impl Value for DayTotal {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let fields = Fields::read(raw)?;
        Ok(Self {
            date: fields.get("date")?,
            plays: fields.get("plays")?,
            heard_ms: fields.get("heard_ms")?,
        })
    }
}

/// Full look-back figures for one account and period.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Lookback {
    pub first_ms: Option<u64>,
    pub rule: CountRule,
    pub starts: u64,
    pub plays: u64,
    pub heard_ms: u64,
    pub short_heard: u64,
    pub unknown_heard: u64,
    pub unreadable_rows_scanned: u64,
    pub fallback_local_plays: u64,
    pub estimated_offset_min: Option<i16>,

    pub unique_songs: u64,
    pub unique_artists: u64,
    pub unique_albums: u64,
    pub unique_playlists: u64,
    pub unique_genres: u64,

    pub songs: Vec<Rank>,
    pub artists: Vec<Rank>,
    pub albums: Vec<Rank>,
    pub playlists: Vec<Rank>,
    pub genres: Vec<Rank>,

    pub first_play: Option<FirstPlay>,
    pub days: Vec<DayTotal>,
    pub by_hour_plays: [u64; 24],
    pub by_hour_heard_ms: [u64; 24],
    pub by_weekday_plays: [u64; 7],
    pub by_weekday_heard_ms: [u64; 7],
}

fn read_u64_array<const N: usize>(fields: &Fields<'_>, key: &str) -> Result<[u64; N], BadMessage> {
    let raw = fields.0.get(key).ok_or(BadMessage::Form)?;
    let values: Vec<u64> = wire::plain_json(raw.get())?;
    values.try_into().map_err(|_| BadMessage::Form)
}

impl Value for Lookback {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let fields = Fields::read(raw)?;
        let list = |name: &str, limit: usize| -> Result<Vec<Rank>, BadMessage> {
            let raw = fields.0.get(name).ok_or(BadMessage::Form)?;
            let rows: Vec<&RawValue> = wire::plain_json(raw.get())?;
            if rows.len() > limit {
                return Err(BadMessage::Form);
            }
            rows.into_iter().map(Rank::read).collect()
        };
        let days_raw = fields.0.get("days").ok_or(BadMessage::Form)?;
        let days_items: Vec<&RawValue> = wire::plain_json(days_raw.get())?;
        let days = days_items
            .into_iter()
            .map(DayTotal::read)
            .collect::<Result<Vec<_>, _>>()?;
        let estimated_offset_min =
            match fields.0.get("estimated_offset_min").ok_or(BadMessage::Form)? {
                raw if raw.get() == "null" => None,
                raw => Some(wire::plain_json::<i16>(raw.get())?),
            };
        let lookback = Self {
            first_ms: fields.get("first_ms")?,
            rule: fields.get("rule")?,
            starts: fields.get("starts")?,
            plays: fields.get("plays")?,
            heard_ms: fields.get("heard_ms")?,
            short_heard: fields.get("short_heard")?,
            unknown_heard: fields.get("unknown_heard")?,
            unreadable_rows_scanned: fields.get("unreadable_rows_scanned")?,
            fallback_local_plays: fields.get("fallback_local_plays")?,
            estimated_offset_min,
            unique_songs: fields.get("unique_songs")?,
            unique_artists: fields.get("unique_artists")?,
            unique_albums: fields.get("unique_albums")?,
            unique_playlists: fields.get("unique_playlists")?,
            unique_genres: fields.get("unique_genres")?,
            songs: list("songs", TOP_SONGS)?,
            artists: list("artists", TOP_GROUPS)?,
            albums: list("albums", TOP_GROUPS)?,
            playlists: list("playlists", TOP_GROUPS)?,
            genres: list("genres", TOP_GROUPS)?,
            first_play: fields.get("first_play")?,
            days,
            by_hour_plays: read_u64_array::<24>(&fields, "by_hour_plays")?,
            by_hour_heard_ms: read_u64_array::<24>(&fields, "by_hour_heard_ms")?,
            by_weekday_plays: read_u64_array::<7>(&fields, "by_weekday_plays")?,
            by_weekday_heard_ms: read_u64_array::<7>(&fields, "by_weekday_heard_ms")?,
        };
        lookback.check()?;
        Ok(lookback)
    }

    fn check(&self) -> Result<(), BadMessage> {
        let max_heard = self.plays.saturating_mul(u64::from(PLAY_MAX_MS));
        if self.first_ms.is_some_and(|ms| ms > TIME_MAX_MS)
            || self.plays > self.starts
            || self.heard_ms > max_heard
            || self.short_heard.saturating_add(self.unknown_heard) > self.starts
            || (self.rule == CountRule::Heard30s
                && self
                    .plays
                    .saturating_add(self.short_heard)
                    .saturating_add(self.unknown_heard)
                    != self.starts)
            || self.fallback_local_plays > self.plays
            || self
                .estimated_offset_min
                .is_some_and(|o| !(-OFFSET_MIN_BOUND..=OFFSET_MIN_BOUND).contains(&o))
            || self.unique_songs > self.plays
            || self.unique_artists > self.plays.saturating_mul(32)
            || self.unique_albums > self.plays
            || self.unique_playlists > self.plays
            || self.unique_genres > self.plays.saturating_mul(GENRES_MAX as u64)
            || self.songs.len() > TOP_SONGS
            || [&self.artists, &self.albums, &self.playlists, &self.genres]
                .into_iter()
                .any(|ranks| ranks.len() > TOP_GROUPS)
            || [&self.songs, &self.artists, &self.albums, &self.playlists, &self.genres]
                .into_iter()
                .any(|ranks| {
                    ranks.iter().any(|row| row.plays == 0 || row.plays > self.plays)
                        || ranks.windows(2).any(|rows| rows[0].plays < rows[1].plays)
                })
            || self.genres.iter().any(|row| {
                row.name.trim().is_empty()
                    || row.name.chars().take(GENRE_CHARS + 1).count() > GENRE_CHARS
                    || !row.key.is_empty()
                    || !row.detail.is_empty()
                    || !row.album.is_empty()
            })
            || (self.first_play.is_some() && self.plays == 0)
            || (self.first_play.is_none() && self.plays > 0)
            || self.days.iter().any(|d| d.plays == 0)
            || self.days.windows(2).any(|w| w[0].date >= w[1].date)
            || self.days.iter().map(|d| d.plays).sum::<u64>() != self.plays
            || self.days.iter().map(|d| d.heard_ms).sum::<u64>() != self.heard_ms
            || self.by_hour_plays.iter().sum::<u64>() != self.plays
            || self.by_hour_heard_ms.iter().sum::<u64>() != self.heard_ms
            || self.by_weekday_plays.iter().sum::<u64>() != self.plays
            || self.by_weekday_heard_ms.iter().sum::<u64>() != self.heard_ms
        {
            return Err(BadMessage::Form);
        }
        Ok(())
    }
}

impl ReplyResult for Lookback {
    const MAX_DONE_BYTES: usize = REPLY_BYTES;
}

/// Choose the fallback UTC offset for plays without an offset of their own:
/// the most-recorded offset inside the account's most-recorded time zone, else the account's
/// most-recorded offset overall, else the asker's `asker_offset_min`.
pub fn resolve_fallback_offset<'a>(
    samples: impl IntoIterator<Item = (Option<&'a str>, Option<i16>)>,
    asker_offset_min: i16,
) -> i16 {
    let mut zone_totals: BTreeMap<&'a str, usize> = BTreeMap::new();
    let mut zone_offsets: BTreeMap<&'a str, BTreeMap<i16, usize>> = BTreeMap::new();
    let mut all_offsets: BTreeMap<i16, usize> = BTreeMap::new();

    for (zone, offset) in samples {
        let valid_offset = offset.filter(|o| (-OFFSET_MIN_BOUND..=OFFSET_MIN_BOUND).contains(o));
        if let Some(o) = valid_offset {
            *all_offsets.entry(o).or_default() += 1;
        }
        if let Some(z) = zone.filter(|z| !z.is_empty()) {
            *zone_totals.entry(z).or_default() += 1;
            if let Some(o) = valid_offset {
                *zone_offsets.entry(z).or_default().entry(o).or_default() += 1;
            }
        }
    }

    let mut best_zone: Option<(&'a str, usize)> = None;
    for (zone, count) in zone_totals {
        if zone_offsets.get(zone).is_some_and(|offsets| !offsets.is_empty())
            && best_zone.is_none_or(|(_, best)| count > best)
        {
            best_zone = Some((zone, count));
        }
    }
    if let Some((zone, _)) = best_zone {
        if let Some(offsets) = zone_offsets.get(zone) {
            if let Some(offset) = most_common_offset(offsets) {
                return offset;
            }
        }
    }
    most_common_offset(&all_offsets).unwrap_or(asker_offset_min)
}

pub(super) fn most_common_offset(counts: &BTreeMap<i16, usize>) -> Option<i16> {
    let mut best: Option<(i16, usize)> = None;
    for (&offset, &count) in counts {
        if best.is_none_or(|(_, best_count)| count > best_count) {
            best = Some((offset, count));
        }
    }
    best.map(|(offset, _)| offset)
}

#[derive(Hash, PartialEq, Eq)]
enum ArtistBucketKey<'a> {
    Id(&'a str),
    Name(&'a str),
}

#[derive(Hash, PartialEq, Eq)]
enum AlbumBucketKey<'a> {
    Id(&'a str),
    NameAndArtist(&'a str, &'a str),
}

pub(super) fn norm_name(s: &str) -> String {
    s.trim().to_lowercase()
}

fn album_artist_label(play: &Play) -> String {
    if !play.album_artists.is_empty() {
        let joined: Vec<&str> = play
            .album_artists
            .iter()
            .map(|credit| credit.name.as_str())
            .collect();
        clean_text(&joined.join(", "))
    } else {
        play.artist.clone()
    }
}

/// Whose a name is, among the artists credited on the counted plays: the one artist with an id of
/// that name. An id that is only the name ([`crate::ids::artist_is_only_a_name`]) is an artist of
/// its own only where nobody else has the name.
#[derive(Default)]
struct NameOwners<'a> {
    known: HashMap<String, Option<(&'a str, &'a str)>>,
    only_names: HashMap<String, Option<(&'a str, &'a str)>>,
}

impl<'a> NameOwners<'a> {
    fn credited(&mut self, credit: &'a ArtistCredit) {
        let name = norm_name(&credit.name);
        if name.is_empty() {
            return;
        }
        let owners =
            if crate::ids::artist_is_only_a_name(&credit.id) { &mut self.only_names } else { &mut self.known };
        owners
            .entry(name)
            .and_modify(|existing| match existing {
                Some((id, name)) if *id == credit.id.as_str() => *name = credit.name.as_str(),
                _ => *existing = None,
            })
            .or_insert(Some((credit.id.as_str(), credit.name.as_str())));
    }

    /// The id and the spelling an older play goes by, which has only the name.
    fn of_name(&self, name: &str) -> Option<(&'a str, &'a str)> {
        let name = norm_name(name);
        *self.known.get(&name).or_else(|| self.only_names.get(&name))?
    }

    /// The id a credit counts under.
    fn of_credit(&self, credit: &'a ArtistCredit) -> &'a str {
        let id = credit.id.as_str();
        if !crate::ids::artist_is_only_a_name(id) {
            return id;
        }
        self.known.get(&norm_name(&credit.name)).copied().flatten().map_or(id, |(known, _)| known)
    }
}

/// Count look-back figures over assembled plays for `query`.
///
/// `account_fallback_offset_min`: when `Some`, supplies the account's most-recorded offset
/// (resolved across the account's history) for plays that carry no offset of their own.
pub fn tally(
    plays: &[Play],
    query: Query,
    first_ms: Option<u64>,
    unreadable_rows_scanned: u64,
    account_fallback_offset_min: Option<i16>,
) -> Lookback {
    let fallback_offset = account_fallback_offset_min
        .filter(|o| (-OFFSET_MIN_BOUND..=OFFSET_MIN_BOUND).contains(o))
        .unwrap_or_else(|| {
            resolve_fallback_offset(
                plays
                    .iter()
                    .map(|p| (p.local_zone.as_deref(), p.started_local.map(|m| m.offset_min))),
                query.fallback_offset_min,
            )
        });

    let mut order: Vec<usize> = (0..plays.len()).collect();
    order.sort_by_key(|&i| {
        let p = &plays[i];
        (p.started_at_ms, p.device, p.sequence, p.id)
    });

    let mut starts = 0u64;
    let mut counted = 0u64;
    let mut heard_ms = 0u64;
    let mut short_heard = 0u64;
    let mut unknown_heard = 0u64;
    let mut fallback_local_plays = 0u64;
    let mut first_play: Option<FirstPlay> = None;

    // Pass A: filter to counted plays in the window and collect unique recap artist/album IDs
    // so old-form plays fold into a recap ID ONLY on an exact, unique normalized-name match.
    let mut counted_plays: Vec<(&Play, LocalMoment, LocalDate, bool)> = Vec::new();
    let mut name_owners = NameOwners::default();
    let mut album_key_to_id: HashMap<(String, String), Option<(&str, &str, String)>> = HashMap::new();

    for idx in order {
        let play = &plays[idx];
        let (moment, estimated) = match play.started_local {
            Some(moment) => (moment, false),
            None => match LocalMoment::from_utc(play.started_at_ms, fallback_offset) {
                Some(moment) => (moment, true),
                None => continue,
            },
        };
        let Some(local_date) = LocalDate::new(moment.date) else { continue };
        if query.from_date.is_some_and(|from| local_date < from)
            || query.through_date.is_some_and(|through| local_date > through)
        {
            continue;
        }

        starts += 1;
        match play.heard_ms {
            None => unknown_heard += 1,
            Some(ms) if ms < HEARD_THRESHOLD_MS => short_heard += 1,
            Some(_) => {}
        }
        let counts = match query.rule {
            CountRule::AllStarts => true,
            CountRule::Heard30s => play.heard_ms.is_some_and(|ms| ms >= HEARD_THRESHOLD_MS),
        };
        if !counts {
            continue;
        }

        for credit in &play.artists {
            name_owners.credited(credit);
        }
        if let Some(album_id) = play.album_id.as_deref() {
            let alb_norm = norm_name(&play.album);
            let detail = album_artist_label(play);
            let art_norm = norm_name(&detail);
            if !alb_norm.is_empty() {
                album_key_to_id
                    .entry((alb_norm, art_norm))
                    .and_modify(|existing| match existing {
                        Some((id, name, det)) if *id == album_id => {
                            *name = play.album.as_str();
                            *det = detail.clone();
                        }
                        _ => *existing = None,
                    })
                    .or_insert(Some((album_id, play.album.as_str(), detail)));
            }
        }
        counted_plays.push((play, moment, local_date, estimated));
    }

    let mut songs: HashMap<std::borrow::Cow<'_, str>, Rank> = HashMap::new();
    let mut artists: HashMap<ArtistBucketKey<'_>, Rank> = HashMap::new();
    let mut albums: HashMap<AlbumBucketKey<'_>, Rank> = HashMap::new();
    let mut playlists: HashMap<&str, Rank> = HashMap::new();
    let mut genres: HashMap<&str, Rank> = HashMap::new();
    let mut days_map: BTreeMap<LocalDate, (u64, u64)> = BTreeMap::new();
    let mut by_hour_plays = [0u64; 24];
    let mut by_hour_heard_ms = [0u64; 24];
    let mut by_weekday_plays = [0u64; 7];
    let mut by_weekday_heard_ms = [0u64; 7];

    for (play, moment, local_date, estimated) in counted_plays {
        counted += 1;
        let play_heard = u64::from(play.heard_ms.unwrap_or(0));
        heard_ms = heard_ms.saturating_add(play_heard);
        if estimated {
            fallback_local_plays += 1;
        }

        if first_play.is_none() {
            first_play = Some(FirstPlay {
                song_id: play.song_id.clone(),
                title: play.title.clone(),
                artist: play.artist.clone(),
                album: play.album.clone(),
                started_at_ms: play.started_at_ms,
                local_date,
                local_hour: moment.hour,
                local_minute: moment.minute,
                local_estimated: estimated,
            });
        }

        let day = days_map.entry(local_date).or_insert((0, 0));
        day.0 += 1;
        day.1 = day.1.saturating_add(play_heard);

        let hour = usize::from(moment.hour).min(23);
        by_hour_plays[hour] += 1;
        by_hour_heard_ms[hour] = by_hour_heard_ms[hour].saturating_add(play_heard);

        let weekday = moment.date.weekday().num_days_from_monday() as usize;
        if weekday < 7 {
            by_weekday_plays[weekday] += 1;
            by_weekday_heard_ms[weekday] = by_weekday_heard_ms[weekday].saturating_add(play_heard);
        }

        let song = songs.entry(crate::ids::recording(&play.song_id)).or_insert_with(|| Rank {
            key: play.song_id.clone(),
            name: play.title.clone(),
            detail: play.artist.clone(),
            album: play.album.clone(),
            plays: 0,
            heard_ms: 0,
        });
        // Ascending iteration: newest recorded song_id and tags win.
        song.key.clone_from(&play.song_id);
        song.name.clone_from(&play.title);
        song.detail.clone_from(&play.artist);
        song.album.clone_from(&play.album);
        song.plays += 1;
        song.heard_ms = song.heard_ms.saturating_add(play_heard);

        if !play.artists.is_empty() {
            let mut seen_ids: Vec<&str> = Vec::with_capacity(play.artists.len());
            for credit in &play.artists {
                let id = name_owners.of_credit(credit);
                if seen_ids.contains(&id) {
                    continue;
                }
                seen_ids.push(id);
                let entry = artists
                    .entry(ArtistBucketKey::Id(id))
                    .or_insert_with(|| Rank {
                        key: id.to_owned(),
                        name: credit.name.clone(),
                        detail: String::new(),
                        album: String::new(),
                        plays: 0,
                        heard_ms: 0,
                    });
                entry.name.clone_from(&credit.name);
                entry.plays += 1;
                entry.heard_ms = entry.heard_ms.saturating_add(play_heard);
            }
        } else if !play.artist.is_empty() {
            if let Some((unique_id, canonical_name)) = name_owners.of_name(&play.artist) {
                let entry = artists
                    .entry(ArtistBucketKey::Id(unique_id))
                    .or_insert_with(|| Rank {
                        key: unique_id.to_owned(),
                        name: canonical_name.to_owned(),
                        detail: String::new(),
                        album: String::new(),
                        plays: 0,
                        heard_ms: 0,
                    });
                entry.plays += 1;
                entry.heard_ms = entry.heard_ms.saturating_add(play_heard);
            } else {
                let entry = artists
                    .entry(ArtistBucketKey::Name(play.artist.as_str()))
                    .or_insert_with(|| Rank {
                        key: String::new(),
                        name: play.artist.clone(),
                        detail: String::new(),
                        album: String::new(),
                        plays: 0,
                        heard_ms: 0,
                    });
                entry.plays += 1;
                entry.heard_ms = entry.heard_ms.saturating_add(play_heard);
            }
        }

        if let Some(album_id) = play.album_id.as_deref() {
            let detail = album_artist_label(play);
            let entry = albums
                .entry(AlbumBucketKey::Id(album_id))
                .or_insert_with(|| Rank {
                    key: album_id.to_owned(),
                    name: play.album.clone(),
                    detail: detail.clone(),
                    album: String::new(),
                    plays: 0,
                    heard_ms: 0,
                });
            if !play.album.is_empty() {
                entry.name.clone_from(&play.album);
            }
            if !detail.is_empty() {
                entry.detail = detail;
            }
            entry.plays += 1;
            entry.heard_ms = entry.heard_ms.saturating_add(play_heard);
        } else if !play.album.is_empty() {
            let lookup = (norm_name(&play.album), norm_name(&play.artist));
            if let Some(Some((unique_id, canonical_name, canonical_detail))) = album_key_to_id.get(&lookup) {
                let entry = albums
                    .entry(AlbumBucketKey::Id(*unique_id))
                    .or_insert_with(|| Rank {
                        key: (*unique_id).to_owned(),
                        name: (*canonical_name).to_owned(),
                        detail: canonical_detail.clone(),
                        album: String::new(),
                        plays: 0,
                        heard_ms: 0,
                    });
                entry.plays += 1;
                entry.heard_ms = entry.heard_ms.saturating_add(play_heard);
            } else {
                let entry = albums
                    .entry(AlbumBucketKey::NameAndArtist(
                        play.album.as_str(),
                        play.artist.as_str(),
                    ))
                    .or_insert_with(|| Rank {
                        key: String::new(),
                        name: play.album.clone(),
                        detail: play.artist.clone(),
                        album: String::new(),
                        plays: 0,
                        heard_ms: 0,
                    });
                entry.plays += 1;
                entry.heard_ms = entry.heard_ms.saturating_add(play_heard);
            }
        }

        if let Some(Source::Playlist { id, name }) = &play.from {
            let entry = playlists.entry(id.as_str()).or_insert_with(|| Rank {
                key: id.clone(),
                name: String::new(),
                detail: String::new(),
                album: String::new(),
                plays: 0,
                heard_ms: 0,
            });
            if let Some(label) = name {
                entry.name.clone_from(label);
            }
            entry.plays += 1;
            entry.heard_ms = entry.heard_ms.saturating_add(play_heard);
        }

        for genre in &play.genres {
            let entry = genres.entry(genre.as_str()).or_insert_with(|| Rank {
                key: String::new(),
                name: genre.clone(),
                detail: String::new(),
                album: String::new(),
                plays: 0,
                heard_ms: 0,
            });
            entry.plays += 1;
            entry.heard_ms = entry.heard_ms.saturating_add(play_heard);
        }
    }

    let days = days_map
        .into_iter()
        .map(|(date, (plays, heard_ms))| DayTotal { date, plays, heard_ms })
        .collect();

    Lookback {
        first_ms,
        rule: query.rule,
        starts,
        plays: counted,
        heard_ms,
        short_heard,
        unknown_heard,
        unreadable_rows_scanned,
        fallback_local_plays,
        estimated_offset_min: (fallback_local_plays > 0).then_some(fallback_offset),
        unique_songs: songs.len() as u64,
        unique_artists: artists.len() as u64,
        unique_albums: albums.len() as u64,
        unique_playlists: playlists.len() as u64,
        unique_genres: genres.len() as u64,
        songs: top(songs.into_values(), TOP_SONGS),
        artists: top(artists.into_values(), TOP_GROUPS),
        albums: top(albums.into_values(), TOP_GROUPS),
        playlists: top(playlists.into_values(), TOP_GROUPS),
        genres: top(genres.into_values(), TOP_GROUPS),
        first_play,
        days,
        by_hour_plays,
        by_hour_heard_ms,
        by_weekday_plays,
        by_weekday_heard_ms,
    }
}

fn top(rows: impl Iterator<Item = Rank>, limit: usize) -> Vec<Rank> {
    let mut rows: Vec<_> = rows.collect();
    let order = |a: &Rank, b: &Rank| {
        b.plays
            .cmp(&a.plays)
            .then((&a.name, &a.detail, &a.key).cmp(&(&b.name, &b.detail, &b.key)))
    };
    if rows.len() > limit {
        rows.select_nth_unstable_by(limit, order);
        rows.truncate(limit);
    }
    rows.sort_unstable_by(order);
    rows
}

/// Build the look-back [`Query`] corresponding to a "Your stats" `period` code
/// (same period numbering as [`super::stats::span`]), using the viewer's local date and offset.
pub fn query_for_period<T: TimeZone>(period: usize, now: &DateTime<T>, rule: CountRule) -> Query {
    let today = now.date_naive();
    let offset_min = (now.offset().fix().local_minus_utc() / 60)
        .clamp(-i32::from(OFFSET_MIN_BOUND), i32::from(OFFSET_MIN_BOUND)) as i16;
    let (from_date, through_date) = match period {
        0 => (LocalDate::new(today), LocalDate::new(today)),
        1 => {
            let monday = today - Days::new(today.weekday().num_days_from_monday().into());
            (LocalDate::new(monday), LocalDate::new(today))
        }
        2 => (LocalDate::new(today.with_day(1).unwrap_or(today)), LocalDate::new(today)),
        4 => (today.checked_sub_months(Months::new(3)).and_then(LocalDate::new), LocalDate::new(today)),
        5 => (today.checked_sub_months(Months::new(6)).and_then(LocalDate::new), LocalDate::new(today)),
        6 => (today.checked_sub_months(Months::new(12)).and_then(LocalDate::new), LocalDate::new(today)),
        1000..=9999 => (
            LocalDate::from_ymd(period as i32, 1, 1),
            LocalDate::from_ymd(period as i32, 12, 31),
        ),
        _ => (None, None),
    };
    Query { from_date, through_date, rule, fallback_offset_min: offset_min }
}

impl Lookback {
    /// Six summary figures for "Your stats": minutes/hours listened, song starts,
    /// different songs, artists (by credit), albums, and playlists.
    pub fn figures(&self) -> Vec<(String, String)> {
        let mut out = super::stats::base_figures(
            self.heard_ms,
            self.starts,
            self.unique_songs,
            self.unique_artists,
        );
        out.push(super::stats::figure(self.unique_albums, "album", "albums"));
        out.push(super::stats::figure(self.unique_playlists, "playlist", "playlists"));
        out
    }
}

/// Ready-to-place runs of the first-song line so an app can elide only `title` while keeping
/// the lead-in, artist, and time intact — without adding any separators or " by " glue.
/// Concatenating `lead + title + artist + time` equals `text`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FirstSongLine {
    pub lead: String,
    pub title: String,
    pub artist: String,
    pub time: String,
    pub text: String,
}

pub(super) fn short_date(date: LocalDate, include_year: bool) -> String {
    let date = date.date();
    let weekday = match date.weekday() {
        chrono::Weekday::Mon => "Mon",
        chrono::Weekday::Tue => "Tue",
        chrono::Weekday::Wed => "Wed",
        chrono::Weekday::Thu => "Thu",
        chrono::Weekday::Fri => "Fri",
        chrono::Weekday::Sat => "Sat",
        chrono::Weekday::Sun => "Sun",
    };
    let month = match date.month() {
        1 => "Jan",
        2 => "Feb",
        3 => "Mar",
        4 => "Apr",
        5 => "May",
        6 => "Jun",
        7 => "Jul",
        8 => "Aug",
        9 => "Sep",
        10 => "Oct",
        11 => "Nov",
        _ => "Dec",
    };
    if include_year {
        format!("{weekday} {} {month} {}", date.day(), date.year())
    } else {
        format!("{weekday} {} {month}", date.day())
    }
}

pub(super) fn format_local_clock(hour: u8, minute: u8, estimated: bool) -> String {
    let (h12, meridiem) = match hour {
        0 => (12, "am"),
        1..=11 => (hour, "am"),
        12 => (12, "pm"),
        h => (h - 12, "pm"),
    };
    if estimated {
        format!("about {h12}:{minute:02} {meridiem}")
    } else {
        format!("{h12}:{minute:02} {meridiem}")
    }
}

pub(super) fn format_first_play_time(first: &FirstPlay, include_year: bool) -> String {
    format!(
        "{}, {}",
        short_date(first.local_date, include_year),
        format_local_clock(first.local_hour, first.local_minute, first.local_estimated),
    )
}

/// Build the first-song line as ready-to-place runs, inserting "about" before the time when
/// `local_estimated`. Neither Windows nor the phone needs to add colons, commas, or " by ".
pub fn first_song_parts(period: usize, first: &FirstPlay) -> FirstSongLine {
    let lead_words = match period {
        0 => "First song today".to_owned(),
        1 => "First song this week".to_owned(),
        2 => "First song this month".to_owned(),
        super::stats::ALL => "First song recorded".to_owned(),
        4 => "First song in the last 3 months".to_owned(),
        5 => "First song in the last 6 months".to_owned(),
        6 => "First song in the last 12 months".to_owned(),
        1000..=9999 => format!("First song in {period}"),
        _ => "First song in this period".to_owned(),
    };
    let (title, artist_raw) = match (first.title.is_empty(), first.artist.is_empty()) {
        (false, false) => (first.title.clone(), first.artist.clone()),
        (false, true) => (first.title.clone(), String::new()),
        (true, false) => (first.artist.clone(), String::new()),
        (true, true) => ("Unknown song".to_owned(), String::new()),
    };
    let time_words = if period == 0 {
        format_local_clock(first.local_hour, first.local_minute, first.local_estimated)
    } else {
        format_first_play_time(first, matches!(period, super::stats::ALL | 4 | 5 | 6))
    };
    let lead = format!("{lead_words}: ");
    let artist = if artist_raw.is_empty() { String::new() } else { format!(" by {artist_raw}") };
    let time = format!(", {time_words}");
    let text = format!("{lead}{title}{artist}{time}");
    FirstSongLine { lead, title, artist, time, text }
}

/// Candidate artist in the local library passed by an app for id-first / unique-name matching.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArtistCandidate<'a> {
    pub id: &'a str,
    pub name: &'a str,
}

/// Candidate album in the local library passed by an app for id-first / unique-name matching.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AlbumCandidate<'a> {
    pub id: &'a str,
    pub title: &'a str,
    pub artist: &'a str,
}

/// Candidate live playlist passed by an app for id lookup and live-name resolution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlaylistCandidate<'a> {
    pub id: &'a str,
    pub name: &'a str,
}

/// Library and playlist candidates supplied by an app to resolve ids and live playlist names.
#[derive(Debug, Clone, Copy, Default)]
pub struct LibraryCandidates<'a> {
    pub artists: &'a [ArtistCandidate<'a>],
    pub albums: &'a [AlbumCandidate<'a>],
    pub playlists: &'a [PlaylistCandidate<'a>],
}

/// Core's exact, unique library matching rule: match by recorded `id` first when non-empty;
/// otherwise match only if exactly one candidate satisfies `matches_name`.
pub fn match_library_by_id_or_unique<'a, T>(
    recorded_id: &str,
    candidates: &'a [T],
    id_of: impl Fn(&T) -> &str,
    matches_name: impl Fn(&T) -> bool,
) -> Option<&'a T> {
    if !recorded_id.is_empty() {
        if let Some(found) = candidates.iter().find(|c| id_of(c) == recorded_id) {
            return Some(found);
        }
    }
    let mut matching = candidates.iter().filter(|c| matches_name(c));
    let first = matching.next()?;
    matching.next().is_none().then_some(first)
}

/// Kind of one ordered section in [`StatsView`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StatsSectionKind {
    Artists,
    Songs,
    Albums,
    Playlists,
    Genres,
}

/// One row in a [`StatsSection`] carrying final display words and resolved open id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StatsRow {
    pub key: String,
    pub open_id: Option<String>,
    pub title: String,
    pub subtitle: String,
    pub count_label: String,
    pub artist: String,
    pub album: String,
}

/// One ordered section in [`StatsView`] with its final heading and rows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StatsSection {
    pub kind: StatsSectionKind,
    pub title: String,
    pub rows: Vec<StatsRow>,
}

/// Final, decision-free view of "Your stats" for one period, shared by Windows and the phone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StatsView {
    pub first_ms: Option<u64>,
    pub starts: u64,
    pub empty: String,
    pub figures: Vec<(String, String)>,
    pub first_song: Option<FirstSongLine>,
    pub about: String,
    pub notice: String,
    pub sections: Vec<StatsSection>,
    pub habits: Vec<super::habits::HabitChart>,
    pub habits_note: String,
}

fn album_subtitle(count: u64, artist: &str) -> String {
    let starts = super::stats::starts(count);
    if artist.is_empty() { starts } else { format!("{starts} • {artist}") }
}

pub(super) fn resolve_playlist_display(
    key: &str,
    copied_name: &str,
    playlists: &[PlaylistCandidate<'_>],
) -> (String, Option<String>, bool) {
    let live = playlists.iter().find(|p| p.id == key);
    let live_name = live.map(|p| p.name).filter(|name| !name.trim().is_empty());
    let (name, unavailable) = match live_name {
        Some(name) => (name.to_owned(), false),
        None if !copied_name.trim().is_empty() => (copied_name.to_owned(), false),
        None => (super::stats::UNNAMED_PLAYLIST.to_owned(), true),
    };
    (name, live.map(|p| p.id.to_owned()), unavailable)
}

pub(super) fn song_subtitle(artist: &str, album: &str) -> String {
    match (artist.is_empty(), album.is_empty()) {
        (false, false) => format!("{artist} • {album}"),
        (false, true) => artist.to_owned(),
        (true, false) => album.to_owned(),
        (true, true) => String::new(),
    }
}

fn build_sections<'a>(
    artists_in: impl Iterator<Item = (&'a str, &'a str, u64)>,
    songs_in: impl Iterator<Item = (&'a str, &'a str, &'a str, &'a str, u64)>,
    albums_in: impl Iterator<Item = (&'a str, &'a str, &'a str, u64)>,
    playlists_in: impl Iterator<Item = (&'a str, &'a str, u64)>,
    genres_in: impl Iterator<Item = (&'a str, u64)>,
    candidates: &LibraryCandidates<'_>,
) -> Vec<StatsSection> {
    let artists: Vec<StatsRow> = artists_in
        .map(|(key, name, count)| {
            let matched = match_library_by_id_or_unique(
                key,
                candidates.artists,
                |c| c.id,
                |c| c.name == name,
            );
            let count_label = super::stats::starts(count);
            StatsRow {
                key: key.to_owned(),
                open_id: matched.map(|c| c.id.to_owned()),
                title: name.to_owned(),
                subtitle: count_label.clone(),
                count_label,
                artist: String::new(),
                album: String::new(),
            }
        })
        .collect();
    let songs: Vec<StatsRow> = songs_in
        .map(|(key, title, artist, album, count)| StatsRow {
            key: key.to_owned(),
            open_id: (!key.is_empty()).then(|| key.to_owned()),
            title: title.to_owned(),
            subtitle: song_subtitle(artist, album),
            count_label: super::stats::starts(count),
            artist: artist.to_owned(),
            album: album.to_owned(),
        })
        .collect();
    let albums: Vec<StatsRow> = albums_in
        .map(|(key, name, detail, count)| {
            let matched = match_library_by_id_or_unique(
                key,
                candidates.albums,
                |c| c.id,
                |c| c.title == name && c.artist == detail,
            );
            StatsRow {
                key: key.to_owned(),
                open_id: matched.map(|c| c.id.to_owned()),
                title: name.to_owned(),
                subtitle: album_subtitle(count, detail),
                count_label: super::stats::starts(count),
                artist: detail.to_owned(),
                album: String::new(),
            }
        })
        .collect();
    let playlists: Vec<StatsRow> = playlists_in
        .map(|(key, copied_name, count)| {
            let (title, open_id, _) =
                resolve_playlist_display(key, copied_name, candidates.playlists);
            let count_label = super::stats::starts(count);
            StatsRow {
                key: key.to_owned(),
                open_id,
                title,
                subtitle: count_label.clone(),
                count_label,
                artist: String::new(),
                album: String::new(),
            }
        })
        .collect();
    let genres: Vec<StatsRow> = genres_in
        .map(|(name, count)| {
            let count_label = super::stats::starts(count);
            StatsRow {
                key: String::new(),
                open_id: Some(name.to_owned()),
                title: name.to_owned(),
                subtitle: count_label.clone(),
                count_label,
                artist: String::new(),
                album: String::new(),
            }
        })
        .collect();

    [
        (StatsSectionKind::Artists, super::stats::TOP_ARTISTS_TITLE, artists),
        (StatsSectionKind::Songs, super::stats::TOP_SONGS_TITLE, songs),
        (StatsSectionKind::Albums, super::stats::TOP_ALBUMS_TITLE, albums),
        (StatsSectionKind::Playlists, super::stats::TOP_PLAYLISTS_TITLE, playlists),
        (StatsSectionKind::Genres, super::stats::TOP_GENRES_TITLE, genres),
    ]
    .into_iter()
    .filter(|(_, _, rows)| !rows.is_empty())
    .map(|(kind, title, rows)| StatsSection { kind, title: title.to_owned(), rows })
    .collect()
}

/// Project [`StatsData`] and app-supplied [`LibraryCandidates`] into final display values.
pub fn project_stats(
    period: usize, data: &StatsData, candidates: &LibraryCandidates<'_>, calendar: Option<super::habits::Calendar<'_>>,
) -> StatsView {
    let (habits, habits_note) = super::habits::project(period, data, calendar);
    match data {
        StatsData::Overview(ov) => {
            if ov.starts == 0 {
                return StatsView {
                    first_ms: ov.first_ms,
                    starts: 0,
                    empty: super::stats::empty(period).to_owned(),
                    figures: Vec::new(),
                    first_song: None,
                    about: String::new(),
                    notice: String::new(),
                    sections: Vec::new(),
                    habits,
                    habits_note,
                };
            }
            let sections = build_sections(
                ov.artists.iter().map(|r| (r.key.as_str(), r.name.as_str(), r.starts)),
                ov.songs.iter().map(|r| (r.key.as_str(), r.name.as_str(), r.detail.as_str(), r.album.as_str(), r.starts)),
                ov.albums.iter().map(|r| (r.key.as_str(), r.name.as_str(), r.detail.as_str(), r.starts)),
                ov.playlists.iter().map(|r| (r.key.as_str(), r.name.as_str(), r.starts)),
                ov.genres.iter().map(|r| (r.name.as_str(), r.starts)),
                candidates,
            );
            StatsView {
                first_ms: ov.first_ms,
                starts: ov.starts,
                empty: String::new(),
                figures: ov.figures(),
                first_song: None,
                about: super::stats::ABOUT.to_owned(),
                notice: if ov.partial { super::stats::partial() } else { String::new() },
                sections,
                habits,
                habits_note,
            }
        }
        StatsData::Lookback { answer, first_heard } => {
            if answer.starts == 0 {
                return StatsView {
                    first_ms: answer.first_ms,
                    starts: 0,
                    empty: super::stats::empty(period).to_owned(),
                    figures: Vec::new(),
                    first_song: None,
                    about: String::new(),
                    notice: String::new(),
                    sections: Vec::new(),
                    habits,
                    habits_note,
                };
            }
            let sections = build_sections(
                answer.artists.iter().map(|r| (r.key.as_str(), r.name.as_str(), r.plays)),
                answer.songs.iter().map(|r| (r.key.as_str(), r.name.as_str(), r.detail.as_str(), r.album.as_str(), r.plays)),
                answer.albums.iter().map(|r| (r.key.as_str(), r.name.as_str(), r.detail.as_str(), r.plays)),
                answer.playlists.iter().map(|r| (r.key.as_str(), r.name.as_str(), r.plays)),
                answer.genres.iter().map(|r| (r.name.as_str(), r.plays)),
                candidates,
            );
            StatsView {
                first_ms: answer.first_ms,
                starts: answer.starts,
                empty: String::new(),
                figures: answer.figures(),
                first_song: first_heard.as_ref().map(|first| first_song_parts(period, first)),
                about: super::stats::ABOUT_WITH_FIRST_SONG.to_owned(),
                notice: String::new(),
                sections,
                habits,
                habits_note,
            }
        }
    }
}

/// Plain-English line naming the first song heard for 30+ seconds in the period, in Windows' voice.
pub fn first_song_line(period: usize, first: &FirstPlay) -> String {
    first_song_parts(period, first).text
}

/// One coherent source of listening figures handed to the "Your stats" page.
/// Never mixes counts from `overview` and `lookback` on the same page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StatsData {
    /// Legacy server without `stats_lookback`, or look-back unavailable/failed:
    /// exact 4-figure overview page as before.
    Overview(super::stats::Overview),
    /// Server offering `stats_lookback`: 6-figure look-back (`all_starts`) plus
    /// optional `heard_30s` first-song play (omitted cleanly if none or unavailable).
    Lookback {
        answer: Box<Lookback>,
        first_heard: Option<FirstPlay>,
    },
}

impl StatsData {
    pub fn first_ms(&self) -> Option<u64> {
        match self {
            Self::Overview(overview) => overview.first_ms,
            Self::Lookback { answer, .. } => answer.first_ms,
        }
    }

    /// Combine a newly arrived `incoming` payload with the page's `previous` payload for the
    /// same period key. When `preserve_first_heard` is true (intermediate 6-figure paint while
    /// `heard_30s` is still in flight, or after `heard_30s` failed), an already-shown
    /// `first_heard` line is preserved on non-empty look-back answers instead of being wiped.
    pub fn merge_refresh(previous: Option<&Self>, incoming: Self, preserve_first_heard: bool) -> Self {
        if !preserve_first_heard {
            return incoming;
        }
        match (previous, incoming) {
            (
                Some(Self::Lookback { first_heard: Some(prior), .. }),
                Self::Lookback { answer, first_heard: None },
            ) if answer.starts > 0 => Self::Lookback { answer, first_heard: Some(prior.clone()) },
            (_, incoming) => incoming,
        }
    }
}

/// What HTTP call to make next when refreshing "Your stats" for one period.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FetchStep {
    AskOverview,
    AskLookback(Query),
    WaitThenAskLookback { wait_ms: u64, query: Query },
}

/// Outcome of executing one [`FetchStep`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchReply {
    Overview(super::stats::Overview),
    Lookback(Box<Lookback>),
    Busy { retry_after_ms: u64 },
    Unreachable,
    Unavailable,
}

/// Next action or final result from [`FetchMachine::advance`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchDecision {
    Next(FetchStep),
    PublishAndNext { data: StatsData, next: FetchStep },
    Done {
        result: Result<StatsData, &'static str>,
        /// True when `heard_30s` failed (not a true empty answer): keep the 6 figures and any
        /// already-shown first-song line, and retry on the next visible tick.
        first_heard_failed: bool,
    },
}

const BUSY_RETRY_MIN_MS: u64 = 250;
const BUSY_RETRY_MAX_MS: u64 = 2_000;
const BUSY_RETRY_DEFAULT_MS: u64 = 500;

/// Deduplicates look-back diagnostic log lines to at most one per `(rule, reason)` per run,
/// and trims an over-limit log file by dropping the OLDEST lines so the newest failures survive.
#[derive(Debug, Default)]
pub struct LookbackLogGate {
    seen: std::collections::HashSet<String>,
}

impl LookbackLogGate {
    pub fn should_log(&mut self, rule: CountRule, reason: &str) -> bool {
        let kind = match rule {
            CountRule::AllStarts => "all_starts",
            CountRule::Heard30s => "heard_30s",
        };
        self.seen.insert(format!("{kind}:{reason}"))
    }
}

/// Append `new_line` to `existing`, dropping the oldest complete lines if total bytes exceed `max_bytes`.
pub fn trim_log_to_newest(existing: &str, new_line: &str, max_bytes: usize) -> String {
    let mut combined = String::with_capacity(existing.len() + new_line.len());
    combined.push_str(existing);
    combined.push_str(new_line);
    if combined.len() <= max_bytes {
        return combined;
    }
    let excess = combined.len() - max_bytes;
    let cut = combined[excess..]
        .find('\n')
        .map_or(combined.len() - new_line.len().min(max_bytes), |offset| excess + offset + 1);
    let kept = &combined[cut..];
    if kept.len() <= max_bytes {
        kept.to_owned()
    } else {
        new_line.chars().take(max_bytes).collect()
    }
}

/// Classify an `/events/overview` raw transport + wire reply `(status, body)` into a [`FetchReply`].
pub fn classify_overview_reply(
    reply: Result<(u16, &[u8]), crate::nexus::transport::TransportError>,
    accepts: impl Fn(&account::Receipt) -> bool,
) -> FetchReply {
    match reply {
        Err(_) => FetchReply::Unreachable,
        Ok((status, body)) => match super::stats::read_reply(status, body) {
            Ok(Reply::Done { result, receipt }) if accepts(&receipt) => FetchReply::Overview(result),
            _ => FetchReply::Unavailable,
        },
    }
}

/// Classify an `/events/lookback` raw transport + wire reply `(status, body)` into a
/// [`FetchReply`] and optional non-secret failure reason for diagnostic logging.
pub fn classify_lookback_reply(
    reply: Result<(u16, &[u8]), crate::nexus::transport::TransportError>,
    accepts: impl Fn(&account::Receipt) -> bool,
) -> (FetchReply, Option<String>) {
    match reply {
        Err(error) => (FetchReply::Unreachable, Some(format!("transport {error:?}"))),
        Ok((status, body)) => match read_reply(status, body) {
            Err(_) => (FetchReply::Unavailable, Some(format!("unreadable reply (status {status})"))),
            Ok(Reply::Done { result, receipt }) if accepts(&receipt) => {
                (FetchReply::Lookback(Box::new(result)), None)
            }
            Ok(Reply::Done { .. }) => (FetchReply::Unavailable, Some("receipt scope mismatch".to_owned())),
            Ok(Reply::Refused(account::Refusal::Busy { retry_after_seconds })) => {
                let retry_after_ms = retry_after_seconds
                    .map_or(BUSY_RETRY_DEFAULT_MS, |wait| wait.seconds().saturating_mul(1_000));
                (FetchReply::Busy { retry_after_ms }, Some(format!("busy (status {status})")))
            }
            Ok(Reply::RefusedWithReceipt(refused))
                if matches!(refused.reason(), account::Refusal::Busy { .. }) =>
            {
                let retry_after_ms = match refused.reason() {
                    account::Refusal::Busy { retry_after_seconds } => retry_after_seconds
                        .map_or(BUSY_RETRY_DEFAULT_MS, |wait| wait.seconds().saturating_mul(1_000)),
                    _ => BUSY_RETRY_DEFAULT_MS,
                };
                (FetchReply::Busy { retry_after_ms }, Some(format!("busy (status {status})")))
            }
            Ok(_) => (FetchReply::Unavailable, Some(format!("refused (status {status})"))),
        },
    }
}

/// Pure core coordinator for one "Your stats" page read slot: supersedes older chip reads and
/// retries on the next 20-second tick after a look-back fallback even if `stamp.change` did not move.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct StatsReadTracker {
    active_id: u64,
    attempted_change: Option<u64>,
    fell_back_from_lookback: bool,
}

impl StatsReadTracker {
    pub fn begin(&mut self) -> u64 {
        self.active_id = self.active_id.wrapping_add(1);
        self.active_id
    }

    pub fn cancel(&mut self) {
        self.active_id = self.active_id.wrapping_add(1);
    }

    pub fn is_current(&self, id: u64) -> bool {
        self.active_id == id
    }

    pub fn should_fetch(&mut self, observed_change: u64) -> bool {
        if self.fell_back_from_lookback {
            self.attempted_change = Some(observed_change);
            return true;
        }
        if self.attempted_change.is_some_and(|prior| !super::stats::overview_changed(prior, observed_change)) {
            return false;
        }
        self.attempted_change = Some(observed_change);
        true
    }

    pub fn note_finished(
        &mut self,
        lookback_expected: bool,
        result: &Result<StatsData, &'static str>,
        first_heard_failed: bool,
    ) {
        self.fell_back_from_lookback = lookback_expected
            && (first_heard_failed || !matches!(result, Ok(StatsData::Lookback { .. })));
    }

    pub fn reset_for_new_key(&mut self) {
        self.active_id = self.active_id.wrapping_add(1);
        self.attempted_change = None;
        self.fell_back_from_lookback = false;
    }
}

/// Pure decision machine for one "Your stats" refresh pass (no I/O, no threads).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchMachine {
    base_query: Option<Query>,
    state: FetchState,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum FetchState {
    WaitingOverview,
    WaitingAllStarts { retried_busy: bool },
    WaitingFirstHeard { answer: Box<Lookback>, retried_busy: bool },
}

impl FetchMachine {
    pub fn start(lookback_query: Option<Query>) -> (Self, FetchStep) {
        if let Some(base) = lookback_query {
            let query = Query { rule: CountRule::AllStarts, ..base };
            (
                Self { base_query: Some(query), state: FetchState::WaitingAllStarts { retried_busy: false } },
                FetchStep::AskLookback(query),
            )
        } else {
            (Self { base_query: None, state: FetchState::WaitingOverview }, FetchStep::AskOverview)
        }
    }

    pub fn advance(&mut self, reply: FetchReply) -> FetchDecision {
        let current = std::mem::replace(&mut self.state, FetchState::WaitingOverview);
        match current {
            FetchState::WaitingOverview => match reply {
                FetchReply::Overview(overview) => FetchDecision::Done {
                    result: Ok(StatsData::Overview(overview)),
                    first_heard_failed: false,
                },
                FetchReply::Unreachable => FetchDecision::Done {
                    result: Err(super::stats::UNREACHABLE),
                    first_heard_failed: false,
                },
                FetchReply::Unavailable | FetchReply::Busy { .. } | FetchReply::Lookback(_) => {
                    FetchDecision::Done {
                        result: Err(super::stats::UNAVAILABLE),
                        first_heard_failed: false,
                    }
                }
            },
            FetchState::WaitingAllStarts { retried_busy } => match reply {
                FetchReply::Lookback(answer) => {
                    if answer.starts == 0 {
                        FetchDecision::Done {
                            result: Ok(StatsData::Lookback { answer, first_heard: None }),
                            first_heard_failed: false,
                        }
                    } else {
                        let base = self.base_query.expect("lookback query present");
                        let next_query = Query { rule: CountRule::Heard30s, ..base };
                        let publish = StatsData::Lookback { answer: answer.clone(), first_heard: None };
                        self.state = FetchState::WaitingFirstHeard { answer, retried_busy: false };
                        FetchDecision::PublishAndNext {
                            data: publish,
                            next: FetchStep::AskLookback(next_query),
                        }
                    }
                }
                FetchReply::Busy { retry_after_ms } if !retried_busy => {
                    let query = Query { rule: CountRule::AllStarts, ..self.base_query.expect("lookback query present") };
                    self.state = FetchState::WaitingAllStarts { retried_busy: true };
                    FetchDecision::Next(FetchStep::WaitThenAskLookback {
                        wait_ms: retry_after_ms.clamp(BUSY_RETRY_MIN_MS, BUSY_RETRY_MAX_MS),
                        query,
                    })
                }
                FetchReply::Unavailable | FetchReply::Unreachable | FetchReply::Busy { .. } | FetchReply::Overview(_) => {
                    self.state = FetchState::WaitingOverview;
                    FetchDecision::Next(FetchStep::AskOverview)
                }
            },
            FetchState::WaitingFirstHeard { answer, retried_busy } => match reply {
                FetchReply::Lookback(heard) => FetchDecision::Done {
                    result: Ok(StatsData::Lookback {
                        answer,
                        first_heard: heard.first_play,
                    }),
                    first_heard_failed: false,
                },
                FetchReply::Busy { retry_after_ms } if !retried_busy => {
                    let query = Query { rule: CountRule::Heard30s, ..self.base_query.expect("lookback query present") };
                    self.state = FetchState::WaitingFirstHeard { answer, retried_busy: true };
                    FetchDecision::Next(FetchStep::WaitThenAskLookback {
                        wait_ms: retry_after_ms.clamp(BUSY_RETRY_MIN_MS, BUSY_RETRY_MAX_MS),
                        query,
                    })
                }
                FetchReply::Unavailable | FetchReply::Unreachable | FetchReply::Busy { .. } | FetchReply::Overview(_) => {
                    FetchDecision::Done {
                        result: Ok(StatsData::Lookback { answer, first_heard: None }),
                        first_heard_failed: true,
                    }
                }
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nexus::account::DeviceId;
    use crate::nexus::events::plays::{PlayReader, RowOutcome, StoredRow, read as read_plays};
    use crate::nexus::events::recap::{self, Credit, LocalTime, StartFacts};
    use crate::nexus::events::{
        Began, EventId, Kind, PlayedFrom, Record, Sound, Stopped, end_open_start,
    };
    use crate::nexus::proto::SPEAKS;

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

    fn recap_start(id: u8, at_ms: u64, seq: u64, kind: Kind, facts: StartFacts) -> String {
        let placed = Record::new(eid(id), at_ms, kind).unwrap().place(seq).unwrap();
        recap::Row::start(&placed, facts).unwrap().original().to_owned()
    }

    fn recap_stop(
        id: u8,
        start: u8,
        at_ms: u64,
        seq: u64,
        heard_ms: Option<u32>,
        why: Stopped,
    ) -> String {
        let placed = Record::new(
            eid(id),
            at_ms,
            Kind::Stop {
                start: eid(start),
                position_ms: heard_ms,
                duration_ms: heard_ms.map(|h| h.max(180_000)),
                heard_ms,
                why,
            },
        )
        .unwrap()
        .place(seq)
        .unwrap();
        recap::Row::read(&placed.line().unwrap())
            .unwrap()
            .original()
            .to_owned()
    }

    fn song_start(song_id: &str, title: &str, artist: &str, album: &str, from: PlayedFrom) -> Kind {
        Kind::Start {
            song_id: song_id.into(),
            title: title.into(),
            artist: artist.into(),
            album: album.into(),
            genres: vec!["Folk".into()],
            from,
            began: Began::PressedHere,
            sound: Sound::Streamed,
            position_ms: 0,
        }
    }

    fn query_all(rule: CountRule, offset: i16) -> Query {
        Query {
            from_date: None,
            through_date: None,
            rule,
            fallback_offset_min: offset,
        }
    }

    #[test]
    fn request_wire_round_trip_and_invalid_queries_refused() {
        let head = RequestHead { speaks: SPEAKS, restore: 2 };
        let q = Query {
            from_date: LocalDate::from_ymd(2026, 12, 1),
            through_date: LocalDate::from_ymd(2026, 12, 31),
            rule: CountRule::Heard30s,
            fallback_offset_min: 600,
        };
        let encoded = write_request(head, q).unwrap();
        let decoded: Request = account::read(encoded.bytes()).unwrap();
        assert_eq!(decoded.query, q);

        let bad_dates = Request {
            head: RequestHead { speaks: SPEAKS, restore: 2 },
            query: Query {
                from_date: LocalDate::from_ymd(2026, 12, 31),
                through_date: LocalDate::from_ymd(2026, 12, 1),
                rule: CountRule::AllStarts,
                fallback_offset_min: 0,
            },
        };
        assert!(account::encode(&bad_dates).is_err());

        let bad_offset = Request {
            head: RequestHead { speaks: SPEAKS, restore: 2 },
            query: Query {
                from_date: None,
                through_date: None,
                rule: CountRule::AllStarts,
                fallback_offset_min: 900,
            },
        };
        assert!(account::encode(&bad_offset).is_err());
    }

    #[test]
    fn heard_30s_rule_excludes_short_and_unknown_heard_and_reports_unknown_count() {
        let t0 = 1_796_868_000_000;
        let mut facts = StartFacts::default();
        facts.local = LocalTime { offset_min: Some(600), zone: Some("Australia/Brisbane".into()) };

        let s1 = recap_start(1, t0, 1, song_start("s-1", "Long Song", "Pine", "A", PlayedFrom::Queue), facts.clone());
        let e1 = recap_stop(2, 1, t0 + 30_000, 2, Some(30_000), Stopped::Next);
        let s2 = recap_start(3, t0 + 60_000, 3, song_start("s-2", "Short Skip", "Pine", "A", PlayedFrom::Queue), facts.clone());
        let e2 = recap_stop(4, 3, t0 + 89_999, 4, Some(29_999), Stopped::Next);
        let s3 = compact_line(5, t0 + 120_000, 5, song_start("s-3", "Killed Song", "Pine", "A", PlayedFrom::Queue));
        let e3 = String::from_utf8(
            end_open_start(eid(5), None, eid(6), t0 + 150_000)
                .unwrap()
                .place(6)
                .unwrap()
                .line()
                .unwrap(),
        )
        .unwrap();

        let plays = read_plays([
            StoredRow::recap(dev(1), &s1, None),
            StoredRow::recap(dev(1), &e1, None),
            StoredRow::recap(dev(1), &s2, None),
            StoredRow::recap(dev(1), &e2, None),
            StoredRow::compact(dev(1), &s3),
            StoredRow::compact(dev(1), &e3),
        ]);

        let recap = tally(&plays, query_all(CountRule::Heard30s, 600), Some(t0), 0, None);
        assert_eq!(recap.starts, 3);
        assert_eq!(recap.plays, 1);
        assert_eq!(recap.heard_ms, 30_000);
        assert_eq!(recap.unknown_heard, 1);
        assert_eq!(recap.songs.len(), 1);
        assert_eq!(recap.songs[0].key, "s-1");

        let stats = tally(&plays, query_all(CountRule::AllStarts, 600), Some(t0), 0, None);
        assert_eq!(stats.starts, 3);
        assert_eq!(stats.plays, 3);
        assert_eq!(stats.heard_ms, 59_999);
        assert_eq!(stats.unknown_heard, 1);
    }

    #[test]
    fn counts_by_artist_credits_album_id_playlist_name_and_recording_mbid() {
        let t0 = 1_796_868_000_000;
        let mbid = "11111111-2222-3333-4444-555555555555";
        let mut f1 = StartFacts::default();
        f1.local = LocalTime { offset_min: Some(600), zone: Some("Australia/Brisbane".into()) };
        f1.artists = vec![
            Credit { id: Some("art-a".into()), name: "Artist A".into(), mbid: None },
            Credit { id: Some("art-b".into()), name: "Artist B".into(), mbid: None },
        ];
        f1.album_artists = vec![Credit { id: Some("art-va".into()), name: "Various".into(), mbid: None }];
        f1.album_id = Some("alb-comp".into());
        f1.recording_mbid = Some(mbid.into());
        f1.source_name = Some("Road Trip".into());

        let mut f2 = StartFacts::default();
        f2.local = LocalTime { offset_min: Some(600), zone: Some("Australia/Brisbane".into()) };
        f2.artists = vec![Credit { id: Some("art-a".into()), name: "Artist A".into(), mbid: None }];
        f2.album_artists = vec![Credit { id: Some("art-va".into()), name: "Various".into(), mbid: None }];
        f2.album_id = Some("alb-comp".into());
        f2.recording_mbid = Some(mbid.into());
        f2.source_name = Some("Road Trip Renamed".into());

        let s1 = recap_start(
            1,
            t0,
            1,
            song_start("s-old", "Morning", "Artist A feat. Artist B", "Comp", PlayedFrom::Playlist { id: "pl-1".into() }),
            f1,
        );
        let e1 = recap_stop(2, 1, t0 + 180_000, 2, Some(180_000), Stopped::Finished);
        let s2 = recap_start(
            3,
            t0 + 200_000,
            3,
            song_start("s-new", "Morning (Remaster)", "Artist A", "Comp", PlayedFrom::Playlist { id: "pl-1".into() }),
            f2,
        );
        let e2 = recap_stop(4, 3, t0 + 380_000, 4, Some(180_000), Stopped::Finished);

        let plays = read_plays([
            StoredRow::recap(dev(1), &s1, None),
            StoredRow::recap(dev(1), &e1, None),
            StoredRow::recap(dev(1), &s2, None),
            StoredRow::recap(dev(1), &e2, None),
        ]);

        let res = tally(&plays, query_all(CountRule::AllStarts, 600), Some(t0), 0, None);
        assert_eq!(res.unique_artists, 2);
        assert_eq!(res.artists[0].key, "art-a");
        assert_eq!(res.artists[0].plays, 2);
        assert_eq!(res.artists[1].key, "art-b");
        assert_eq!(res.artists[1].plays, 1);
        assert_eq!(res.unique_albums, 1);
        assert_eq!(res.albums[0].key, "alb-comp");
        assert_eq!(res.albums[0].detail, "Various");
        assert_eq!(res.albums[0].plays, 2);
        assert_eq!(res.unique_playlists, 1);
        assert_eq!(res.playlists[0].key, "pl-1");
        assert_eq!(res.playlists[0].name, "Road Trip Renamed");
    }

    // Failing-first test (Point 3): measured plays under 30 s are reported in short_heard.
    #[test]
    fn heard_30s_reports_short_heard_count_and_partitions_all_starts() {
        let t0 = 1_796_868_000_000;
        let mut f = StartFacts::default();
        f.local = LocalTime { offset_min: Some(600), zone: Some("Australia/Brisbane".into()) };
        let s1 = recap_start(1, t0, 1, song_start("s-1", "Long", "Pine", "A", PlayedFrom::Queue), f.clone());
        let e1 = recap_stop(2, 1, t0 + 45_000, 2, Some(45_000), Stopped::Finished);
        let s2 = recap_start(3, t0 + 60_000, 3, song_start("s-2", "Short", "Pine", "A", PlayedFrom::Queue), f);
        let e2 = recap_stop(4, 3, t0 + 75_000, 4, Some(15_000), Stopped::Next);
        let s3 = compact_line(5, t0 + 120_000, 5, song_start("s-3", "Killed", "Pine", "A", PlayedFrom::Queue));
        let e3 = String::from_utf8(
            end_open_start(eid(5), None, eid(6), t0 + 140_000)
                .unwrap()
                .place(6)
                .unwrap()
                .line()
                .unwrap(),
        )
        .unwrap();
        let plays = read_plays([
            StoredRow::recap(dev(1), &s1, None), StoredRow::recap(dev(1), &e1, None),
            StoredRow::recap(dev(1), &s2, None), StoredRow::recap(dev(1), &e2, None),
            StoredRow::compact(dev(1), &s3), StoredRow::compact(dev(1), &e3),
        ]);
        let res = tally(&plays, query_all(CountRule::Heard30s, 600), Some(t0), 0, None);
        assert_eq!(res.short_heard, 1);
        assert_eq!(res.plays + res.short_heard + res.unknown_heard, res.starts);
        let bytes = serde_json::to_vec(&res).unwrap();
        let decoded: Lookback = wire::read_value(&bytes, REPLY_BYTES).unwrap();
        assert_eq!(decoded.short_heard, 1);
    }

    // Failing-first test (Point 2): AllStarts matches stats::Overview on starts, heard_ms, songs,
    // playlists, and genres on the exact same rows (even when two song_ids share a recording_mbid),
    // while differing deliberately only on artists (by credit) and albums (by album_id).
    #[test]
    fn all_starts_matches_stats_overview_on_shared_figures() {
        use crate::nexus::events::stats::Tally as OverviewTally;
        let t0 = 1_796_868_000_000;
        let mbid = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";

        let mut f1 = StartFacts::default();
        f1.local = LocalTime { offset_min: Some(600), zone: Some("Australia/Brisbane".into()) };
        f1.artists = vec![
            Credit { id: Some("art-1".into()), name: "Kestrel".into(), mbid: None },
            Credit { id: Some("art-2".into()), name: "Guest".into(), mbid: None },
        ];
        f1.album_id = Some("alb-shared".into());
        f1.recording_mbid = Some(mbid.into());
        f1.source_name = Some("Drive".into());

        let mut f2 = StartFacts::default();
        f2.local = LocalTime { offset_min: Some(600), zone: Some("Australia/Brisbane".into()) };
        f2.artists = vec![Credit { id: Some("art-1".into()), name: "Kestrel".into(), mbid: None }];
        f2.album_id = Some("alb-shared".into());
        f2.recording_mbid = Some(mbid.into());

        let k1 = song_start("song-a", "Harbour", "Kestrel feat. Guest", "Anthology", PlayedFrom::Playlist { id: "pl-1".into() });
        let k2 = song_start("song-b", "Harbour", "Kestrel", "Anthology", PlayedFrom::Playlist { id: "pl-1".into() });
        let k3 = song_start("song-c", "Anchor", "Solo", "Solo Album", PlayedFrom::Queue);

        let r1 = Record::new(eid(1), t0, k1.clone()).unwrap();
        let r2 = Record::new(eid(3), t0 + 100_000, k2.clone()).unwrap();
        let r3 = Record::new(eid(5), t0 + 200_000, k3.clone()).unwrap();

        // Feed newest-first to OverviewTally (as server/src/events/overview.rs does)
        let mut ov_tally = OverviewTally::default();
        ov_tally.observe(&r3, Some(15_000));
        ov_tally.observe(&r2, Some(90_000));
        ov_tally.observe(&r1, Some(180_000));
        let ov = ov_tally.finish(Some(t0));

        let s1 = recap_start(1, t0, 1, k1, f1);
        let e1 = recap_stop(2, 1, t0 + 180_000, 2, Some(180_000), Stopped::Finished);
        let s2 = recap_start(3, t0 + 100_000, 3, k2, f2);
        let e2 = recap_stop(4, 3, t0 + 190_000, 4, Some(90_000), Stopped::Finished);
        let s3 = compact_line(5, t0 + 200_000, 5, k3);
        let e3 = compact_line(
            6,
            t0 + 215_000,
            6,
            Kind::Stop {
                start: eid(5),
                position_ms: Some(15_000),
                duration_ms: Some(180_000),
                heard_ms: Some(15_000),
                why: Stopped::Next,
            },
        );
        let plays = read_plays([
            StoredRow::recap(dev(1), &s1, None), StoredRow::recap(dev(1), &e1, None),
            StoredRow::recap(dev(1), &s2, None), StoredRow::recap(dev(1), &e2, None),
            StoredRow::compact(dev(1), &s3), StoredRow::compact(dev(1), &e3),
        ]);
        let lb = tally(&plays, query_all(CountRule::AllStarts, 600), Some(t0), 0, None);

        // Shared figures MUST match Overview identically:
        assert_eq!(lb.starts, ov.starts);
        assert_eq!(lb.plays, ov.starts);
        assert_eq!(lb.heard_ms, ov.heard_ms);
        assert_eq!(lb.unique_songs, ov.unique_songs);
        let ov_songs: Vec<(&str, u64)> = ov.songs.iter().map(|r| (r.key.as_str(), r.starts)).collect();
        let lb_songs: Vec<(&str, u64)> = lb.songs.iter().map(|r| (r.key.as_str(), r.plays)).collect();
        assert_eq!(lb_songs, ov_songs);
        let ov_playlists: Vec<(&str, u64)> = ov.playlists.iter().map(|r| (r.key.as_str(), r.starts)).collect();
        let lb_playlists: Vec<(&str, u64)> = lb.playlists.iter().map(|r| (r.key.as_str(), r.plays)).collect();
        assert_eq!(lb_playlists, ov_playlists);
        let ov_genres: Vec<(&str, u64)> = ov.genres.iter().map(|r| (r.name.as_str(), r.starts)).collect();
        let lb_genres: Vec<(&str, u64)> = lb.genres.iter().map(|r| (r.name.as_str(), r.plays)).collect();
        assert_eq!(lb_genres, ov_genres);

        // Deliberate S5 differences:
        // - Overview split "Anthology" into 2 albums by track artist; Lookback groups by album_id (1 + Solo Album = 2 vs Overview's 3).
        assert_eq!(ov.albums.len(), 3);
        assert_eq!(lb.unique_albums, 2);
        // - Overview counted "Kestrel feat. Guest" as one artist; Lookback credits Kestrel (2), Guest (1), Solo (1).
        assert_eq!(lb.unique_artists, 3);
        assert_eq!(lb.artists[0].key, "art-1");
        assert_eq!(lb.artists[0].plays, 2);
    }

    // Failing-first test (S5 Ruling 1): December 2026 shape (1-6 Dec compact, 7+ Dec recap) folds
    // old-form artist/album into unique matching recap IDs while leaving multi-artist strings alone.
    #[test]
    fn old_form_artist_and_album_fold_into_unique_recap_ids_across_december_switch() {
        // 2026-12-03 10:00 +10:00 == 2026-12-03T00:00:00Z (pre-switch compact)
        let dec3 = 1_796_256_000_000;
        // 2026-12-10 12:00 +10:00 == 2026-12-10T02:00:00Z (post-switch recap)
        let dec10 = 1_796_868_000_000;

        // Pre-switch compact play 1: matches unique recap credit "Kestrel Trio" (different case & outer spaces)
        // and matches unique recap album ("Northern Crossing", "Kestrel Trio").
        let c1 = compact_line(
            1,
            dec3,
            1,
            song_start("s-1", "Dawn", "  kestrel trio  ", "Northern Crossing", PlayedFrom::Queue),
        );
        let c1_stop = compact_line(
            2,
            dec3 + 120_000,
            2,
            Kind::Stop {
                start: eid(1),
                position_ms: Some(120_000),
                duration_ms: Some(180_000),
                heard_ms: Some(120_000),
                why: Stopped::Finished,
            },
        );
        // Pre-switch compact play 2: multi-artist display string "Kestrel Trio & Guest Voice"
        // matches NO single credit -> must stay as its own entry and NOT fold.
        let c2 = compact_line(
            3,
            dec3 + 300_000,
            3,
            song_start("s-2", "Duet", "Kestrel Trio & Guest Voice", "Northern Crossing", PlayedFrom::Queue),
        );
        let c2_stop = compact_line(
            4,
            dec3 + 420_000,
            4,
            Kind::Stop {
                start: eid(3),
                position_ms: Some(120_000),
                duration_ms: Some(180_000),
                heard_ms: Some(120_000),
                why: Stopped::Finished,
            },
        );

        // Post-switch recap play on Dec 10 with credit id "art-kestrel" and album_id "alb-crossing"
        let mut f = StartFacts::default();
        f.local = LocalTime { offset_min: Some(600), zone: Some("Australia/Brisbane".into()) };
        f.artists = vec![Credit { id: Some("art-kestrel".into()), name: "Kestrel Trio".into(), mbid: None }];
        f.album_artists = vec![Credit { id: Some("art-kestrel".into()), name: "Kestrel Trio".into(), mbid: None }];
        f.album_id = Some("alb-crossing".into());
        let r1 = recap_start(
            5,
            dec10,
            5,
            song_start("s-3", "Dusk", "Kestrel Trio", "Northern Crossing", PlayedFrom::Queue),
            f,
        );
        let r1_stop = recap_stop(6, 5, dec10 + 180_000, 6, Some(180_000), Stopped::Finished);

        let plays = read_plays([
            StoredRow::compact(dev(1), &c1),
            StoredRow::compact(dev(1), &c1_stop),
            StoredRow::compact(dev(1), &c2),
            StoredRow::compact(dev(1), &c2_stop),
            StoredRow::recap(dev(1), &r1, None),
            StoredRow::recap(dev(1), &r1_stop, None),
        ]);

        let q = Query {
            from_date: LocalDate::from_ymd(2026, 12, 1),
            through_date: LocalDate::from_ymd(2026, 12, 31),
            rule: CountRule::AllStarts,
            fallback_offset_min: 600,
        };
        let res = tally(&plays, q, Some(dec3), 0, None);
        // Only 2 artists: "art-kestrel" (2 plays: c1 folded + r1) and "Kestrel Trio & Guest Voice" (1 play)
        assert_eq!(res.unique_artists, 2);
        assert_eq!(res.artists[0].key, "art-kestrel");
        assert_eq!(res.artists[0].name, "Kestrel Trio");
        assert_eq!(res.artists[0].plays, 2);
        assert_eq!(res.artists[0].heard_ms, 300_000);
        assert_eq!(res.artists[1].key, "");
        assert_eq!(res.artists[1].name, "Kestrel Trio & Guest Voice");
        assert_eq!(res.artists[1].plays, 1);

        // Only 2 albums: "alb-crossing" (2 plays: c1 folded + r1) and ("Northern Crossing", "Kestrel Trio & Guest Voice") (1 play)
        assert_eq!(res.unique_albums, 2);
        assert_eq!(res.albums[0].key, "alb-crossing");
        assert_eq!(res.albums[0].plays, 2);
        assert_eq!(res.albums[1].key, "");
        assert_eq!(res.albums[1].plays, 1);
    }

    // Failing-first test (S5 Ruling 1): ambiguous name (two distinct credit/album IDs sharing one
    // name) MUST NOT fold old-form plays, while a unique name in the same window DOES fold.
    #[test]
    fn ambiguous_artist_or_album_name_with_two_recap_ids_does_not_fold_old_form() {
        let t0 = 1_796_868_000_000;
        let mut base = StartFacts::default();
        base.local = LocalTime { offset_min: Some(600), zone: Some("Australia/Brisbane".into()) };

        // Two distinct recap artists both named "North", and two distinct albums both named "Echo" by "North"
        let mut f_n1 = base.clone();
        f_n1.artists = vec![Credit { id: Some("art-north-1".into()), name: "North".into(), mbid: None }];
        f_n1.album_artists = vec![Credit { id: Some("art-north-1".into()), name: "North".into(), mbid: None }];
        f_n1.album_id = Some("alb-echo-1".into());
        let r_n1 = recap_start(1, t0, 1, song_start("s-1", "One", "North", "Echo", PlayedFrom::Queue), f_n1);

        let mut f_n2 = base.clone();
        f_n2.artists = vec![Credit { id: Some("art-north-2".into()), name: "North".into(), mbid: None }];
        f_n2.album_artists = vec![Credit { id: Some("art-north-2".into()), name: "North".into(), mbid: None }];
        f_n2.album_id = Some("alb-echo-2".into());
        let r_n2 = recap_start(2, t0 + 10_000, 2, song_start("s-2", "Two", "North", "Echo", PlayedFrom::Queue), f_n2);

        // One unique artist "Harbour" and unique album "Coast"
        let mut f_h = base;
        f_h.artists = vec![Credit { id: Some("art-harbour".into()), name: "Harbour".into(), mbid: None }];
        f_h.album_artists = vec![Credit { id: Some("art-harbour".into()), name: "Harbour".into(), mbid: None }];
        f_h.album_id = Some("alb-coast".into());
        let r_h = recap_start(3, t0 + 20_000, 3, song_start("s-3", "Three", "Harbour", "Coast", PlayedFrom::Queue), f_h);

        // Old-form play of ambiguous "North" / "Echo" (must NOT fold)
        let c_amb = compact_line(4, t0 + 30_000, 4, song_start("s-4", "Four", "North", "Echo", PlayedFrom::Queue));
        // Old-form play of unique "Harbour" / "Coast" (MUST fold)
        let c_uniq = compact_line(5, t0 + 40_000, 5, song_start("s-5", "Five", "Harbour", "Coast", PlayedFrom::Queue));

        let plays = read_plays([
            StoredRow::recap(dev(1), &r_n1, None),
            StoredRow::recap(dev(1), &r_n2, None),
            StoredRow::recap(dev(1), &r_h, None),
            StoredRow::compact(dev(1), &c_amb),
            StoredRow::compact(dev(1), &c_uniq),
        ]);

        let res = tally(&plays, query_all(CountRule::AllStarts, 600), Some(t0), 0, None);
        // Artists: art-harbour (2), art-north-1 (1), art-north-2 (1), unkeyed "North" (1) => 4 unique
        assert_eq!(res.unique_artists, 4);
        assert_eq!(res.artists[0].key, "art-harbour");
        assert_eq!(res.artists[0].plays, 2);
        // Albums: alb-coast (2), alb-echo-1 (1), alb-echo-2 (1), unkeyed ("Echo","North") (1) => 4 unique
        assert_eq!(res.unique_albums, 4);
        assert_eq!(res.albums[0].key, "alb-coast");
        assert_eq!(res.albums[0].plays, 2);
    }

    const KESTREL: &str = "artist:mbid:11111111-2222-3333-4444-555555555555";
    const OTHER_KESTREL: &str = "artist:mbid:66666666-7777-4888-8999-aaaaaaaaaaaa";
    const KESTREL_BY_NAME: &str = "artist:name:artist:kestrel%20trio";

    /// One start for each line, a minute apart: the artists credited on it (none: an older play),
    /// and how long it was heard.
    fn starts_by(lines: &[(&[(&str, &str)], u32)]) -> Vec<Play> {
        let t0 = 1_796_868_000_000;
        let written: Vec<(String, String)> = lines
            .iter()
            .enumerate()
            .map(|(n, (credits, heard))| {
                let (n, at) = (n as u8, t0 + n as u64 * 60_000);
                let mut facts = StartFacts::default();
                facts.local = LocalTime { offset_min: Some(600), zone: Some("Australia/Brisbane".into()) };
                facts.artists = credits
                    .iter()
                    .map(|(id, name)| Credit { id: Some((*id).into()), name: (*name).into(), mbid: None })
                    .collect();
                let shown = credits.first().map_or("Kestrel Trio", |(_, name)| name);
                let song = song_start(&format!("s-{n}"), "Dusk", shown, "", PlayedFrom::Queue);
                (
                    recap_start(2 * n + 1, at, u64::from(2 * n + 1), song, facts),
                    recap_stop(2 * n + 2, 2 * n + 1, at + 50_000, u64::from(2 * n + 2), Some(*heard), Stopped::Next),
                )
            })
            .collect();
        read_plays(written.iter().flat_map(|(start, stop)| {
            [StoredRow::recap(dev(1), start, None), StoredRow::recap(dev(1), stop, None)]
        }))
    }

    fn artists_of(plays: &[Play], rule: CountRule) -> Vec<(String, String, u64)> {
        let counted = tally(plays, query_all(rule, 600), None, 0, None);
        assert_eq!(counted.unique_artists, counted.artists.len() as u64);
        counted.artists.into_iter().map(|row| (row.key, row.name, row.plays)).collect()
    }

    // Aurral names an artist by the name alone where it does not know the MusicBrainz id: a
    // flow's song, or a song without tags.
    #[test]
    fn an_artist_known_only_by_name_is_the_one_musicbrainz_artist_of_that_name() {
        let own: &[(&str, &str)] = &[(KESTREL, "Kestrel Trio")];
        let by_name: &[(&str, &str)] = &[(KESTREL_BY_NAME, " kestrel trio")];
        let one = |plays| vec![(KESTREL.to_owned(), "Kestrel Trio".to_owned(), plays)];
        for lines in [
            [(by_name, 45_000), (own, 45_000), (own, 45_000)],
            [(own, 45_000), (by_name, 45_000), (own, 45_000)],
            [(own, 45_000), (own, 45_000), (by_name, 45_000)],
        ] {
            let plays = starts_by(&lines);
            for rule in [CountRule::AllStarts, CountRule::Heard30s] {
                let counted = artists_of(&plays, rule);
                assert_eq!(counted.len(), 1, "one artist stands once");
                assert_eq!((counted[0].0.as_str(), counted[0].2), (KESTREL, 3));
            }
        }
        // An older play that has only the name is theirs as well.
        assert_eq!(artists_of(&starts_by(&[(&[], 45_000), (own, 45_000), (by_name, 45_000), (own, 45_000)]), CountRule::AllStarts), one(4));
        // Both on one play: one play of one artist.
        let both: &[(&str, &str)] = &[(KESTREL_BY_NAME, "Kestrel Trio"), (KESTREL, "Kestrel Trio")];
        assert_eq!(artists_of(&starts_by(&[(both, 45_000)]), CountRule::AllStarts), one(1));
    }

    #[test]
    fn an_artist_known_only_by_name_stays_apart_where_nobody_can_tell_whose_it_is() {
        let own: &[(&str, &str)] = &[(KESTREL, "Kestrel Trio")];
        let other: &[(&str, &str)] = &[(OTHER_KESTREL, "Kestrel Trio")];
        let by_name: &[(&str, &str)] = &[(KESTREL_BY_NAME, "Kestrel Trio")];
        let row = |key: &str, plays| (key.to_owned(), "Kestrel Trio".to_owned(), plays);

        // Two artists of that name.
        let two = starts_by(&[(own, 45_000), (own, 45_000), (own, 45_000), (other, 45_000), (other, 45_000), (by_name, 45_000)]);
        assert_eq!(artists_of(&two, CountRule::AllStarts), [row(KESTREL, 3), row(OTHER_KESTREL, 2), row(KESTREL_BY_NAME, 1)]);
        // None of that name: as it is, and an older play with it.
        assert_eq!(artists_of(&starts_by(&[(by_name, 45_000), (&[], 45_000)]), CountRule::AllStarts), [row(KESTREL_BY_NAME, 2)]);
        // A play that does not count says nothing about the name.
        let short = starts_by(&[(own, 5_000), (by_name, 45_000)]);
        assert_eq!(artists_of(&short, CountRule::Heard30s), [row(KESTREL_BY_NAME, 1)]);
        assert_eq!(artists_of(&short, CountRule::AllStarts), [row(KESTREL, 2)]);
        // Another name is another artist.
        let guest: &[(&str, &str)] = &[("artist:name:artist:kestrel%20trio%20%26%20guest", "Kestrel Trio & Guest")];
        assert_eq!(artists_of(&starts_by(&[(own, 45_000), (guest, 45_000)]), CountRule::AllStarts).len(), 2);
    }

    // Aurral writes the words where a song of a flow or a playlist has no album it knows, and gives
    // no album id with them.
    #[test]
    fn the_words_unknown_album_without_an_album_id_are_no_album() {
        const NONE: &str = "Unknown Album";
        let t0 = 1_796_868_000_000;
        let start = |n: u8, artist: &str, album: &str, album_id: Option<&str>| {
            let mut facts = StartFacts::default();
            facts.local = LocalTime { offset_min: Some(600), zone: Some("Australia/Brisbane".into()) };
            facts.album_id = album_id.map(Into::into);
            let song = song_start(&format!("s-{n}"), "Dusk", artist, album, PlayedFrom::Queue);
            recap_start(n, t0 + u64::from(n) * 60_000, u64::from(n), song, facts)
        };
        let albums = |plays: &[Play]| {
            let counted = tally(plays, query_all(CountRule::AllStarts, 600), None, 0, None);
            assert_eq!(counted.unique_albums, counted.albums.len() as u64);
            let rows = counted.albums.iter().map(|row| (row.key.clone(), row.name.clone(), row.detail.clone(), row.plays)).collect::<Vec<_>>();
            (rows, counted)
        };
        let of = |key: &str, name: &str, artist: &str, plays| (key.to_owned(), name.to_owned(), artist.to_owned(), plays);

        // Three such plays, one of them written in the older form, and one of an album.
        let (one, two) = (start(1, "Kestrel Trio", NONE, None), start(2, "The Salt Road", NONE, None));
        let older = compact_line(3, t0 + 180_000, 3, song_start("s-3", "Dusk", "Kestrel Trio", NONE, PlayedFrom::Queue));
        let known = start(4, "The Salt Road", "Lanterns", Some("al-lanterns"));
        let (rows, counted) = albums(&read_plays([
            StoredRow::recap(dev(1), &one, None),
            StoredRow::recap(dev(1), &two, None),
            StoredRow::compact(dev(1), &older),
            StoredRow::recap(dev(1), &known, None),
        ]));
        assert_eq!(rows, [of("al-lanterns", "Lanterns", "The Salt Road", 1)]);
        assert_eq!((counted.plays, counted.unique_songs, counted.unique_artists), (4, 4, 2), "the plays count as any other");
        assert_eq!(counted.first_play.unwrap().album, "");
        for song in &counted.songs {
            assert_eq!(song.album, if song.key == "s-4" { "Lanterns" } else { "" }, "{}", song.key);
        }

        // An album the library itself has under those words has an id: it is one, and a play
        // without the id is not taken for it.
        let titled = start(1, "Kestrel Trio", NONE, Some("al-untitled"));
        let (rows, counted) = albums(&read_plays([
            StoredRow::recap(dev(1), &titled, None),
            StoredRow::compact(dev(1), &older),
        ]));
        assert_eq!(rows, [of("al-untitled", NONE, "Kestrel Trio", 1)]);
        assert_eq!(counted.first_play.unwrap().album, NONE);

        // Any other words are an album's name.
        for name in ["unknown album", "Unknown Album (Live)", "Unknown"] {
            let (rows, _) = albums(&read_plays([StoredRow::recap(dev(1), &start(1, "Kestrel Trio", name, None), None)]));
            assert_eq!(rows, [of("", name, "Kestrel Trio", 1)]);
        }
    }

    #[test]
    fn local_date_filter_handles_midnight_and_dst_fall_back_hour() {
        let eve_ms = 1_775_307_300_000;
        let dst1_ms = 1_775_315_700_000;
        let dst2_ms = 1_775_321_100_000;
        let next_ms = 1_775_397_900_000;

        let make = |id: u8, at_ms: u64, offset: i16| {
            let mut f = StartFacts::default();
            f.local = LocalTime { offset_min: Some(offset), zone: Some("Australia/Sydney".into()) };
            let s = recap_start(id, at_ms, u64::from(id), song_start(&format!("s-{id}"), "T", "A", "B", PlayedFrom::Queue), f);
            let e = recap_stop(id + 10, id, at_ms + 60_000, u64::from(id) + 10, Some(60_000), Stopped::Finished);
            (s, e)
        };
        let (s1, e1) = make(1, eve_ms, 660);
        let (s2, e2) = make(2, dst1_ms, 660);
        let (s3, e3) = make(3, dst2_ms, 600);
        let (s4, e4) = make(4, next_ms, 600);

        let plays = read_plays([
            StoredRow::recap(dev(1), &s1, None), StoredRow::recap(dev(1), &e1, None),
            StoredRow::recap(dev(1), &s2, None), StoredRow::recap(dev(1), &e2, None),
            StoredRow::recap(dev(1), &s3, None), StoredRow::recap(dev(1), &e3, None),
            StoredRow::recap(dev(1), &s4, None), StoredRow::recap(dev(1), &e4, None),
        ]);

        let q = Query {
            from_date: LocalDate::from_ymd(2026, 4, 5),
            through_date: LocalDate::from_ymd(2026, 4, 5),
            rule: CountRule::AllStarts,
            fallback_offset_min: 0,
        };
        let res = tally(&plays, q, Some(eve_ms), 0, None);
        assert_eq!(res.plays, 2);
        assert_eq!(res.by_hour_plays[2], 2);
        assert_eq!(res.days, vec![DayTotal {
            date: LocalDate::from_ymd(2026, 4, 5).unwrap(),
            plays: 2,
            heard_ms: 120_000,
        }]);
        assert_eq!(res.by_weekday_plays[6], 2);
    }

    #[test]
    fn fallback_offset_uses_most_recorded_account_zone_else_askers_offset() {
        let samples = [
            (Some("Australia/Brisbane"), Some(600)),
            (Some("Australia/Brisbane"), Some(600)),
            (Some("America/New_York"), Some(-300)),
        ];
        assert_eq!(resolve_fallback_offset(samples, -480), 600);
        assert_eq!(resolve_fallback_offset(std::iter::empty(), -480), -480);

        let t0 = 1_796_050_800_000;
        let s = compact_line(1, t0, 1, song_start("s-1", "Pre-switch", "A", "B", PlayedFrom::Queue));
        let plays = read_plays([StoredRow::compact(dev(1), &s)]);
        let q = Query {
            from_date: LocalDate::from_ymd(2026, 12, 1),
            through_date: LocalDate::from_ymd(2026, 12, 1),
            rule: CountRule::AllStarts,
            fallback_offset_min: 0,
        };
        let res = tally(&plays, q, Some(t0), 0, Some(600));
        assert_eq!(res.plays, 1);
        assert_eq!(res.fallback_local_plays, 1);
        assert_eq!(res.estimated_offset_min, Some(600));
        assert_eq!(res.first_play.as_ref().unwrap().local_date, LocalDate::from_ymd(2026, 12, 1).unwrap());
        assert!(res.first_play.as_ref().unwrap().local_estimated);
    }

    #[test]
    fn first_play_respects_counting_rule_and_populates_daily_and_hour_bars() {
        let mon_ms = 1_797_200_100_000;
        let mon2_ms = mon_ms + 300_000;
        let tue_ms = mon_ms + 86_400_000 + (11 * 60 + 25) * 60_000;

        let mut f = StartFacts::default();
        f.local = LocalTime { offset_min: Some(600), zone: Some("Australia/Brisbane".into()) };

        let s1 = recap_start(1, mon_ms, 1, song_start("s-skip", "Quick Skip", "A", "B", PlayedFrom::Queue), f.clone());
        let e1 = recap_stop(2, 1, mon_ms + 10_000, 2, Some(10_000), Stopped::Next);
        let s2 = recap_start(3, mon2_ms, 3, song_start("s-real", "Real First", "A", "B", PlayedFrom::Queue), f.clone());
        let e2 = recap_stop(4, 3, mon2_ms + 120_000, 4, Some(120_000), Stopped::Finished);
        let s3 = recap_start(5, tue_ms, 5, song_start("s-tue", "Evening Track", "A", "B", PlayedFrom::Queue), f);
        let e3 = recap_stop(6, 5, tue_ms + 90_000, 6, Some(90_000), Stopped::Finished);

        let plays = read_plays([
            StoredRow::recap(dev(1), &s1, None), StoredRow::recap(dev(1), &e1, None),
            StoredRow::recap(dev(1), &s2, None), StoredRow::recap(dev(1), &e2, None),
            StoredRow::recap(dev(1), &s3, None), StoredRow::recap(dev(1), &e3, None),
        ]);

        let res = tally(&plays, query_all(CountRule::Heard30s, 600), Some(mon_ms), 2, None);
        let fp = res.first_play.as_ref().expect("first_play present");
        assert_eq!(fp.song_id, "s-real");
        assert_eq!(fp.title, "Real First");
        assert_eq!(fp.local_date, LocalDate::from_ymd(2026, 12, 14).unwrap());
        assert_eq!((fp.local_hour, fp.local_minute), (8, 20));
        assert!(!fp.local_estimated);
        assert_eq!(res.unreadable_rows_scanned, 2);
        assert_eq!(res.days.len(), 2);
        assert_eq!(res.days[0], DayTotal { date: LocalDate::from_ymd(2026, 12, 14).unwrap(), plays: 1, heard_ms: 120_000 });
        assert_eq!(res.days[1], DayTotal { date: LocalDate::from_ymd(2026, 12, 15).unwrap(), plays: 1, heard_ms: 90_000 });
        assert_eq!(res.by_hour_plays[8], 1);
        assert_eq!(res.by_hour_heard_ms[8], 120_000);
        assert_eq!(res.by_hour_plays[19], 1);
        assert_eq!(res.by_weekday_plays[0], 1);
        assert_eq!(res.by_weekday_plays[1], 1);
    }

    #[test]
    fn lookback_answer_round_trips_over_wire_and_hides_names_in_debug() {
        let t0 = 1_797_200_100_000;
        let mut f = StartFacts::default();
        f.local = LocalTime { offset_min: Some(600), zone: Some("Australia/Brisbane".into()) };
        f.source_name = Some("Private Playlist Name".into());
        let s = recap_start(
            1,
            t0,
            1,
            song_start("s-1", "Private Song Title", "Private Artist", "Private Album", PlayedFrom::Playlist { id: "pl-1".into() }),
            f,
        );
        let e = recap_stop(2, 1, t0 + 60_000, 2, Some(60_000), Stopped::Finished);
        let plays = read_plays([StoredRow::recap(dev(1), &s, None), StoredRow::recap(dev(1), &e, None)]);
        let answer = tally(&plays, query_all(CountRule::AllStarts, 600), Some(t0), 0, None);

        let bytes = serde_json::to_vec(&answer).unwrap();
        let decoded: Lookback = wire::read_value(&bytes, REPLY_BYTES).unwrap();
        assert_eq!(decoded, answer);
        let dbg = format!("{:?} {:?}", decoded.songs, decoded.first_play);
        assert!(!dbg.contains("Private"));
    }

    #[test]
    fn observe_for_started_attaches_known_stops_skips_orphans_and_counts_invalid() {
        let t0 = 1_797_200_100_000;
        let s1 = compact_line(1, t0, 1, song_start("s-1", "A", "B", "C", PlayedFrom::Queue));
        let stop_known = recap_stop(2, 1, t0 + 45_000, 2, Some(45_000), Stopped::Finished);
        let stop_orphan = recap_stop(3, 99, t0 + 50_000, 3, Some(50_000), Stopped::Finished);

        let mut reader = PlayReader::new();
        assert!(!reader.has_starts());
        assert_eq!(reader.observe(StoredRow::compact(dev(1), &s1)), RowOutcome::Accepted);
        assert!(reader.has_starts());
        assert_eq!(reader.observe_for_started(StoredRow::recap(dev(1), &stop_known, None)), RowOutcome::Accepted);
        assert_eq!(reader.observe_for_started(StoredRow::recap(dev(1), &stop_orphan, None)), RowOutcome::Ignored);
        assert_eq!(reader.observe_for_started(StoredRow::compact(dev(1), "{bad")), RowOutcome::Invalid);
        let plays = reader.finish();
        assert_eq!(plays.len(), 1);
        assert_eq!(plays[0].heard_ms, Some(45_000));
    }

    #[test]
    fn query_for_period_maps_every_stats_period_and_offset() {
        use chrono::FixedOffset;
        // Sat 19 Dec 2026 18:30 +10:00 (Monday of that week is 14 Dec 2026).
        let bris = FixedOffset::east_opt(10 * 3600).unwrap();
        let now = bris.with_ymd_and_hms(2026, 12, 19, 18, 30, 0).unwrap();

        let today = query_for_period(0, &now, CountRule::AllStarts);
        assert_eq!(today.from_date, LocalDate::from_ymd(2026, 12, 19));
        assert_eq!(today.through_date, LocalDate::from_ymd(2026, 12, 19));
        assert_eq!(today.fallback_offset_min, 600);
        assert_eq!(today.rule, CountRule::AllStarts);

        let week = query_for_period(1, &now, CountRule::Heard30s);
        assert_eq!(week.from_date, LocalDate::from_ymd(2026, 12, 14));
        assert_eq!(week.through_date, LocalDate::from_ymd(2026, 12, 19));
        assert_eq!(week.rule, CountRule::Heard30s);

        let month = query_for_period(2, &now, CountRule::AllStarts);
        assert_eq!(month.from_date, LocalDate::from_ymd(2026, 12, 1));
        assert_eq!(month.through_date, LocalDate::from_ymd(2026, 12, 19));

        let all = query_for_period(super::super::stats::ALL, &now, CountRule::AllStarts);
        assert_eq!((all.from_date, all.through_date), (None, None));

        let m3 = query_for_period(4, &now, CountRule::AllStarts);
        assert_eq!(m3.from_date, LocalDate::from_ymd(2026, 9, 19));
        assert_eq!(m3.through_date, LocalDate::from_ymd(2026, 12, 19));

        let m6 = query_for_period(5, &now, CountRule::AllStarts);
        assert_eq!(m6.from_date, LocalDate::from_ymd(2026, 6, 19));
        assert_eq!(m6.through_date, LocalDate::from_ymd(2026, 12, 19));

        let m12 = query_for_period(6, &now, CountRule::AllStarts);
        assert_eq!(m12.from_date, LocalDate::from_ymd(2025, 12, 19));
        assert_eq!(m12.through_date, LocalDate::from_ymd(2026, 12, 19));

        let yr = query_for_period(2025, &now, CountRule::AllStarts);
        assert_eq!(yr.from_date, LocalDate::from_ymd(2025, 1, 1));
        assert_eq!(yr.through_date, LocalDate::from_ymd(2025, 12, 31));

        let ny = FixedOffset::west_opt(5 * 3600).unwrap();
        let ny_now = ny.with_ymd_and_hms(2026, 12, 19, 3, 30, 0).unwrap();
        assert_eq!(query_for_period(0, &ny_now, CountRule::AllStarts).fallback_offset_min, -300);
    }

    #[test]
    fn lookback_figures_formats_six_figures_with_singular_plural_and_hour_threshold() {
        let mut lb = tally(&[], query_all(CountRule::AllStarts, 600), None, 0, None);
        lb.heard_ms = 60_000;
        lb.starts = 1;
        lb.unique_songs = 1;
        lb.unique_artists = 1;
        lb.unique_albums = 1;
        lb.unique_playlists = 1;
        assert_eq!(
            lb.figures(),
            vec![
                ("1".into(), "minute listened".into()),
                ("1".into(), "song start".into()),
                ("1".into(), "different song".into()),
                ("1".into(), "artist".into()),
                ("1".into(), "album".into()),
                ("1".into(), "playlist".into()),
            ]
        );

        lb.heard_ms = 6_000 * 60_000;
        lb.starts = 1_234;
        lb.unique_songs = 42;
        lb.unique_artists = 15;
        lb.unique_albums = 12;
        lb.unique_playlists = 3;
        assert_eq!(
            lb.figures(),
            vec![
                ("100".into(), "hours listened".into()),
                ("1,234".into(), "song starts".into()),
                ("42".into(), "different songs".into()),
                ("15".into(), "artists".into()),
                ("12".into(), "albums".into()),
                ("3".into(), "playlists".into()),
            ]
        );
    }

    #[test]
    fn first_song_line_formats_each_period_in_windows_voice() {
        let first = FirstPlay {
            song_id: "s-1".into(),
            title: "Lantern".into(),
            artist: "Pine".into(),
            album: "Coast".into(),
            started_at_ms: 1_796_074_920_000,
            local_date: LocalDate::from_ymd(2026, 12, 1).unwrap(), // Tuesday
            local_hour: 7,
            local_minute: 42,
            local_estimated: false,
        };
        assert_eq!(first_song_line(0, &first), "First song today: Lantern by Pine, 7:42 am");
        assert_eq!(first_song_line(1, &first), "First song this week: Lantern by Pine, Tue 1 Dec, 7:42 am");
        assert_eq!(first_song_line(2, &first), "First song this month: Lantern by Pine, Tue 1 Dec, 7:42 am");
        assert_eq!(
            first_song_line(super::super::stats::ALL, &first),
            "First song recorded: Lantern by Pine, Tue 1 Dec 2026, 7:42 am"
        );
        assert_eq!(
            first_song_line(4, &first),
            "First song in the last 3 months: Lantern by Pine, Tue 1 Dec 2026, 7:42 am"
        );
        assert_eq!(first_song_line(2026, &first), "First song in 2026: Lantern by Pine, Tue 1 Dec, 7:42 am");

        let midnight = FirstPlay { local_hour: 0, local_minute: 5, ..first.clone() };
        assert_eq!(first_song_line(0, &midnight), "First song today: Lantern by Pine, 12:05 am");
        let noon = FirstPlay { local_hour: 12, local_minute: 0, ..first.clone() };
        assert_eq!(first_song_line(0, &noon), "First song today: Lantern by Pine, 12:00 pm");
        let evening = FirstPlay { local_hour: 19, local_minute: 9, artist: String::new(), ..first };
        assert_eq!(first_song_line(0, &evening), "First song today: Lantern, 7:09 pm");
    }

    #[test]
    fn fetch_machine_uses_only_overview_when_lookback_unsupported_and_falls_back_cleanly() {
        let base = Query {
            from_date: LocalDate::from_ymd(2026, 12, 1),
            through_date: LocalDate::from_ymd(2026, 12, 19),
            rule: CountRule::AllStarts,
            fallback_offset_min: 600,
        };

        // 1. Old server without stats_lookback: asks ONLY overview.
        let (mut m, step) = FetchMachine::start(None);
        assert_eq!(step, FetchStep::AskOverview);
        let overview = super::super::stats::Overview { starts: 3, ..Default::default() };
        assert_eq!(
            m.advance(FetchReply::Overview(overview.clone())),
            FetchDecision::Done {
                result: Ok(StatsData::Overview(overview.clone())),
                first_heard_failed: false,
            }
        );

        // 2. New server with starts > 0: asks all_starts, then sequentially heard_30s.
        let (mut m, step) = FetchMachine::start(Some(base));
        assert_eq!(step, FetchStep::AskLookback(Query { rule: CountRule::AllStarts, ..base }));
        let mut lb_all = tally(&[], base, None, 0, None);
        lb_all.starts = 4;
        lb_all.unique_albums = 2;
        let next_step = match m.advance(FetchReply::Lookback(Box::new(lb_all.clone()))) {
            FetchDecision::Next(s) | FetchDecision::PublishAndNext { next: s, .. } => s,
            other => panic!("expected heard_30s next, got {other:?}"),
        };
        assert_eq!(next_step, FetchStep::AskLookback(Query { rule: CountRule::Heard30s, ..base }));
        let first = FirstPlay {
            song_id: "s-1".into(),
            title: "Lantern".into(),
            artist: "Pine".into(),
            album: "Coast".into(),
            started_at_ms: 1_796_074_920_000,
            local_date: LocalDate::from_ymd(2026, 12, 1).unwrap(),
            local_hour: 7,
            local_minute: 42,
            local_estimated: false,
        };
        let mut lb_heard = tally(&[], Query { rule: CountRule::Heard30s, ..base }, None, 0, None);
        lb_heard.first_play = Some(first.clone());
        assert_eq!(
            m.advance(FetchReply::Lookback(Box::new(lb_heard))),
            FetchDecision::Done {
                result: Ok(StatsData::Lookback {
                    answer: Box::new(lb_all.clone()),
                    first_heard: Some(first),
                }),
                first_heard_failed: false,
            }
        );

        // 3. New server with starts == 0: finishes immediately without asking heard_30s.
        let (mut m, _) = FetchMachine::start(Some(base));
        let lb_empty = tally(&[], base, None, 0, None);
        assert_eq!(
            m.advance(FetchReply::Lookback(Box::new(lb_empty.clone()))),
            FetchDecision::Done {
                result: Ok(StatsData::Lookback {
                    answer: Box::new(lb_empty),
                    first_heard: None,
                }),
                first_heard_failed: false,
            }
        );

        // 4. New server where heard_30s fails: still returns all 6 figures cleanly with first_heard_failed: true.
        let (mut m, _) = FetchMachine::start(Some(base));
        let next_step = match m.advance(FetchReply::Lookback(Box::new(lb_all.clone()))) {
            FetchDecision::Next(s) | FetchDecision::PublishAndNext { next: s, .. } => s,
            other => panic!("expected heard_30s next, got {other:?}"),
        };
        assert_eq!(next_step, FetchStep::AskLookback(Query { rule: CountRule::Heard30s, ..base }));
        assert_eq!(
            m.advance(FetchReply::Unreachable),
            FetchDecision::Done {
                result: Ok(StatsData::Lookback {
                    answer: Box::new(lb_all),
                    first_heard: None,
                }),
                first_heard_failed: true,
            }
        );

        // 5. New server where all_starts fails: falls back once to overview; if overview answers,
        // returns today's 4-figure page; if overview also fails, returns standard status words.
        let (mut m, _) = FetchMachine::start(Some(base));
        assert_eq!(m.advance(FetchReply::Unavailable), FetchDecision::Next(FetchStep::AskOverview));
        assert_eq!(
            m.advance(FetchReply::Overview(overview.clone())),
            FetchDecision::Done {
                result: Ok(StatsData::Overview(overview)),
                first_heard_failed: false,
            }
        );

        let (mut m, _) = FetchMachine::start(Some(base));
        assert_eq!(m.advance(FetchReply::Unreachable), FetchDecision::Next(FetchStep::AskOverview));
        assert_eq!(
            m.advance(FetchReply::Unreachable),
            FetchDecision::Done {
                result: Err(super::super::stats::UNREACHABLE),
                first_heard_failed: false,
            }
        );
    }

    #[test]
    fn fetch_machine_retries_once_on_busy_publishes_six_figures_first_and_classifies_replies() {
        let base = Query {
            from_date: LocalDate::from_ymd(2026, 12, 1),
            through_date: LocalDate::from_ymd(2026, 12, 19),
            rule: CountRule::AllStarts,
            fallback_offset_min: 600,
        };
        let mut lb_all = tally(&[], base, None, 0, None);
        lb_all.starts = 4;

        // Busy once on all_starts -> waits briefly and retries once -> succeeds and publishes 6 figures immediately.
        let (mut m, _) = FetchMachine::start(Some(base));
        assert_eq!(
            m.advance(FetchReply::Busy { retry_after_ms: 1_000 }),
            FetchDecision::Next(FetchStep::WaitThenAskLookback {
                wait_ms: 1_000,
                query: Query { rule: CountRule::AllStarts, ..base },
            })
        );
        assert_eq!(
            m.advance(FetchReply::Lookback(Box::new(lb_all.clone()))),
            FetchDecision::PublishAndNext {
                data: StatsData::Lookback { answer: Box::new(lb_all.clone()), first_heard: None },
                next: FetchStep::AskLookback(Query { rule: CountRule::Heard30s, ..base }),
            }
        );
        // Busy once on heard_30s -> waits and retries once; busy twice -> finishes without first_heard.
        assert_eq!(
            m.advance(FetchReply::Busy { retry_after_ms: 100 }),
            FetchDecision::Next(FetchStep::WaitThenAskLookback {
                wait_ms: 250,
                query: Query { rule: CountRule::Heard30s, ..base },
            })
        );
        assert_eq!(
            m.advance(FetchReply::Busy { retry_after_ms: 500 }),
            FetchDecision::Done {
                result: Ok(StatsData::Lookback { answer: Box::new(lb_all), first_heard: None }),
                first_heard_failed: true,
            }
        );

        // Busy twice on all_starts -> falls back to overview.
        let (mut m, _) = FetchMachine::start(Some(base));
        assert!(matches!(m.advance(FetchReply::Busy { retry_after_ms: 5_000 }), FetchDecision::Next(FetchStep::WaitThenAskLookback { wait_ms: 2_000, .. })));
        assert_eq!(m.advance(FetchReply::Busy { retry_after_ms: 1_000 }), FetchDecision::Next(FetchStep::AskOverview));

        // Classifiers decode raw wire status + bytes in core using the server's real 200 and 429 shapes:
        // - 200 OK: real `tally` answer encoded as `Reply::Done { result, receipt }`
        // - server/src/events.rs `busy()` -> status 429, `{"refused":{"busy":{"retry_after_seconds":null}}}`
        // - server/src/accounts/session.rs `desk::Busy` -> status 429, `{"refused":{"busy":{"retry_after_seconds":1}}}`
        let t0 = 1_797_630_120_000; // 2026-12-19 07:42 +10:00 (UTC 2026-12-18 21:42)
        let mut facts = StartFacts::default();
        facts.local = LocalTime { offset_min: Some(600), zone: Some("Australia/Brisbane".into()) };
        let mut reader = PlayReader::new();
        reader.observe(StoredRow::recap(
            dev(1),
            &recap_start(1, t0, 1, song_start("s-1", "Lantern", "Pine", "Coast", PlayedFrom::Queue), facts),
            Some(t0),
        ));
        reader.observe(StoredRow::recap(
            dev(1),
            &recap_stop(2, 1, t0 + 90_000, 2, Some(90_000), Stopped::Finished),
            Some(t0 + 90_000),
        ));
        let real_plays = reader.finish();
        let real_lb = tally(&real_plays, Query { rule: CountRule::AllStarts, ..base }, Some(t0), 0, None);
        let receipt = account::Receipt {
            stamp: account::Stamp {
                backend: crate::nexus::proto::BackendId::from_bytes([1; 16]),
                restore: 1,
                account: account::AccountId::new(1).unwrap(),
                life: 1,
                change: 5,
                tag: account::StampTag::from_bytes([2; 32]),
            },
            music_login_count: 1,
        };
        let done_bytes = account::encode(&Reply::Done { result: real_lb.clone(), receipt }).unwrap();
        let (r_ok, reason) = classify_lookback_reply(Ok((200, done_bytes.bytes())), |_| true);
        assert_eq!(r_ok, FetchReply::Lookback(Box::new(real_lb)));
        assert_eq!(reason, None);

        let (r_unreach, reason) = classify_lookback_reply(Err(crate::nexus::transport::TransportError::Unreachable), |_| true);
        assert!(matches!(r_unreach, FetchReply::Unreachable));
        assert_eq!(reason.as_deref(), Some("transport Unreachable"));

        let slot_busy = Reply::<Lookback>::Refused(account::Refusal::Busy { retry_after_seconds: None });
        let slot_busy_bytes = account::encode(&slot_busy).unwrap();
        assert_eq!(slot_busy.status(), 429);
        assert_eq!(slot_busy_bytes.bytes(), br#"{"refused":{"busy":{"retry_after_seconds":null}}}"#);
        let (r_slot_busy, reason) = classify_lookback_reply(Ok((429, slot_busy_bytes.bytes())), |_| true);
        assert_eq!(r_slot_busy, FetchReply::Busy { retry_after_ms: BUSY_RETRY_DEFAULT_MS });
        assert_eq!(reason.as_deref(), Some("busy (status 429)"));

        let desk_busy = Reply::<Lookback>::Refused(account::Refusal::Busy { retry_after_seconds: account::Wait::new(1) });
        let desk_busy_bytes = account::encode(&desk_busy).unwrap();
        assert_eq!(desk_busy.status(), 429);
        assert_eq!(desk_busy_bytes.bytes(), br#"{"refused":{"busy":{"retry_after_seconds":1}}}"#);
        let (r_desk_busy, reason) = classify_lookback_reply(Ok((429, desk_busy_bytes.bytes())), |_| true);
        assert_eq!(r_desk_busy, FetchReply::Busy { retry_after_ms: 1_000 });
        assert_eq!(reason.as_deref(), Some("busy (status 429)"));

        // Real 503 answers (`not_dealt_with` or empty timeout shell) classify as Unavailable (fall back).
        let (r_not_dealt, reason) = classify_lookback_reply(Ok((503, br#"{"refused":"not_dealt_with"}"#)), |_| true);
        assert_eq!(r_not_dealt, FetchReply::Unavailable);
        assert_eq!(reason.as_deref(), Some("refused (status 503)"));
        let (r_timeout, reason) = classify_lookback_reply(Ok((503, b"")), |_| true);
        assert_eq!(r_timeout, FetchReply::Unavailable);
        assert_eq!(reason.as_deref(), Some("unreadable reply (status 503)"));

        assert!(matches!(classify_overview_reply(Err(crate::nexus::transport::TransportError::Unreachable), |_| true), FetchReply::Unreachable));
    }

    #[test]
    fn stats_read_tracker_supersedes_older_reads_and_retries_after_fallback_without_change() {
        let mut tracker = StatsReadTracker::default();
        let first = tracker.begin();
        assert!(tracker.is_current(first));
        let second = tracker.begin();
        assert!(!tracker.is_current(first));
        assert!(tracker.is_current(second));

        // Normal change gating: same change skips fetch.
        assert!(tracker.should_fetch(10));
        assert!(!tracker.should_fetch(10));

        // After falling back to Overview on a lookback-capable server, next tick MUST fetch even at change 10.
        let ov = Ok(StatsData::Overview(super::super::stats::Overview::default()));
        tracker.note_finished(true, &ov, false);
        assert!(tracker.should_fetch(10));

        // After heard_30s fails (first_heard_failed = true), next tick MUST retry even at the same change 10.
        let mut lb_nonempty = tally(&[], query_all(CountRule::AllStarts, 600), None, 0, None);
        lb_nonempty.starts = 2;
        let lb_missing = Ok(StatsData::Lookback { answer: Box::new(lb_nonempty.clone()), first_heard: None });
        tracker.note_finished(true, &lb_missing, true);
        assert!(tracker.should_fetch(10), "failed heard_30s must retry at fixed change mark");

        // Preserving an already-shown first_heard during intermediate publish or failed heard_30s,
        // while replacing it cleanly when heard_30s succeeds (including true empty).
        let known_first = FirstPlay {
            song_id: "s-1".into(),
            title: "Lantern".into(),
            artist: "Pine".into(),
            album: "Coast".into(),
            started_at_ms: 1_796_074_920_000,
            local_date: LocalDate::from_ymd(2026, 12, 1).unwrap(),
            local_hour: 7,
            local_minute: 42,
            local_estimated: false,
        };
        let shown = StatsData::Lookback { answer: Box::new(lb_nonempty.clone()), first_heard: Some(known_first.clone()) };
        let preserved = StatsData::merge_refresh(
            Some(&shown),
            StatsData::Lookback { answer: Box::new(lb_nonempty.clone()), first_heard: None },
            true,
        );
        assert!(matches!(preserved, StatsData::Lookback { first_heard: Some(ref f), .. } if f.title == "Lantern"));
        let cleared_true_empty = StatsData::merge_refresh(
            Some(&shown),
            StatsData::Lookback { answer: Box::new(lb_nonempty.clone()), first_heard: None },
            false,
        );
        assert!(matches!(cleared_true_empty, StatsData::Lookback { first_heard: None, .. }));

        // Once heard_30s succeeds (either recovering a known song or returning a true empty answer),
        // same change skips fetch again.
        let lb_recovered = Ok(StatsData::Lookback { answer: Box::new(lb_nonempty.clone()), first_heard: Some(known_first) });
        tracker.note_finished(true, &lb_recovered, false);
        assert!(!tracker.should_fetch(10));

        // True empty (first_heard_failed = false) also does NOT retry at the same change.
        assert!(tracker.should_fetch(11));
        tracker.note_finished(true, &lb_missing, false);
        assert!(!tracker.should_fetch(11), "true empty heard_30s must not retry at fixed change mark");
        assert!(tracker.should_fetch(12));

        tracker.cancel();
        assert!(!tracker.is_current(second));
    }

    #[test]
    fn first_song_parts_uses_about_when_estimated_and_exposes_parts() {
        let exact = FirstPlay {
            song_id: "s-1".into(),
            title: "Lantern".into(),
            artist: "Pine".into(),
            album: "Coast".into(),
            started_at_ms: 1_796_074_920_000,
            local_date: LocalDate::from_ymd(2026, 12, 1).unwrap(),
            local_hour: 7,
            local_minute: 42,
            local_estimated: false,
        };
        let parts = first_song_parts(2, &exact);
        assert_eq!(parts.lead, "First song this month: ");
        assert_eq!(parts.title, "Lantern");
        assert_eq!(parts.artist, " by Pine");
        assert_eq!(parts.time, ", Tue 1 Dec, 7:42 am");
        assert_eq!(parts.text, "First song this month: Lantern by Pine, Tue 1 Dec, 7:42 am");
        assert_eq!(format!("{}{}{}{}", parts.lead, parts.title, parts.artist, parts.time), parts.text);

        // Without an artist, `artist` run is empty and concatenation still equals `text` cleanly.
        let no_artist = FirstPlay { artist: String::new(), ..exact.clone() };
        let p_no_artist = first_song_parts(0, &no_artist);
        assert_eq!(p_no_artist.lead, "First song today: ");
        assert_eq!(p_no_artist.title, "Lantern");
        assert_eq!(p_no_artist.artist, "");
        assert_eq!(p_no_artist.time, ", 7:42 am");
        assert_eq!(p_no_artist.text, "First song today: Lantern, 7:42 am");
        assert_eq!(format!("{}{}{}{}", p_no_artist.lead, p_no_artist.title, p_no_artist.artist, p_no_artist.time), p_no_artist.text);

        let est = FirstPlay { local_estimated: true, ..exact };
        let p0 = first_song_parts(0, &est);
        assert_eq!(p0.time, ", about 7:42 am");
        assert_eq!(p0.text, "First song today: Lantern by Pine, about 7:42 am");
        assert_eq!(format!("{}{}{}{}", p0.lead, p0.title, p0.artist, p0.time), p0.text);

        let p2 = first_song_parts(2, &est);
        assert_eq!(p2.time, ", Tue 1 Dec, about 7:42 am");
        assert_eq!(p2.text, "First song this month: Lantern by Pine, Tue 1 Dec, about 7:42 am");

        let pall = first_song_parts(super::super::stats::ALL, &est);
        assert_eq!(pall.time, ", Tue 1 Dec 2026, about 7:42 am");
        assert_eq!(pall.text, "First song recorded: Lantern by Pine, Tue 1 Dec 2026, about 7:42 am");
    }

    #[test]
    fn project_stats_returns_final_ordered_sections_row_words_library_ids_and_about() {
        let mut lb = tally(&[], query_all(CountRule::AllStarts, 600), Some(1_796_074_920_000), 0, None);
        lb.starts = 5;
        lb.plays = 5;
        lb.heard_ms = 480_000;
        lb.unique_songs = 3;
        lb.unique_artists = 4;
        lb.unique_albums = 2;
        lb.unique_playlists = 3;
        lb.unique_genres = 1;
        lb.artists = vec![
            Rank { key: "art-pine".into(), name: "Pine".into(), detail: String::new(), album: String::new(), plays: 3, heard_ms: 180_000 },
            Rank { key: String::new(), name: "Pine".into(), detail: String::new(), album: String::new(), plays: 1, heard_ms: 60_000 },
            Rank { key: String::new(), name: "Cedar".into(), detail: String::new(), album: String::new(), plays: 1, heard_ms: 60_000 },
        ];
        lb.songs = vec![
            Rank { key: "song-1".into(), name: "Lantern".into(), detail: "Pine & Cedar".into(), album: "Coast".into(), plays: 3, heard_ms: 180_000 },
        ];
        lb.albums = vec![
            Rank { key: "alb-coast".into(), name: "Coast".into(), detail: "Pine".into(), album: String::new(), plays: 3, heard_ms: 180_000 },
            Rank { key: String::new(), name: "Solo".into(), detail: String::new(), album: String::new(), plays: 1, heard_ms: 60_000 },
        ];
        lb.playlists = vec![
            Rank { key: "pl-live".into(), name: "Old Label".into(), detail: String::new(), album: String::new(), plays: 2, heard_ms: 120_000 },
            Rank { key: "pl-live-empty".into(), name: "Copied Mix".into(), detail: String::new(), album: String::new(), plays: 2, heard_ms: 120_000 },
            Rank { key: "pl-deleted".into(), name: "Late Night Mix".into(), detail: String::new(), album: String::new(), plays: 1, heard_ms: 60_000 },
            Rank { key: "pl-unnamed".into(), name: String::new(), detail: String::new(), album: String::new(), plays: 1, heard_ms: 60_000 },
        ];
        lb.genres = vec![
            Rank { key: String::new(), name: "Indie Folk".into(), detail: String::new(), album: String::new(), plays: 3, heard_ms: 180_000 },
        ];
        let first = FirstPlay {
            song_id: "song-1".into(),
            title: "Lantern".into(),
            artist: "Pine".into(),
            album: "Coast".into(),
            started_at_ms: 1_796_074_920_000,
            local_date: LocalDate::from_ymd(2026, 12, 1).unwrap(),
            local_hour: 7,
            local_minute: 42,
            local_estimated: true,
        };
        let artists = [
            ArtistCandidate { id: "art-pine", name: "Pine" },
            ArtistCandidate { id: "art-pine-2", name: "Pine" },
            ArtistCandidate { id: "art-cedar", name: "Cedar" },
        ];
        let albums = [AlbumCandidate { id: "alb-coast", title: "Coast", artist: "Pine" }];
        let playlists = [
            PlaylistCandidate { id: "pl-live", name: "Renamed Live Playlist" },
            PlaylistCandidate { id: "pl-live-empty", name: "   " },
        ];
        let candidates = LibraryCandidates { artists: &artists, albums: &albums, playlists: &playlists };

        let view = project_stats(2, &StatsData::Lookback { answer: Box::new(lb), first_heard: Some(first) }, &candidates, None);
        assert_eq!(view.figures.len(), 6);
        assert_eq!(view.about, super::super::stats::ABOUT_WITH_FIRST_SONG);
        assert_eq!(view.first_song.as_ref().unwrap().time, ", Tue 1 Dec, about 7:42 am");
        let kinds: Vec<_> = view.sections.iter().map(|s| s.kind).collect();
        assert_eq!(kinds, vec![
            StatsSectionKind::Artists,
            StatsSectionKind::Songs,
            StatsSectionKind::Albums,
            StatsSectionKind::Playlists,
            StatsSectionKind::Genres,
        ]);
        // Artists: id-first disambiguates Pine; ambiguous nameless Pine stays None; unique Cedar resolves.
        assert_eq!(view.sections[0].rows[0].open_id.as_deref(), Some("art-pine"));
        assert_eq!(view.sections[0].rows[0].subtitle, "3 starts");
        assert_eq!(view.sections[0].rows[1].open_id, None);
        assert_eq!(view.sections[0].rows[2].open_id.as_deref(), Some("art-cedar"));
        // Songs: final "Artist • Album" subtitle + count_label.
        assert_eq!(view.sections[1].rows[0].subtitle, "Pine & Cedar • Coast");
        assert_eq!(view.sections[1].rows[0].count_label, "3 starts");
        // Albums: "3 starts • Pine" and "1 start" (no empty bullet).
        assert_eq!(view.sections[2].rows[0].open_id.as_deref(), Some("alb-coast"));
        assert_eq!(view.sections[2].rows[0].subtitle, "3 starts • Pine");
        assert_eq!(view.sections[2].rows[1].subtitle, "1 start");
        // Playlists: live name (with open_id), empty live name falls back to copied name (with open_id),
        // deleted copied name (no open_id), unavailable (no open_id).
        assert_eq!((view.sections[3].rows[0].title.as_str(), view.sections[3].rows[0].open_id.as_deref()), ("Renamed Live Playlist", Some("pl-live")));
        assert_eq!((view.sections[3].rows[1].title.as_str(), view.sections[3].rows[1].open_id.as_deref()), ("Copied Mix", Some("pl-live-empty")));
        assert_eq!((view.sections[3].rows[2].title.as_str(), view.sections[3].rows[2].open_id.as_deref()), ("Late Night Mix", None));
        assert_eq!((view.sections[3].rows[3].title.as_str(), view.sections[3].rows[3].open_id.as_deref()), (super::super::stats::UNNAMED_PLAYLIST, None));
        // Genres: open by name.
        assert_eq!(view.sections[4].rows[0].open_id.as_deref(), Some("Indie Folk"));

        // Legacy Overview keeps original ABOUT, 4 figures, no first_song, and partial notice.
        let ov = super::super::stats::Overview { starts: 1, partial: true, ..Default::default() };
        let ov_view = project_stats(0, &StatsData::Overview(ov), &LibraryCandidates::default(), None);
        assert_eq!(ov_view.figures.len(), 4);
        assert_eq!(ov_view.about, super::super::stats::ABOUT);
        assert_eq!(ov_view.notice, super::super::stats::partial());
        assert!(ov_view.first_song.is_none());
    }

    #[test]
    fn query_for_period_matches_stats_span_days_for_every_period() {
        use chrono::FixedOffset;
        for offset_hours in [10, -5] {
            let zone = FixedOffset::east_opt(offset_hours * 3600).unwrap();
            let now = zone.with_ymd_and_hms(2026, 12, 19, 18, 30, 0).unwrap();
            for period in [0, 1, 2, super::super::stats::ALL, 4, 5, 6, 2025] {
                let span = super::super::stats::span(period, &now);
                let q = query_for_period(period, &now, CountRule::AllStarts);
                if period == super::super::stats::ALL {
                    assert_eq!((q.from_date, q.through_date), (None, None));
                } else {
                    let from_dt = DateTime::from_timestamp_millis(span.from_ms as i64).unwrap().with_timezone(&zone);
                    let last_dt = DateTime::from_timestamp_millis((span.before_ms - 1) as i64).unwrap().with_timezone(&zone);
                    assert_eq!(q.from_date, LocalDate::new(from_dt.date_naive()), "period {period} offset {offset_hours}");
                    assert_eq!(q.through_date, LocalDate::new(last_dt.date_naive()), "period {period} offset {offset_hours}");
                }
            }
        }
    }

    #[test]
    fn query_for_period_handles_dst_transition_month_end_and_year_end_in_non_utc_zone() {
        use chrono::FixedOffset;
        // DST offset change in Australia/Sydney (+10:00 winter vs +11:00 summer)
        let aest = FixedOffset::east_opt(10 * 3600).unwrap();
        let aedt = FixedOffset::east_opt(11 * 3600).unwrap();
        let before_dst = aest.with_ymd_and_hms(2026, 10, 3, 23, 30, 0).unwrap();
        let after_dst = aedt.with_ymd_and_hms(2026, 10, 4, 3, 30, 0).unwrap();
        let q_before = query_for_period(0, &before_dst, CountRule::AllStarts);
        let q_after = query_for_period(0, &after_dst, CountRule::AllStarts);
        assert_eq!(q_before.fallback_offset_min, 600);
        assert_eq!(q_after.fallback_offset_min, 660);
        assert_eq!(q_before.from_date, LocalDate::from_ymd(2026, 10, 3));
        assert_eq!(q_after.from_date, LocalDate::from_ymd(2026, 10, 4));

        // Month-end clamping (May 31 - 3 months = Feb 28 in non-leap 2026; May 31 - 3 months = Feb 29 in leap 2024)
        let may31_2026 = aest.with_ymd_and_hms(2026, 5, 31, 12, 0, 0).unwrap();
        assert_eq!(query_for_period(4, &may31_2026, CountRule::AllStarts).from_date, LocalDate::from_ymd(2026, 2, 28));
        let may31_2024 = aest.with_ymd_and_hms(2024, 5, 31, 12, 0, 0).unwrap();
        assert_eq!(query_for_period(4, &may31_2024, CountRule::AllStarts).from_date, LocalDate::from_ymd(2024, 2, 29));

        // Year-end & cross-year Monday week boundary (Thu 1 Jan 2026 in -05:00 -> Monday is 29 Dec 2025)
        let est = FixedOffset::west_opt(5 * 3600).unwrap();
        let jan1 = est.with_ymd_and_hms(2026, 1, 1, 0, 15, 0).unwrap();
        let q_week = query_for_period(1, &jan1, CountRule::AllStarts);
        assert_eq!(q_week.from_date, LocalDate::from_ymd(2025, 12, 29));
        assert_eq!(q_week.through_date, LocalDate::from_ymd(2026, 1, 1));
        assert_eq!(q_week.fallback_offset_min, -300);
        let dec31 = aest.with_ymd_and_hms(2026, 12, 31, 23, 59, 0).unwrap();
        let q_yr = query_for_period(2026, &dec31, CountRule::AllStarts);
        assert_eq!((q_yr.from_date, q_yr.through_date), (LocalDate::from_ymd(2026, 1, 1), LocalDate::from_ymd(2026, 12, 31)));
    }
}
