//! The December 2026 listening recap.

use chrono::{DateTime, TimeZone};
use serde::{Deserialize, Serialize};

use super::lookback::{CountRule, LibraryCandidates, LocalDate, Lookback, Query};

pub const TITLE: &str = "Your December 2026";
pub const SUBTITLE: &str = "1–31 December · Plays recorded on this account";
pub const RULE_NOTE: &str =
    "A play counts once you've heard 30 seconds. Your stats counts every start.";
pub const BACK_LABEL: &str = "Back";
pub const REFRESH_LABEL: &str = "Refresh";
pub const LOADING_MESSAGE: &str = "Getting your December plays…";
pub const ERROR_MESSAGE: &str = "Couldn't get your December plays. Try again.";
pub const UNREADABLE_HISTORY_NOTICE: &str =
    "Some history couldn't be read. These figures may be incomplete.";
pub const RECORDING_OFF_NOTE: &str = "Detailed recording is off. This uses your ordinary listening history and any earlier details you kept.";
pub const NOT_ACCEPTED_NOTE: &str =
    "This includes ordinary listening history. Some details may be missing.";
pub const EMPTY_NO_STARTS: &str = "No December starts were found in your history.";
pub const EMPTY_SHORT_ONLY: &str = "No recorded play reached 30 seconds.";
pub const EMPTY_UNCONFIRMED: &str = "We couldn't confirm 30 seconds for any December play.";
pub const UNKNOWN_SONG: &str = "Unknown song";
pub const UNKNOWN_ALBUM: &str = "Unknown album";
pub const FIRST_SONG_HEADING: &str = "First song";
pub const YOUR_SONG_HEADING: &str = "Your song";
pub const NO_ARTIST_DETAILS: &str = "No artist details";
pub const NO_ALBUM_DETAILS: &str = "No album details";
pub const TIME_APPROXIMATE_NOTE: &str =
    "Listening time is approximate and includes only these plays.";
pub const EARLIER_PLAYS_GROUPING_NOTE: &str =
    "Earlier plays can list several artists as one and split one album across artists.";
pub const SONGS_HEADING: &str = "Songs";
pub const SONGS_NOTE: &str = "Separate copies in your library can count as different songs.";
pub const ARTISTS_HEADING: &str = "Artists";
pub const ARTISTS_NOTE: &str =
    "A play can count for several artists. Earlier credits can appear under one name.";
pub const ALBUMS_HEADING: &str = "Albums";
pub const ALBUMS_NOTE: &str = "Earlier plays can show the same album under different artists.";
pub const GENRES_HEADING: &str = "Genres";
pub const GENRES_NOTE: &str = "Only saved tags count. One song can have several.";
pub const PLAYLISTS_HEADING: &str = "Playlists";
pub const PLAYLISTS_NOTE: &str = "These plays started from a playlist. Names can change.";
pub const MORE_TIED_ENTRIES_NOTE: &str = "More entries had the same count.";
pub const EACH_ONE_PLAY_NOTE: &str = "Each had one play.";
pub const DAYS_HEADING: &str = "Days you listened";
pub const ONE_PLAY_EACH_DAY_LINE: &str = "1 play on each of those days.";
pub const DAYS_GAP_NOTE: &str = "A gap means no play was recorded for that day.";
pub const ABOUT_HEADING: &str = "About these figures";
pub const ABOUT_LINES: [&str; 3] = [
    "This uses the history your devices have sent. Plays made offline can arrive later.",
    "Detailed recording starts after you accept the notice. Ordinary history counts too, including plays before then or while detailed recording was off. Older apps can send fewer details.",
    "Where local time is missing, we estimate it. This can change which plays fall in December.",
];

/// The viewer supplies only a fallback UTC offset in minutes. Both dates are inclusive.
pub fn query(offset_min: i16) -> Query {
    Query {
        from_date: LocalDate::from_ymd(2026, 12, 1),
        through_date: LocalDate::from_ymd(2026, 12, 31),
        rule: CountRule::Heard30s,
        fallback_offset_min: offset_min,
    }
}

/// Product choices awaiting owner confirmation (plan §6).
/// Each default is one field so flipping a decision is a one-line change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Policy {
    /// Offer the entry to accounts whose detailed recording is off or not yet accepted.
    pub show_when_recording_off: bool,
    /// Automatically remove the entry after 31 January 2027 (viewer's local clock).
    pub close_after_january: bool,
    /// Include the "Longest run" line in Block E ("Days you listened").
    pub show_longest_run: bool,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            show_when_recording_off: false,
            close_after_january: false,
            show_longest_run: false,
        }
    }
}

/// Session and capability facts supplied by the app for entry gating.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EntrySession {
    pub signed_in: bool,
    pub verified: bool,
    pub offline: bool,
    pub stats_lookback: bool,
}

impl EntrySession {
    pub fn eligible() -> Self {
        Self { signed_in: true, verified: true, offline: false, stats_lookback: true }
    }
}

/// Whether the account's listening history can currently be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryState {
    Open,
    Held,
}

/// Confirmed detailed-recording state for this account.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordingState {
    /// Confirmed on (A2) or detailed notice accepted (pre-A2).
    On,
    /// Confirmed switched off (A2).
    Off,
    /// Confirmed not yet accepted.
    NotAccepted,
    /// Switch-off is pending confirmation; always hidden.
    SwitchingOff,
    /// Choice state cannot be confirmed; always hidden.
    Unknown,
}

/// Target route opened by the quiet December entry row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Destination {
    December2026,
}

/// Visible December entry row returned by [`entry`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub label: String,
    pub note: Option<String>,
    pub destination: Destination,
    pub next_boundary_ms: Option<u64>,
}

/// Whether to show or hide the December entry row in "Your stats".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EntryDecision {
    Hidden { next_boundary_ms: Option<u64> },
    Shown(Entry),
}

/// Pure lifecycle state passed into [`view`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewPhase {
    Loading,
    Failed,
    Ready,
}

/// Pure view inputs passed alongside an optional [`Lookback`] answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ViewState {
    pub phase: ViewPhase,
    pub recording: RecordingState,
    pub policy: Policy,
}

impl ViewState {
    pub fn loading() -> Self {
        Self { phase: ViewPhase::Loading, recording: RecordingState::On, policy: Policy::default() }
    }

    pub fn failed() -> Self {
        Self { phase: ViewPhase::Failed, recording: RecordingState::On, policy: Policy::default() }
    }

    pub fn ready(recording: RecordingState, policy: Policy) -> Self {
        Self { phase: ViewPhase::Ready, recording, policy }
    }
}

impl Default for ViewState {
    fn default() -> Self {
        Self::ready(RecordingState::On, Policy::default())
    }
}

/// Final page status rendered by both apps without further decisions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PageStatus {
    Loading,
    Error,
    Empty,
    Ready,
}

/// First-song card (Block A).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FirstSongCard {
    pub heading: String,
    pub title: String,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub playlist: Option<String>,
    pub when: String,
    pub spoken: String,
}

/// One headline figure in Block A.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Figure {
    pub value: Option<String>,
    pub label: String,
    pub spoken: String,
}

/// Block A: first song, headline totals, and coverage notes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverviewBlock {
    pub first_song: FirstSongCard,
    pub figures: Vec<Figure>,
    pub notes: Vec<String>,
}

/// Which ranked list a [`ListBlock`] represents.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ListSection {
    Songs,
    Artists,
    Albums,
    Genres,
    Playlists,
}

/// Kind of already-resolved navigation or cover target on a [`ListRow`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetKind {
    Song,
    Artist,
    Album,
    Genre,
    Playlist,
}

/// Resolved target for an app's existing Stats action or cover lookup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RowTarget {
    pub kind: TargetKind,
    pub id: String,
}

/// One row in Blocks B–D with final display text and optional resolved target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListRow {
    pub name: String,
    pub detail: String,
    pub count: String,
    pub target: Option<RowTarget>,
    pub spoken: String,
}

/// One ranked list block (Blocks B–D), capped at five rows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListBlock {
    pub section: ListSection,
    pub heading: String,
    pub summary: Option<String>,
    pub note: String,
    pub rows: Vec<ListRow>,
    pub footnotes: Vec<String>,
}

/// Block E ("Days you listened") — text only in slice 7b; bars land in slice 7e.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaysBlock {
    pub heading: String,
    pub lines: Vec<String>,
    pub notes: Vec<String>,
    pub spoken: String,
}

/// One ordered block on the December page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Block {
    Overview(OverviewBlock),
    List(ListBlock),
    Days(DaysBlock),
}

/// Footnote block always shown on `Ready` and `Empty` views.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AboutBlock {
    pub heading: String,
    pub lines: Vec<String>,
}

/// Named placeholders for chart blocks added in slice 7e after S6 merges.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PendingSection {
    DaysBars,
    WhenYouListened,
}

/// Final, decision-free model for "Your December 2026" shared by Windows and Android.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecemberView {
    pub title: String,
    pub subtitle: String,
    pub rule_note: String,
    pub back_label: String,
    pub refresh_label: String,
    pub status: PageStatus,
    pub status_message: Option<String>,
    pub notices: Vec<String>,
    pub empty_message: Option<String>,
    pub empty_notes: Vec<String>,
    pub blocks: Vec<Block>,
    pub pending_sections: Vec<PendingSection>,
    pub about: Option<AboutBlock>,
    pub accessible_summary: String,
}

/// Decide whether the December entry row appears in "Your stats" for this viewer.
pub fn entry<T: TimeZone>(
    _now: &DateTime<T>,
    _session: EntrySession,
    _history: HistoryState,
    _recording: RecordingState,
    _policy: Policy,
) -> EntryDecision {
    EntryDecision::Hidden { next_boundary_ms: None }
}

/// Project an optional [`Lookback`] answer, app library candidates, and pure view state into
/// final display values for "Your December 2026".
pub fn view(
    _answer: Option<&Lookback>,
    _candidates: &LibraryCandidates<'_>,
    _state: ViewState,
) -> DecemberView {
    DecemberView {
        title: String::new(),
        subtitle: String::new(),
        rule_note: String::new(),
        back_label: String::new(),
        refresh_label: String::new(),
        status: PageStatus::Loading,
        status_message: None,
        notices: Vec::new(),
        empty_message: None,
        empty_notes: Vec::new(),
        blocks: Vec::new(),
        pending_sections: Vec::new(),
        about: None,
        accessible_summary: String::new(),
    }
}

#[cfg(test)]
pub(crate) use tests::example_month;

#[cfg(test)]
mod tests {
    use super::query;
    use crate::nexus::account::DeviceId;
    use crate::nexus::events::lookback::{self, CountRule, LocalDate, Lookback, Query, Rank};
    use crate::nexus::events::plays::{PlayReader, RowOutcome, StoredRow};
    use crate::nexus::events::recap::{Credit, LocalTime, Row, StartFacts};
    use crate::nexus::events::{Began, EventId, Kind, Placed, PlayedFrom, Record, Sound, Stopped};
    use chrono::DateTime;
    use serde_json::json;

    #[test]
    fn december_query_stays_in_2026_in_january() {
        for now in ["2027-01-02T12:00:00+10:00", "2027-01-31T23:59:59-03:30"] {
            let viewer = DateTime::parse_from_rfc3339(now).unwrap();
            let offset = (viewer.offset().local_minus_utc() / 60) as i16;
            assert_eq!(
                serde_json::to_value(query(offset)).unwrap(),
                json!({
                    "from_date": "2026-12-01",
                    "through_date": "2026-12-31",
                    "rule": "heard_30s",
                    "fallback_offset_min": offset
                })
            );
        }
    }

    #[test]
    fn two_intervals_make_one_play_two_starts_do_not() {
        let mut reader = PlayReader::new();
        let at = brisbane("2026-12-01T07:42:00");
        compact(&mut reader, 1, at, lantern());
        compact(&mut reader, 2, at + 18_000, stop(1, 18_000));
        compact(&mut reader, 3, at + 20_000, Kind::Resume { start: id(1), position_ms: 18_000 });
        compact(&mut reader, 4, at + 32_000, stop_at(1, 12_000, 30_000));

        // Same song, but neither subsequent start reaches the threshold on its own.
        compact(&mut reader, 5, at + 60_000, lantern());
        compact(&mut reader, 6, at + 78_000, stop(5, 18_000));
        compact(&mut reader, 7, at + 90_000, lantern());
        compact(&mut reader, 8, at + 108_000, stop(7, 18_000));

        let answer = read(reader, query(600));
        assert_eq!(answer.starts, 3);
        assert_eq!(answer.plays, 1);
        assert_eq!(answer.heard_ms, 30_000);
        assert_eq!(answer.short_heard, 2);
        assert_eq!(answer.first_play.unwrap().started_at_ms, at);
    }

    #[test]
    fn only_the_local_start_places_a_play_in_december() {
        let mut reader = PlayReader::new();
        for (n, local) in [
            (1, "2026-11-30T23:59:50"),
            (3, "2026-12-31T23:59:50"),
            (5, "2027-01-01T00:01:00"),
        ] {
            detailed(
                &mut reader, 1, n, local, lantern(),
                credits("juniper", "Juniper Static", "glasswork"), 30_000,
            );
        }
        // A viewer west of UTC must still see the recorded Brisbane date.
        let answer = read(reader, query(-480));
        assert_eq!(answer.starts, 1);
        assert_eq!(answer.plays, 1);
        assert_eq!(answer.heard_ms, 30_000);
        let first = answer.first_play.unwrap();
        assert_eq!(first.started_at_ms, brisbane("2026-12-31T23:59:50"));
        assert_eq!(first.local_date.to_string(), "2026-12-31");
        assert_eq!((first.local_hour, first.local_minute), (23, 59));
    }

    #[test]
    fn first_crosses_midnight_and_arrives_late() {
        let with_midnight = || {
            let mut reader = shared_walk();
            detailed(
                &mut reader, 1, 10, "2026-12-31T23:59:50", lantern(),
                credits("juniper", "Juniper Static", "glasswork"), 30_000,
            );
            reader
        };
        let answer = read(with_midnight(), query(600));
        assert_eq!(answer.starts, 6);
        assert_eq!(answer.plays, 4);
        assert_eq!(answer.heard_ms, 150_000);
        assert_eq!(answer.days.len(), 3);
        assert_eq!(answer.days[2].date.to_string(), "2026-12-31");
        assert_eq!(answer.days[2].plays, 1);
        assert_eq!(answer.days[2].heard_ms, 30_000);
        assert_eq!(answer.by_hour_plays[23], 1);
        assert_eq!(answer.first_play.unwrap().title, "Glass Lantern");

        // Device two reconnects after New Year. Its local December start is still November in UTC.
        let mut reader = with_midnight();
        detailed(
            &mut reader, 2, 1, "2026-12-01T00:00:10",
            song("dawn", "Dawn Receiver", "Violet Sundial", "Ink Harbour", PlayedFrom::Queue),
            credits("violet", "Violet Sundial", "ink"), 30_000,
        );
        let refreshed = read(reader, query(600));
        assert_eq!(refreshed.starts, 7);
        assert_eq!(refreshed.plays, 5);
        assert_eq!(refreshed.heard_ms, 180_000);
        assert_eq!(refreshed.days.len(), 3);
        assert_eq!(refreshed.days[0].plays, 2);
        let first = refreshed.first_play.unwrap();
        assert_eq!(first.title, "Dawn Receiver");
        assert_eq!(first.started_at_ms, brisbane("2026-12-01T00:00:10"));
        assert_eq!(first.local_date.to_string(), "2026-12-01");
        assert!(!first.local_estimated);
    }

    #[test]
    fn mixed_forms_keep_unique_and_ambiguous_names_apart() {
        let mut reader = shared_walk();
        // One matching Juniper ID, but two pairs of IDs for Violet and Ink Harbour.
        let at = brisbane("2026-12-09T08:00:00");
        let old = song("old", "Sea Dial", "violet sundial", "INK HARBOUR", PlayedFrom::Queue);
        compact(&mut reader, 10, at, old);
        compact(&mut reader, 11, at + 30_000, stop(10, 30_000));
        detailed(
            &mut reader, 1, 12, "2026-12-09T08:01:00",
            song("new", "Sea Dial", "Violet Sundial", "Ink Harbour", PlayedFrom::Queue),
            credits("violet-2", "Violet Sundial", "ink-2"), 30_000,
        );
        let echo = song("echo", "Echo Reed", "JUNIPER STATIC", "glasswork", PlayedFrom::Queue);
        compact(&mut reader, 14, at + 120_000, echo);
        compact(&mut reader, 15, at + 150_000, stop(14, 30_000));

        let answer = read(reader, query(600));
        assert_eq!(answer.unique_artists, 4);
        assert_eq!(answer.unique_albums, 4);
        assert_eq!(ranks(&answer.artists), [
            ("juniper", "Juniper Static", "", "", 3, 105_000),
            ("violet", "Violet Sundial", "", "", 1, 45_000),
            ("violet-2", "Violet Sundial", "", "", 1, 30_000),
            ("", "violet sundial", "", "", 1, 30_000),
        ]);
        assert_eq!(ranks(&answer.albums), [
            ("glasswork", "Glasswork", "Juniper Static", "", 3, 105_000),
            ("", "INK HARBOUR", "violet sundial", "", 1, 30_000),
            ("ink", "Ink Harbour", "Violet Sundial", "", 1, 45_000),
            ("ink-2", "Ink Harbour", "Violet Sundial", "", 1, 30_000),
        ]);
    }

    #[test]
    fn shared_walk_checks_the_whole_month() {
        let january = DateTime::parse_from_rfc3339("2027-01-02T12:00:00+10:00").unwrap();
        let year = read(shared_walk(), lookback::query_for_period(2026, &january, CountRule::AllStarts));
        assert_eq!(year.starts, 5);
        assert_eq!(year.plays, 5);

        let answer = super::example_month();
        assert_eq!(answer.rule, CountRule::Heard30s);
        assert_eq!(answer.first_ms, Some(1_796_074_800_000));
        assert_eq!(answer.starts, 5);
        assert_eq!(answer.short_heard, 1);
        assert_eq!(answer.unknown_heard, 1);
        assert_eq!(answer.unreadable_rows_scanned, 0);
        assert_eq!(answer.plays, 3);
        assert_eq!(answer.heard_ms, 120_000);
        assert_eq!(answer.heard_ms / 60_000, 2);
        assert_eq!(answer.fallback_local_plays, 1);
        assert_eq!(answer.estimated_offset_min, Some(600));

        let first = answer.first_play.as_ref().unwrap();
        assert_eq!(first.song_id, "lantern");
        assert_eq!(first.title, "Glass Lantern");
        assert_eq!(first.artist, "Juniper Static");
        assert_eq!(first.album, "Glasswork");
        assert_eq!(first.started_at_ms, 1_796_074_920_000);
        assert_eq!(first.local_date, LocalDate::from_ymd(2026, 12, 1).unwrap());
        assert_eq!((first.local_hour, first.local_minute), (7, 42));
        assert!(first.local_estimated);

        assert_eq!(answer.unique_songs, 3);
        assert_eq!(answer.unique_artists, 2);
        assert_eq!(answer.unique_albums, 2);
        assert_eq!(answer.unique_playlists, 1);
        assert_eq!(answer.unique_genres, 1);
        assert_eq!(ranks(&answer.songs), [
            ("copper", "Copper Rain", "Juniper Static", "Glasswork", 1, 45_000),
            ("lantern", "Glass Lantern", "Juniper Static", "Glasswork", 1, 30_000),
            ("tidal", "Tidal Window", "Violet Sundial", "Ink Harbour", 1, 45_000),
        ]);
        assert_eq!(ranks(&answer.artists), [
            ("juniper", "Juniper Static", "", "", 2, 75_000),
            ("violet", "Violet Sundial", "", "", 1, 45_000),
        ]);
        assert_eq!(ranks(&answer.albums), [
            ("glasswork", "Glasswork", "Juniper Static", "", 2, 75_000),
            ("ink", "Ink Harbour", "Violet Sundial", "", 1, 45_000),
        ]);
        assert_eq!(ranks(&answer.playlists), [("night", "Night Drive", "", "", 1, 45_000)]);
        assert_eq!(ranks(&answer.genres), [("", "Indie Folk", "", "", 3, 120_000)]);

        assert_eq!(answer.days.len(), 2);
        assert_eq!(answer.days[0].date.to_string(), "2026-12-01");
        assert_eq!((answer.days[0].plays, answer.days[0].heard_ms), (1, 30_000));
        assert_eq!(answer.days[1].date.to_string(), "2026-12-08");
        assert_eq!((answer.days[1].plays, answer.days[1].heard_ms), (2, 90_000));
        assert_eq!(answer.by_weekday_plays, [0, 3, 0, 0, 0, 0, 0]);
        assert_eq!(answer.by_weekday_heard_ms, [0, 120_000, 0, 0, 0, 0, 0]);
        let mut counts = [0; 24];
        counts[7] = 1;
        counts[19] = 2;
        assert_eq!(answer.by_hour_plays, counts);
        let mut milliseconds = [0; 24];
        milliseconds[7] = 30_000;
        milliseconds[19] = 90_000;
        assert_eq!(answer.by_hour_heard_ms, milliseconds);
    }

    /// The five-start Brisbane account for shared December presentation tests.
    pub(crate) fn example_month() -> Lookback {
        read(shared_walk(), query(600))
    }

    fn shared_walk() -> PlayReader {
        let mut reader = PlayReader::new();
        let opener = brisbane("2026-12-01T07:40:00");
        compact(&mut reader, 1, opener, song("intro", "Paper Spark", "", "", PlayedFrom::Queue));
        compact(&mut reader, 2, opener + 8_000, stop(1, 8_000));
        let first = brisbane("2026-12-01T07:42:00");
        compact(&mut reader, 3, first, lantern());
        compact(&mut reader, 4, first + 30_000, stop(3, 30_000));
        let lost = song("lost", "Loose Thread", "", "", PlayedFrom::Queue);
        compact(&mut reader, 5, brisbane("2026-12-01T07:44:00"), lost);

        let night = PlayedFrom::Playlist { id: "night".into() };
        detailed(
            &mut reader, 1, 6, "2026-12-08T19:00:00",
            song("copper", "Copper Rain", "Juniper Static", "Glasswork", night),
            StartFacts {
                source_name: Some("Night Drive".into()),
                ..credits("juniper", "Juniper Static", "glasswork")
            },
            45_000,
        );
        detailed(
            &mut reader, 1, 8, "2026-12-08T19:02:00",
            song("tidal", "Tidal Window", "Violet Sundial", "Ink Harbour", PlayedFrom::Queue),
            credits("violet", "Violet Sundial", "ink"), 45_000,
        );
        reader
    }

    fn read(reader: PlayReader, query: Query) -> Lookback {
        let plays = reader.finish();
        let first_ms = plays.first().map(|p| p.started_at_ms);
        lookback::tally(&plays, query, first_ms, 0, None)
    }

    type RankFields<'a> = (&'a str, &'a str, &'a str, &'a str, u64, u64);

    fn ranks(rows: &[Rank]) -> Vec<RankFields<'_>> {
        rows.iter().map(|r| (
            r.key.as_str(), r.name.as_str(), r.detail.as_str(), r.album.as_str(), r.plays, r.heard_ms,
        )).collect()
    }

    fn brisbane(local: &str) -> u64 {
        DateTime::parse_from_rfc3339(&format!("{local}+10:00")).unwrap().timestamp_millis() as u64
    }

    fn id(n: u8) -> EventId {
        EventId::from_bytes([n; 16])
    }

    fn placed(n: u8, at: u64, kind: Kind) -> Placed {
        Record::new(id(n), at, kind).unwrap().place(u64::from(n)).unwrap()
    }

    fn compact(reader: &mut PlayReader, n: u8, at: u64, kind: Kind) {
        let line = String::from_utf8(placed(n, at, kind).line().unwrap()).unwrap();
        let row = StoredRow::compact(DeviceId::new(1).unwrap(), &line);
        assert_eq!(reader.observe(row), RowOutcome::Accepted);
    }

    fn detailed(
        reader: &mut PlayReader, device: u64, n: u8, local: &str,
        kind: Kind, facts: StartFacts, heard_ms: u32,
    ) {
        let device = DeviceId::new(device).unwrap();
        let at = brisbane(local);
        let start = Row::start(&placed(n, at, kind), facts).unwrap();
        let end = placed(n + 1, at + u64::from(heard_ms), stop(n, heard_ms));
        let end = Row::read(&end.line().unwrap()).unwrap();
        for row in [start, end] {
            let stored = StoredRow::recap(device, row.original(), None);
            assert_eq!(reader.observe(stored), RowOutcome::Accepted);
        }
    }

    fn credits(artist_id: &str, artist: &str, album_id: &str) -> StartFacts {
        StartFacts {
            local: LocalTime { offset_min: Some(600), zone: Some("Australia/Brisbane".into()) },
            artists: vec![Credit { id: Some(artist_id.into()), name: artist.into(), mbid: None }],
            album_id: Some(album_id.into()),
            ..StartFacts::default()
        }
    }

    fn lantern() -> Kind {
        song("lantern", "Glass Lantern", "Juniper Static", "Glasswork", PlayedFrom::Queue)
    }

    fn song(song_id: &str, title: &str, artist: &str, album: &str, from: PlayedFrom) -> Kind {
        Kind::Start {
            song_id: song_id.into(),
            title: title.into(),
            artist: artist.into(),
            album: album.into(),
            genres: vec!["Indie Folk".into()],
            from,
            began: Began::PressedHere,
            sound: Sound::Streamed,
            position_ms: 0,
        }
    }

    fn stop(start: u8, heard_ms: u32) -> Kind {
        stop_at(start, heard_ms, heard_ms)
    }

    fn stop_at(start: u8, heard_ms: u32, position_ms: u32) -> Kind {
        Kind::Stop {
            start: id(start),
            position_ms: Some(position_ms),
            duration_ms: Some(180_000),
            heard_ms: Some(heard_ms),
            why: Stopped::Next,
        }
    }
}

#[cfg(test)]
mod view_tests {
    use super::*;
    use crate::nexus::events::lookback::{
        AlbumCandidate, ArtistCandidate, CountRule, DayTotal, FirstPlay, LibraryCandidates,
        LocalDate, Lookback, PlaylistCandidate, Rank,
    };
    use chrono::DateTime;
    use serde_json::Value as JsonValue;

    fn dec(day: u32) -> LocalDate {
        LocalDate::from_ymd(2026, 12, day).unwrap()
    }

    fn base_lookback() -> Lookback {
        Lookback {
            first_ms: Some(1_796_074_800_000),
            rule: CountRule::Heard30s,
            starts: 0,
            plays: 0,
            heard_ms: 0,
            short_heard: 0,
            unknown_heard: 0,
            unreadable_rows_scanned: 0,
            fallback_local_plays: 0,
            estimated_offset_min: None,
            unique_songs: 0,
            unique_artists: 0,
            unique_albums: 0,
            unique_playlists: 0,
            unique_genres: 0,
            songs: Vec::new(),
            artists: Vec::new(),
            albums: Vec::new(),
            playlists: Vec::new(),
            genres: Vec::new(),
            first_play: None,
            days: Vec::new(),
            by_hour_plays: [0; 24],
            by_hour_heard_ms: [0; 24],
            by_weekday_plays: [0; 7],
            by_weekday_heard_ms: [0; 7],
        }
    }

    fn rank(key: &str, name: &str, detail: &str, album: &str, plays: u64) -> Rank {
        Rank {
            key: key.to_owned(),
            name: name.to_owned(),
            detail: detail.to_owned(),
            album: album.to_owned(),
            plays,
            heard_ms: plays * 30_000,
        }
    }

    fn first_play(day: u32, hour: u8, minute: u8, estimated: bool) -> FirstPlay {
        FirstPlay {
            song_id: "lantern".to_owned(),
            title: "Glass Lantern".to_owned(),
            artist: "Juniper Static".to_owned(),
            album: "Glasswork".to_owned(),
            started_at_ms: 1_796_074_920_000,
            local_date: dec(day),
            local_hour: hour,
            local_minute: minute,
            local_estimated: estimated,
        }
    }

    fn expected_about() -> AboutBlock {
        AboutBlock {
            heading: ABOUT_HEADING.to_owned(),
            lines: ABOUT_LINES.iter().map(|line| (*line).to_owned()).collect(),
        }
    }

    fn rfc3339(ts: &str) -> DateTime<chrono::FixedOffset> {
        DateTime::parse_from_rfc3339(ts).unwrap()
    }

    fn assert_no_raw_numbers_or_bools(value: &JsonValue, path: &str) {
        match value {
            JsonValue::Null | JsonValue::String(_) => {}
            JsonValue::Bool(b) => panic!("raw boolean at {path}: {b}"),
            JsonValue::Number(n) => panic!("raw number at {path}: {n}"),
            JsonValue::Array(items) => {
                for (i, item) in items.iter().enumerate() {
                    assert_no_raw_numbers_or_bools(item, &format!("{path}[{i}]"));
                }
            }
            JsonValue::Object(map) => {
                for (k, v) in map {
                    assert_no_raw_numbers_or_bools(v, &format!("{path}.{k}"));
                }
            }
        }
    }

    #[test]
    fn zero_short_unknown_and_one_have_distinct_words() {
        let none = LibraryCandidates::default();

        // Loading state.
        let loading = view(None, &none, ViewState::loading());
        assert_eq!(loading.title, TITLE);
        assert_eq!(loading.subtitle, SUBTITLE);
        assert_eq!(loading.rule_note, RULE_NOTE);
        assert_eq!(loading.back_label, BACK_LABEL);
        assert_eq!(loading.refresh_label, REFRESH_LABEL);
        assert_eq!(loading.status, PageStatus::Loading);
        assert_eq!(loading.status_message.as_deref(), Some(LOADING_MESSAGE));
        assert!(loading.blocks.is_empty());
        assert!(loading.pending_sections.is_empty());
        assert!(loading.about.is_none());

        // Failed state never shows zero.
        let failed = view(None, &none, ViewState::failed());
        assert_eq!(failed.status, PageStatus::Error);
        assert_eq!(failed.status_message.as_deref(), Some(ERROR_MESSAGE));
        assert!(failed.empty_message.is_none());
        assert!(failed.blocks.is_empty());
        assert!(failed.about.is_none());

        // Wrong rule, missing answer on Ready, or out-of-month date are rejected as Error.
        let wrong_rule = Lookback { rule: CountRule::AllStarts, ..base_lookback() };
        assert_eq!(view(Some(&wrong_rule), &none, ViewState::default()).status, PageStatus::Error);
        assert_eq!(view(None, &none, ViewState::default()).status, PageStatus::Error);
        let bad_day = Lookback {
            plays: 1,
            starts: 1,
            heard_ms: 30_000,
            first_play: Some(FirstPlay {
                local_date: LocalDate::from_ymd(2027, 1, 1).unwrap(),
                ..first_play(1, 7, 42, false)
            }),
            days: vec![DayTotal {
                date: LocalDate::from_ymd(2027, 1, 1).unwrap(),
                plays: 1,
                heard_ms: 30_000,
            }],
            ..base_lookback()
        };
        assert_eq!(view(Some(&bad_day), &none, ViewState::default()).status, PageStatus::Error);

        // Zero state 1: no recorded starts.
        let no_starts = view(Some(&base_lookback()), &none, ViewState::default());
        assert_eq!(no_starts.status, PageStatus::Empty);
        assert_eq!(no_starts.empty_message.as_deref(), Some(EMPTY_NO_STARTS));
        assert!(no_starts.empty_notes.is_empty());
        assert!(no_starts.notices.is_empty());
        assert!(no_starts.blocks.is_empty());
        assert!(no_starts.pending_sections.is_empty());
        assert_eq!(no_starts.about, Some(expected_about()));

        // Zero state 2: starts, all measured short.
        let short_only = Lookback { starts: 2, short_heard: 2, ..base_lookback() };
        let short_view = view(Some(&short_only), &none, ViewState::default());
        assert_eq!(short_view.status, PageStatus::Empty);
        assert_eq!(short_view.empty_message.as_deref(), Some(EMPTY_SHORT_ONLY));
        assert_eq!(short_view.empty_notes, vec!["2 starts were under 30 seconds."]);
        assert_eq!(short_view.about, Some(expected_about()));

        // Zero state 3: some/all unmeasured, plus unreadable history notice ahead of result.
        let unknown = Lookback {
            starts: 2,
            short_heard: 1,
            unknown_heard: 1,
            unreadable_rows_scanned: 4,
            ..base_lookback()
        };
        let unknown_view = view(Some(&unknown), &none, ViewState::default());
        assert_eq!(unknown_view.status, PageStatus::Empty);
        assert_eq!(unknown_view.notices, vec![UNREADABLE_HISTORY_NOTICE]);
        assert_eq!(unknown_view.empty_message.as_deref(), Some(EMPTY_UNCONFIRMED));
        assert_eq!(
            unknown_view.empty_notes,
            vec!["1 start was under 30 seconds.", "Time heard was missing for 1 start."]
        );
        assert_eq!(unknown_view.about, Some(expected_about()));

        // One-play mode: seconds (< 1 min), blank title -> "Unknown song", blank artist omitted,
        // retained album ID without title -> "Unknown album", playlist fallback -> unavailable,
        // zero artists -> "No artist details", A only + About, no lists or charts.
        let one_play = Lookback {
            starts: 4,
            plays: 1,
            heard_ms: 45_000,
            short_heard: 1,
            unknown_heard: 2,
            fallback_local_plays: 1,
            unique_songs: 1,
            unique_artists: 0,
            unique_albums: 1,
            unique_playlists: 1,
            unique_genres: 1,
            songs: vec![rank("s1", "", "", "", 1)],
            albums: vec![rank("alb-1", "", "", "", 1)],
            playlists: vec![rank("pl-1", "", "", "", 1)],
            genres: vec![rank("", "Indie Folk", "", "", 1)],
            first_play: Some(FirstPlay {
                song_id: "s1".to_owned(),
                title: String::new(),
                artist: String::new(),
                album: String::new(),
                started_at_ms: 1_796_074_920_000,
                local_date: dec(1),
                local_hour: 7,
                local_minute: 42,
                local_estimated: true,
            }),
            days: vec![DayTotal { date: dec(1), plays: 1, heard_ms: 45_000 }],
            ..base_lookback()
        };
        let one_view = view(Some(&one_play), &none, ViewState::default());
        assert_eq!(one_view.status, PageStatus::Ready);
        assert!(one_view.pending_sections.is_empty());
        assert_eq!(one_view.about, Some(expected_about()));
        assert_eq!(one_view.blocks.len(), 1);
        let Block::Overview(ov) = &one_view.blocks[0] else {
            panic!("expected OverviewBlock");
        };
        assert_eq!(ov.first_song.heading, YOUR_SONG_HEADING);
        assert_eq!(ov.first_song.title, UNKNOWN_SONG);
        assert_eq!(ov.first_song.artist, None);
        assert_eq!(ov.first_song.album.as_deref(), Some(UNKNOWN_ALBUM));
        assert_eq!(ov.first_song.playlist.as_deref(), Some(super::super::stats::UNNAMED_PLAYLIST));
        assert_eq!(ov.first_song.when, "Tue 1 Dec, about 7:42 am");
        assert_eq!(
            ov.figures,
            vec![
                Figure { value: Some("1".into()), label: "play".into(), spoken: "1 play".into() },
                Figure {
                    value: Some("45".into()),
                    label: "seconds listened".into(),
                    spoken: "45 seconds listened".into(),
                },
                Figure { value: Some("1".into()), label: "song".into(), spoken: "1 song".into() },
                Figure {
                    value: None,
                    label: NO_ARTIST_DETAILS.into(),
                    spoken: NO_ARTIST_DETAILS.into(),
                },
                Figure { value: Some("1".into()), label: "album".into(), spoken: "1 album".into() },
                Figure {
                    value: Some("1".into()),
                    label: "playlist".into(),
                    spoken: "1 playlist".into(),
                },
            ]
        );
        assert_eq!(
            ov.notes,
            vec![
                TIME_APPROXIMATE_NOTE,
                "Local time was estimated for 1 play.",
                EARLIER_PLAYS_GROUPING_NOTE,
                "1 start was under 30 seconds.",
                "Time heard was missing for 2 starts.",
            ]
        );

        // One-play mode with 1 minute, no album, 0 playlists, and live playlist rename check.
        let one_min = Lookback {
            starts: 1,
            plays: 1,
            heard_ms: 60_000,
            unique_songs: 1,
            unique_artists: 1,
            unique_albums: 0,
            unique_playlists: 0,
            first_play: Some(FirstPlay { album: String::new(), ..first_play(1, 7, 42, false) }),
            days: vec![DayTotal { date: dec(1), plays: 1, heard_ms: 60_000 }],
            ..base_lookback()
        };
        let one_min_view = view(Some(&one_min), &none, ViewState::default());
        let Block::Overview(ov2) = &one_min_view.blocks[0] else {
            panic!("expected OverviewBlock");
        };
        assert_eq!(ov2.first_song.when, "Tue 1 Dec, 7:42 am");
        assert_eq!(ov2.first_song.album, None);
        assert_eq!(ov2.first_song.playlist, None);
        assert_eq!(ov2.figures[1].value.as_deref(), Some("1"));
        assert_eq!(ov2.figures[1].label, "minute listened");
        assert_eq!(ov2.figures[4].value, None);
        assert_eq!(ov2.figures[4].label, NO_ALBUM_DETAILS);
        assert_eq!(ov2.figures[5].value.as_deref(), Some("0"));
        assert_eq!(ov2.figures[5].label, "playlists");
    }

    #[test]
    fn ties_at_five_are_disclosed() {
        let answer = Lookback {
            starts: 20,
            plays: 20,
            heard_ms: 600_000,
            unique_songs: 6,
            unique_artists: 6,
            unique_albums: 6,
            unique_playlists: 2,
            unique_genres: 1,
            songs: vec![
                rank("s1", "Alpha", "Juniper Static", "Glasswork", 5),
                rank("s2", "Bravo", "Juniper Static", "", 4),
                rank("s3", "Charlie", "", "Glasswork", 3),
                rank("s4", "", "", "", 2),
                rank("s5", "Echo", "Violet Sundial", "Ink Harbour", 2),
                rank("s6", "Foxtrot", "Violet Sundial", "Ink Harbour", 2),
            ],
            artists: vec![
                rank("a1", "Artist One", "", "", 1),
                rank("", "Unique Name", "", "", 1),
                rank("", "Shared Name", "", "", 1),
                rank("a4", "Artist Four", "", "", 1),
                rank("a5", "Artist Five", "", "", 1),
                rank("a6", "Artist Six", "", "", 1),
            ],
            albums: vec![
                rank("alb1", "", "Juniper Static", "", 5),
                rank("", "Unique Album", "Artist One", "", 4),
                rank("", "Ambiguous Album", "Artist One", "", 3),
                rank("alb4", "Album Four", "Artist Four", "", 2),
                rank("alb5", "Album Five", "Artist Five", "", 2),
                rank("alb6", "Album Six", "Artist Six", "", 1),
            ],
            playlists: vec![
                rank("pl-live", "Old Copied Name", "", "", 3),
                rank("pl-gone", "Saved Copy", "", "", 1),
            ],
            genres: vec![rank("", "Indie Folk", "", "", 4)],
            first_play: Some(first_play(8, 19, 0, false)),
            days: vec![
                DayTotal { date: dec(1), plays: 9, heard_ms: 270_000 },
                DayTotal { date: dec(8), plays: 9, heard_ms: 270_000 },
                DayTotal { date: dec(15), plays: 2, heard_ms: 60_000 },
            ],
            ..base_lookback()
        };
        let artists = [
            ArtistCandidate { id: "a1", name: "Artist One" },
            ArtistCandidate { id: "a2", name: "Unique Name" },
            ArtistCandidate { id: "a3a", name: "Shared Name" },
            ArtistCandidate { id: "a3b", name: "Shared Name" },
        ];
        let albums = [
            AlbumCandidate { id: "alb1", title: "Live Title", artist: "Juniper Static" },
            AlbumCandidate { id: "alb2", title: "Unique Album", artist: "Artist One" },
            AlbumCandidate { id: "alb3a", title: "Ambiguous Album", artist: "Artist One" },
            AlbumCandidate { id: "alb3b", title: "Ambiguous Album", artist: "Artist One" },
        ];
        let playlists = [PlaylistCandidate { id: "pl-live", name: "Current Drive" }];
        let candidates =
            LibraryCandidates { artists: &artists, albums: &albums, playlists: &playlists };

        let v = view(Some(&answer), &candidates, ViewState::default());
        assert_eq!(v.status, PageStatus::Ready);

        // Songs: capped at 5, 5th & 6th tie at 2 -> tie footnote only.
        let Block::List(songs) = &v.blocks[1] else { panic!("expected Songs block") };
        assert_eq!(songs.section, ListSection::Songs);
        assert_eq!(songs.rows.len(), 5);
        assert_eq!(songs.rows[0].detail, "Juniper Static • Glasswork");
        assert_eq!(songs.rows[3].name, UNKNOWN_SONG);
        assert_eq!(songs.rows[3].detail, "");
        assert_eq!(songs.footnotes, vec![MORE_TIED_ENTRIES_NOTE]);

        // Artists: capped at 5, all 1 play AND 5th & 6th tie -> both footnotes, plus target rules.
        let Block::List(artists_block) = &v.blocks[2] else { panic!("expected Artists block") };
        assert_eq!(artists_block.section, ListSection::Artists);
        assert_eq!(artists_block.rows.len(), 5);
        assert_eq!(
            artists_block.rows[0].target,
            Some(RowTarget { kind: TargetKind::Artist, id: "a1".into() })
        );
        assert_eq!(
            artists_block.rows[1].target,
            Some(RowTarget { kind: TargetKind::Artist, id: "a2".into() })
        );
        assert_eq!(artists_block.rows[2].target, None);
        assert_eq!(artists_block.footnotes, vec![EACH_ONE_PLAY_NOTE, MORE_TIED_ENTRIES_NOTE]);

        // Albums: 5th (2) > 6th (1) -> no tie note; retained empty title -> "Unknown album" with ID target.
        let Block::List(albums_block) = &v.blocks[3] else { panic!("expected Albums block") };
        assert_eq!(albums_block.section, ListSection::Albums);
        assert_eq!(albums_block.rows.len(), 5);
        assert_eq!(albums_block.rows[0].name, UNKNOWN_ALBUM);
        assert_eq!(
            albums_block.rows[0].target,
            Some(RowTarget { kind: TargetKind::Album, id: "alb1".into() })
        );
        assert_eq!(
            albums_block.rows[1].target,
            Some(RowTarget { kind: TargetKind::Album, id: "alb2".into() })
        );
        assert_eq!(albums_block.rows[2].target, None);
        assert!(albums_block.footnotes.is_empty());

        // Genres: single row -> no "Each had one play." and summary shows "1 genre".
        let Block::List(genres_block) = &v.blocks[4] else { panic!("expected Genres block") };
        assert_eq!(genres_block.section, ListSection::Genres);
        assert_eq!(genres_block.summary.as_deref(), Some("1 genre"));
        assert!(genres_block.footnotes.is_empty());

        // Playlists: live rename + target; deleted playlist keeps copied name and target None.
        let Block::List(playlists_block) = &v.blocks[5] else { panic!("expected Playlists block") };
        assert_eq!(playlists_block.section, ListSection::Playlists);
        assert_eq!(playlists_block.rows[0].name, "Current Drive");
        assert_eq!(
            playlists_block.rows[0].target,
            Some(RowTarget { kind: TargetKind::Playlist, id: "pl-live".into() })
        );
        assert_eq!(playlists_block.rows[1].name, "Saved Copy");
        assert_eq!(playlists_block.rows[1].target, None);

        // Days: 2 days tied at 9 plays.
        let Block::Days(days_block) = &v.blocks[6] else { panic!("expected Days block") };
        assert_eq!(days_block.lines, vec!["3 days with a play", "2 days tied at 9 plays"]);
        assert_eq!(
            v.pending_sections,
            vec![PendingSection::DaysBars, PendingSection::WhenYouListened]
        );

        // Single active date with several plays: sole summary and F suppressed.
        let one_day = Lookback {
            plays: 3,
            starts: 3,
            heard_ms: 90_000,
            unique_songs: 1,
            songs: vec![rank("s1", "Alpha", "", "", 3)],
            first_play: Some(first_play(8, 19, 0, false)),
            days: vec![DayTotal { date: dec(8), plays: 3, heard_ms: 90_000 }],
            ..base_lookback()
        };
        let one_day_view = view(Some(&one_day), &LibraryCandidates::default(), ViewState::default());
        let Block::Days(one_day_block) = one_day_view.blocks.last().unwrap() else {
            panic!("expected Days block");
        };
        assert_eq!(one_day_block.lines, vec!["Tue 8 Dec · 3 plays"]);
        assert_eq!(one_day_view.pending_sections, vec![PendingSection::DaysBars]);

        // All active dates have 1 play.
        let flat_days = Lookback {
            plays: 2,
            starts: 2,
            heard_ms: 60_000,
            unique_songs: 1,
            songs: vec![rank("s1", "Alpha", "", "", 2)],
            first_play: Some(first_play(1, 7, 42, false)),
            days: vec![
                DayTotal { date: dec(1), plays: 1, heard_ms: 30_000 },
                DayTotal { date: dec(2), plays: 1, heard_ms: 30_000 },
            ],
            ..base_lookback()
        };
        let flat_view = view(Some(&flat_days), &LibraryCandidates::default(), ViewState::default());
        let Block::Days(flat_block) = flat_view.blocks.last().unwrap() else {
            panic!("expected Days block");
        };
        assert_eq!(flat_block.lines, vec!["2 days with a play", ONE_PLAY_EACH_DAY_LINE]);
    }

    #[test]
    fn off_never_changes_the_notice() {
        let open_at = rfc3339("2027-01-05T09:00:00+10:00");
        let eligible = EntrySession::eligible();
        let allow_off = Policy { show_when_recording_off: true, ..Policy::default() };

        // Ineligible session states or held history always hide the entry.
        for bad in [
            EntrySession { signed_in: false, ..eligible },
            EntrySession { verified: false, ..eligible },
            EntrySession { offline: true, ..eligible },
            EntrySession { stats_lookback: false, ..eligible },
        ] {
            assert_eq!(
                entry(&open_at, bad, HistoryState::Open, RecordingState::On, allow_off),
                EntryDecision::Hidden { next_boundary_ms: None }
            );
        }
        assert_eq!(
            entry(&open_at, eligible, HistoryState::Held, RecordingState::On, allow_off),
            EntryDecision::Hidden { next_boundary_ms: None }
        );

        // Pending switch-off and unconfirmed choice state are ALWAYS hidden regardless of policy.
        for state in [RecordingState::SwitchingOff, RecordingState::Unknown] {
            for policy in [Policy::default(), allow_off] {
                assert_eq!(
                    entry(&open_at, eligible, HistoryState::Open, state, policy),
                    EntryDecision::Hidden { next_boundary_ms: None }
                );
            }
        }

        // Default policy hides Off and NotAccepted.
        assert_eq!(
            entry(&open_at, eligible, HistoryState::Open, RecordingState::Off, Policy::default()),
            EntryDecision::Hidden { next_boundary_ms: None }
        );
        assert_eq!(
            entry(
                &open_at,
                eligible,
                HistoryState::Open,
                RecordingState::NotAccepted,
                Policy::default()
            ),
            EntryDecision::Hidden { next_boundary_ms: None }
        );

        // When enabled by policy, Off and NotAccepted open the same private December destination
        // with their exact disclosure notes and no notice acknowledgement.
        assert_eq!(
            entry(&open_at, eligible, HistoryState::Open, RecordingState::Off, allow_off),
            EntryDecision::Shown(Entry {
                label: TITLE.to_owned(),
                note: Some(RECORDING_OFF_NOTE.to_owned()),
                destination: Destination::December2026,
                next_boundary_ms: None,
            })
        );
        assert_eq!(
            entry(&open_at, eligible, HistoryState::Open, RecordingState::NotAccepted, allow_off),
            EntryDecision::Shown(Entry {
                label: TITLE.to_owned(),
                note: Some(NOT_ACCEPTED_NOTE.to_owned()),
                destination: Destination::December2026,
                next_boundary_ms: None,
            })
        );

        // Rendering the view while Off or NotAccepted places the exact notice above A and keeps
        // the About disclosure and figures intact without mutating any state.
        let sample = super::example_month();
        let none = LibraryCandidates::default();
        let on_view = view(Some(&sample), &none, ViewState::ready(RecordingState::On, allow_off));
        let off_view = view(Some(&sample), &none, ViewState::ready(RecordingState::Off, allow_off));
        let unaccepted_view =
            view(Some(&sample), &none, ViewState::ready(RecordingState::NotAccepted, allow_off));

        assert!(on_view.notices.is_empty());
        assert_eq!(off_view.notices, vec![RECORDING_OFF_NOTE]);
        assert_eq!(unaccepted_view.notices, vec![NOT_ACCEPTED_NOTE]);
        assert_eq!(off_view.about, on_view.about);
        assert_eq!(unaccepted_view.about, on_view.about);
        assert_eq!(off_view.blocks, on_view.blocks);
        assert_eq!(unaccepted_view.blocks, on_view.blocks);
    }

    #[test]
    fn window_uses_viewer_clock() {
        let eligible = EntrySession::eligible();
        let policy = Policy::default();

        // Same UTC instant 2027-01-02T02:00:00Z: noon in Brisbane (+10), 2am in UTC, 6pm Jan 1 in LA (-8).
        let brisbane_open = rfc3339("2027-01-02T12:00:00+10:00");
        let utc_same_instant = rfc3339("2027-01-02T02:00:00+00:00");
        let la_same_instant = rfc3339("2027-01-01T18:00:00-08:00");
        assert_eq!(brisbane_open.timestamp_millis(), utc_same_instant.timestamp_millis());
        assert_eq!(brisbane_open.timestamp_millis(), la_same_instant.timestamp_millis());

        assert_eq!(
            entry(&brisbane_open, eligible, HistoryState::Open, RecordingState::On, policy),
            EntryDecision::Shown(Entry {
                label: TITLE.to_owned(),
                note: None,
                destination: Destination::December2026,
                next_boundary_ms: None,
            })
        );
        assert_eq!(
            entry(&utc_same_instant, eligible, HistoryState::Open, RecordingState::On, policy),
            EntryDecision::Hidden {
                next_boundary_ms: Some(rfc3339("2027-01-02T12:00:00+00:00").timestamp_millis() as u64),
            }
        );
        assert_eq!(
            entry(&la_same_instant, eligible, HistoryState::Open, RecordingState::On, policy),
            EntryDecision::Hidden {
                next_boundary_ms: Some(rfc3339("2027-01-02T12:00:00-08:00").timestamp_millis() as u64),
            }
        );

        // One second before local noon is still hidden with next boundary at local noon.
        let one_sec_before = rfc3339("2027-01-02T11:59:59+10:00");
        assert_eq!(
            entry(&one_sec_before, eligible, HistoryState::Open, RecordingState::On, policy),
            EntryDecision::Hidden {
                next_boundary_ms: Some(brisbane_open.timestamp_millis() as u64),
            }
        );

        // With January closing enabled, expiry also follows the viewer's local clock.
        let closing = Policy { close_after_january: true, ..Policy::default() };
        let last_sec_jan = rfc3339("2027-01-31T23:59:59+10:00");
        let feb_brisbane = rfc3339("2027-02-01T00:00:00+10:00");
        let same_utc_honolulu = rfc3339("2027-01-31T04:00:00-10:00");
        assert_eq!(feb_brisbane.timestamp_millis(), same_utc_honolulu.timestamp_millis());

        assert_eq!(
            entry(&last_sec_jan, eligible, HistoryState::Open, RecordingState::On, closing),
            EntryDecision::Shown(Entry {
                label: TITLE.to_owned(),
                note: None,
                destination: Destination::December2026,
                next_boundary_ms: Some(feb_brisbane.timestamp_millis() as u64),
            })
        );
        assert_eq!(
            entry(&feb_brisbane, eligible, HistoryState::Open, RecordingState::On, closing),
            EntryDecision::Hidden { next_boundary_ms: None }
        );
        assert_eq!(
            entry(&same_utc_honolulu, eligible, HistoryState::Open, RecordingState::On, closing),
            EntryDecision::Shown(Entry {
                label: TITLE.to_owned(),
                note: None,
                destination: Destination::December2026,
                next_boundary_ms: Some(
                    rfc3339("2027-02-01T00:00:00-10:00").timestamp_millis() as u64
                ),
            })
        );
    }

    #[test]
    fn example_month_view_matches_golden_blocks() {
        let answer = super::example_month();
        let got = view(Some(&answer), &LibraryCandidates::default(), ViewState::default());

        let expected = DecemberView {
            title: TITLE.to_owned(),
            subtitle: SUBTITLE.to_owned(),
            rule_note: RULE_NOTE.to_owned(),
            back_label: BACK_LABEL.to_owned(),
            refresh_label: REFRESH_LABEL.to_owned(),
            status: PageStatus::Ready,
            status_message: None,
            notices: Vec::new(),
            empty_message: None,
            empty_notes: Vec::new(),
            blocks: vec![
                Block::Overview(OverviewBlock {
                    first_song: FirstSongCard {
                        heading: FIRST_SONG_HEADING.to_owned(),
                        title: "Glass Lantern".to_owned(),
                        artist: Some("Juniper Static".to_owned()),
                        album: None,
                        playlist: None,
                        when: "Tue 1 Dec, about 7:42 am".to_owned(),
                        spoken: "First song: Glass Lantern by Juniper Static, Tue 1 Dec, about 7:42 am"
                            .to_owned(),
                    },
                    figures: vec![
                        Figure {
                            value: Some("3".to_owned()),
                            label: "plays".to_owned(),
                            spoken: "3 plays".to_owned(),
                        },
                        Figure {
                            value: Some("2".to_owned()),
                            label: "minutes listened".to_owned(),
                            spoken: "2 minutes listened".to_owned(),
                        },
                        Figure {
                            value: Some("3".to_owned()),
                            label: "songs".to_owned(),
                            spoken: "3 songs".to_owned(),
                        },
                        Figure {
                            value: Some("2".to_owned()),
                            label: "artists".to_owned(),
                            spoken: "2 artists".to_owned(),
                        },
                        Figure {
                            value: Some("2".to_owned()),
                            label: "albums".to_owned(),
                            spoken: "2 albums".to_owned(),
                        },
                        Figure {
                            value: Some("1".to_owned()),
                            label: "playlist".to_owned(),
                            spoken: "1 playlist".to_owned(),
                        },
                    ],
                    notes: vec![
                        TIME_APPROXIMATE_NOTE.to_owned(),
                        "Local time was estimated for 1 play.".to_owned(),
                        EARLIER_PLAYS_GROUPING_NOTE.to_owned(),
                        "1 start was under 30 seconds.".to_owned(),
                        "Time heard was missing for 1 start.".to_owned(),
                    ],
                }),
                Block::List(ListBlock {
                    section: ListSection::Songs,
                    heading: SONGS_HEADING.to_owned(),
                    summary: None,
                    note: SONGS_NOTE.to_owned(),
                    rows: vec![
                        ListRow {
                            name: "Copper Rain".to_owned(),
                            detail: "Juniper Static • Glasswork".to_owned(),
                            count: "1 play".to_owned(),
                            target: Some(RowTarget {
                                kind: TargetKind::Song,
                                id: "copper".to_owned(),
                            }),
                            spoken: "Copper Rain, Juniper Static, Glasswork, 1 play".to_owned(),
                        },
                        ListRow {
                            name: "Glass Lantern".to_owned(),
                            detail: "Juniper Static • Glasswork".to_owned(),
                            count: "1 play".to_owned(),
                            target: Some(RowTarget {
                                kind: TargetKind::Song,
                                id: "lantern".to_owned(),
                            }),
                            spoken: "Glass Lantern, Juniper Static, Glasswork, 1 play".to_owned(),
                        },
                        ListRow {
                            name: "Tidal Window".to_owned(),
                            detail: "Violet Sundial • Ink Harbour".to_owned(),
                            count: "1 play".to_owned(),
                            target: Some(RowTarget {
                                kind: TargetKind::Song,
                                id: "tidal".to_owned(),
                            }),
                            spoken: "Tidal Window, Violet Sundial, Ink Harbour, 1 play".to_owned(),
                        },
                    ],
                    footnotes: vec![EACH_ONE_PLAY_NOTE.to_owned()],
                }),
                Block::List(ListBlock {
                    section: ListSection::Artists,
                    heading: ARTISTS_HEADING.to_owned(),
                    summary: None,
                    note: ARTISTS_NOTE.to_owned(),
                    rows: vec![
                        ListRow {
                            name: "Juniper Static".to_owned(),
                            detail: String::new(),
                            count: "2 plays".to_owned(),
                            target: None,
                            spoken: "Juniper Static, 2 plays".to_owned(),
                        },
                        ListRow {
                            name: "Violet Sundial".to_owned(),
                            detail: String::new(),
                            count: "1 play".to_owned(),
                            target: None,
                            spoken: "Violet Sundial, 1 play".to_owned(),
                        },
                    ],
                    footnotes: Vec::new(),
                }),
                Block::List(ListBlock {
                    section: ListSection::Albums,
                    heading: ALBUMS_HEADING.to_owned(),
                    summary: None,
                    note: ALBUMS_NOTE.to_owned(),
                    rows: vec![
                        ListRow {
                            name: "Glasswork".to_owned(),
                            detail: "Juniper Static".to_owned(),
                            count: "2 plays".to_owned(),
                            target: None,
                            spoken: "Glasswork, Juniper Static, 2 plays".to_owned(),
                        },
                        ListRow {
                            name: "Ink Harbour".to_owned(),
                            detail: "Violet Sundial".to_owned(),
                            count: "1 play".to_owned(),
                            target: None,
                            spoken: "Ink Harbour, Violet Sundial, 1 play".to_owned(),
                        },
                    ],
                    footnotes: Vec::new(),
                }),
                Block::List(ListBlock {
                    section: ListSection::Genres,
                    heading: GENRES_HEADING.to_owned(),
                    summary: Some("1 genre".to_owned()),
                    note: GENRES_NOTE.to_owned(),
                    rows: vec![ListRow {
                        name: "Indie Folk".to_owned(),
                        detail: String::new(),
                        count: "3 plays".to_owned(),
                        target: Some(RowTarget {
                            kind: TargetKind::Genre,
                            id: "Indie Folk".to_owned(),
                        }),
                        spoken: "Indie Folk, 3 plays".to_owned(),
                    }],
                    footnotes: Vec::new(),
                }),
                Block::List(ListBlock {
                    section: ListSection::Playlists,
                    heading: PLAYLISTS_HEADING.to_owned(),
                    summary: None,
                    note: PLAYLISTS_NOTE.to_owned(),
                    rows: vec![ListRow {
                        name: "Night Drive".to_owned(),
                        detail: String::new(),
                        count: "1 play".to_owned(),
                        target: None,
                        spoken: "Night Drive, 1 play".to_owned(),
                    }],
                    footnotes: Vec::new(),
                }),
                Block::Days(DaysBlock {
                    heading: DAYS_HEADING.to_owned(),
                    lines: vec![
                        "2 days with a play".to_owned(),
                        "Most plays on Tue 8 Dec · 2 plays".to_owned(),
                    ],
                    notes: vec![
                        DAYS_GAP_NOTE.to_owned(),
                        "Local time was estimated for 1 play.".to_owned(),
                    ],
                    spoken: "Days you listened. 2 days with a play. Most plays on Tue 8 Dec · 2 plays. A gap means no play was recorded for that day. Local time was estimated for 1 play."
                        .to_owned(),
                }),
            ],
            pending_sections: vec![PendingSection::DaysBars, PendingSection::WhenYouListened],
            about: Some(expected_about()),
            accessible_summary: "Your December 2026. 3 plays, 2 minutes listened. First song: Glass Lantern by Juniper Static, Tue 1 Dec, about 7:42 am"
                .to_owned(),
        };

        assert_eq!(got, expected);
    }

    #[test]
    fn policy_choices_toggle_recording_off_january_close_and_longest_run() {
        let default = Policy::default();
        assert_eq!(
            default,
            Policy {
                show_when_recording_off: false,
                close_after_january: false,
                show_longest_run: false,
            }
        );

        let eligible = EntrySession::eligible();
        let feb = rfc3339("2027-02-01T00:00:00+10:00");

        // Default keeps entry open past January; flipping close_after_january removes it.
        assert!(matches!(
            entry(&feb, eligible, HistoryState::Open, RecordingState::On, default),
            EntryDecision::Shown(Entry { next_boundary_ms: None, .. })
        ));
        assert_eq!(
            entry(
                &feb,
                eligible,
                HistoryState::Open,
                RecordingState::On,
                Policy { close_after_january: true, ..default }
            ),
            EntryDecision::Hidden { next_boundary_ms: None }
        );

        // Flipping show_when_recording_off opens Off and NotAccepted.
        let open_jan = rfc3339("2027-01-10T10:00:00+10:00");
        assert!(matches!(
            entry(
                &open_jan,
                eligible,
                HistoryState::Open,
                RecordingState::Off,
                Policy { show_when_recording_off: true, ..default }
            ),
            EntryDecision::Shown(_)
        ));

        // Longest run: default omits it; enabled omits runs < 2; formats unique & tied runs.
        let with_run = Policy { show_longest_run: true, ..default };
        let none = LibraryCandidates::default();

        // Non-consecutive dates (example_month: 1 Dec and 8 Dec) never emit a run.
        let sample_with_run =
            view(Some(&super::example_month()), &none, ViewState::ready(RecordingState::On, with_run));
        let Block::Days(sample_days) = sample_with_run.blocks.last().unwrap() else {
            panic!("expected Days block");
        };
        assert_eq!(sample_days.lines.len(), 2);

        // Unique 4-day run 8–11 Dec.
        let four_run = Lookback {
            starts: 5,
            plays: 5,
            heard_ms: 150_000,
            unique_songs: 1,
            songs: vec![rank("s1", "Alpha", "", "", 5)],
            first_play: Some(first_play(8, 10, 0, false)),
            days: vec![
                DayTotal { date: dec(8), plays: 2, heard_ms: 60_000 },
                DayTotal { date: dec(9), plays: 1, heard_ms: 30_000 },
                DayTotal { date: dec(10), plays: 1, heard_ms: 30_000 },
                DayTotal { date: dec(11), plays: 1, heard_ms: 30_000 },
            ],
            ..base_lookback()
        };
        let off_run_view = view(Some(&four_run), &none, ViewState::default());
        let Block::Days(off_days) = off_run_view.blocks.last().unwrap() else {
            panic!("expected Days block");
        };
        assert_eq!(off_days.lines.len(), 2);

        let on_run_view =
            view(Some(&four_run), &none, ViewState::ready(RecordingState::On, with_run));
        let Block::Days(on_days) = on_run_view.blocks.last().unwrap() else {
            panic!("expected Days block");
        };
        assert_eq!(
            on_days.lines,
            vec![
                "4 days with a play",
                "Most plays on Tue 8 Dec · 2 plays",
                "Longest run · 4 days, 8–11 Dec",
            ]
        );

        // Tied 3-day runs 2–4 Dec and 10–12 Dec -> earliest start wins with "(tied)".
        let tied_run = Lookback {
            starts: 6,
            plays: 6,
            heard_ms: 180_000,
            unique_songs: 1,
            songs: vec![rank("s1", "Alpha", "", "", 6)],
            first_play: Some(first_play(2, 10, 0, false)),
            days: vec![
                DayTotal { date: dec(2), plays: 1, heard_ms: 30_000 },
                DayTotal { date: dec(3), plays: 1, heard_ms: 30_000 },
                DayTotal { date: dec(4), plays: 1, heard_ms: 30_000 },
                DayTotal { date: dec(10), plays: 1, heard_ms: 30_000 },
                DayTotal { date: dec(11), plays: 1, heard_ms: 30_000 },
                DayTotal { date: dec(12), plays: 1, heard_ms: 30_000 },
            ],
            ..base_lookback()
        };
        let tied_view =
            view(Some(&tied_run), &none, ViewState::ready(RecordingState::On, with_run));
        let Block::Days(tied_days) = tied_view.blocks.last().unwrap() else {
            panic!("expected Days block");
        };
        assert_eq!(
            tied_days.lines,
            vec![
                "6 days with a play",
                ONE_PLAY_EACH_DAY_LINE,
                "Longest run · 3 days, 2–4 Dec (tied)",
            ]
        );
    }

    #[test]
    fn december_view_json_round_trips_with_final_values_only() {
        let none = LibraryCandidates::default();
        let sample = super::example_month();
        let empty = base_lookback();
        let views = [
            view(Some(&sample), &none, ViewState::default()),
            view(Some(&empty), &none, ViewState::default()),
            view(None, &none, ViewState::loading()),
            view(None, &none, ViewState::failed()),
        ];
        assert_eq!(views[0].status, PageStatus::Ready);
        assert_eq!(views[1].status, PageStatus::Empty);
        assert_eq!(views[2].status, PageStatus::Loading);
        assert_eq!(views[3].status, PageStatus::Error);

        for v in views {
            let encoded = serde_json::to_string(&v).unwrap();
            let decoded: DecemberView = serde_json::from_str(&encoded).unwrap();
            assert_eq!(decoded, v);

            let raw: JsonValue = serde_json::from_str(&encoded).unwrap();
            assert_no_raw_numbers_or_bools(&raw, "DecemberView");
        }

        // EntryDecision also round-trips cleanly.
        let shown = entry(
            &rfc3339("2027-01-02T12:00:00+10:00"),
            EntrySession::eligible(),
            HistoryState::Open,
            RecordingState::On,
            Policy { close_after_january: true, ..Policy::default() },
        );
        let hidden = entry(
            &rfc3339("2027-01-02T11:59:59+10:00"),
            EntrySession::eligible(),
            HistoryState::Open,
            RecordingState::On,
            Policy::default(),
        );
        for decision in [shown, hidden] {
            let encoded = serde_json::to_string(&decision).unwrap();
            let decoded: EntryDecision = serde_json::from_str(&encoded).unwrap();
            assert_eq!(decoded, decision);
        }
    }
}
