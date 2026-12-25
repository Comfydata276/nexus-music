//! The account's listening overview. The server supplies checked records from
//! every device. Both apps use the same periods, meanings and display words.

use std::collections::HashMap;

use chrono::{DateTime, Datelike, Days, Months, NaiveDate, TimeDelta, TimeZone};
use serde::Serialize;
use serde_json::value::RawValue;

use super::{Kind, PLAY_MAX_MS, PlayedFrom, Record, TEXT_CHARS, TIME_MAX_MS, clean_display_text};
use crate::nexus::account::{self, Reply, ReplyResult, RequestHead};
use crate::nexus::wire::{self, BadMessage, Fields, Value};

pub const PATH: &str = "/nexus/api/events/overview";
pub const REPLY_BYTES: usize = 192 * 1024;
pub const TOP_SONGS: usize = 25;
pub const TOP_GROUPS: usize = 10;
pub const START_LIMIT: u64 = 32_000;

pub const PERIODS: [&str; 4] = ["Today", "This week", "This month", "All time"];
pub const ALL: usize = 3;
const FIRST_YEAR: usize = 1000;
const LAST_YEAR: usize = 9999;

pub const TITLE: &str = "Your stats";
pub const TOP_ARTISTS_TITLE: &str = "Top artists";
pub const TOP_ALBUMS_TITLE: &str = "Top albums";
pub const TOP_GENRES_TITLE: &str = "Top genres";
pub const TOP_PLAYLISTS_TITLE: &str = "Top playlists";
pub const TOP_SONGS_TITLE: &str = "Top songs";
pub const UNNAMED_PLAYLIST: &str = "Playlist name unavailable";
pub const UPDATE_SERVER: &str = "Update your Nexus server to see account-wide stats.";
pub const CAPABILITY: &str = "stats_overview";
pub const RECORDING_COPIES: &str = "Your server's admin can see what you listened to and keep a copy. You can delete your listening history in Settings under Account. The server keeps its nightly backups for seven nights. Copies already taken stay with whoever took them.";
pub const CHECKING: &str = "Getting your stats from your Nexus server…";
pub const UNREACHABLE: &str = "Couldn't reach your Nexus server. Try again when it's available.";
pub const OFFLINE: &str = "Turn off Offline mode to see your stats.";
pub const SIGN_IN: &str = "Sign in to Nexus Music to see your stats.";
pub const UNAVAILABLE: &str = "Your Nexus server couldn't provide your stats. Try again.";
pub const REFRESH: &str = "Refresh";
pub const DELETE_HISTORY: &str = "Delete history…";
pub const DELETED: &str = "Your listening history was deleted.";
/// C61 (R1): the delete was not sent, because the server could not be reached.
pub const NOT_DELETED_UNREACHABLE: &str = "Couldn't reach your Nexus server, so nothing was deleted. Try again when it's available.";
/// C61 (R5): the delete went out and its answer could not be read; the server, read again
/// within core's bound, still shows the history. Says what was seen, not that it never happens.
pub const NOT_DELETED_YET: &str = "Your Nexus server shows nothing deleted yet. Wait a minute, then open Your stats: if your history is still there, delete it again.";
/// C61 (R5): the delete went out, its answer could not be read, and the server could not be
/// asked whether it was done.
pub const DELETE_UNCONFIRMED: &str = "Your Nexus server couldn't confirm whether your listening history was deleted. When it's available, open Your stats: if your history is still there, delete it again.";
/// C61 (K7): a delete made for an account signed out of (or replaced by another) since, said
/// for that account and never as the next one's.
pub const DELETED_SIGNED_OUT: &str = "The listening history of the account you signed out of was deleted.";
pub const DELETE_SIGNED_OUT_UNCONFIRMED: &str = "You signed out before your Nexus server confirmed whether that account's listening history was deleted. Sign in to it again and open Your stats: if its history is still there, delete it again.";
pub const NOT_DELETED_SIGNED_OUT: &str = "Nothing was deleted from the account you signed out of.";
pub const ABOUT: &str = "These are song starts your Nexus server recorded across your devices. Listening time uses the time heard when a device records the end of a song.";
pub const ABOUT_WITH_FIRST_SONG: &str = "These are song starts your Nexus server recorded across your devices. Listening time uses the time heard when a device records the end of a song. The first song is the first one you listened to for 30 seconds or more.";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Span {
    pub from_ms: u64,
    pub before_ms: u64,
}

impl Value for Span {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let fields = Fields::read(raw)?;
        let span = Self { from_ms: fields.get("from_ms")?, before_ms: fields.get("before_ms")? };
        span.check()?;
        Ok(span)
    }

    fn check(&self) -> Result<(), BadMessage> {
        if self.from_ms >= self.before_ms || self.before_ms > TIME_MAX_MS + 1 {
            return Err(BadMessage::Form);
        }
        Ok(())
    }
}

fn midnight<T: TimeZone>(day: NaiveDate, zone: &T) -> u64 {
    let Some(midnight) = day.and_hms_opt(0, 0, 0) else { return 0 };
    // Offset changes at midnight can skip part of a day, or a whole date.
    (0..=1_440).find_map(|minute| {
        let local = midnight.checked_add_signed(TimeDelta::minutes(minute))?;
        zone.from_local_datetime(&local).earliest()
    }).map_or(0, |at| at.timestamp_millis().max(0) as u64)
}

/// The signed change mark advances on listening writes from any device. The
/// account-management revision in StatsPage does not track those writes.
pub fn overview_changed(cached_change: u64, observed_change: u64) -> bool {
    observed_change > cached_change
}

/// Use the viewer's local calendar, including its offset at each boundary.
pub fn span<T: TimeZone>(period: usize, now: &DateTime<T>) -> Span {
    let today = now.date_naive();
    let zone = now.timezone();
    let began = |day| midnight(day, &zone);
    let months_back = |count| today.checked_sub_months(Months::new(count)).map_or(0, began);
    let year_began = |year| NaiveDate::from_ymd_opt(year, 1, 1).map_or(0, began);
    let tomorrow = today.succ_opt().map_or(TIME_MAX_MS + 1, began).clamp(1, TIME_MAX_MS + 1);
    let (from_ms, before_ms) = match period {
        0 => (began(today).min(tomorrow - 1), tomorrow),
        1 => (began(today - Days::new(today.weekday().num_days_from_monday().into())), tomorrow),
        2 => (began(today.with_day(1).unwrap_or(today)), tomorrow),
        4 => (months_back(3), tomorrow),
        5 => (months_back(6), tomorrow),
        6 => (months_back(12), tomorrow),
        FIRST_YEAR..=LAST_YEAR => {
            let end = if period == LAST_YEAR { TIME_MAX_MS + 1 } else { year_began(period as i32 + 1).max(1) };
            (year_began(period as i32).min(end - 1), end)
        }
        _ => (0, TIME_MAX_MS + 1),
    };
    Span { from_ms, before_ms }
}

pub fn filters<T: TimeZone>(first_ms: Option<u64>, now: &DateTime<T>) -> Vec<(String, usize)> {
    let mut filters = vec![
        ("Everything".into(), ALL),
        ("Last 3 months".into(), 4),
        ("Last 6 months".into(), 5),
        ("Last 12 months".into(), 6),
    ];
    let first = first_ms.and_then(|ms| DateTime::from_timestamp_millis(ms as i64))
        .map(|at| at.with_timezone(&now.timezone()).year().max(1970));
    if let Some(first) = first.filter(|first| *first < now.year()) {
        filters.extend((first..=now.year()).rev().map(|year| (year.to_string(), year as usize)));
    }
    filters
}

pub fn empty(period: usize) -> &'static str {
    match period {
        0 => "No song starts recorded today.",
        1 => "No song starts recorded this week.",
        2 => "No song starts recorded this month.",
        ALL => "No song starts recorded yet.",
        _ => "No song starts recorded in this period.",
    }
}

pub fn partial() -> String {
    format!("Showing the latest {} song starts in this period.", grouped(START_LIMIT))
}

pub(super) fn grouped(number: u64) -> String {
    let digits = number.to_string();
    let mut grouped = String::new();
    for (position, digit) in digits.chars().enumerate() {
        if position > 0 && (digits.len() - position) % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    grouped
}

pub fn starts(count: u64) -> String {
    format!("{} {}", grouped(count), if count == 1 { "start" } else { "starts" })
}

wire::object! {
    Request { head: RequestHead, span: Span }
    check(request) { request.span.check() }
}

impl wire::Message for Request {
    const MAX_BYTES: usize = account::SMALL_REQUEST_MAX_BYTES;
}

/// A ranked group. For songs key is the recorded ID, name the title, detail
/// the displayed artist and album the displayed album. For an album, name
/// and detail hold the title and artist. A playlist uses just its recorded ID.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct Rank {
    pub key: String,
    pub name: String,
    pub detail: String,
    pub album: String,
    pub starts: u64,
}

impl std::fmt::Debug for Rank {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Rank(..)")
    }
}

impl Value for Rank {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let fields = Fields::read(raw)?;
        let text = |name| {
            wire::read_text(fields.0.get(name)?, |value| {
                (value.chars().take(TEXT_CHARS + 1).count() <= TEXT_CHARS
                    && !value.chars().any(super::disallowed_display_char)).then(|| value.to_string())
            }).ok()
        };
        Ok(Self {
            key: crate::ids::read_or_none(fields.0.get("key").ok_or(BadMessage::Form)?)?,
            name: text("name").ok_or(BadMessage::Form)?,
            detail: text("detail").ok_or(BadMessage::Form)?,
            album: text("album").ok_or(BadMessage::Form)?,
            starts: fields.get("starts")?,
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Overview {
    pub first_ms: Option<u64>,
    pub starts: u64,
    pub heard_ms: u64,
    pub unique_songs: u64,
    pub unique_artists: u64,
    pub partial: bool,
    pub songs: Vec<Rank>,
    pub artists: Vec<Rank>,
    pub albums: Vec<Rank>,
    pub playlists: Vec<Rank>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub genres: Vec<Rank>,
}

impl Value for Overview {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let fields = Fields::read(raw)?;
        let list = |name, limit| {
            let raw = fields.0.get(name).ok_or(BadMessage::Form)?;
            let rows: Vec<&RawValue> = wire::plain_json(raw.get())?;
            if rows.len() > limit {
                return Err(BadMessage::Form);
            }
            rows.into_iter().map(Rank::read).collect()
        };
        let overview = Self {
            first_ms: fields.get("first_ms")?,
            starts: fields.get("starts")?,
            heard_ms: fields.get("heard_ms")?,
            unique_songs: fields.get("unique_songs")?,
            unique_artists: fields.get("unique_artists")?,
            partial: fields.get("partial")?,
            songs: list("songs", TOP_SONGS)?,
            artists: list("artists", TOP_GROUPS)?,
            albums: list("albums", TOP_GROUPS)?,
            playlists: list("playlists", TOP_GROUPS)?,
            genres: if fields.0.contains_key("genres") { list("genres", TOP_GROUPS)? } else { Vec::new() },
        };
        overview.check()?;
        Ok(overview)
    }

    fn check(&self) -> Result<(), BadMessage> {
        if self.genres.iter().any(|row| {
            row.name.trim().is_empty() || row.name.chars().take(super::GENRE_CHARS + 1).count() > super::GENRE_CHARS
                || !row.key.is_empty() || !row.detail.is_empty() || !row.album.is_empty()
        }) || self.first_ms.is_some_and(|ms| ms > TIME_MAX_MS)
            || self.starts > START_LIMIT
            || self.heard_ms > self.starts * u64::from(PLAY_MAX_MS)
            || self.unique_songs > self.starts
            || self.unique_artists > self.starts
            || self.songs.len() > TOP_SONGS
            || [&self.artists, &self.albums, &self.playlists, &self.genres].into_iter().any(|ranks| ranks.len() > TOP_GROUPS)
            || [&self.songs, &self.artists, &self.albums, &self.playlists, &self.genres].into_iter().any(|ranks| {
                ranks.iter().any(|row| row.starts == 0 || row.starts > self.starts)
                    || ranks.windows(2).any(|rows| rows[0].starts < rows[1].starts)
            })
        {
            return Err(BadMessage::Form);
        }
        Ok(())
    }
}

impl ReplyResult for Overview {
    const MAX_DONE_BYTES: usize = REPLY_BYTES;
}

pub fn read_reply(status: u16, body: &[u8]) -> Result<Reply<Overview>, BadMessage> {
    account::read_reply(status, body)
}

pub(super) fn figure(n: u64, one: &str, many: &str) -> (String, String) {
    (grouped(n), if n == 1 { one } else { many }.into())
}

pub(super) fn base_figures(heard_ms: u64, starts: u64, unique_songs: u64, unique_artists: u64) -> Vec<(String, String)> {
    let minutes = heard_ms / 60_000;
    vec![
        if minutes >= 6_000 { figure(minutes / 60, "hour listened", "hours listened") }
        else { figure(minutes, "minute listened", "minutes listened") },
        figure(starts, "song start", "song starts"),
        figure(unique_songs, "different song", "different songs"),
        figure(unique_artists, "artist", "artists"),
    ]
}

impl Overview {
    pub fn figures(&self) -> Vec<(String, String)> {
        base_figures(self.heard_ms, self.starts, self.unique_songs, self.unique_artists)
    }
}

#[derive(Default)]
pub struct Tally {
    starts: u64,
    heard_ms: u64,
    partial: bool,
    songs: HashMap<String, Rank>,
    artists: HashMap<String, u64>,
    albums: HashMap<(String, String), u64>,
    playlists: HashMap<String, u64>,
    genres: HashMap<String, u64>,
}

impl Tally {
    /// Feed newest starts first so a song's newest recorded tags win. The
    /// caller joins at most one recorded stop to the start on its own device.
    pub fn observe(&mut self, record: &Record, heard_ms: Option<u32>) {
        let Kind::Start { song_id, title, artist, album, genres, from, .. } = record.kind() else { return };
        if self.starts == START_LIMIT {
            self.partial = true;
            return;
        }
        self.starts += 1;
        self.heard_ms += u64::from(heard_ms.unwrap_or_default().min(PLAY_MAX_MS));
        let artist = clean_display_text(artist);
        // (A start has no album's id here.)
        let album = clean_display_text(crate::ids::album_name(album, None));
        self.songs.entry(crate::ids::recording(song_id).into_owned()).or_insert_with(|| Rank {
            key: song_id.clone(), name: clean_display_text(title), detail: artist.clone(), album: album.clone(), starts: 0,
        }).starts += 1;

        if !artist.is_empty() {
            *self.artists.entry(artist.clone()).or_default() += 1;
        }
        if !album.is_empty() {
            *self.albums.entry((album, artist)).or_default() += 1;
        }
        for genre in genres {
            if let Some(count) = self.genres.get_mut(genre) {
                *count += 1;
            } else {
                self.genres.insert(genre.clone(), 1);
            }
        }
        if let PlayedFrom::Playlist { id } = from {
            *self.playlists.entry(id.clone()).or_default() += 1;
        }
    }

    pub fn finish(self, first_ms: Option<u64>) -> Overview {
        let unique_songs = self.songs.len() as u64;
        let unique_artists = self.artists.len() as u64;
        let rank = |key, name, detail, starts| Rank { key, name, detail, album: String::new(), starts };
        Overview {
            first_ms, starts: self.starts, heard_ms: self.heard_ms,
            unique_songs, unique_artists, partial: self.partial,
            songs: top(self.songs.into_values(), TOP_SONGS),
            artists: top(self.artists.into_iter().map(|(name, n)| rank(String::new(), name, String::new(), n)), TOP_GROUPS),
            albums: top(self.albums.into_iter().map(|((name, artist), n)| rank(String::new(), name, artist, n)), TOP_GROUPS),
            playlists: top(self.playlists.into_iter().map(|(key, n)| rank(key, String::new(), String::new(), n)), TOP_GROUPS),
            genres: top(self.genres.into_iter().map(|(name, n)| rank(String::new(), name, String::new(), n)), TOP_GROUPS),
        }
    }
}

fn top(rows: impl Iterator<Item = Rank>, limit: usize) -> Vec<Rank> {
    let mut rows: Vec<_> = rows.collect();
    let rank_order = |a: &Rank, b: &Rank| b.starts.cmp(&a.starts)
        .then((&a.name, &a.detail, &a.key).cmp(&(&b.name, &b.detail, &b.key)));
    if rows.len() > limit {
        rows.select_nth_unstable_by(limit, rank_order);
        rows.truncate(limit);
    }
    rows.sort_unstable_by(rank_order);
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nexus::events::{Began, EventId, Sound};

    #[test]
    fn periods_use_local_calendar_and_monday() {
        let zone = chrono::FixedOffset::east_opt(10 * 3600).unwrap();
        let at = |month, day, hour| zone.with_ymd_and_hms(2026, month, day, hour, 0, 0).unwrap();
        let now = at(11, 18, 15);
        assert_eq!(span(0, &now).from_ms, at(11, 18, 0).timestamp_millis() as u64);
        assert_eq!(span(1, &now).from_ms, at(11, 16, 0).timestamp_millis() as u64);
        assert_eq!(span(2, &now).from_ms, at(11, 1, 0).timestamp_millis() as u64);
        assert_eq!(span(4, &now).from_ms, at(8, 18, 0).timestamp_millis() as u64);
        assert_eq!(span(2026, &now).from_ms, at(1, 1, 0).timestamp_millis() as u64);
        assert_eq!(span(ALL, &now).from_ms, 0);
        assert_eq!(filters(Some(1), &now).last().unwrap().1, 1970);
    }

    #[test]
    fn figures_and_rankings_come_from_the_recorded_starts_and_duration() {
        let start = |id: u8, song_id: &str, album: &str, artist: &str, from| Record::new(
            EventId::from_bytes([id; 16]), u64::from(id),
            Kind::Start {
                genres: Vec::new(),
                song_id: song_id.into(), title: "Recorded song".into(), artist: artist.into(), album: album.into(),
                from, began: Began::PressedHere, sound: Sound::Streamed, position_ms: 0,
            },
        ).unwrap();
        let playlist = || PlayedFrom::Playlist { id: "a-playlist".into() };
        let mut tally = Tally::default();
        tally.observe(&start(3, "song-a", "Blue", "Sample Artist", playlist()), Some(30_001));
        tally.observe(&start(2, "song-a", "Blue", "Sample Artist", PlayedFrom::Queue), None);
        tally.observe(&start(1, "song-b", "Blue", "Other Artist", playlist()), Some(30_000));
        let stats = tally.finish(Some(1));
        assert_eq!(stats.figures(), [
            ("1".into(), "minute listened".into()), ("3".into(), "song starts".into()),
            ("2".into(), "different songs".into()), ("2".into(), "artists".into()),
        ]);
        assert_eq!(stats.heard_ms, 60_001);
        assert_eq!(stats.songs[0].key, "song-a");
        assert_eq!(stats.artists[0].name, "Sample Artist");
        assert_eq!(stats.albums.len(), 2);
        assert_eq!(stats.playlists[0].starts, 2);
    }

    #[test]
    fn a_song_played_from_two_albums_is_one_song_in_the_ranking() {
        use crate::ids::samples::{SONG, SONG_COPY, SONG_IN_JAPANESE};
        let mut tally = Tally::default();
        for (id, song_id) in [(1, SONG_COPY), (2, SONG), (3, SONG_IN_JAPANESE), (4, SONG_COPY)] {
            tally.observe(&Record::new(EventId::from_bytes([id; 16]), u64::from(id), Kind::Start {
                genres: Vec::new(), song_id: song_id.into(), title: "Low tide".into(), artist: "The Salt Road".into(), album: "Lanterns".into(),
                from: PlayedFrom::Queue, began: Began::PressedHere, sound: Sound::Streamed, position_ms: 0,
            }).unwrap(), None);
        }
        let stats = tally.finish(None);
        assert_eq!(stats.songs.iter().map(|song| song.starts).collect::<Vec<_>>(), [3, 1]);
        assert_eq!(stats.unique_songs, 2);
    }

    #[test]
    fn the_words_unknown_album_are_no_album_here_either() {
        let mut tally = Tally::default();
        for (id, artist, album) in [(1, "Kestrel Trio", "Unknown Album"), (2, "The Salt Road", "Unknown Album"), (3, "The Salt Road", "Lanterns")] {
            tally.observe(&Record::new(EventId::from_bytes([id; 16]), u64::from(id), Kind::Start {
                genres: Vec::new(), song_id: format!("s-{id}"), title: "Dusk".into(), artist: artist.into(), album: album.into(),
                from: PlayedFrom::Queue, began: Began::PressedHere, sound: Sound::Streamed, position_ms: 0,
            }).unwrap(), None);
        }
        let stats = tally.finish(None);
        assert_eq!(stats.albums.iter().map(|album| (album.name.as_str(), album.starts)).collect::<Vec<_>>(), [("Lanterns", 1)]);
        assert_eq!((stats.starts, stats.unique_songs, stats.unique_artists), (3, 3, 2));
        assert!(stats.songs.iter().all(|song| song.album == if song.key == "s-3" { "Lanterns" } else { "" }));
    }

    #[test]
    fn bad_spans_and_oversized_ranks_are_refused() {
        assert!(wire::read_value::<Span>(br#"{"from_ms":9,"before_ms":9}"#, 64).is_err());
        let over = Overview { starts: START_LIMIT + 1, ..Overview::default() };
        assert!(over.check().is_err());
        let inconsistent = Overview { starts: 1, unique_songs: 2, ..Overview::default() };
        assert!(inconsistent.check().is_err());
    }

    #[test]
    fn genre_ranks_use_the_genre_name_limit_and_have_no_routing_fields() {
        let read = |name: &str, key: &str, detail: &str, album: &str| {
            let mut overview = serde_json::to_value(Overview { starts: 1, ..Overview::default() }).unwrap();
            overview["genres"] = serde_json::json!([{
                "name": name, "key": key, "detail": detail, "album": album, "starts": 1,
            }]);
            wire::read_value::<Overview>(&serde_json::to_vec(&overview).unwrap(), REPLY_BYTES)
        };
        assert!(read(&"🌿".repeat(super::super::GENRE_CHARS), "", "", "").is_ok());
        assert!(read(&"🌿".repeat(super::super::GENRE_CHARS + 1), "", "", "").is_err());
        assert!(read(" ", "", "", "").is_err());
        for (key, detail, album) in [("x", "", ""), ("", "x", ""), ("", "", "x")] {
            assert!(read("Folk", key, detail, album).is_err());
        }
    }

}


#[cfg(test)]
mod refresh_tests {
    use super::overview_changed;

    #[test]
    fn only_a_newer_checked_store_revision_needs_another_overview() {
        assert!(!overview_changed(11, 10));
        assert!(!overview_changed(11, 11));
        assert!(overview_changed(11, 12));
    }
}
