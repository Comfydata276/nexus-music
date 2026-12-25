//! The December 2026 listening recap.

use std::fmt;

use chrono::{DateTime, Datelike, NaiveDate, NaiveDateTime, TimeDelta, TimeZone};
use serde::{Deserialize, Serialize};

use super::habits;
use super::lookback::{
    self, CountRule, DayTotal, FirstPlay, LibraryCandidates, LocalDate, Lookback, Query,
};
use super::stats::{self, grouped};

pub const TITLE: &str = "Your December 2026";
pub const SUBTITLE: &str = "1–31 December · Plays recorded on this account";
pub const RULE_NOTE: &str =
    "A play counts once you've heard 30 seconds. Your stats counts every start.";
pub const BACK_LABEL: &str = "Back";
pub const REFRESH_LABEL: &str = "Refresh";
pub const LOADING_MESSAGE: &str = "Getting your December plays…";
pub const ERROR_MESSAGE: &str = "Couldn't get your December plays. Choose Refresh to try again.";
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
pub const TIME_APPROXIMATE_ONE_PLAY_NOTE: &str =
    "Listening time is approximate and includes only this play.";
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
pub const PLAYLISTS_NOTE: &str =
    "A play counts here if it started from a playlist. Names can change.";
pub const MORE_TIED_ENTRIES_NOTE: &str = "More entries had the same count.";
pub const EACH_ONE_PLAY_NOTE: &str = "Each had one play.";
pub const DAYS_HEADING: &str = "Days you listened";
pub const ONE_PLAY_EACH_DAY_LINE: &str = "1 play on each of those days.";
pub const DAYS_GAP_NOTE: &str = "A gap means no play was recorded for that day.";
pub const HABITS_HEADING: &str = "When you listened";
pub const HABITS_LOCAL_TIME_NOTE: &str = "Each play goes by the local time it started.";
pub const WEEKDAY_HEADING: &str = "By day of the week";
pub const HOUR_HEADING: &str = "By time of day";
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
    /// Offer the entry at all. Off in 1.x: its server starts empty, and these pages are of
    /// December 2026 alone. The pages stay for a later year's to grow from.
    pub offered: bool,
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
            offered: false,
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
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FirstSongCard {
    pub heading: String,
    pub title: String,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub playlist: Option<String>,
    pub when: String,
    pub spoken: String,
}

impl fmt::Debug for FirstSongCard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("FirstSongCard(..)")
    }
}

/// One headline figure in Block A.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Figure {
    pub value: Option<String>,
    pub label: String,
    pub spoken: String,
}

impl fmt::Debug for Figure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Figure(..)")
    }
}

/// Block A: first song, headline totals, and coverage notes.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverviewBlock {
    pub first_song: FirstSongCard,
    pub figures: Vec<Figure>,
    pub notes: Vec<String>,
}

impl fmt::Debug for OverviewBlock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("OverviewBlock(..)")
    }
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

/// Kind of navigation or cover lookup key on a [`ListRow`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetKind {
    Song,
    Artist,
    Album,
    Genre,
    Playlist,
}

/// Lookup key for an app's existing Stats action or cover lookup.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RowTarget {
    pub kind: TargetKind,
    pub id: String,
}

impl fmt::Debug for RowTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RowTarget(..)")
    }
}

/// One row in Blocks B–D with final display text and optional lookup target.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListRow {
    pub name: String,
    pub detail: String,
    pub count: String,
    pub target: Option<RowTarget>,
    pub spoken: String,
}

impl fmt::Debug for ListRow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ListRow(..)")
    }
}

/// One ranked list block (Blocks B–D), capped at five rows.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListBlock {
    pub section: ListSection,
    pub heading: String,
    pub summary: Option<String>,
    pub note: String,
    pub rows: Vec<ListRow>,
    pub footnotes: Vec<String>,
}

impl fmt::Debug for ListBlock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ListBlock(..)")
    }
}

/// One bar in a December chart (Blocks E and F).
/// Heights use S6's shared `0..=habits::HEIGHT_MAX` (`0..=64`) scale; zero means zero plays.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChartBar {
    pub tick: String,
    pub height: u8,
    pub emphasis: bool,
    pub spoken: String,
}

impl fmt::Debug for ChartBar {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ChartBar(..)")
    }
}

/// Block E ("Days you listened"): 31 day bars across 1–31 December plus summary text.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaysBlock {
    pub heading: String,
    pub bars: Vec<ChartBar>,
    pub lines: Vec<String>,
    pub notes: Vec<String>,
    pub spoken: String,
}

impl fmt::Debug for DaysBlock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("DaysBlock(..)")
    }
}

/// One distribution chart inside Block F ("When you listened").
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HabitSeries {
    pub heading: String,
    pub summary: String,
    pub bars: Vec<ChartBar>,
    pub spoken: String,
}

impl fmt::Debug for HabitSeries {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("HabitSeries(..)")
    }
}

/// Block F ("When you listened"): weekday (7) and hour (24) charts.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HabitsBlock {
    pub heading: String,
    pub notes: Vec<String>,
    pub charts: Vec<HabitSeries>,
    pub spoken: String,
}

impl fmt::Debug for HabitsBlock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("HabitsBlock(..)")
    }
}

/// One ordered block on the December page.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Block {
    Overview(OverviewBlock),
    List(ListBlock),
    Days(DaysBlock),
    Habits(HabitsBlock),
}

impl fmt::Debug for Block {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Block(..)")
    }
}

/// Footnote block always shown on `Ready` and `Empty` views.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AboutBlock {
    pub heading: String,
    pub lines: Vec<String>,
}

/// Final, decision-free model for "Your December 2026" shared by Windows and Android.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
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
    pub about: Option<AboutBlock>,
    pub accessible_summary: String,
}

impl fmt::Debug for DecemberView {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("DecemberView(..)")
    }
}

const LIST_LIMIT: usize = 5;

fn dec_start() -> LocalDate {
    LocalDate::from_ymd(2026, 12, 1).expect("2026-12-01 is a valid LocalDate")
}

fn dec_end() -> LocalDate {
    LocalDate::from_ymd(2026, 12, 31).expect("2026-12-31 is a valid LocalDate")
}

fn open_local_time() -> NaiveDateTime {
    NaiveDate::from_ymd_opt(2027, 1, 2)
        .and_then(|d| d.and_hms_opt(12, 0, 0))
        .expect("2027-01-02 12:00:00 is valid")
}

fn close_local_time() -> NaiveDateTime {
    NaiveDate::from_ymd_opt(2027, 2, 1)
        .and_then(|d| d.and_hms_opt(0, 0, 0))
        .expect("2027-02-01 00:00:00 is valid")
}

fn local_instant_ms<T: TimeZone>(local: NaiveDateTime, zone: &T) -> Option<u64> {
    // Offset changes (DST) can skip a local wall-clock instant; advance by minutes until valid.
    (0..=1_440)
        .find_map(|minute| {
            let candidate = local.checked_add_signed(TimeDelta::minutes(minute))?;
            zone.from_local_datetime(&candidate).earliest()
        })
        .and_then(|at| u64::try_from(at.timestamp_millis()).ok())
}

/// Decide whether the December entry row appears in "Your stats" for this viewer.
pub fn entry<T: TimeZone>(
    now: &DateTime<T>,
    session: EntrySession,
    history: HistoryState,
    recording: RecordingState,
    policy: Policy,
) -> EntryDecision {
    if !policy.offered
        || !session.signed_in
        || !session.verified
        || session.offline
        || !session.stats_lookback
        || history != HistoryState::Open
    {
        return EntryDecision::Hidden { next_boundary_ms: None };
    }

    let note = match recording {
        RecordingState::On => None,
        RecordingState::Off if policy.show_when_recording_off => {
            Some(RECORDING_OFF_NOTE.to_owned())
        }
        RecordingState::NotAccepted if policy.show_when_recording_off => {
            Some(NOT_ACCEPTED_NOTE.to_owned())
        }
        RecordingState::Off
        | RecordingState::NotAccepted
        | RecordingState::SwitchingOff
        | RecordingState::Unknown => return EntryDecision::Hidden { next_boundary_ms: None },
    };

    let local = now.naive_local();
    let zone = now.timezone();
    let open = open_local_time();
    if local < open {
        return EntryDecision::Hidden { next_boundary_ms: local_instant_ms(open, &zone) };
    }

    let close = close_local_time();
    if policy.close_after_january && local >= close {
        return EntryDecision::Hidden { next_boundary_ms: None };
    }

    let next_boundary_ms =
        if policy.close_after_january { local_instant_ms(close, &zone) } else { None };

    EntryDecision::Shown(Entry {
        label: TITLE.to_owned(),
        note,
        destination: Destination::December2026,
        next_boundary_ms,
    })
}

/// Project an optional [`Lookback`] answer, app library candidates, and pure view state into
/// final display values for "Your December 2026".
pub fn view(
    answer: Option<&Lookback>,
    candidates: &LibraryCandidates<'_>,
    state: ViewState,
) -> DecemberView {
    match state.phase {
        ViewPhase::Loading => {
            return shell_view(
                PageStatus::Loading,
                Some(LOADING_MESSAGE.to_owned()),
                format!("{TITLE}. {LOADING_MESSAGE}"),
            );
        }
        ViewPhase::Failed => {
            return shell_view(
                PageStatus::Error,
                Some(ERROR_MESSAGE.to_owned()),
                format!("{TITLE}. {ERROR_MESSAGE}"),
            );
        }
        ViewPhase::Ready => {}
    }

    let Some(answer) = answer.filter(|a| is_valid_december_answer(a)) else {
        return shell_view(
            PageStatus::Error,
            Some(ERROR_MESSAGE.to_owned()),
            format!("{TITLE}. {ERROR_MESSAGE}"),
        );
    };

    if answer.plays == 0 {
        let message = if answer.starts == 0 {
            EMPTY_NO_STARTS
        } else if answer.unknown_heard == 0 {
            EMPTY_SHORT_ONLY
        } else {
            EMPTY_UNCONFIRMED
        };
        return DecemberView {
            title: TITLE.to_owned(),
            subtitle: SUBTITLE.to_owned(),
            rule_note: RULE_NOTE.to_owned(),
            back_label: BACK_LABEL.to_owned(),
            refresh_label: REFRESH_LABEL.to_owned(),
            status: PageStatus::Empty,
            status_message: None,
            notices: coverage_notices(answer, state.recording),
            empty_message: Some(message.to_owned()),
            empty_notes: short_and_unknown_notes(answer),
            blocks: Vec::new(),
            about: Some(about_block()),
            accessible_summary: format!("{TITLE}. {message}"),
        };
    }

    let first = answer.first_play.as_ref().expect("validated non-empty first_play");
    let first_song = first_song_card(answer, first, candidates);
    let figure_list = figures(answer);
    let time_note = if answer.plays == 1 {
        TIME_APPROXIMATE_ONE_PLAY_NOTE
    } else {
        TIME_APPROXIMATE_NOTE
    };
    let mut overview_notes = vec![time_note.to_owned()];
    if let Some(est) = estimated_line(answer.fallback_local_plays) {
        overview_notes.push(est);
    }
    overview_notes.push(EARLIER_PLAYS_GROUPING_NOTE.to_owned());
    overview_notes.extend(short_and_unknown_notes(answer));

    let accessible_summary = format!(
        "{TITLE}. {}, {}. {}",
        figure_list[0].spoken, figure_list[1].spoken, first_song.spoken
    );

    let mut blocks = vec![Block::Overview(OverviewBlock {
        first_song,
        figures: figure_list,
        notes: overview_notes,
    })];
    if answer.plays >= 2 {
        blocks.extend(sections(answer, candidates));
        if let Some(days) = days_block(answer, state.policy) {
            blocks.push(Block::Days(days));
            if let Some(habits) = habits_block(answer) {
                blocks.push(Block::Habits(habits));
            }
        }
    }

    DecemberView {
        title: TITLE.to_owned(),
        subtitle: SUBTITLE.to_owned(),
        rule_note: RULE_NOTE.to_owned(),
        back_label: BACK_LABEL.to_owned(),
        refresh_label: REFRESH_LABEL.to_owned(),
        status: PageStatus::Ready,
        status_message: None,
        notices: coverage_notices(answer, state.recording),
        empty_message: None,
        empty_notes: Vec::new(),
        blocks,
        about: Some(about_block()),
        accessible_summary,
    }
}

fn shell_view(
    status: PageStatus,
    status_message: Option<String>,
    accessible_summary: String,
) -> DecemberView {
    DecemberView {
        title: TITLE.to_owned(),
        subtitle: SUBTITLE.to_owned(),
        rule_note: RULE_NOTE.to_owned(),
        back_label: BACK_LABEL.to_owned(),
        refresh_label: REFRESH_LABEL.to_owned(),
        status,
        status_message,
        notices: Vec::new(),
        empty_message: None,
        empty_notes: Vec::new(),
        blocks: Vec::new(),
        about: None,
        accessible_summary,
    }
}

fn about_block() -> AboutBlock {
    AboutBlock {
        heading: ABOUT_HEADING.to_owned(),
        lines: ABOUT_LINES.iter().map(|line| (*line).to_owned()).collect(),
    }
}

fn is_valid_december_answer(answer: &Lookback) -> bool {
    if answer.rule != CountRule::Heard30s {
        return false;
    }
    let start = dec_start();
    let end = dec_end();
    if answer.plays > 0 && answer.first_play.is_none() {
        return false;
    }
    if let Some(first) = &answer.first_play {
        if first.local_date < start || first.local_date > end {
            return false;
        }
    }
    answer.days.iter().all(|day| day.plays > 0 && day.date >= start && day.date <= end)
}

fn coverage_notices(answer: &Lookback, recording: RecordingState) -> Vec<String> {
    let mut notices = Vec::new();
    match recording {
        RecordingState::Off => notices.push(RECORDING_OFF_NOTE.to_owned()),
        RecordingState::NotAccepted => notices.push(NOT_ACCEPTED_NOTE.to_owned()),
        RecordingState::On | RecordingState::SwitchingOff | RecordingState::Unknown => {}
    }
    if answer.unreadable_rows_scanned > 0 {
        notices.push(UNREADABLE_HISTORY_NOTICE.to_owned());
    }
    notices
}

fn plays_count(count: u64) -> String {
    format!("{} {}", grouped(count), if count == 1 { "play" } else { "plays" })
}

fn estimated_line(fallback_local_plays: u64) -> Option<String> {
    (fallback_local_plays > 0)
        .then(|| format!("Local time was estimated for {}.", plays_count(fallback_local_plays)))
}

fn short_and_unknown_notes(answer: &Lookback) -> Vec<String> {
    let mut lines = Vec::new();
    if answer.short_heard == 1 {
        lines.push("1 start was under 30 seconds.".to_owned());
    } else if answer.short_heard > 1 {
        lines.push(format!("{} starts were under 30 seconds.", grouped(answer.short_heard)));
    }
    if answer.unknown_heard == 1 {
        lines.push("Time heard was missing for 1 start.".to_owned());
    } else if answer.unknown_heard > 1 {
        lines.push(format!(
            "Time heard was missing for {} starts.",
            grouped(answer.unknown_heard)
        ));
    }
    lines
}

fn resolve_playlist(
    key: &str,
    copied_name: &str,
    candidates: &LibraryCandidates<'_>,
) -> (String, Option<RowTarget>, bool) {
    let (name, open_id, unavailable) =
        lookback::resolve_playlist_display(key, copied_name, candidates.playlists);
    let target = open_id.map(|id| RowTarget { kind: TargetKind::Playlist, id });
    (name, target, unavailable)
}

fn first_song_card(
    answer: &Lookback,
    first: &FirstPlay,
    candidates: &LibraryCandidates<'_>,
) -> FirstSongCard {
    let one_play = answer.plays == 1;
    let heading = if one_play { YOUR_SONG_HEADING } else { FIRST_SONG_HEADING }.to_owned();
    let title = if first.title.trim().is_empty() {
        UNKNOWN_SONG.to_owned()
    } else {
        first.title.clone()
    };
    let artist = (!first.artist.trim().is_empty()).then(|| first.artist.clone());

    let (album, playlist, playlist_unavailable) = if one_play {
        let album = if !first.album.trim().is_empty() {
            Some(first.album.clone())
        } else if let Some(row) = answer.albums.first() {
            if !row.name.trim().is_empty() {
                Some(row.name.clone())
            } else if !row.key.trim().is_empty() {
                Some(UNKNOWN_ALBUM.to_owned())
            } else {
                None
            }
        } else {
            None
        };
        let (playlist, playlist_unavailable) = match answer.playlists.first() {
            Some(row) => {
                let (name, _, unavailable) = resolve_playlist(&row.key, &row.name, candidates);
                (Some(name), unavailable)
            }
            None => (None, false),
        };
        (album, playlist, playlist_unavailable)
    } else {
        (None, None, false)
    };

    let when = lookback::format_first_play_time(first, false);

    let mut spoken = format!("{heading}: {title}");
    if let Some(artist) = &artist {
        spoken.push_str(" by ");
        spoken.push_str(artist);
    }
    if let Some(album) = &album {
        spoken.push_str(", on ");
        spoken.push_str(album);
    }
    if let Some(playlist) = &playlist
        && !playlist_unavailable
    {
        spoken.push_str(", from playlist ");
        spoken.push_str(playlist);
    }
    spoken.push_str(", ");
    spoken.push_str(&when);
    if playlist_unavailable {
        spoken.push_str(". Playlist name unavailable.");
    }

    FirstSongCard { heading, title, artist, album, playlist, when, spoken }
}

fn counted_figure(n: u64, one: &str, many: &str) -> Figure {
    let (value, label) = stats::figure(n, one, many);
    let spoken = format!("{value} {label}");
    Figure { value: Some(value), label, spoken }
}

fn missing_details_figure(label: &str) -> Figure {
    Figure { value: None, label: label.to_owned(), spoken: label.to_owned() }
}

fn figures(answer: &Lookback) -> Vec<Figure> {
    let listening_time = if answer.heard_ms < 60_000 {
        counted_figure(answer.heard_ms / 1_000, "second listened", "seconds listened")
    } else {
        counted_figure(answer.heard_ms / 60_000, "minute listened", "minutes listened")
    };
    let artists = if answer.unique_artists == 0 {
        missing_details_figure(NO_ARTIST_DETAILS)
    } else {
        counted_figure(answer.unique_artists, "artist", "artists")
    };
    let albums = if answer.unique_albums == 0 {
        missing_details_figure(NO_ALBUM_DETAILS)
    } else {
        counted_figure(answer.unique_albums, "album", "albums")
    };
    vec![
        counted_figure(answer.plays, "play", "plays"),
        listening_time,
        counted_figure(answer.unique_songs, "different song", "different songs"),
        artists,
        albums,
        counted_figure(answer.unique_playlists, "playlist", "playlists"),
    ]
}

fn list_footnotes(mut plays: impl Iterator<Item = u64>, shown_len: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut all_one = shown_len >= 2;
    let mut fifth = None;
    for index in 0..shown_len {
        if let Some(count) = plays.next() {
            if count != 1 {
                all_one = false;
            }
            if index + 1 == LIST_LIMIT {
                fifth = Some(count);
            }
        }
    }
    if all_one {
        out.push(EACH_ONE_PLAY_NOTE.to_owned());
    }
    if let (Some(fifth_count), Some(sixth_count)) = (fifth, plays.next())
        && fifth_count == sixth_count
    {
        out.push(MORE_TIED_ENTRIES_NOTE.to_owned());
    }
    out
}

fn join_spoken(parts: &[&str]) -> String {
    parts.iter().copied().filter(|part| !part.is_empty()).collect::<Vec<_>>().join(", ")
}

fn sections(answer: &Lookback, candidates: &LibraryCandidates<'_>) -> Vec<Block> {
    let mut out = Vec::new();

    // B · Songs
    if !answer.songs.is_empty() {
        let rows: Vec<ListRow> = answer
            .songs
            .iter()
            .take(LIST_LIMIT)
            .map(|row| {
                let name = if row.name.trim().is_empty() {
                    UNKNOWN_SONG.to_owned()
                } else {
                    row.name.clone()
                };
                let detail = lookback::song_subtitle(&row.detail, &row.album);
                let count = plays_count(row.plays);
                let target = (!row.key.is_empty())
                    .then(|| RowTarget { kind: TargetKind::Song, id: row.key.clone() });
                let spoken = join_spoken(&[&name, &row.detail, &row.album, &count]);
                ListRow { name, detail, count, target, spoken }
            })
            .collect();
        let footnotes = list_footnotes(answer.songs.iter().map(|row| row.plays), rows.len());
        out.push(Block::List(ListBlock {
            section: ListSection::Songs,
            heading: SONGS_HEADING.to_owned(),
            summary: None,
            note: SONGS_NOTE.to_owned(),
            rows,
            footnotes,
        }));
    }

    // B · Artists
    if !answer.artists.is_empty() {
        let rows: Vec<ListRow> = answer
            .artists
            .iter()
            .take(LIST_LIMIT)
            .map(|row| {
                let matched = lookback::match_library_by_id_or_unique(
                    &row.key,
                    candidates.artists,
                    |c| c.id,
                    |c| c.name == row.name,
                );
                let count = plays_count(row.plays);
                let spoken = join_spoken(&[&row.name, &count]);
                ListRow {
                    name: row.name.clone(),
                    detail: String::new(),
                    count,
                    target: matched
                        .map(|c| RowTarget { kind: TargetKind::Artist, id: c.id.to_owned() }),
                    spoken,
                }
            })
            .collect();
        let footnotes = list_footnotes(answer.artists.iter().map(|row| row.plays), rows.len());
        out.push(Block::List(ListBlock {
            section: ListSection::Artists,
            heading: ARTISTS_HEADING.to_owned(),
            summary: None,
            note: ARTISTS_NOTE.to_owned(),
            rows,
            footnotes,
        }));
    }

    // C · Albums
    let album_iter = || {
        answer
            .albums
            .iter()
            .filter(|row| !row.name.trim().is_empty() || !row.key.trim().is_empty())
    };
    let album_rows: Vec<ListRow> = album_iter()
        .take(LIST_LIMIT)
        .map(|row| {
            let name = if row.name.trim().is_empty() {
                UNKNOWN_ALBUM.to_owned()
            } else {
                row.name.clone()
            };
            let matched = lookback::match_library_by_id_or_unique(
                &row.key,
                candidates.albums,
                |c| c.id,
                |c| !row.name.is_empty() && c.title == row.name && c.artist == row.detail,
            );
            let count = plays_count(row.plays);
            let spoken = join_spoken(&[&name, &row.detail, &count]);
            ListRow {
                name,
                detail: row.detail.clone(),
                count,
                target: matched.map(|c| RowTarget { kind: TargetKind::Album, id: c.id.to_owned() }),
                spoken,
            }
        })
        .collect();
    if !album_rows.is_empty() {
        let footnotes = list_footnotes(album_iter().map(|row| row.plays), album_rows.len());
        out.push(Block::List(ListBlock {
            section: ListSection::Albums,
            heading: ALBUMS_HEADING.to_owned(),
            summary: None,
            note: ALBUMS_NOTE.to_owned(),
            rows: album_rows,
            footnotes,
        }));
    }

    // C · Genres
    if !answer.genres.is_empty() {
        let rows: Vec<ListRow> = answer
            .genres
            .iter()
            .take(LIST_LIMIT)
            .map(|row| {
                let count = plays_count(row.plays);
                let spoken = join_spoken(&[&row.name, &count]);
                ListRow {
                    name: row.name.clone(),
                    detail: String::new(),
                    count,
                    target: (!row.name.is_empty())
                        .then(|| RowTarget { kind: TargetKind::Genre, id: row.name.clone() }),
                    spoken,
                }
            })
            .collect();
        let footnotes = list_footnotes(answer.genres.iter().map(|row| row.plays), rows.len());
        let summary = format!(
            "{} {}",
            grouped(answer.unique_genres),
            if answer.unique_genres == 1 { "genre" } else { "genres" }
        );
        out.push(Block::List(ListBlock {
            section: ListSection::Genres,
            heading: GENRES_HEADING.to_owned(),
            summary: Some(summary),
            note: GENRES_NOTE.to_owned(),
            rows,
            footnotes,
        }));
    }

    // D · Playlists
    if !answer.playlists.is_empty() {
        let rows: Vec<ListRow> = answer
            .playlists
            .iter()
            .take(LIST_LIMIT)
            .map(|row| {
                let (name, target, _) = resolve_playlist(&row.key, &row.name, candidates);
                let count = plays_count(row.plays);
                let spoken = join_spoken(&[&name, &count]);
                ListRow { name, detail: String::new(), count, target, spoken }
            })
            .collect();
        let footnotes = list_footnotes(answer.playlists.iter().map(|row| row.plays), rows.len());
        out.push(Block::List(ListBlock {
            section: ListSection::Playlists,
            heading: PLAYLISTS_HEADING.to_owned(),
            summary: None,
            note: PLAYLISTS_NOTE.to_owned(),
            rows,
            footnotes,
        }));
    }

    out
}

fn longest_run_line(days: &[DayTotal]) -> Option<String> {
    let mut dates: Vec<NaiveDate> = days.iter().map(|d| d.date.date()).collect();
    dates.sort_unstable();
    dates.dedup();
    if dates.len() < 2 {
        return None;
    }

    let mut best_len: u64 = 0;
    let mut best_start: u32 = 0;
    let mut best_end: u32 = 0;
    let mut ties: u64 = 0;

    let mut run_start = dates[0];
    let mut prev = dates[0];
    let mut run_len: u64 = 1;

    let mut record = |start: NaiveDate, end: NaiveDate, len: u64| {
        if len < 2 {
            return;
        }
        if len > best_len {
            best_len = len;
            best_start = start.day();
            best_end = end.day();
            ties = 1;
        } else if len == best_len {
            ties += 1;
        }
    };

    for &date in &dates[1..] {
        if prev.succ_opt() == Some(date) {
            run_len += 1;
        } else {
            record(run_start, prev, run_len);
            run_start = date;
            run_len = 1;
        }
        prev = date;
    }
    record(run_start, prev, run_len);

    if best_len < 2 {
        return None;
    }
    let suffix = if ties > 1 { " (tied)" } else { "" };
    Some(format!("Longest run · {} days, {best_start}–{best_end} Dec{suffix}", grouped(best_len)))
}

fn ensure_period(sentence: &str) -> String {
    if sentence.ends_with('.') || sentence.ends_with('…') {
        sentence.to_owned()
    } else {
        format!("{sentence}.")
    }
}

fn days_block(answer: &Lookback, policy: Policy) -> Option<DaysBlock> {
    if answer.days.is_empty() {
        return None;
    }

    let mut lines = Vec::new();
    if answer.days.len() == 1 {
        let only = answer.days[0];
        lines.push(format!("{} · {}", lookback::short_date(only.date, false), plays_count(only.plays)));
    } else {
        lines.push(format!("{} days with a play", grouped(answer.days.len() as u64)));
        let max_plays = answer.days.iter().map(|d| d.plays).max().unwrap_or(0);
        if max_plays == 1 {
            lines.push(ONE_PLAY_EACH_DAY_LINE.to_owned());
        } else {
            let peaks: Vec<&DayTotal> =
                answer.days.iter().filter(|d| d.plays == max_plays).collect();
            if peaks.len() == 1 {
                lines.push(format!(
                    "Most plays on {} · {}",
                    lookback::short_date(peaks[0].date, false),
                    plays_count(max_plays)
                ));
            } else {
                lines.push(format!(
                    "{} days tied at {}",
                    grouped(peaks.len() as u64),
                    plays_count(max_plays)
                ));
            }
        }
        if policy.show_longest_run {
            if let Some(run) = longest_run_line(&answer.days) {
                lines.push(run);
            }
        }
    }

    let mut notes = vec![DAYS_GAP_NOTE.to_owned()];
    if let Some(est) = estimated_line(answer.fallback_local_plays) {
        notes.push(est);
    }

    let mut spoken_parts = vec![ensure_period(DAYS_HEADING)];
    spoken_parts.extend(lines.iter().map(|l| ensure_period(l)));
    spoken_parts.extend(notes.iter().map(|n| ensure_period(n)));
    let spoken = spoken_parts.join(" ");

    Some(DaysBlock {
        heading: DAYS_HEADING.to_owned(),
        bars: days_bars(&answer.days),
        lines,
        notes,
        spoken,
    })
}

fn days_bars(days: &[DayTotal]) -> Vec<ChartBar> {
    let mut counts = [0u64; 31];
    for day in days {
        let index = (day.date.date().day() - 1) as usize;
        counts[index] = counts[index].saturating_add(day.plays);
    }
    let peak = counts.iter().copied().max().unwrap_or(0);
    let first = dec_start().date();
    let last = dec_end().date();
    (1u32..=31)
        .map(|day_num| {
            let local = LocalDate::from_ymd(2026, 12, day_num)
                .expect("1..=31 December 2026 is a valid LocalDate");
            let count = counts[(day_num - 1) as usize];
            ChartBar {
                tick: habits::month_day_tick(local.date(), first, last),
                height: habits::height(count, peak),
                emphasis: peak > 0 && count == peak,
                spoken: format!("{}, {}", lookback::short_date(local, false), plays_count(count)),
            }
        })
        .collect()
}

fn weekday_series(counts: &[u64; 7]) -> HabitSeries {
    let peak = counts.iter().copied().max().unwrap_or(0);
    let bars: Vec<ChartBar> = counts
        .iter()
        .enumerate()
        .map(|(index, &count)| ChartBar {
            tick: habits::weekday_tick(index),
            height: habits::height(count, peak),
            emphasis: peak > 0 && count == peak,
            spoken: format!("{}, {}", habits::WEEKDAY_NAMES[index], plays_count(count)),
        })
        .collect();
    let peaks: Vec<usize> = counts
        .iter()
        .enumerate()
        .filter_map(|(i, &c)| (peak > 0 && c == peak).then_some(i))
        .collect();
    let summary = match peaks.as_slice() {
        [] => String::new(),
        [only] => format!("{} · {}", habits::WEEKDAY_NAMES[*only], plays_count(peak)),
        many => format!("{} weekdays tied at {}", grouped(many.len() as u64), plays_count(peak)),
    };
    let spoken = if summary.is_empty() {
        ensure_period(WEEKDAY_HEADING)
    } else {
        format!("{} {}", ensure_period(WEEKDAY_HEADING), ensure_period(&summary))
    };
    HabitSeries { heading: WEEKDAY_HEADING.to_owned(), summary, bars, spoken }
}

fn hour_span(hour: usize) -> String {
    format!("{}–{}", habits::clock(hour), habits::clock((hour + 1) % 24))
}

fn hour_series(counts: &[u64; 24]) -> HabitSeries {
    let peak = counts.iter().copied().max().unwrap_or(0);
    let bars: Vec<ChartBar> = counts
        .iter()
        .enumerate()
        .map(|(hour, &count)| ChartBar {
            tick: habits::hour_tick(hour),
            height: habits::height(count, peak),
            emphasis: peak > 0 && count == peak,
            spoken: format!("{}, {}", hour_span(hour), plays_count(count)),
        })
        .collect();
    let peaks: Vec<usize> = counts
        .iter()
        .enumerate()
        .filter_map(|(h, &c)| (peak > 0 && c == peak).then_some(h))
        .collect();
    let summary = match peaks.as_slice() {
        [] => String::new(),
        [only] => format!("{} · {}", hour_span(*only), plays_count(peak)),
        many => format!("{} hours tied at {}", grouped(many.len() as u64), plays_count(peak)),
    };
    let spoken = if summary.is_empty() {
        ensure_period(HOUR_HEADING)
    } else {
        format!("{} {}", ensure_period(HOUR_HEADING), ensure_period(&summary))
    };
    HabitSeries { heading: HOUR_HEADING.to_owned(), summary, bars, spoken }
}

fn habits_block(answer: &Lookback) -> Option<HabitsBlock> {
    if answer.days.len() < 2 {
        return None;
    }
    let charts = vec![
        weekday_series(&answer.by_weekday_plays),
        hour_series(&answer.by_hour_plays),
    ];
    let mut notes = vec![HABITS_LOCAL_TIME_NOTE.to_owned()];
    if let Some(est) = estimated_line(answer.fallback_local_plays) {
        notes.push(est);
    }
    let mut spoken_parts = vec![ensure_period(HABITS_HEADING)];
    spoken_parts.extend(charts.iter().map(|chart| chart.spoken.clone()));
    spoken_parts.extend(notes.iter().map(|note| ensure_period(note)));
    let spoken = spoken_parts.join(" ");
    Some(HabitsBlock { heading: HABITS_HEADING.to_owned(), notes, charts, spoken })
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

    #[test]
    fn account_fallback_beats_viewer_offset_at_month_edge_with_tied_zones() {
        let mut reader = PlayReader::new();
        let utc = |ts: &str| DateTime::parse_from_rfc3339(ts).unwrap().timestamp_millis() as u64;
        let device = DeviceId::new(1).unwrap();

        // Two detailed November starts in tied zones: Pacific/Auckland (+780) and
        // America/Chicago (-360). Equal counts favour lexicographically first zone (-360).
        for (n, at_ts, offset, zone) in [
            (1, "2026-11-10T01:00:00Z", 780, "Pacific/Auckland"),
            (3, "2026-11-12T01:00:00Z", -360, "America/Chicago"),
        ] {
            let at = utc(at_ts);
            let facts = StartFacts {
                local: LocalTime { offset_min: Some(offset), zone: Some(zone.into()) },
                ..StartFacts::default()
            };
            let start = Row::start(&placed(n, at, lantern()), facts).unwrap();
            let end = placed(n + 1, at + 30_000, stop(n, 30_000));
            let end = Row::read(&end.line().unwrap()).unwrap();
            for row in [start, end] {
                assert_eq!(reader.observe(StoredRow::recap(device, row.original(), None)), RowOutcome::Accepted);
            }
        }

        // Compact start at 2026-12-01T02:00:00Z: Nov 30 20:00 in -360 (out of December),
        // even though it would be Dec 1 12:00 in the viewer's +600 offset.
        let nov_edge = utc("2026-12-01T02:00:00Z");
        compact(&mut reader, 5, nov_edge, song("nov-edge", "Early Drift", "Juniper Static", "Glasswork", PlayedFrom::Queue));
        compact(&mut reader, 6, nov_edge + 30_000, stop(5, 30_000));

        // Compact start at 2027-01-01T02:00:00Z: Dec 31 20:00 in -360 (in December),
        // even though it would be Jan 1 12:00 in the viewer's +600 offset.
        let dec_edge = utc("2027-01-01T02:00:00Z");
        compact(&mut reader, 7, dec_edge, song("dec-edge", "Midnight Coast", "Violet Sundial", "Ink Harbour", PlayedFrom::Queue));
        compact(&mut reader, 8, dec_edge + 40_000, stop(7, 40_000));

        // Viewer sits at +600 (Brisbane), completely different from the inferred -360.
        let answer = read(reader, query(600));
        assert_eq!(answer.estimated_offset_min, Some(-360));
        assert_eq!(answer.starts, 1);
        assert_eq!(answer.plays, 1);
        assert_eq!(answer.fallback_local_plays, 1);
        let first = answer.first_play.as_ref().unwrap();
        assert_eq!(first.title, "Midnight Coast");
        assert_eq!(first.local_date, LocalDate::from_ymd(2026, 12, 31).unwrap());
        assert_eq!((first.local_hour, first.local_minute), (20, 0));
        assert!(first.local_estimated);

        let got = super::view(
            Some(&answer),
            &lookback::LibraryCandidates::default(),
            super::ViewState::default(),
        );
        assert_eq!(got.status, super::PageStatus::Ready);
        let super::Block::Overview(ov) = &got.blocks[0] else {
            panic!("expected OverviewBlock");
        };
        assert_eq!(ov.first_song.heading, "Your song");
        assert_eq!(ov.first_song.when, "Thu 31 Dec, about 8:00 pm");
        assert_eq!(ov.notes[0], "Listening time is approximate and includes only this play.");
        assert_eq!(ov.notes[1], "Local time was estimated for 1 play.");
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
            heading: "About these figures".to_owned(),
            lines: vec![
                "This uses the history your devices have sent. Plays made offline can arrive later."
                    .to_owned(),
                "Detailed recording starts after you accept the notice. Ordinary history counts too, including plays before then or while detailed recording was off. Older apps can send fewer details."
                    .to_owned(),
                "Where local time is missing, we estimate it. This can change which plays fall in December."
                    .to_owned(),
            ],
        }
    }

    fn rfc3339(ts: &str) -> DateTime<chrono::FixedOffset> {
        DateTime::parse_from_rfc3339(ts).unwrap()
    }

    fn assert_final_view_json_values(value: &JsonValue, path: &str) {
        match value {
            JsonValue::Null | JsonValue::String(_) => {}
            JsonValue::Bool(b) => {
                if !(path.ends_with(".emphasis") && path.contains(".bars[")) {
                    panic!("raw boolean at {path}: {b}");
                }
            }
            JsonValue::Number(n) => {
                let allowed = path.ends_with(".height")
                    && path.contains(".bars[")
                    && n.as_u64()
                        .is_some_and(|v| v <= u64::from(crate::nexus::events::habits::HEIGHT_MAX));
                if !allowed {
                    panic!("raw number at {path}: {n}");
                }
            }
            JsonValue::Array(items) => {
                for (i, item) in items.iter().enumerate() {
                    assert_final_view_json_values(item, &format!("{path}[{i}]"));
                }
            }
            JsonValue::Object(map) => {
                for (k, v) in map {
                    assert_final_view_json_values(v, &format!("{path}.{k}"));
                }
            }
        }
    }

    fn expected_example_days_bars() -> Vec<ChartBar> {
        let mut bars = Vec::with_capacity(31);
        for day in 1u32..=31 {
            let local = dec(day);
            let tick = match day {
                1 | 8 | 15 | 22 | 31 => day.to_string(),
                _ => String::new(),
            };
            let (count, height, emphasis) = match day {
                1 => (1, 32, false),
                8 => (2, 64, true),
                _ => (0, 0, false),
            };
            let spoken = format!(
                "{}, {}",
                crate::nexus::events::lookback::short_date(local, false),
                plays_count(count)
            );
            bars.push(ChartBar { tick, height, emphasis, spoken });
        }
        bars
    }

    fn expected_example_habits_block() -> HabitsBlock {
        let weekday_names = [
            ("Mon", "Monday"),
            ("Tue", "Tuesday"),
            ("Wed", "Wednesday"),
            ("Thu", "Thursday"),
            ("Fri", "Friday"),
            ("Sat", "Saturday"),
            ("Sun", "Sunday"),
        ];
        let weekday_bars: Vec<ChartBar> = weekday_names
            .iter()
            .enumerate()
            .map(|(i, (tick, name))| {
                let (count, height, emphasis) = if i == 1 { (3, 64, true) } else { (0, 0, false) };
                ChartBar {
                    tick: (*tick).to_owned(),
                    height,
                    emphasis,
                    spoken: format!("{name}, {}", plays_count(count)),
                }
            })
            .collect();

        let clock = |h: usize| {
            let n = (h + 11) % 12 + 1;
            format!("{n} {}", if h < 12 { "am" } else { "pm" })
        };
        let hour_bars: Vec<ChartBar> = (0..24)
            .map(|h| {
                let tick = if h % 6 == 0 { clock(h) } else { String::new() };
                let (count, height, emphasis) = match h {
                    7 => (1, 32, false),
                    19 => (2, 64, true),
                    _ => (0, 0, false),
                };
                ChartBar {
                    tick,
                    height,
                    emphasis,
                    spoken: format!("{}–{}, {}", clock(h), clock((h + 1) % 24), plays_count(count)),
                }
            })
            .collect();

        HabitsBlock {
            heading: "When you listened".to_owned(),
            notes: vec![
                "Each play goes by the local time it started.".to_owned(),
                "Local time was estimated for 1 play.".to_owned(),
            ],
            charts: vec![
                HabitSeries {
                    heading: "By day of the week".to_owned(),
                    summary: "Tuesday · 3 plays".to_owned(),
                    bars: weekday_bars,
                    spoken: "By day of the week. Tuesday · 3 plays.".to_owned(),
                },
                HabitSeries {
                    heading: "By time of day".to_owned(),
                    summary: "7 pm–8 pm · 2 plays".to_owned(),
                    bars: hour_bars,
                    spoken: "By time of day. 7 pm–8 pm · 2 plays.".to_owned(),
                },
            ],
            spoken: "When you listened. By day of the week. Tuesday · 3 plays. By time of day. 7 pm–8 pm · 2 plays. Each play goes by the local time it started. Local time was estimated for 1 play."
                .to_owned(),
        }
    }

    fn parse_spoken_plays(spoken: &str) -> u64 {
        let tail = spoken.rsplit_once(", ").expect("spoken bar has ', <count>'").1;
        let num = tail
            .strip_suffix(" play")
            .or_else(|| tail.strip_suffix(" plays"))
            .expect("spoken bar uses 'play' or 'plays', never 'starts'");
        num.replace(',', "").parse::<u64>().expect("valid grouped play count")
    }

    #[test]
    fn zero_short_unknown_and_one_have_distinct_words() {
        let none = LibraryCandidates::default();

        // Loading state ignores any stale answer.
        let stale = super::example_month();
        let loading = view(Some(&stale), &none, ViewState::loading());
        assert_eq!(loading.title, "Your December 2026");
        assert_eq!(loading.subtitle, "1–31 December · Plays recorded on this account");
        assert_eq!(
            loading.rule_note,
            "A play counts once you've heard 30 seconds. Your stats counts every start."
        );
        assert_eq!(loading.back_label, "Back");
        assert_eq!(loading.refresh_label, "Refresh");
        assert_eq!(loading.status, PageStatus::Loading);
        assert_eq!(loading.status_message.as_deref(), Some("Getting your December plays…"));
        assert!(loading.blocks.is_empty());
        assert!(loading.about.is_none());

        // Failed state ignores any stale answer and never shows zero.
        let failed = view(Some(&stale), &none, ViewState::failed());
        assert_eq!(failed.status, PageStatus::Error);
        assert_eq!(
            failed.status_message.as_deref(),
            Some("Couldn't get your December plays. Choose Refresh to try again.")
        );
        assert_eq!(failed.refresh_label, "Refresh");
        assert_eq!(
            failed.accessible_summary,
            "Your December 2026. Couldn't get your December plays. Choose Refresh to try again."
        );
        assert!(failed.empty_message.is_none());
        assert!(failed.blocks.is_empty());
        assert!(failed.about.is_none());

        // Wrong rule, missing answer on Ready, or out-of-month date (even with valid first_play)
        // are rejected as Error.
        let wrong_rule = Lookback { rule: CountRule::AllStarts, ..base_lookback() };
        assert_eq!(view(Some(&wrong_rule), &none, ViewState::default()).status, PageStatus::Error);
        assert_eq!(view(None, &none, ViewState::default()).status, PageStatus::Error);
        let bad_day_only = Lookback {
            plays: 1,
            starts: 1,
            heard_ms: 30_000,
            first_play: Some(first_play(1, 7, 42, false)),
            days: vec![DayTotal {
                date: LocalDate::from_ymd(2027, 1, 1).unwrap(),
                plays: 1,
                heard_ms: 30_000,
            }],
            ..base_lookback()
        };
        assert_eq!(view(Some(&bad_day_only), &none, ViewState::default()).status, PageStatus::Error);

        // Zero state 1: no recorded starts.
        let no_starts = view(Some(&base_lookback()), &none, ViewState::default());
        assert_eq!(no_starts.status, PageStatus::Empty);
        assert_eq!(
            no_starts.empty_message.as_deref(),
            Some("No December starts were found in your history.")
        );
        assert!(no_starts.empty_notes.is_empty());
        assert!(no_starts.notices.is_empty());
        assert!(no_starts.blocks.is_empty());
        assert_eq!(no_starts.about, Some(expected_about()));

        // Zero state 2: starts, all measured short.
        let short_only = Lookback { starts: 2, short_heard: 2, ..base_lookback() };
        let short_view = view(Some(&short_only), &none, ViewState::default());
        assert_eq!(short_view.status, PageStatus::Empty);
        assert_eq!(
            short_view.empty_message.as_deref(),
            Some("No recorded play reached 30 seconds.")
        );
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
        assert_eq!(
            unknown_view.notices,
            vec!["Some history couldn't be read. These figures may be incomplete."]
        );
        assert_eq!(
            unknown_view.empty_message.as_deref(),
            Some("We couldn't confirm 30 seconds for any December play.")
        );
        assert_eq!(
            unknown_view.empty_notes,
            vec!["1 start was under 30 seconds.", "Time heard was missing for 1 start."]
        );
        assert_eq!(unknown_view.about, Some(expected_about()));

        // One-play mode: fractional 59,999 ms (< 1 min -> 59 seconds), blank title -> "Unknown song",
        // blank artist omitted, retained album ID without title -> "Unknown album", deleted unnamed
        // playlist -> separate spoken fallback sentence, zero artists -> "No artist details",
        // singular time-approximation note, A only + About, no lists or charts.
        let one_play = Lookback {
            starts: 4,
            plays: 1,
            heard_ms: 59_999,
            short_heard: 1,
            unknown_heard: 2,
            unreadable_rows_scanned: 2,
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
            days: vec![DayTotal { date: dec(1), plays: 1, heard_ms: 59_999 }],
            ..base_lookback()
        };
        let one_view = view(Some(&one_play), &none, ViewState::default());
        assert_eq!(one_view.status, PageStatus::Ready);
        assert_eq!(
            one_view.notices,
            vec!["Some history couldn't be read. These figures may be incomplete."]
        );
        assert_eq!(one_view.about, Some(expected_about()));
        assert_eq!(one_view.blocks.len(), 1);
        let Block::Overview(ov) = &one_view.blocks[0] else {
            panic!("expected OverviewBlock");
        };
        assert_eq!(ov.first_song.heading, "Your song");
        assert_eq!(ov.first_song.title, "Unknown song");
        assert_eq!(ov.first_song.artist, None);
        assert_eq!(ov.first_song.album.as_deref(), Some("Unknown album"));
        assert_eq!(ov.first_song.playlist.as_deref(), Some("Playlist name unavailable"));
        assert_eq!(ov.first_song.when, "Tue 1 Dec, about 7:42 am");
        assert_eq!(
            ov.first_song.spoken,
            "Your song: Unknown song, on Unknown album, Tue 1 Dec, about 7:42 am. Playlist name unavailable."
        );
        assert_eq!(
            ov.figures,
            vec![
                Figure { value: Some("1".into()), label: "play".into(), spoken: "1 play".into() },
                Figure {
                    value: Some("59".into()),
                    label: "seconds listened".into(),
                    spoken: "59 seconds listened".into(),
                },
                Figure {
                    value: Some("1".into()),
                    label: "different song".into(),
                    spoken: "1 different song".into(),
                },
                Figure {
                    value: None,
                    label: "No artist details".into(),
                    spoken: "No artist details".into(),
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
                "Listening time is approximate and includes only this play.",
                "Local time was estimated for 1 play.",
                "Earlier plays can list several artists as one and split one album across artists.",
                "1 start was under 30 seconds.",
                "Time heard was missing for 2 starts.",
            ]
        );

        // Real playlist literally named "Playlist name unavailable" still speaks as a playlist name.
        let literal_pl = [PlaylistCandidate { id: "pl-1", name: "Playlist name unavailable" }];
        let literal_candidates = LibraryCandidates { playlists: &literal_pl, ..none };
        let literal_view = view(Some(&one_play), &literal_candidates, ViewState::default());
        let Block::Overview(ov_lit) = &literal_view.blocks[0] else {
            panic!("expected OverviewBlock");
        };
        assert_eq!(
            ov_lit.first_song.spoken,
            "Your song: Unknown song, on Unknown album, from playlist Playlist name unavailable, Tue 1 Dec, about 7:42 am"
        );

        // One-play mode with 119,999 ms (floors to 1 minute), no album, 0 playlists.
        let one_min = Lookback {
            starts: 1,
            plays: 1,
            heard_ms: 119_999,
            unique_songs: 1,
            unique_artists: 1,
            unique_albums: 0,
            unique_playlists: 0,
            first_play: Some(FirstPlay { album: String::new(), ..first_play(1, 7, 42, false) }),
            days: vec![DayTotal { date: dec(1), plays: 1, heard_ms: 119_999 }],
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
        assert_eq!(ov2.figures[4].label, "No album details");
        assert_eq!(ov2.figures[5].value.as_deref(), Some("0"));
        assert_eq!(ov2.figures[5].label, "playlists");
        assert_eq!(ov2.notes[0], "Listening time is approximate and includes only this play.");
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
        assert_eq!(
            playlists_block.note,
            "A play counts here if it started from a playlist. Names can change."
        );
        assert_eq!(playlists_block.rows[0].name, "Current Drive");
        assert_eq!(
            playlists_block.rows[0].target,
            Some(RowTarget { kind: TargetKind::Playlist, id: "pl-live".into() })
        );
        assert_eq!(playlists_block.rows[1].name, "Saved Copy");
        assert_eq!(playlists_block.rows[1].target, None);

        // Several plays from one playlist (plus blank live name falling back to copied name)
        // still uses the same number-independent playlist note and plural time note.
        let one_playlist_many = Lookback {
            starts: 3,
            plays: 3,
            heard_ms: 120_000,
            fallback_local_plays: 14,
            unique_songs: 1,
            unique_playlists: 1,
            songs: vec![rank("s1", "Alpha", "", "", 3)],
            playlists: vec![rank("pl-blank", "Morning Walk", "", "", 3)],
            first_play: Some(first_play(8, 19, 0, false)),
            days: vec![DayTotal { date: dec(8), plays: 3, heard_ms: 120_000 }],
            ..base_lookback()
        };
        let blank_live = [PlaylistCandidate { id: "pl-blank", name: "   " }];
        let one_pl_view = view(
            Some(&one_playlist_many),
            &LibraryCandidates { playlists: &blank_live, ..LibraryCandidates::default() },
            ViewState::default(),
        );
        let Block::Overview(one_pl_ov) = &one_pl_view.blocks[0] else {
            panic!("expected OverviewBlock");
        };
        assert_eq!(
            one_pl_ov.notes[0],
            "Listening time is approximate and includes only these plays."
        );
        assert_eq!(one_pl_ov.notes[1], "Local time was estimated for 14 plays.");
        let Block::List(one_pl_block) = &one_pl_view.blocks[2] else {
            panic!("expected Playlists block");
        };
        assert_eq!(one_pl_block.section, ListSection::Playlists);
        assert_eq!(
            one_pl_block.note,
            "A play counts here if it started from a playlist. Names can change."
        );
        assert_eq!(one_pl_block.rows[0].name, "Morning Walk");
        assert_eq!(
            one_pl_block.rows[0].target,
            Some(RowTarget { kind: TargetKind::Playlist, id: "pl-blank".into() })
        );

        // Days: 2 days tied at 9 plays.
        let Block::Days(days_block) = &v.blocks[6] else { panic!("expected Days block") };
        assert_eq!(days_block.lines, vec!["3 days with a play", "2 days tied at 9 plays"]);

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
        let flat_block = flat_view
            .blocks
            .iter()
            .find_map(|b| match b {
                Block::Days(d) => Some(d),
                _ => None,
            })
            .expect("expected Days block");
        assert_eq!(flat_block.lines, vec!["2 days with a play", ONE_PLAY_EACH_DAY_LINE]);
    }

    #[test]
    fn off_never_changes_the_notice() {
        let open_at = rfc3339("2027-01-05T09:00:00+10:00");
        let eligible = EntrySession::eligible();
        let allow_off = Policy { show_when_recording_off: true, ..OFFERED };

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
            for policy in [OFFERED, allow_off] {
                assert_eq!(
                    entry(&open_at, eligible, HistoryState::Open, state, policy),
                    EntryDecision::Hidden { next_boundary_ms: None }
                );
            }
        }

        // Default policy hides Off and NotAccepted.
        assert_eq!(
            entry(&open_at, eligible, HistoryState::Open, RecordingState::Off, OFFERED),
            EntryDecision::Hidden { next_boundary_ms: None }
        );
        assert_eq!(
            entry(
                &open_at,
                eligible,
                HistoryState::Open,
                RecordingState::NotAccepted,
                OFFERED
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
        let policy = OFFERED;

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
        let closing = Policy { close_after_january: true, ..OFFERED };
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
            title: "Your December 2026".to_owned(),
            subtitle: "1–31 December · Plays recorded on this account".to_owned(),
            rule_note:
                "A play counts once you've heard 30 seconds. Your stats counts every start."
                    .to_owned(),
            back_label: "Back".to_owned(),
            refresh_label: "Refresh".to_owned(),
            status: PageStatus::Ready,
            status_message: None,
            notices: Vec::new(),
            empty_message: None,
            empty_notes: Vec::new(),
            blocks: vec![
                Block::Overview(OverviewBlock {
                    first_song: FirstSongCard {
                        heading: "First song".to_owned(),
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
                            label: "different songs".to_owned(),
                            spoken: "3 different songs".to_owned(),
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
                        "Listening time is approximate and includes only these plays.".to_owned(),
                        "Local time was estimated for 1 play.".to_owned(),
                        "Earlier plays can list several artists as one and split one album across artists."
                            .to_owned(),
                        "1 start was under 30 seconds.".to_owned(),
                        "Time heard was missing for 1 start.".to_owned(),
                    ],
                }),
                Block::List(ListBlock {
                    section: ListSection::Songs,
                    heading: "Songs".to_owned(),
                    summary: None,
                    note: "Separate copies in your library can count as different songs."
                        .to_owned(),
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
                    footnotes: vec!["Each had one play.".to_owned()],
                }),
                Block::List(ListBlock {
                    section: ListSection::Artists,
                    heading: "Artists".to_owned(),
                    summary: None,
                    note: "A play can count for several artists. Earlier credits can appear under one name."
                        .to_owned(),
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
                    heading: "Albums".to_owned(),
                    summary: None,
                    note: "Earlier plays can show the same album under different artists."
                        .to_owned(),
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
                    heading: "Genres".to_owned(),
                    summary: Some("1 genre".to_owned()),
                    note: "Only saved tags count. One song can have several.".to_owned(),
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
                    heading: "Playlists".to_owned(),
                    summary: None,
                    note: "A play counts here if it started from a playlist. Names can change."
                        .to_owned(),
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
                    heading: "Days you listened".to_owned(),
                    bars: expected_example_days_bars(),
                    lines: vec![
                        "2 days with a play".to_owned(),
                        "Most plays on Tue 8 Dec · 2 plays".to_owned(),
                    ],
                    notes: vec![
                        "A gap means no play was recorded for that day.".to_owned(),
                        "Local time was estimated for 1 play.".to_owned(),
                    ],
                    spoken: "Days you listened. 2 days with a play. Most plays on Tue 8 Dec · 2 plays. A gap means no play was recorded for that day. Local time was estimated for 1 play."
                        .to_owned(),
                }),
                Block::Habits(expected_example_habits_block()),
            ],
            about: Some(expected_about()),
            accessible_summary: "Your December 2026. 3 plays, 2 minutes listened. First song: Glass Lantern by Juniper Static, Tue 1 Dec, about 7:42 am"
                .to_owned(),
        };

        assert_eq!(got, expected);
    }

    /// The entry's own rules, for a server that has a December 2026.
    const OFFERED: Policy = Policy {
        offered: true,
        show_when_recording_off: false,
        close_after_january: false,
        show_longest_run: false,
    };

    /// A 1.x server starts empty, so it has no December 2026 to show: whoever asks, and whenever.
    #[test]
    fn december_2026_is_not_offered_on_1_x() {
        for at in ["2027-01-02T11:59:59+10:00", "2027-01-02T12:00:00+10:00", "2027-06-01T09:00:00+10:00", "2028-01-02T12:00:00+10:00"] {
            for recording in [RecordingState::On, RecordingState::Off, RecordingState::NotAccepted] {
                assert_eq!(
                    entry(&rfc3339(at), EntrySession::eligible(), HistoryState::Open, recording, Policy::default()),
                    EntryDecision::Hidden { next_boundary_ms: None },
                    "{at}"
                );
            }
        }
    }

    #[test]
    fn policy_choices_toggle_recording_off_january_close_and_longest_run() {
        let default = Policy::default();
        assert_eq!(
            default,
            Policy {
                offered: false,
                show_when_recording_off: false,
                close_after_january: false,
                show_longest_run: false,
            }
        );
        let default = Policy { offered: true, ..default };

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

        fn find_days(view: &DecemberView) -> &DaysBlock {
            view.blocks
                .iter()
                .find_map(|b| match b {
                    Block::Days(d) => Some(d),
                    _ => None,
                })
                .expect("expected Days block")
        }

        // Non-consecutive dates (example_month: 1 Dec and 8 Dec) never emit a run.
        let sample_with_run =
            view(Some(&super::example_month()), &none, ViewState::ready(RecordingState::On, with_run));
        let sample_days = find_days(&sample_with_run);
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
        let off_days = find_days(&off_run_view);
        assert_eq!(off_days.lines.len(), 2);

        let on_run_view =
            view(Some(&four_run), &none, ViewState::ready(RecordingState::On, with_run));
        let on_days = find_days(&on_run_view);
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
        let tied_days = find_days(&tied_view);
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
            assert_final_view_json_values(&raw, "DecemberView");
            assert!(raw.get("pending_sections").is_none());
        }

        // EntryDecision also round-trips cleanly.
        let shown = entry(
            &rfc3339("2027-01-02T12:00:00+10:00"),
            EntrySession::eligible(),
            HistoryState::Open,
            RecordingState::On,
            Policy { close_after_january: true, ..OFFERED },
        );
        let hidden = entry(
            &rfc3339("2027-01-02T11:59:59+10:00"),
            EntrySession::eligible(),
            HistoryState::Open,
            RecordingState::On,
            OFFERED,
        );
        for decision in [shown, hidden] {
            let encoded = serde_json::to_string(&decision).unwrap();
            let decoded: EntryDecision = serde_json::from_str(&encoded).unwrap();
            assert_eq!(decoded, decision);
        }

        // Raw consumer JSON check (decoupled from Rust Deserialize): notices precede blocks,
        // song targets carry lookup keys while absent artists stay null, and literal M1 notes
        // appear on the wire.
        let warned = Lookback { unreadable_rows_scanned: 2, ..super::example_month() };
        let warned_view = view(
            Some(&warned),
            &none,
            ViewState::ready(
                RecordingState::Off,
                Policy { show_when_recording_off: true, ..Policy::default() },
            ),
        );
        let raw: JsonValue = serde_json::to_value(&warned_view).unwrap();
        assert_final_view_json_values(&raw, "DecemberView.warned");
        assert!(raw.get("pending_sections").is_none());
        assert_eq!(raw["status"], "ready");
        assert_eq!(
            raw["notices"],
            serde_json::json!([
                "Detailed recording is off. This uses your ordinary listening history and any earlier details you kept.",
                "Some history couldn't be read. These figures may be incomplete."
            ])
        );
        assert_eq!(raw["blocks"][0]["kind"], "overview");
        assert_eq!(
            raw["blocks"][0]["notes"][0],
            "Listening time is approximate and includes only these plays."
        );
        assert_eq!(
            raw["blocks"][1]["rows"][0]["target"],
            serde_json::json!({ "kind": "song", "id": "copper" })
        );
        assert!(raw["blocks"][2]["rows"][0]["target"].is_null());
        assert_eq!(
            raw["blocks"][5]["note"],
            "A play counts here if it started from a playlist. Names can change."
        );
        assert_eq!(raw["blocks"][6]["kind"], "days");
        assert_eq!(raw["blocks"][6]["bars"].as_array().unwrap().len(), 31);
        assert_eq!(
            raw["blocks"][6]["bars"][0],
            serde_json::json!({
                "tick": "1",
                "height": 32,
                "emphasis": false,
                "spoken": "Tue 1 Dec, 1 play"
            })
        );
        assert_eq!(
            raw["blocks"][6]["bars"][7],
            serde_json::json!({
                "tick": "8",
                "height": 64,
                "emphasis": true,
                "spoken": "Tue 8 Dec, 2 plays"
            })
        );
        assert!(raw["blocks"][6]["bars"][7].get("compact_tick").is_none());
        assert_eq!(raw["blocks"][7]["kind"], "habits");
        assert_eq!(raw["blocks"][7]["charts"][0]["summary"], "Tuesday · 3 plays");
        assert_eq!(raw["blocks"][7]["charts"][1]["summary"], "7 pm–8 pm · 2 plays");
        assert_eq!(raw["about"]["lines"].as_array().unwrap().len(), 3);
    }

    #[test]
    fn all_31_days_include_gaps() {
        let none = LibraryCandidates::default();
        let sample = super::example_month();
        let v = view(Some(&sample), &none, ViewState::default());
        let days = v
            .blocks
            .iter()
            .find_map(|b| match b {
                Block::Days(d) => Some(d),
                _ => None,
            })
            .expect("expected Days block");

        assert_eq!(days.bars.len(), 31);
        let ticks: Vec<(usize, &str)> = days
            .bars
            .iter()
            .enumerate()
            .filter(|(_, bar)| !bar.tick.is_empty())
            .map(|(i, bar)| (i, bar.tick.as_str()))
            .collect();
        assert_eq!(ticks, vec![(0, "1"), (7, "8"), (14, "15"), (21, "22"), (30, "31")]);

        assert_eq!(
            days.bars[0],
            ChartBar {
                tick: "1".into(),
                height: 32,
                emphasis: false,
                spoken: "Tue 1 Dec, 1 play".into(),
            }
        );
        assert_eq!(
            days.bars[1],
            ChartBar {
                tick: String::new(),
                height: 0,
                emphasis: false,
                spoken: "Wed 2 Dec, 0 plays".into(),
            }
        );
        assert_eq!(
            days.bars[7],
            ChartBar {
                tick: "8".into(),
                height: crate::nexus::events::habits::HEIGHT_MAX,
                emphasis: true,
                spoken: "Tue 8 Dec, 2 plays".into(),
            }
        );
        assert_eq!(
            days.bars[30],
            ChartBar {
                tick: "31".into(),
                height: 0,
                emphasis: false,
                spoken: "Thu 31 Dec, 0 plays".into(),
            }
        );
        assert_eq!(days.bars.iter().filter(|b| b.height == 0).count(), 29);
        assert!(days.bars.iter().all(|b| !b.spoken.contains("start")));

        // Extreme ratio: 1 play against 1,200 keeps minimum nonzero height 1 on S6's 0..=64 scale.
        let skewed = Lookback {
            starts: 1_201,
            plays: 1_201,
            heard_ms: 1_201 * 30_000,
            unique_songs: 1,
            songs: vec![rank("s1", "Alpha", "", "", 1_201)],
            first_play: Some(first_play(1, 7, 42, false)),
            days: vec![
                DayTotal { date: dec(1), plays: 1, heard_ms: 30_000 },
                DayTotal { date: dec(31), plays: 1_200, heard_ms: 1_200 * 30_000 },
            ],
            ..base_lookback()
        };
        let skewed_view = view(Some(&skewed), &none, ViewState::default());
        let skewed_days = skewed_view
            .blocks
            .iter()
            .find_map(|b| match b {
                Block::Days(d) => Some(d),
                _ => None,
            })
            .expect("expected Days block");
        assert_eq!(skewed_days.bars.len(), 31);
        assert_eq!(skewed_days.bars[0].height, 1);
        assert!(!skewed_days.bars[0].emphasis);
        assert_eq!(skewed_days.bars[0].spoken, "Tue 1 Dec, 1 play");
        assert_eq!(skewed_days.bars[14].tick, "15");
        assert_eq!(skewed_days.bars[14].height, 0);
        assert_eq!(skewed_days.bars[14].spoken, "Tue 15 Dec, 0 plays");
        assert_eq!(skewed_days.bars[30].height, crate::nexus::events::habits::HEIGHT_MAX);
        assert!(skewed_days.bars[30].emphasis);
        assert_eq!(skewed_days.bars[30].spoken, "Thu 31 Dec, 1,200 plays");
    }

    #[test]
    fn weekday_and_hour_totals_equal_plays() {
        let none = LibraryCandidates::default();
        let sample = super::example_month();
        let v = view(Some(&sample), &none, ViewState::default());

        let days_idx = v
            .blocks
            .iter()
            .position(|b| matches!(b, Block::Days(_)))
            .expect("expected Days block");
        let Block::Days(days) = &v.blocks[days_idx] else { unreachable!() };
        let Block::Habits(habits) =
            v.blocks.get(days_idx + 1).expect("expected Habits block after Days")
        else {
            panic!("expected Habits block immediately after Days");
        };

        assert_eq!(habits.heading, HABITS_HEADING);
        assert_eq!(
            habits.notes,
            vec![
                "Each play goes by the local time it started.",
                "Local time was estimated for 1 play.",
            ]
        );
        assert_eq!(habits.charts.len(), 2);

        let weekday = &habits.charts[0];
        assert_eq!(weekday.heading, WEEKDAY_HEADING);
        assert_eq!(weekday.summary, "Tuesday · 3 plays");
        assert_eq!(
            weekday.bars.iter().map(|b| b.tick.as_str()).collect::<Vec<_>>(),
            vec!["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"]
        );
        assert_eq!(weekday.bars[1].height, 64);
        assert!(weekday.bars[1].emphasis);
        assert_eq!(weekday.bars[1].spoken, "Tuesday, 3 plays");

        let hour = &habits.charts[1];
        assert_eq!(hour.heading, HOUR_HEADING);
        assert_eq!(hour.summary, "7 pm–8 pm · 2 plays");
        let hour_ticks: Vec<(usize, &str)> = hour
            .bars
            .iter()
            .enumerate()
            .filter(|(_, b)| !b.tick.is_empty())
            .map(|(i, b)| (i, b.tick.as_str()))
            .collect();
        assert_eq!(hour_ticks, vec![(0, "12 am"), (6, "6 am"), (12, "12 pm"), (18, "6 pm")]);
        assert_eq!(hour.bars[0].spoken, "12 am–1 am, 0 plays");
        assert_eq!(hour.bars[7].height, 32);
        assert!(!hour.bars[7].emphasis);
        assert_eq!(hour.bars[7].spoken, "7 am–8 am, 1 play");
        assert_eq!(hour.bars[19].height, 64);
        assert!(hour.bars[19].emphasis);
        assert_eq!(hour.bars[19].spoken, "7 pm–8 pm, 2 plays");
        assert_eq!(hour.bars[23].spoken, "11 pm–12 am, 0 plays");

        let day_sum: u64 = days.bars.iter().map(|b| parse_spoken_plays(&b.spoken)).sum();
        let weekday_sum: u64 = weekday.bars.iter().map(|b| parse_spoken_plays(&b.spoken)).sum();
        let hour_sum: u64 = hour.bars.iter().map(|b| parse_spoken_plays(&b.spoken)).sum();
        assert_eq!(day_sum, sample.plays);
        assert_eq!(weekday_sum, sample.plays);
        assert_eq!(hour_sum, sample.plays);

        // Midnight & noon hours without estimated times omit the estimate note.
        let mut by_hour = [0u64; 24];
        by_hour[0] = 2;
        by_hour[12] = 1;
        by_hour[23] = 4;
        let midnight = Lookback {
            starts: 7,
            plays: 7,
            heard_ms: 7 * 30_000,
            unique_songs: 1,
            songs: vec![rank("s1", "Alpha", "", "", 7)],
            first_play: Some(first_play(4, 0, 5, false)),
            days: vec![
                DayTotal { date: dec(4), plays: 4, heard_ms: 120_000 },
                DayTotal { date: dec(5), plays: 3, heard_ms: 90_000 },
            ],
            by_weekday_plays: [0, 0, 0, 0, 4, 3, 0],
            by_hour_plays: by_hour,
            ..base_lookback()
        };
        let mv = view(Some(&midnight), &none, ViewState::default());
        let Block::Habits(mh) = mv.blocks.last().unwrap() else {
            panic!("expected Habits block");
        };
        assert_eq!(mh.notes, vec!["Each play goes by the local time it started."]);
        assert_eq!(mh.charts[0].summary, "Friday · 4 plays");
        assert_eq!(mh.charts[1].summary, "11 pm–12 am · 4 plays");
        assert_eq!(mh.charts[1].bars[0].spoken, "12 am–1 am, 2 plays");
        assert_eq!(mh.charts[1].bars[12].spoken, "12 pm–1 pm, 1 play");
        assert_eq!(mh.charts[1].bars[23].spoken, "11 pm–12 am, 4 plays");
        assert_eq!(
            mh.charts[0].bars.iter().map(|b| parse_spoken_plays(&b.spoken)).sum::<u64>(),
            7
        );
        assert_eq!(
            mh.charts[1].bars.iter().map(|b| parse_spoken_plays(&b.spoken)).sum::<u64>(),
            7
        );
    }

    #[test]
    fn one_day_hides_habits() {
        let none = LibraryCandidates::default();

        // Zero plays: neither Days nor Habits.
        let empty = view(Some(&base_lookback()), &none, ViewState::default());
        assert!(!empty.blocks.iter().any(|b| matches!(b, Block::Days(_) | Block::Habits(_))));

        // Single play: Overview only, neither Days nor Habits.
        let one_play = Lookback {
            starts: 1,
            plays: 1,
            heard_ms: 30_000,
            unique_songs: 1,
            songs: vec![rank("s1", "Alpha", "", "", 1)],
            first_play: Some(first_play(8, 19, 0, false)),
            days: vec![DayTotal { date: dec(8), plays: 1, heard_ms: 30_000 }],
            by_weekday_plays: [0, 1, 0, 0, 0, 0, 0],
            by_hour_plays: {
                let mut h = [0; 24];
                h[19] = 1;
                h
            },
            ..base_lookback()
        };
        let one_play_view = view(Some(&one_play), &none, ViewState::default());
        assert!(!one_play_view.blocks.iter().any(|b| matches!(b, Block::Days(_) | Block::Habits(_))));

        // Multiple plays on one active date: Days (31 bars) is shown, Habits is suppressed.
        let one_day = Lookback {
            starts: 3,
            plays: 3,
            heard_ms: 90_000,
            unique_songs: 1,
            songs: vec![rank("s1", "Alpha", "", "", 3)],
            first_play: Some(first_play(8, 19, 0, false)),
            days: vec![DayTotal { date: dec(8), plays: 3, heard_ms: 90_000 }],
            by_weekday_plays: [0, 3, 0, 0, 0, 0, 0],
            by_hour_plays: {
                let mut h = [0; 24];
                h[19] = 3;
                h
            },
            ..base_lookback()
        };
        let one_day_view = view(Some(&one_day), &none, ViewState::default());
        assert!(!one_day_view.blocks.iter().any(|b| matches!(b, Block::Habits(_))));
        let days = one_day_view
            .blocks
            .iter()
            .find_map(|b| match b {
                Block::Days(d) => Some(d),
                _ => None,
            })
            .expect("expected Days block");
        assert_eq!(days.bars.len(), 31);
        assert_eq!(days.bars[7].height, 64);
        assert!(days.bars[7].emphasis);
        assert_eq!(days.bars[7].spoken, "Tue 8 Dec, 3 plays");
        assert_eq!(days.bars.iter().filter(|b| b.height == 0).count(), 30);
    }

    #[test]
    fn tied_peaks_and_earliest_equal_run() {
        let none = LibraryCandidates::default();
        let mut by_hour = [0u64; 24];
        by_hour[0] = 2;
        by_hour[6] = 1;
        by_hour[12] = 2;
        by_hour[18] = 1;
        by_hour[23] = 2;
        let answer = Lookback {
            starts: 8,
            plays: 8,
            heard_ms: 8 * 30_000,
            unique_songs: 1,
            songs: vec![rank("s1", "Alpha", "", "", 8)],
            first_play: Some(first_play(2, 0, 15, false)),
            days: vec![
                DayTotal { date: dec(2), plays: 2, heard_ms: 60_000 },
                DayTotal { date: dec(3), plays: 1, heard_ms: 30_000 },
                DayTotal { date: dec(4), plays: 1, heard_ms: 30_000 },
                DayTotal { date: dec(10), plays: 2, heard_ms: 60_000 },
                DayTotal { date: dec(11), plays: 1, heard_ms: 30_000 },
                DayTotal { date: dec(12), plays: 1, heard_ms: 30_000 },
            ],
            // Wed (Dec 2) = 2, Thu (Dec 3 & 10) = 3, Fri (Dec 4 & 11) = 2, Sat (Dec 12) = 1
            // Give Wed and Thu equal peak 3 by setting explicit weekday totals summing to 8.
            by_weekday_plays: [0, 0, 3, 3, 1, 1, 0],
            by_hour_plays: by_hour,
            ..base_lookback()
        };
        let v = view(
            Some(&answer),
            &none,
            ViewState::ready(
                RecordingState::On,
                Policy { show_longest_run: true, ..Policy::default() },
            ),
        );

        let days = v
            .blocks
            .iter()
            .find_map(|b| match b {
                Block::Days(d) => Some(d),
                _ => None,
            })
            .expect("expected Days block");
        assert_eq!(
            days.lines,
            vec![
                "6 days with a play",
                "2 days tied at 2 plays",
                "Longest run · 3 days, 2–4 Dec (tied)",
            ]
        );
        let emphasised_days: Vec<usize> = days
            .bars
            .iter()
            .enumerate()
            .filter(|(_, b)| b.emphasis)
            .map(|(i, _)| i + 1)
            .collect();
        assert_eq!(emphasised_days, vec![2, 10]);
        assert_eq!(days.bars[1].height, 64);
        assert_eq!(days.bars[9].height, 64);
        assert_eq!(days.bars[2].height, 32);
        assert!(!days.bars[2].emphasis);

        let habits = v
            .blocks
            .iter()
            .find_map(|b| match b {
                Block::Habits(h) => Some(h),
                _ => None,
            })
            .expect("expected Habits block");
        assert_eq!(habits.charts[0].summary, "2 weekdays tied at 3 plays");
        let emphasised_weekdays: Vec<&str> = habits.charts[0]
            .bars
            .iter()
            .filter(|b| b.emphasis)
            .map(|b| b.tick.as_str())
            .collect();
        assert_eq!(emphasised_weekdays, vec!["Wed", "Thu"]);
        assert_eq!(habits.charts[0].bars[2].height, 64);
        assert_eq!(habits.charts[0].bars[3].height, 64);

        assert_eq!(habits.charts[1].summary, "3 hours tied at 2 plays");
        let emphasised_hours: Vec<usize> = habits.charts[1]
            .bars
            .iter()
            .enumerate()
            .filter(|(_, b)| b.emphasis)
            .map(|(h, _)| h)
            .collect();
        assert_eq!(emphasised_hours, vec![0, 12, 23]);
        for h in [0, 12, 23] {
            assert_eq!(habits.charts[1].bars[h].height, 64);
        }
    }

    #[test]
    fn debug_output_redacts_listening_history() {
        let v = view(Some(&super::example_month()), &LibraryCandidates::default(), ViewState::default());
        let mut rendered = vec![format!("{v:?}")];
        assert_eq!(rendered[0], "DecemberView(..)");
        for block in &v.blocks {
            rendered.push(format!("{block:?}"));
            match block {
                Block::Overview(ov) => {
                    rendered.push(format!("{ov:?}"));
                    rendered.push(format!("{:?}", ov.first_song));
                    for fig in &ov.figures {
                        rendered.push(format!("{fig:?}"));
                    }
                }
                Block::List(list) => {
                    rendered.push(format!("{list:?}"));
                    for row in &list.rows {
                        rendered.push(format!("{row:?}"));
                        if let Some(target) = &row.target {
                            rendered.push(format!("{target:?}"));
                        }
                    }
                }
                Block::Days(days) => {
                    rendered.push(format!("{days:?}"));
                    for bar in &days.bars {
                        rendered.push(format!("{bar:?}"));
                    }
                }
                Block::Habits(habits) => {
                    rendered.push(format!("{habits:?}"));
                    for chart in &habits.charts {
                        rendered.push(format!("{chart:?}"));
                        for bar in &chart.bars {
                            rendered.push(format!("{bar:?}"));
                        }
                    }
                }
            }
        }
        let all_debug = rendered.join("\n");
        for secret in [
            "Glass Lantern",
            "Copper Rain",
            "Tidal Window",
            "Juniper Static",
            "Violet Sundial",
            "Glasswork",
            "Ink Harbour",
            "Night Drive",
            "Indie Folk",
            "copper",
            "lantern",
            "tidal",
            "7:42",
            "Tue 1 Dec",
            "Tue 8 Dec",
            "Tuesday",
            "7 pm",
        ] {
            assert!(!all_debug.contains(secret), "Debug output leaked {secret:?}: {all_debug}");
        }
    }
}
