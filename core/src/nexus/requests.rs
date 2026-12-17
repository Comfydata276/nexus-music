//! The app's Requests calls and what the Nexus server says back (§16.1).
//! The transport owns authentication, backend identity, and complete HTTP messages.
//! A change's request ID belongs to the action and must be reused if its begin is retried.

use std::borrow::Cow;
use std::collections::{BTreeSet, HashSet, VecDeque};
use std::fmt;
use std::num::NonZeroU64;
use std::time::Duration;

use serde::{Deserialize, Serialize, de};
use serde_json::value::RawValue;

use super::account::{self, AccountId, Receipt};
use super::admin;
use super::events::clean_display_text;
use super::wire::{self, BadMessage, Fields, Value, WireBody};
pub use super::account::{RequestHead, RequestId};
use crate::bulk;
use crate::lidarr::{self, AlbumPlacement, ArtistOffer, Listed, Pending, PlacementRecovery, RequestLidarr, Single, WayBack};
use crate::musicbrainz::MusicBrainz;
use crate::offer::Offer;

// the design does not say how to spell the path and JSON tags. One POST with a closed call tag.
pub const REQUESTS: &str = "/nexus/api/requests";
pub const PATHS: &[&str] = &[REQUESTS];
/// The admin page sends this to the shared page ingress, not the app route.
pub const ADMIN_REQUESTS: &str = "/nexus/api/admin/requests";
pub const ADMIN_ATTRIBUTION: &str = "/nexus/api/admin/request-attribution";
pub const CALL_MAX_BYTES: usize = wire::BODY_MAX_BYTES;
pub const SMALL_REPLY_MAX_BYTES: usize = account::SMALL_REPLY_MAX_BYTES;
// The lead's ruling on §7.1 and §16.1: keep the small ceiling for status, jobs and
// errors. A successful list has its own bounds and is refused whole when over them.
pub const LIST_REPLY_MAX_BYTES: usize = account::LIST_REPLY_MAX_BYTES;
pub const PAGE_MAX_ITEMS: usize = 500;
pub const NUMBER_PAGE_MAX_ITEMS: usize = 5000;
pub const ITEM_MAX_BYTES: usize = 1024;
// the design does not say how long snapshots stay live or how many to keep.
pub const SNAPSHOTS_PER_SESSION: usize = 4;
pub const SNAPSHOT_IDLE_SECONDS: u64 = 5 * 60;
pub const SEARCH_MAX_CHARS: usize = 200;
pub const BUSY_MAX_ARTISTS: usize = 500;
pub const BATCH_MAX_LINES: usize = 2000;
/// Time given to the submitting session to resolve a line on the device.
pub const RESOLUTION_WAIT_SECONDS: u64 = 5 * 60;
pub const RUNNING_PER_ACCOUNT: usize = 1;
pub const RUNNING_MAX: usize = 4;
pub const WAITING_MAX: usize = 16;
pub const QUEUE_PER_ACCOUNT: usize = 500;
pub const QUEUE_MAX: usize = 2_000;
pub const BATCH_QUEUE_PER_ACCOUNT: usize = 10;
pub const BATCH_QUEUE_MAX: usize = 40;
pub const QUEUE_FAILED_MAX: usize = 50;
pub const QUEUE_FAILED_RETENTION_MS: u64 = 24 * 60 * 60 * 1000;
pub const KEPT_ALBUMS: usize = 500;
pub const KEPT_ARTISTS: usize = 200;
pub const OFFER_LIFETIME_SECONDS: i64 = 3600;

// the design does not say the total list or individual text field ceilings. Use
// Lidarr's existing 100 x 500 pending bound for any complete list. Every text field
// is subject to the combined per-item ceiling as well.
pub const LIST_MAX_ITEMS: usize = 50_000;
pub const NAME_MAX_BYTES: usize = ITEM_MAX_BYTES;
pub const ABOUT_MAX_BYTES: usize = ITEM_MAX_BYTES;
pub const COVER_MAX_BYTES: usize = ITEM_MAX_BYTES;
pub const CHANGE_MAX_RELEASES: usize = KEPT_ALBUMS;

// the design does not say the integer widths. Lidarr's numbers are positive signed
// 64-bit integers, as in the released core; a begin receipt and job each use a nonzero u64.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "i64", into = "i64")]
pub struct LidarrNumber(i64);

impl LidarrNumber {
    pub fn new(number: i64) -> Option<Self> {
        (number > 0).then_some(Self(number))
    }

    pub fn get(self) -> i64 {
        self.0
    }
}

impl TryFrom<i64> for LidarrNumber {
    type Error = WireError;

    fn try_from(number: i64) -> Result<Self, Self::Error> {
        Self::new(number).ok_or(WireError::Bounds)
    }
}

impl From<LidarrNumber> for i64 {
    fn from(number: LidarrNumber) -> Self {
        number.get()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct JobId(pub NonZeroU64);

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct MusicBrainzId(String);

impl MusicBrainzId {
    // the design does not say whether to accept other spellings of a UUID. Keep the
    // canonical lowercase 8-4-4-4-12 spelling; accept all UUID versions.
    pub fn new(text: &str) -> Option<Self> {
        is_mbid(text).then(|| Self(text.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for MusicBrainzId {
    type Error = WireError;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        if !is_mbid(&text) {
            return Err(WireError::Bounds);
        }
        Ok(Self(text))
    }
}

impl From<MusicBrainzId> for String {
    fn from(id: MusicBrainzId) -> Self {
        id.0
    }
}

fn is_mbid(text: &str) -> bool {
    text.len() == 36 && text.bytes().enumerate().all(|(at, byte)| match at {
        8 | 13 | 18 | 23 => byte == b'-',
        _ => matches!(byte, b'0'..=b'9' | b'a'..=b'f'),
    })
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct OfferName(pub MusicBrainzId);

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Search(String);

impl Search {
    pub fn new(text: &str) -> Option<Self> {
        valid_search(text).then(|| Self(text.to_owned()))
    }

    /// Keep the device's ordinary search usable while the wire stays strict.
    fn from_input(text: &str) -> Result<Option<Self>, String> {
        let text: String = text.chars().take(SEARCH_MAX_CHARS)
            .map(|ch| if ch.is_control() { ' ' } else { ch }).collect();
        if text.trim().is_empty() {
            return Ok(None);
        }
        Self::try_from(text).map(Some).map_err(|_| SEARCH_WORDS_REFUSED.into())
    }

    /// Hand this to a Lidarr find method, which encodes it as one search value.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for Search {
    type Error = WireError;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        if !valid_search(&text) {
            return Err(WireError::Bounds);
        }
        Ok(Self(text))
    }
}

impl From<Search> for String {
    fn from(search: Search) -> Self {
        search.0
    }
}

fn valid_search(text: &str) -> bool {
    // the design does not say what to do with surrounding spaces, control characters
    // or alternate spellings of the reserved prefix. Keep ordinary search text as typed,
    // refuse blank/control text, and allow the reserved lookup only in its exact form.
    valid_name_to_find(text) && {
        !reserved_lookup(text) || text.strip_prefix("lidarr:").is_some_and(is_mbid)
    }
}

fn reserved_lookup(text: &str) -> bool {
    text.trim_start().get(..7).is_some_and(|prefix| prefix.eq_ignore_ascii_case("lidarr:"))
}

fn valid_name_to_find(text: &str) -> bool {
    !text.trim().is_empty()
        && text.chars().take(SEARCH_MAX_CHARS + 1).count() <= SEARCH_MAX_CHARS
        && !text.chars().any(char::is_control)
}

/// Authentication stays in the transport header; use the same head as C7.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Message {
    pub head: RequestHead,
    pub call: Call,
}

impl Value for Message {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let fields = Fields::read(raw)?;
        Ok(Self { head: fields.get("head")?, call: fields.get("call")? })
    }

    fn check(&self) -> Result<(), BadMessage> {
        self.call.check().map_err(Into::into)
    }
}

/// the design does not say how to name a page's place. The backend assigns a
/// snapshot number. A continuation advances to the next offset in that same
/// snapshot. The first call has no cursor and starts from offset zero. Keep at
/// most [`SNAPSHOTS_PER_SESSION`] per session. Expire an idle snapshot after
/// [`SNAPSHOT_IDLE_SECONDS`] and answer [`Refusal::SearchAgain`] for an expired cursor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "(NonZeroU64, u32)", into = "(NonZeroU64, u32)")]
pub struct PageCursor {
    snapshot: NonZeroU64,
    offset: u32,
}

impl PageCursor {
    pub fn new(snapshot: NonZeroU64, offset: u32) -> Option<Self> {
        usize::try_from(offset).ok().filter(|&offset| (1..LIST_MAX_ITEMS).contains(&offset))?;
        Some(Self { snapshot, offset })
    }

    pub fn snapshot(self) -> NonZeroU64 { self.snapshot }

    pub fn offset(self) -> u32 { self.offset }
}

impl TryFrom<(NonZeroU64, u32)> for PageCursor {
    type Error = WireError;

    fn try_from((snapshot, offset): (NonZeroU64, u32)) -> Result<Self, WireError> {
        Self::new(snapshot, offset).ok_or(WireError::Bounds)
    }
}

impl From<PageCursor> for (NonZeroU64, u32) {
    fn from(cursor: PageCursor) -> Self { (cursor.snapshot, cursor.offset) }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "ask", rename_all = "snake_case")]
pub enum Call {
    Status,
    FindReleases { search: Search, after: Option<PageCursor> },
    FindAny { search: Search, after: Option<PageCursor> },
    FindArtists { search: Search, after: Option<PageCursor> },
    Tracked { after: Option<PageCursor> },
    ArtistNumbers { after: Option<PageCursor> },
    KnownArtist { artist: MusicBrainzId },
    AlbumsOf { artist: LidarrNumber, after: Option<PageCursor> },
    ReleasesOf { artist: LidarrNumber, after: Option<PageCursor> },
    Listed { artist: LidarrNumber, after: Option<PageCursor> },
    Busy { artists: Vec<LidarrNumber> },
    Pending { after: Option<PageCursor> },
    /// The authenticated account owns the history. There is no account selector.
    AskedHistory { after: Option<PageCursor> },
    BatchLines { job: JobId, after: Option<PageCursor> },
    /// Reply to NeedsResolution for the original batch. Null ends the lookup
    /// without a release. An identical resend acknowledges the saved answer.
    ResolveBatchLine { job: JobId, index: u16, release: Option<MusicBrainzId> },
    Begin { request_id: RequestId, change: Change },
    After { job: JobId },
    Queue { after: Option<PageCursor> },
    CancelQueued { job: JobId },
}

impl Value for Call {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let fields = Fields::read(raw)?;
        let tag: String = member(&fields, "ask")?;
        let after = || member(&fields, "after");
        let search = || member(&fields, "search");
        let number = || member(&fields, "artist");
        let call = match tag.as_str() {
            "status" => Self::Status,
            "find_releases" => Self::FindReleases { search: search()?, after: after()? },
            "find_any" => Self::FindAny { search: search()?, after: after()? },
            "find_artists" => Self::FindArtists { search: search()?, after: after()? },
            "tracked" => Self::Tracked { after: after()? },
            "artist_numbers" => Self::ArtistNumbers { after: after()? },
            "known_artist" => Self::KnownArtist { artist: member(&fields, "artist")? },
            "albums_of" => Self::AlbumsOf { artist: number()?, after: after()? },
            "releases_of" => Self::ReleasesOf { artist: number()?, after: after()? },
            "listed" => Self::Listed { artist: number()?, after: after()? },
            "busy" => Self::Busy { artists: member(&fields, "artists")? },
            "pending" => Self::Pending { after: after()? },
            "asked_history" => Self::AskedHistory { after: after()? },
            "batch_lines" => Self::BatchLines { job: member(&fields, "job")?, after: after()? },
            "resolve_batch_line" => Self::ResolveBatchLine {
                job: member(&fields, "job")?,
                index: member(&fields, "index")?,
                release: member(&fields, "release")?,
            },
            "begin" => Self::Begin { request_id: fields.get("request_id")?, change: object_json(raw_member(&fields, "change")?)? },
            "after" => Self::After { job: member(&fields, "job")? },
            "queue" => Self::Queue { after: after()? },
            "cancel_queued" => Self::CancelQueued { job: member(&fields, "job")? },
            _ => return Err(BadMessage::Form),
        };
        call.check().map_err(BadMessage::from)?;
        Ok(call)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "change", rename_all = "snake_case")]
pub enum Change {
    Request { offer: OfferName },
    AddArtist { artist: MusicBrainzId },
    AddWanting { artist: MusicBrainzId, offers: Vec<OfferName> },
    Want {
        #[serde(deserialize_with = "object")]
        artist: ArtistTarget,
        #[serde(deserialize_with = "objects")]
        albums: Vec<AlbumTarget>,
    },
    ListSingles {
        #[serde(deserialize_with = "object")]
        artist: ArtistTarget,
        offer: OfferName,
    },
    Cancel { album: LidarrNumber, release: MusicBrainzId },
    Batch {
        singles: bool,
        #[serde(deserialize_with = "objects")]
        lines: Vec<BatchLine>,
    },
}

/// The artist the person saw, by its two independent identities.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtistTarget {
    pub id: LidarrNumber,
    pub artist: MusicBrainzId,
}

impl ArtistTarget {
    /// Pass the live number returned by `known_artist(self.artist.as_str())`.
    /// Do this again at execution, under the same mutation turn as the effect.
    pub fn check_current(&self, current: Option<i64>) -> Result<(), Refusal> {
        if current == Some(self.id.get()) { Ok(()) } else { Err(Refusal::SearchAgain) }
    }
}

/// An album from the selected artist's list, with the release-group ID the
/// person saw beside Lidarr's number.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlbumTarget {
    pub id: LidarrNumber,
    pub release: MusicBrainzId,
}

impl AlbumTarget {
    /// `rows` must come from the confirmed artist's list or the same artist's
    /// saved, session-owned offers. Two rows claiming the number are ambiguous.
    pub fn check_current<T: ListedTarget>(&self, rows: &[T]) -> Result<(), Refusal> {
        let mut numbered = rows.iter().filter(|row| row.number() == self.id.get());
        if numbered.next().is_some_and(|row| row.release_id() == self.release.as_str()) && numbered.next().is_none() {
            Ok(())
        } else {
            Err(Refusal::NoLongerListed)
        }
    }
}

/// Allows the same check against a session's displayed rows and Lidarr's live rows.
pub trait ListedTarget {
    fn number(&self) -> i64;
    fn release_id(&self) -> &str;
}

impl ListedTarget for ListedView {
    fn number(&self) -> i64 { self.id.get() }
    fn release_id(&self) -> &str { self.album.as_str() }
}

impl ListedTarget for Listed {
    fn number(&self) -> i64 { self.id }
    fn release_id(&self) -> &str { &self.album }
}

/// All selected names must be resolved in the requesting session's offer book,
/// in input order. Run this again against the durable plan before adding.
pub fn check_add_wanting(artist: &MusicBrainzId, selected: &[OfferName], offers: &[AlbumView]) -> Result<(), Refusal> {
    if !selected.is_empty() && selected.len() == offers.len()
        && selected.iter().zip(offers).all(|(name, offer)| *name == offer.album && offer.artist_id.as_ref() == Some(artist))
    {
        Ok(())
    } else {
        Err(Refusal::SearchAgain)
    }
}

pub fn check_list_singles(
    artist: &ArtistTarget,
    selected: &OfferName,
    offer: &AlbumView,
    current: Option<i64>,
) -> Result<(), Refusal> {
    check_add_wanting(&artist.artist, std::slice::from_ref(selected), std::slice::from_ref(offer))?;
    artist.check_current(current)
}

/// Validate the exact targets while holding the mutation turn, then select only
/// albums that need placing. Pass the returned numbers and a durable save of
/// these placements to `Lidarr::want_before`. The other targets can still be
/// recorded in asked history, without placing them again.
pub fn placements_for_want(
    artist: &ArtistTarget,
    selected: &[AlbumTarget],
    current_number: Option<i64>,
    rows: &[Listed],
) -> Result<Vec<AlbumPlacement>, Refusal> {
    artist.check_current(current_number)?;
    let mut placements = Vec::new();
    for target in selected {
        target.check_current(rows)?;
        if let Some(row) = rows.iter().find(|row| row.id == target.id.get()) {
            let placement = AlbumPlacement::from_listed(artist.artist.as_str(), artist.id.get(), row);
            if placement.newly_placed() {
                placements.push(placement);
            }
        }
    }
    Ok(placements)
}

/// A playlist line is deliberately just three names. It goes through bulk's lookup
/// rules on the server. It cannot carry a playlist ID, a Lidarr setting or an album body.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchLine {
    pub artist: String,
    pub album: String,
    pub song: String,
}

impl BatchLine {
    /// For NeedsResolution, the submitting device records that the lookup
    /// started under this job and line before calling once. Save its result
    /// before sending. If interrupted before the result was saved, submit None.
    /// On a lost response resend the saved result without another lookup.
    pub fn resolve_on_device(&self, musicbrainz: &MusicBrainz, singles: bool) -> Result<Option<MusicBrainzId>, String> {
        musicbrainz.release_with(&self.artist, &self.song, &self.album, singles)?
            .map(|release| MusicBrainzId::try_from(release).map_err(|error| error.to_string())).transpose()
    }

    fn valid(&self) -> bool {
        // An imported playlist can omit the album. The released bulk lookup then
        // finds it via the song. Keep the field present and use an empty string.
        valid_name_to_find(&self.artist)
            && valid_name_to_find(&self.song)
            && (self.album.is_empty() || (valid_name_to_find(&self.album)
                // the design does not say whether a batch album title can select a
                // reserved lookup. Bulk prefixes the search with this title, as is
                // and undecorated. Only ordinary name searches belong here.
                && !reserved_lookup(&self.album)
                && !reserved_lookup(&crate::text::undecorated(&self.album))))
    }
}

/// The persisted fallback for one original line, after account, session and job checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatchResolutionState<'a> {
    Awaiting { since_ms: u64 },
    Saved(Option<&'a MusicBrainzId>),
    /// A missing result expired or its submitting session ended.
    Closed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatchResolutionWrite {
    Save,
    Replay,
}

/// Project an unresolved line from `since_ms`, the line's persisted waiting time, and
/// the same effective clock used to check the submitting session. Since S19k that time
/// is the app's last accepted answer on the line's list (`batch_resolution_restarted`
/// moves it), or when the server reached the line if no answer has come since; so a
/// line closes five minutes after the app last answered on its list. Persist NotFound
/// on closure, then allow the accepted batch to finish even if that original session
/// is gone. This changes no authority for API reads.
pub fn batch_resolution_progress(since_ms: u64, now_ms: u64, submitting_session_live: bool) -> BatchLineProgress {
    if submitting_session_live && now_ms.saturating_sub(since_ms) < RESOLUTION_WAIT_SECONDS * 1000 {
        BatchLineProgress::NeedsResolution
    } else {
        BatchLineProgress::NotFound
    }
}

/// S19k: an answer the app gives on a list restarts the clock of that list's lines still
/// waiting for it, each only while it is still within its limit: `Some(now_ms)`, the time to
/// keep as the line's `awaiting_ms`. So a line's limit is five minutes with no answer from the
/// app on its list, not five minutes from when the server reached it: the app looks the lines
/// up one after another, and a song that waited its turn is not "too late" for that. A line
/// already past its limit (or whose session has ended) stays closed: `None`.
pub fn batch_resolution_restarted(since_ms: u64, now_ms: u64, submitting_session_live: bool) -> Option<u64> {
    (now_ms > since_ms
        && batch_resolution_progress(since_ms, now_ms, submitting_session_live) == BatchLineProgress::NeedsResolution)
        .then_some(now_ms)
}

/// Apply the expiry rule to every unresolved row before testing whether to
/// park the batch. Once all name lookups have finished, NeedsResolution is
/// the only work blocking the prepared batch, even with Found rows ready.
/// A parked batch releases its account worker place. Once all resolutions
/// close, it can enter the same queue again with its accepted work intact.
pub fn batch_parked_on_app(rows: &[BatchLineView]) -> bool {
    rows.iter().any(|row| matches!(row.progress, BatchLineProgress::NeedsResolution))
        && !rows.iter().any(|row| matches!(row.progress, BatchLineProgress::Waiting | BatchLineProgress::Asked { .. }))
}

/// Save a first answer durably before retrying the exact Lidarr lookup.
/// Keep the saved answer even after the line becomes terminal. Check the
/// submitting session before accepting it. Record that the retry has started
/// before calling Lidarr. After a cut with no verdict, fail the line closed.
pub fn check_batch_resolution(
    state: BatchResolutionState<'_>,
    release: Option<&MusicBrainzId>,
    now_ms: u64,
    submitting_session_live: bool,
) -> Result<BatchResolutionWrite, Refusal> {
    match state {
        BatchResolutionState::Awaiting { since_ms }
            if batch_resolution_progress(since_ms, now_ms, submitting_session_live) == BatchLineProgress::NeedsResolution =>
        {
            Ok(BatchResolutionWrite::Save)
        }
        BatchResolutionState::Saved(known) if submitting_session_live && known == release => Ok(BatchResolutionWrite::Replay),
        _ => Err(Refusal::NotAllowed),
    }
}

/// S13 performs one Lidarr lookup for this exact release ID and uses this
/// selection rule. The device's input supplies only the MusicBrainz ID.
/// This is the same ID and release-kind test as the released song fallback.
pub fn batch_fallback_offer<'a>(release: &MusicBrainzId, singles: bool, found: &'a [Offer]) -> Option<&'a Offer> {
    found.iter().find(|offer| offer.album == release.as_str() && (singles || offer.kind() == "Album"))
}

/// Reconcile an interrupted request or batch from the verified artist's list
/// on the original endpoint. The durable album-level observation must predate
/// the placement write. Presence alone records history without removal rights.
pub fn batch_effect_confirmed(
    offer: &Offer,
    artist: &ArtistTarget,
    current_number: Option<i64>,
    listed: &[Listed],
    placement: Option<&AlbumPlacement>,
) -> PlacementRecovery {
    if offer.artist_id != artist.artist.as_str() || artist.check_current(current_number).is_err() {
        return PlacementRecovery::Unconfirmed;
    }
    let mut matching = listed.iter().filter(|row| row.album == offer.album);
    let Some(row) = matching.next() else { return PlacementRecovery::Unconfirmed };
    if row.id <= 0 || (!row.wanted && !row.have) || matching.next().is_some()
        || listed.iter().filter(|other| other.id == row.id).count() != 1
    {
        return PlacementRecovery::Unconfirmed;
    }
    let placed = placement.is_some_and(|before| {
        before.newly_placed() && before.artist == offer.artist_id && before.release == offer.album
            && before.artist_number.is_none_or(|number| number == artist.id.get())
            && before.album_number.is_none_or(|number| number == row.id)
    });
    PlacementRecovery::Listed { placed }
}

fn within(count: usize, max: usize) -> Result<(), WireError> {
    require(count <= max)
}

fn require(valid: bool) -> Result<(), WireError> {
    if valid { Ok(()) } else { Err(WireError::Bounds) }
}

fn unique<T: Ord>(items: &[T]) -> bool {
    let mut seen = BTreeSet::new();
    items.iter().all(|item| seen.insert(item))
}

fn batch_offset(cursor: PageCursor) -> Option<usize> {
    usize::try_from(cursor.offset()).ok().filter(|offset| *offset < BATCH_MAX_LINES)
}

impl Call {
    fn check(&self) -> Result<(), WireError> {
        match self {
            Self::Busy { artists } => {
                within(artists.len(), BUSY_MAX_ARTISTS)?;
                require(unique(artists))
            }
            Self::BatchLines { after, .. } => {
                require(after.is_none_or(|cursor| batch_offset(cursor).is_some()))
            }
            Self::ResolveBatchLine { index, .. } => require(usize::from(*index) < BATCH_MAX_LINES),
            Self::Begin { change, .. } => change.check(),
            _ => Ok(()),
        }
    }
}

impl wire::Message for Message {}

impl Change {
    fn check(&self) -> Result<(), WireError> {
        // the design does not say whether to accept an empty change or repeated selections.
        // Refuse both. The batch preserves repeated lines, which can name the same song.
        match self {
            Self::AddWanting { offers, .. } => {
                within(offers.len(), CHANGE_MAX_RELEASES)?;
                require(!offers.is_empty() && unique(offers))
            }
            Self::Want { albums, .. } => {
                within(albums.len(), CHANGE_MAX_RELEASES)?;
                require(!albums.is_empty()
                    && unique(&albums.iter().map(|album| album.id).collect::<Vec<_>>())
                    && unique(&albums.iter().map(|album| &album.release).collect::<Vec<_>>()))
            }
            Self::Batch { lines, .. } => {
                within(lines.len(), BATCH_MAX_LINES)?;
                require(!lines.is_empty() && lines.iter().all(BatchLine::valid))
            }
            _ => Ok(()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Availability {
    Ready,
    Unconfigured,
    Unavailable,
}

/// Closed codes. No Lidarr error, HTTP error, credential or arbitrary sentence goes on
/// the wire. the design does not say how to label the other refusals. Keep separate
/// codes for the cases the screen can act on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Refusal {
    SwitchedOff,
    SearchAgain,
    Busy,
    NotAllowed,
    AskedByOthers,
    NotSignedIn,
    StartAgain,
    Malformed,
    Incompatible,
    TooLarge,
    LidarrUnavailable,
    LidarrRefused,
    NotAmongReleases,
    WouldNotKeep,
    NoLongerListed,
    LidarrNotSetUp,
    LidarrNoProfiles,
    LidarrSinglesProfileNoNumber,
    LidarrSoundtracksProfileNoNumber,
    LidarrBehindSignIn,
    LidarrSignInRejected,
    LidarrKeyRefused,
    LidarrUnrecognized,
    LidarrCouldNotRestore,
    JobNotFound,
    NotDealtWith,
}

impl Refusal {
    /// Render a refusal for someone making a request in the app.
    pub fn app_sentence(self) -> Cow<'static, str> {
        Cow::Borrowed(match self {
            Self::SwitchedOff => APP_DISABLED,
            Self::LidarrUnavailable => APP_UNAVAILABLE,
            Self::LidarrRefused => "The request could not be completed. Try again in a moment.",
            Self::NotAmongReleases => "That album isn’t listed among the artist’s releases.",
            Self::WouldNotKeep => "The album couldn’t be added to Requests. Try again in a moment.",
            Self::NoLongerListed => "That album is no longer listed.",
            Self::LidarrNotSetUp | Self::LidarrNoProfiles | Self::LidarrSinglesProfileNoNumber
            | Self::LidarrSoundtracksProfileNoNumber | Self::LidarrBehindSignIn
            | Self::LidarrSignInRejected | Self::LidarrKeyRefused | Self::LidarrUnrecognized =>
                "The server couldn’t process this request. Ask the Nexus server admin to check Requests.",
            Self::LidarrCouldNotRestore => "The album was requested. The server couldn’t restore one of its request settings.",
            other => return other.sentence(None),
        })
    }

    /// Server-side wording, including details of the request service and its configuration.
    pub fn sentence(self, wanted: Option<&Offer>) -> Cow<'static, str> {
        match (self, wanted) {
            (Self::NotAmongReleases, Some(offer)) => return lidarr::not_among_releases(offer).into(),
            (Self::WouldNotKeep, Some(offer)) => return lidarr::would_not_keep(offer).into(),
            (Self::LidarrCouldNotRestore, Some(offer)) => return lidarr::could_not_restore(offer).into(),
            _ => {}
        }
        Cow::Borrowed(match self {
            Self::SwitchedOff => "Requests are switched off for you.",
            Self::SearchAgain => "This offer has gone. Search again.",
            Self::Busy => "Requests are busy. Try again in a moment.",
            Self::NotAllowed => "You can't make that request.",
            Self::AskedByOthers => "Another account asked for this album. Ask an admin to take it off the list.",
            Self::NotSignedIn => "Sign in to Nexus Music again.",
            Self::StartAgain => "The server's data was put back. Sign in again.",
            Self::Malformed => "The request wasn't understood.",
            Self::Incompatible => "Update Nexus Music to make this request.",
            Self::TooLarge => "There's too much to show. Try a narrower search.",
            Self::LidarrUnavailable => "The Nexus server couldn't reach Lidarr.",
            Self::LidarrRefused => "Lidarr answered with an error. Try again in a moment.",
            Self::NotAmongReleases => "Lidarr doesn't list that album among the artist's releases.",
            Self::WouldNotKeep => "Lidarr wouldn't keep that album on its list. Try again in a minute.",
            Self::NoLongerListed => crate::requests::NO_LONGER_LISTED,
            Self::LidarrNotSetUp => lidarr::NO_MUSIC_FOLDER,
            Self::LidarrNoProfiles => lidarr::NO_PROFILES,
            Self::LidarrSinglesProfileNoNumber => lidarr::SINGLES_PROFILE_NO_NUMBER,
            Self::LidarrSoundtracksProfileNoNumber => lidarr::SOUNDTRACKS_PROFILE_NO_NUMBER,
            Self::LidarrBehindSignIn => lidarr::NEEDED,
            Self::LidarrSignInRejected => lidarr::SIGN_IN_REJECTED,
            Self::LidarrKeyRefused => lidarr::KEY_REFUSED,
            Self::LidarrUnrecognized => lidarr::UNRECOGNIZED_LIDARR,
            Self::LidarrCouldNotRestore => "The album was requested, but Lidarr's new releases setting couldn't be restored.",
            Self::JobNotFound => "The Nexus server no longer has that request.",
            Self::NotDealtWith => "The Nexus server couldn't deal with the request.",
        })
    }
}

/// Classify an existing Lidarr error before reporting or logging the outcome.
/// `wanted` is the server's own offer, when the operation concerned one album.
/// The bulk worker can store the same reason without its final period.
pub fn refusal_for(error: &str, wanted: Option<&Offer>) -> Refusal {
    let error = if error.ends_with('.') { Cow::Borrowed(error) } else { Cow::Owned(format!("{error}.")) };
    match error.as_ref() {
        crate::requests::NO_LONGER_LISTED => Refusal::NoLongerListed,
        error if error == Refusal::SwitchedOff.sentence(None) => Refusal::SwitchedOff,
        error if error == Refusal::WouldNotKeep.sentence(None) => Refusal::WouldNotKeep,
        error if error == Refusal::SearchAgain.sentence(None) => Refusal::SearchAgain,
        lidarr::NO_MUSIC_FOLDER => Refusal::LidarrNotSetUp,
        lidarr::NO_PROFILES => Refusal::LidarrNoProfiles,
        lidarr::SINGLES_PROFILE_NO_NUMBER => Refusal::LidarrSinglesProfileNoNumber,
        lidarr::SOUNDTRACKS_PROFILE_NO_NUMBER => Refusal::LidarrSoundtracksProfileNoNumber,
        lidarr::NEEDED => Refusal::LidarrBehindSignIn,
        lidarr::SIGN_IN_REJECTED => Refusal::LidarrSignInRejected,
        lidarr::KEY_REFUSED => Refusal::LidarrKeyRefused,
        lidarr::UNRECOGNIZED_LIDARR => Refusal::LidarrUnrecognized,
        error if error.starts_with("Couldn't reach Lidarr.") => Refusal::LidarrUnavailable,
        error if wanted.is_some_and(|offer| error == lidarr::not_among_releases(offer)) => Refusal::NotAmongReleases,
        error if wanted.is_some_and(|offer| error == lidarr::would_not_keep(offer)) => Refusal::WouldNotKeep,
        error if wanted.is_some_and(|offer| error == lidarr::could_not_restore(offer)) => Refusal::LidarrCouldNotRestore,
        _ => Refusal::LidarrRefused,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "done", rename_all = "snake_case")]
pub enum Completed {
    Requested { placed: bool },
    ArtistAdded { count: u32 },
    AddedWanting { artist: LidarrNumber },
    Wanted,
    ListedSingles,
    Cancelled,
    Batch,
}

impl Completed {
    pub fn sentence(&self) -> &'static str {
        match self {
            Self::Requested { .. } => "The album has been requested.",
            Self::ArtistAdded { .. } => "The artist is being followed for requests.",
            Self::AddedWanting { .. } | Self::Wanted => "The releases have been requested.",
            Self::ListedSingles => "The artist's singles will be listed.",
            Self::Cancelled => "The request has been removed.",
            Self::Batch => "The request batch has finished.",
        }
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "answer", rename_all = "snake_case")]
pub enum Answer {
    Status { lidarr: Availability },
    FoundReleases {
        #[serde(deserialize_with = "objects")]
        albums: Vec<AlbumView>,
        #[serde(deserialize_with = "objects")]
        singles: Vec<SingleView>,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        next: Option<PageCursor>,
    },
    FoundAny {
        #[serde(deserialize_with = "objects")]
        albums: Vec<AlbumView>,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        next: Option<PageCursor>,
    },
    FoundArtists {
        #[serde(deserialize_with = "objects")]
        artists: Vec<ArtistView>,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        next: Option<PageCursor>,
    },
    Tracked { artists: Vec<MusicBrainzId>, #[serde(deserialize_with = "Deserialize::deserialize")] next: Option<PageCursor> },
    ArtistNumbers { artists: Vec<(MusicBrainzId, LidarrNumber)>, #[serde(deserialize_with = "Deserialize::deserialize")] next: Option<PageCursor> },
    KnownArtist {
        #[serde(deserialize_with = "Deserialize::deserialize")]
        artist: Option<(LidarrNumber, String)>,
    },
    AlbumsOf {
        #[serde(deserialize_with = "objects")]
        albums: Vec<ReleaseView>,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        next: Option<PageCursor>,
    },
    ReleasesOf {
        #[serde(deserialize_with = "objects")]
        releases: Vec<ReleaseView>,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        next: Option<PageCursor>,
    },
    Listed {
        #[serde(deserialize_with = "objects")]
        releases: Vec<ListedView>,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        next: Option<PageCursor>,
    },
    /// the design does not say how to fit 500 64-bit numbers in a small answer.
    /// Return their zero-based positions in the call's vector.
    Busy { positions: Vec<u16>, stamp: u64 },
    Pending {
        #[serde(deserialize_with = "objects")]
        albums: Vec<PendingView>,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        next: Option<PageCursor>,
    },
    AskedHistory {
        #[serde(deserialize_with = "objects")]
        rows: Vec<AskedRelease>,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        next: Option<PageCursor>,
    },
    Queue {
        #[serde(deserialize_with = "objects")]
        items: Vec<QueuedItem>,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        next: Option<PageCursor>,
    },
    QueueCancelled,
    BatchLines {
        #[serde(deserialize_with = "objects")]
        lines: Vec<BatchLineView>,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        next: Option<PageCursor>,
    },
    BatchResolutionAccepted,
    Begun { job: JobId },
    Working,
    Done {
        #[serde(deserialize_with = "object")]
        result: Completed,
    },
    Failed { reason: Refusal },
    Refused { reason: Refusal },
}

/// MusicBrainz group ID doubles as the offer's name. A mutation must still find that
/// name in its own session's offers; the name conveys no authority by itself.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlbumView {
    pub album: OfferName,
    pub title: String,
    // the design does not say how to encode missing metadata from Lidarr. A release
    // listing can have no embedded artist; only an offer with an artist ID is actionable.
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub artist_id: Option<MusicBrainzId>,
    pub artist: String,
    pub year: String,
    pub cover: String,
    pub requested: bool,
    pub kind: Kind,
    pub soundtrack: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Album,
    Ep,
    Single,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtistView {
    pub id: MusicBrainzId,
    pub name: String,
    pub about: String,
    pub cover: String,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SingleView {
    pub title: String,
    pub artist_id: MusicBrainzId,
    pub votes: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseView {
    #[serde(deserialize_with = "object")]
    pub album: AlbumView,
    pub have: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListedView {
    pub album: MusicBrainzId,
    pub id: LidarrNumber,
    pub wanted: bool,
    pub have: bool,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingView {
    pub id: LidarrNumber,
    pub album: MusicBrainzId,
    pub title: String,
    pub artist: String,
    /// Whether this authenticated account may take this row off Lidarr's list.
    pub removable: bool,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub progress: Option<u8>,
}

/// A durable request, including one that has already arrived. Build this from
/// the ownership record, independent of Lidarr's current pending list.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskedRelease {
    pub release: MusicBrainzId,
    pub artist_id: MusicBrainzId,
    pub title: String,
    pub artist: String,
    pub cover: String,
    pub asked_ms: u64,
}

impl AskedRelease {
    fn valid(&self) -> bool {
        safe_text(&self.title, NAME_MAX_BYTES)
            && safe_text(&self.artist, NAME_MAX_BYTES)
            && safe_text(&self.cover, COVER_MAX_BYTES)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueuedKind {
    Album,
    Artist,
    Cancel,
    Releases,
    Batch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum QueueState {
    Working,
    Queued,
    BatchWorking { added: u16, total: u16 },
    BatchQueued { total: u16 },
    WaitingForYou { pending: u16, total: u16, can_resolve: bool },
    Failed { reason: Refusal },
}

impl QueueState {
    /// Short summary for batch rows shown in the Requests queue.
    pub fn batch_summary(self) -> Option<String> {
        match self {
            Self::BatchWorking { added, total } => Some(format!("{added} of {total} added")),
            Self::BatchQueued { total } => Some(format!("queued: {total} to add")),
            Self::WaitingForYou { pending, can_resolve: true, .. } => {
                Some(format!("waiting for you: {pending} to choose"))
            }
            Self::WaitingForYou { can_resolve: false, .. } => {
                Some("waiting for a choice on another device".to_owned())
            }
            Self::Working | Self::Queued | Self::Failed { .. } => None,
        }
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueuedItem {
    pub job: JobId,
    pub kind: QueuedKind,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub release: Option<MusicBrainzId>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub artist_id: Option<MusicBrainzId>,
    pub title: String,
    pub artist: String,
    pub cover: String,
    #[serde(deserialize_with = "object")]
    pub state: QueueState,
}

impl QueuedItem {
    fn valid(&self) -> bool {
        let state_ok = match self.state {
            QueueState::BatchWorking { added, total } => {
                self.kind == QueuedKind::Batch && total > 0 && usize::from(total) <= BATCH_MAX_LINES && added <= total
            }
            QueueState::BatchQueued { total } => {
                self.kind == QueuedKind::Batch && total > 0 && usize::from(total) <= BATCH_MAX_LINES
            }
            QueueState::WaitingForYou { pending, total, .. } => {
                self.kind == QueuedKind::Batch && pending > 0 && pending <= total && usize::from(total) <= BATCH_MAX_LINES
            }
            QueueState::Working | QueueState::Queued => self.kind != QueuedKind::Batch,
            QueueState::Failed { .. } => true,
        };
        state_ok
            && safe_text(&self.title, NAME_MAX_BYTES)
            && safe_text(&self.artist, NAME_MAX_BYTES)
            && safe_text(&self.cover, COVER_MAX_BYTES)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueRow { pub job: JobId, pub title: String, pub detail: String }

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QueueProjection { pub in_progress: Vec<QueueRow>, pub failed: Vec<QueueRow>, pub sidebar: String }

/// Project server `Call::Queue` rows into Requests page sections and sidebar label.
pub fn project_queue(items: &[QueuedItem]) -> QueueProjection {
    let mut out = QueueProjection::default();
    for item in items {
        let cancel = item.kind == QueuedKind::Cancel;
        let title = if item.kind == QueuedKind::Batch { "List of albums" }
            else if !item.title.is_empty() { &item.title }
            else if cancel { "Taking an album off the list" }
            else if !item.artist.is_empty() { &item.artist }
            else { "Request" }.to_owned();
        let label = |s: String| if !item.artist.is_empty() && !matches!(item.kind, QueuedKind::Artist | QueuedKind::Batch) {
            format!("{} · {s}", item.artist)
        } else { s };
        let (list, detail) = match item.state {
            QueueState::Working => (&mut out.in_progress, label(if cancel { "Working on it now" } else { "Adding now" }.into())),
            QueueState::Queued => (&mut out.in_progress, label("Queued".into())),
            QueueState::BatchWorking { added, total } => (&mut out.in_progress, format!("{added} of {total} added")),
            QueueState::BatchQueued { total } => (&mut out.in_progress, format!("Queued · {total} to add")),
            QueueState::WaitingForYou { pending, can_resolve: true, .. } => (&mut out.in_progress, format!("Looking up releases · {pending} left")),
            QueueState::WaitingForYou { can_resolve: false, .. } => (&mut out.in_progress, "The device that sent this list looks up albums while Nexus Music is open there.".into()),
            QueueState::Failed { reason } => {
                let why = if reason == Refusal::LidarrUnavailable {
                    "Requests couldn't be reached in time. Request it again.".to_owned()
                } else {
                    reason.app_sentence().into_owned()
                };
                (&mut out.failed, if cancel { label(format!("Couldn't be taken off the list · {why}")) } else { label(why) })
            }
        };
        list.push(QueueRow { job: item.job, title, detail });
    }
    out.sidebar = if out.in_progress.is_empty() { "Requests".into() } else { format!("Requests ({})", out.in_progress.len()) };
    out
}

/// [`project_queue`] for a device whose own progress block shows `shown`: that job
/// is left out of "In progress" (the block shows it) but still counts in the sidebar.
pub fn project_queue_shown(items: &[QueuedItem], shown: Option<JobId>) -> QueueProjection {
    let mut out = project_queue(items);
    out.in_progress.retain(|row| Some(row.job) != shown);
    out
}

/// POST to [`ADMIN_ATTRIBUTION`] only after the browser marker, exact Origin,
/// live AdminPage session and current admin authority pass the shared admin gate.
/// The snapshot is bound to that page session, including on continuations.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct AttributionRead {
    pub head: RequestHead,
    pub after: Option<PageCursor>,
}

impl Value for AttributionRead {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let fields = Fields::read(raw)?;
        Ok(Self { head: fields.get("head")?, after: member(&fields, "after")? })
    }
}

impl wire::Message for AttributionRead {
    const MAX_BYTES: usize = account::SMALL_REQUEST_MAX_BYTES;
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct AttributionRow {
    pub account: AccountId,
    pub name: account::Name,
    pub asked: AskedRelease,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub arrived: Option<bool>,
}

impl Value for AttributionRow {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let fields = Fields::read(raw)?;
        Ok(Self {
            account: fields.get("account")?,
            name: fields.get("name")?,
            asked: object_json(raw_member(&fields, "asked")?)?,
            arrived: fields.0.get("arrived").map(|raw| bool::read(raw)).transpose()?,
        })
    }
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct AttributionPage {
    /// One row per recorded requesting account and release, including arrivals.
    pub rows: Vec<AttributionRow>,
    pub next: Option<PageCursor>,
}

impl Value for AttributionPage {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let fields = Fields::read(raw)?;
        let rows: Vec<&RawValue> = wire::plain_json(raw_member(&fields, "rows")?.get())?;
        within(rows.len(), PAGE_MAX_ITEMS).map_err(BadMessage::from)?;
        if rows.iter().any(|row| row.get().len() > ITEM_MAX_BYTES) {
            return Err(BadMessage::TooLarge);
        }
        let next = member(&fields, "next")?;
        let rows = rows.into_iter().map(AttributionRow::read).collect::<Result<_, _>>()?;
        let page = Self { rows, next };
        page.validate().map_err(BadMessage::from)?;
        Ok(page)
    }
}

impl AttributionPage {
    fn validate(&self) -> Result<(), WireError> {
        check_page(self.rows.len(), PAGE_MAX_ITEMS, self.next)?;
        require(self.rows.iter().all(|row| row.asked.valid()))?;
        check_items(&self.rows)
    }
}

// Validate the payload on both read and write; the generic admin envelope's
// default check does not recursively call Value::check on the payload.
impl admin::ResultBody for AttributionPage {
    const MAX_BYTES: usize = LIST_REPLY_MAX_BYTES;
}

pub type AttributionReply = admin::Reply<AttributionPage>;

pub fn read_attribution(body: &[u8]) -> Result<AttributionRead, WireError> {
    wire::read(body).map_err(Into::into)
}

pub fn write_attribution(read: &AttributionRead) -> Result<WireBody, WireError> {
    wire::encode(read).map_err(Into::into)
}

pub fn read_attribution_reply(status: u16, body: &[u8]) -> Result<AttributionReply, WireError> {
    admin::read_reply(status, body).map_err(Into::into)
}

pub fn write_attribution_reply(reply: &AttributionReply) -> Result<WireBody, WireError> {
    if let admin::Reply::Done(page) = reply {
        page.validate()?;
    }
    wire::encode(reply).map_err(Into::into)
}

/// The backend reports progress against the original zero-based submitted index.
/// The app keeps its local playlist associations by that index.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchLineView {
    pub index: u16,
    /// This batch supplied the effect that placed the album.
    pub placed: bool,
    #[serde(deserialize_with = "object")]
    pub progress: BatchLineProgress,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum BatchLineProgress {
    Waiting,
    /// Only the original submitting live session supplies this line's resolution.
    /// The device uses its saved input line and the batch's original preference.
    NeedsResolution,
    Found { #[serde(deserialize_with = "object")] album: BatchAlbum },
    Asked { #[serde(deserialize_with = "object")] album: BatchAlbum },
    Done { #[serde(deserialize_with = "object")] album: BatchAlbum },
    NotFound,
    Failed {
        reason: Refusal,
        #[serde(deserialize_with = "optional_object")]
        album: Option<BatchAlbum>,
    },
}

/// The release found for the line, including what the app needs to match an arrival.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchAlbum {
    pub offer: OfferName,
    pub title: String,
    pub artist: String,
}

impl BatchAlbum {
    fn from_offer(offer: &Offer) -> Option<Self> {
        Some(Self {
            offer: OfferName(MusicBrainzId::new(&offer.album)?),
            title: offer.title.clone(),
            artist: offer.artist.clone(),
        })
    }

    fn valid(&self) -> bool {
        safe_text(&self.title, NAME_MAX_BYTES) && safe_text(&self.artist, NAME_MAX_BYTES)
    }
}

impl BatchLineView {
    /// Project every original index, including aliases of a canonical want.
    /// An unconfirmed recovered effect is failed with a closed code.
    pub fn from_indexed(line: &bulk::IndexedLine) -> Result<Self, WireError> {
        let index = u16::try_from(line.index).map_err(|_| WireError::Bounds)?;
        require(usize::from(index) < BATCH_MAX_LINES)?;
        let album = line.offer.as_ref().and_then(BatchAlbum::from_offer).filter(BatchAlbum::valid);
        let progress = match (line.state, album) {
            (bulk::State::Waiting, _) => BatchLineProgress::Waiting,
            (bulk::State::Found, Some(album)) => BatchLineProgress::Found { album },
            (bulk::State::Asked, Some(album)) => BatchLineProgress::Asked { album },
            (bulk::State::Done, Some(album)) => BatchLineProgress::Done { album },
            (bulk::State::Unknown, _) => BatchLineProgress::NotFound,
            (bulk::State::Failed, album) => {
                let reason = if line.reason == bulk::INTERRUPTED_EFFECT {
                    Refusal::NotDealtWith
                } else {
                    refusal_for(&line.reason, line.offer.as_ref())
                };
                BatchLineProgress::Failed { reason, album }
            }
            _ => BatchLineProgress::Failed { reason: Refusal::LidarrUnrecognized, album: None },
        };
        let placed = line.placed && matches!(progress, BatchLineProgress::Asked { .. } | BatchLineProgress::Done { .. });
        let row = Self { index, placed, progress };
        if check_item(&row).is_err() {
            return Ok(Self { index, placed: false, progress: BatchLineProgress::Failed { reason: Refusal::TooLarge, album: None } });
        }
        Ok(row)
    }

    fn valid(&self) -> bool {
        usize::from(self.index) < BATCH_MAX_LINES
            && (!self.placed || matches!(self.progress, BatchLineProgress::Asked { .. } | BatchLineProgress::Done { .. }))
            && match &self.progress {
            BatchLineProgress::Found { album } | BatchLineProgress::Asked { album }
            | BatchLineProgress::Done { album } => album.valid(),
            BatchLineProgress::Failed { album, .. } => album.as_ref().is_none_or(BatchAlbum::valid),
            _ => true,
        }
    }
}

// Free text can contain a secret pasted into a search or returned by an upstream.
// Only the typed status and error codes are suitable for diagnostics.
macro_rules! redact_debug {
    ($($ty:ty),+ $(,)?) => {
        $(impl fmt::Debug for $ty {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.debug_struct(stringify!($ty)).finish_non_exhaustive()
            }
        })+
    };
}

redact_debug!(Search, BatchLine, Answer, AlbumView, ArtistView, SingleView, PendingView, BatchAlbum, AskedRelease, QueuedItem);

fn safe_text(text: &str, max_bytes: usize) -> bool {
    text.len() <= max_bytes && !text.chars().any(char::is_control)
}

impl AlbumView {
    fn valid(&self) -> bool {
        safe_text(&self.title, NAME_MAX_BYTES)
            && safe_text(&self.artist, NAME_MAX_BYTES)
            && safe_text(&self.cover, COVER_MAX_BYTES)
            && (self.year.is_empty() || (self.year.len() == 4 && self.year.bytes().all(|byte| byte.is_ascii_digit())))
    }
}

impl ArtistView {
    fn valid(&self) -> bool {
        safe_text(&self.name, NAME_MAX_BYTES) && safe_text(&self.about, ABOUT_MAX_BYTES) && safe_text(&self.cover, COVER_MAX_BYTES)
    }
}

impl PendingView {
    /// S13 applies this check to the current row before checking its owners and
    /// cancelling. The number alone may identify a different release now.
    pub fn check_cancel_target(&self, album: LidarrNumber, release: &MusicBrainzId) -> Result<(), Refusal> {
        if self.id == album && &self.album == release { Ok(()) } else { Err(Refusal::NoLongerListed) }
    }

    fn valid(&self) -> bool {
        safe_text(&self.title, NAME_MAX_BYTES) && safe_text(&self.artist, NAME_MAX_BYTES) && self.progress.is_none_or(|progress| progress <= 100)
    }
}

fn raw_member<'a>(fields: &Fields<'a>, key: &str) -> Result<&'a RawValue, BadMessage> {
    fields.0.get(key).copied().ok_or(BadMessage::Form)
}

fn member<T: de::DeserializeOwned>(fields: &Fields<'_>, key: &str) -> Result<T, BadMessage> {
    wire::plain_json(raw_member(fields, key)?.get())
}

fn check_item<T: Serialize>(item: &T) -> Result<(), WireError> {
    let bytes = serde_json::to_vec(item).map_err(|_| WireError::Form)?;
    within_body(bytes.len(), ITEM_MAX_BYTES)
}

fn check_items<T: Serialize>(items: &[T]) -> Result<(), WireError> {
    items.iter().try_for_each(check_item)
}

/// S13 converts Lidarr records individually before paging. An odd record, or one
/// whose encoded row exceeds the item ceiling, must not discard its neighbours.
pub fn lidarr_items<T: TryFrom<U> + Serialize, U>(items: impl IntoIterator<Item = U>) -> Vec<T> {
    items.into_iter().filter_map(|item| T::try_from(item).ok()).filter(|item| check_item(item).is_ok()).collect()
}

fn check_page(count: usize, limit: usize, next: Option<PageCursor>) -> Result<(), WireError> {
    within(count, limit)?;
    require(next.is_none_or(|next| count > 0 && usize::try_from(next.offset()).is_ok_and(|offset| offset >= count)))
}

impl Answer {
    fn check(&self) -> Result<(), WireError> {
        match self {
            Self::FoundReleases { albums, singles, next } => {
                check_page(albums.len().saturating_add(singles.len()), PAGE_MAX_ITEMS, *next)?;
                require(albums.iter().all(|album| album.kind == Kind::Album && album.valid())
                    && singles.iter().all(|single| safe_text(&single.title, NAME_MAX_BYTES) && single.votes >= 0))?;
                check_items(albums)?;
                check_items(singles)
            }
            Self::FoundAny { albums, next } => {
                check_page(albums.len(), PAGE_MAX_ITEMS, *next)?;
                require(albums.iter().all(AlbumView::valid))?;
                check_items(albums)
            }
            Self::FoundArtists { artists, next } => {
                check_page(artists.len(), PAGE_MAX_ITEMS, *next)?;
                require(artists.iter().all(ArtistView::valid))?;
                check_items(artists)
            }
            Self::Tracked { artists, next } => {
                check_page(artists.len(), PAGE_MAX_ITEMS, *next)?;
                require(unique(artists))
            }
            Self::ArtistNumbers { artists, next } => {
                check_page(artists.len(), NUMBER_PAGE_MAX_ITEMS, *next)?;
                require(unique(&artists.iter().map(|(id, _)| id).collect::<Vec<_>>()))
            }
            Self::KnownArtist { artist } => require(artist.as_ref().is_none_or(|(_, name)| safe_text(name, NAME_MAX_BYTES))),
            Self::AlbumsOf { albums, next } => {
                check_page(albums.len(), PAGE_MAX_ITEMS, *next)?;
                require(albums.iter().all(|release| release.album.kind == Kind::Album && release.album.valid()))?;
                check_items(albums)
            }
            Self::ReleasesOf { releases, next } => {
                check_page(releases.len(), PAGE_MAX_ITEMS, *next)?;
                require(releases.iter().all(|release| release.album.valid()))?;
                check_items(releases)
            }
            Self::Listed { releases, next } => check_page(releases.len(), PAGE_MAX_ITEMS, *next),
            Self::Busy { positions, .. } => {
                within(positions.len(), BUSY_MAX_ARTISTS)?;
                require(unique(positions) && positions.iter().all(|&at| usize::from(at) < BUSY_MAX_ARTISTS))
            }
            Self::Pending { albums, next } => {
                check_page(albums.len(), PAGE_MAX_ITEMS, *next)?;
                require(albums.iter().all(PendingView::valid))?;
                check_items(albums)
            }
            Self::AskedHistory { rows, next } => {
                check_page(rows.len(), PAGE_MAX_ITEMS, *next)?;
                require(rows.iter().all(AskedRelease::valid))?;
                check_items(rows)
            }
            Self::Queue { items, next } => {
                check_page(items.len(), PAGE_MAX_ITEMS, *next)?;
                require(items.iter().all(QueuedItem::valid))?;
                check_items(items)
            }
            Self::BatchLines { lines, next } => {
                check_page(lines.len(), PAGE_MAX_ITEMS, *next)?;
                require(lines.iter().all(BatchLineView::valid)
                    && lines.windows(2).all(|rows| matches!(rows, [left, right] if left.index.checked_add(1) == Some(right.index)))
                    && next.is_none_or(|next| batch_offset(next).is_some_and(|offset| {
                        lines.last().is_some_and(|last| usize::from(last.index) + 1 == offset)
                    })))?;
                check_items(lines)
            }
            _ => Ok(()),
        }
    }

    fn list_fields(&self) -> &[&str] {
        match self {
            Self::FoundReleases { .. } => &["albums", "singles"],
            Self::FoundAny { .. } | Self::AlbumsOf { .. } | Self::Pending { .. } => &["albums"],
            Self::FoundArtists { .. } | Self::Tracked { .. } | Self::ArtistNumbers { .. } => &["artists"],
            Self::ReleasesOf { .. } | Self::Listed { .. } => &["releases"],
            Self::BatchLines { .. } => &["lines"],
            Self::AskedHistory { .. } => &["rows"],
            Self::Queue { .. } => &["items"],
            _ => &[],
        }
    }
}

impl wire::Value for Answer {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let answer: Self = object_json(raw)?;
        // Count unknown fields and whitespace inside each item's original JSON, too.
        let fields = Fields::read(raw)?;
        for key in answer.list_fields() {
            let items: Vec<&RawValue> = wire::plain_json(raw_member(&fields, key)?.get())?;
            if items.iter().any(|item| item.get().len() > ITEM_MAX_BYTES) {
                return Err(BadMessage::TooLarge);
            }
        }
        answer.check().map_err(BadMessage::from)?;
        Ok(answer)
    }
}

pub type Reply = account::Reply<Answer>;

impl account::ReplyResult for Answer {
    const MAX_DONE_BYTES: usize = LIST_REPLY_MAX_BYTES;

    fn agrees(&self, _: &Receipt) -> bool {
        self.check().is_ok()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WireError {
    TooLarge,
    Form,
    Bounds,
    Status,
}

impl fmt::Display for WireError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::TooLarge => "Requests message is too large.",
            Self::Form => "Requests message is malformed.",
            Self::Bounds => "Requests message has a field out of bounds.",
            Self::Status => "The Nexus server did not return a Requests answer.",
        })
    }
}

impl From<BadMessage> for WireError {
    fn from(error: BadMessage) -> Self {
        match error {
            BadMessage::TooLarge => Self::TooLarge,
            BadMessage::Form => Self::Form,
            BadMessage::Status(_) => Self::Status,
        }
    }
}

impl From<WireError> for BadMessage {
    fn from(error: WireError) -> Self {
        match error {
            WireError::TooLarge => Self::TooLarge,
            _ => Self::Form,
        }
    }
}

/// The transport must hand in the complete body, with its declared length confirmed.
pub fn read_call(body: &[u8]) -> Result<Message, WireError> {
    wire::read(body).map_err(Into::into)
}

pub fn write_call(message: &Message) -> Result<WireBody, WireError> {
    message.call.check()?;
    wire::encode(message).map_err(Into::into)
}

pub fn read_reply(status: u16, body: &[u8]) -> Result<Reply, WireError> {
    let reply: Reply = account::read_reply(status, body)?;
    within_body(body.len(), reply_limit(&reply))?;
    Ok(reply)
}

pub fn write_reply(reply: &Reply) -> Result<WireBody, WireError> {
    if let Reply::Done { result, .. } = reply {
        result.check()?;
    }
    let bytes = wire::encode(reply)?;
    within_body(bytes.bytes().len(), reply_limit(reply))?;
    Ok(bytes)
}

fn reply_limit(reply: &Reply) -> usize {
    match reply {
        Reply::Done { result, .. } if !result.list_fields().is_empty() => LIST_REPLY_MAX_BYTES,
        _ => SMALL_REPLY_MAX_BYTES,
    }
}

fn within_body(size: usize, limit: usize) -> Result<(), WireError> {
    if size <= limit { Ok(()) } else { Err(WireError::TooLarge) }
}

fn object_json<T: de::DeserializeOwned>(raw: &RawValue) -> Result<T, BadMessage> {
    object(&mut serde_json::Deserializer::from_str(raw.get())).map_err(|_| BadMessage::Form)
}

// Serde's struct reader also accepts an array of positional fields. Require JSON
// objects wherever an object is named in the protocol.
fn object<'de, D: de::Deserializer<'de>, T: Deserialize<'de>>(input: D) -> Result<T, D::Error> {
    struct ObjectVisitor<T>(std::marker::PhantomData<T>);

    impl<'de, T: Deserialize<'de>> de::Visitor<'de> for ObjectVisitor<T> {
        type Value = T;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a JSON object")
        }

        fn visit_map<A: de::MapAccess<'de>>(self, map: A) -> Result<T, A::Error> {
            T::deserialize(de::value::MapAccessDeserializer::new(map))
        }
    }

    input.deserialize_map(ObjectVisitor(std::marker::PhantomData))
}

#[derive(Deserialize)]
#[serde(transparent, bound(deserialize = "T: Deserialize<'de>"))]
struct WireObject<T>(#[serde(deserialize_with = "object")] T);

fn objects<'de, D: de::Deserializer<'de>, T: Deserialize<'de>>(input: D) -> Result<Vec<T>, D::Error> {
    Vec::<WireObject<T>>::deserialize(input).map(|items| items.into_iter().map(|item| item.0).collect())
}

fn optional_object<'de, D: de::Deserializer<'de>, T: Deserialize<'de>>(input: D) -> Result<Option<T>, D::Error> {
    Option::<WireObject<T>>::deserialize(input).map(|item| item.map(|item| item.0))
}

// --- Server rules --------------------------------------------------------------------------

/// The per-account switch. Authentication, including whether this is an account session
/// at all, is decided before applying it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestsAccess {
    On,
    Off,
}

impl Default for RequestsAccess {
    fn default() -> Self {
        Self::On
    }
}

impl RequestsAccess {
    pub fn check(self) -> Result<(), Refusal> {
        match self {
            Self::On => Ok(()),
            Self::Off => Err(Refusal::SwitchedOff),
        }
    }
}

/// Supply every account that asked for this release at this binding and whether
/// that account placed it. Preserve a previously true bit on a later ask by the
/// same account. Members need exclusive ownership and evidence of placement.
pub fn may_cancel(access: RequestsAccess, account: AccountId, admin: bool, requesters: &[(AccountId, bool)]) -> Result<(), Refusal> {
    access.check()?;
    if admin {
        return Ok(());
    }
    if requesters.iter().any(|&(requester, _)| requester != account) {
        return Err(Refusal::AskedByOthers);
    }
    if requesters.iter().any(|&(_, placed)| placed) { Ok(()) } else { Err(Refusal::NotAllowed) }
}

/// One book per authenticated session, discarded when that session ends. S13 must
/// select this book by the authenticated session, never by data in a request.
#[derive(Default)]
pub struct SessionOffers {
    albums: VecDeque<Timed<AlbumView>>,
    artists: VecDeque<Timed<ArtistView>>,
}

struct Timed<T> {
    id: MusicBrainzId,
    offered_at: i64,
    view: T,
}

impl<T> Timed<T> {
    fn fresh(&self, now: i64) -> bool {
        now.checked_sub(self.offered_at).is_some_and(|age| (0..OFFER_LIFETIME_SECONDS).contains(&age))
    }
}

fn remember<T>(book: &mut VecDeque<Timed<T>>, max: usize, id: MusicBrainzId, view: T, now: i64) {
    // the design does not say how to handle repeats or the exact expiry boundary.
    // Reoffering renews and moves a name to the back; an hour old is already gone.
    book.retain(|old| old.id != id && old.fresh(now));
    if book.len() >= max {
        book.pop_front();
    }
    book.push_back(Timed { id, offered_at: now, view });
}

fn resolve<'a, T>(book: &'a VecDeque<Timed<T>>, id: &MusicBrainzId, now: i64) -> Result<&'a T, Refusal> {
    book.iter().find(|offer| &offer.id == id && offer.fresh(now)).map(|offer| &offer.view).ok_or(Refusal::SearchAgain)
}

impl SessionOffers {
    /// Record an offer from a successfully encoded answer, with any missing artist
    /// ID filled from backend records before making it actionable. Resolve and copy
    /// the offer into the queued job at begin so expiration cannot invalidate work
    /// already accepted. Time is monotonic seconds supplied by the server.
    pub fn remember_album(&mut self, album: AlbumView, now: i64) -> Result<(), WireError> {
        require(album.valid() && album.artist_id.is_some())?;
        check_items(std::slice::from_ref(&album))?;
        let id = album.album.0.clone();
        remember(&mut self.albums, KEPT_ALBUMS, id, album, now);
        Ok(())
    }

    pub fn remember_artist(&mut self, artist: ArtistView, now: i64) -> Result<(), WireError> {
        require(artist.valid())?;
        check_items(std::slice::from_ref(&artist))?;
        remember(&mut self.artists, KEPT_ARTISTS, artist.id.clone(), artist, now);
        Ok(())
    }

    pub fn album(&self, name: &OfferName, now: i64) -> Result<&AlbumView, Refusal> {
        resolve(&self.albums, &name.0, now)
    }

    pub fn artist(&self, id: &MusicBrainzId, now: i64) -> Result<&ArtistView, Refusal> {
        resolve(&self.artists, id, now)
    }
}

impl TryFrom<Offer> for AlbumView {
    type Error = WireError;

    fn try_from(offer: Offer) -> Result<Self, WireError> {
        let kind = match offer.kind() {
            "Album" => Kind::Album,
            "EP" => Kind::Ep,
            "Single" => Kind::Single,
            _ => return Err(WireError::Bounds),
        };
        let view = Self {
            album: OfferName(offer.album.try_into()?),
            title: clean_display_text(&offer.title),
            artist_id: if offer.artist_id.is_empty() { None } else { Some(offer.artist_id.try_into()?) },
            artist: clean_display_text(&offer.artist),
            year: offer.year,
            cover: offer.cover,
            requested: offer.requested,
            kind,
            soundtrack: offer.soundtrack,
        };
        require(view.valid())?;
        Ok(view)
    }
}

impl From<AlbumView> for Offer {
    fn from(view: AlbumView) -> Self {
        Self {
            album: view.album.0.into(),
            artist_id: view.artist_id.map(String::from).unwrap_or_default(),
            title: view.title,
            artist: view.artist,
            year: view.year,
            cover: view.cover,
            requested: view.requested,
            kind: match view.kind {
                Kind::Album => "",
                Kind::Ep => "EP",
                Kind::Single => "Single",
            }.into(),
            soundtrack: view.soundtrack,
        }
    }
}

impl TryFrom<ArtistOffer> for ArtistView {
    type Error = WireError;

    fn try_from(offer: ArtistOffer) -> Result<Self, WireError> {
        let view = Self { id: offer.id.try_into()?, name: clean_display_text(&offer.name), about: offer.about, cover: offer.cover };
        require(view.valid())?;
        Ok(view)
    }
}

impl From<ArtistView> for ArtistOffer {
    fn from(view: ArtistView) -> Self {
        Self { id: view.id.into(), name: view.name, about: view.about, cover: view.cover }
    }
}

impl TryFrom<Single> for SingleView {
    type Error = WireError;

    fn try_from(single: Single) -> Result<Self, WireError> {
        let title = clean_display_text(&single.title);
        require(safe_text(&title, NAME_MAX_BYTES) && single.votes >= 0)?;
        Ok(Self { title, artist_id: single.artist_id.try_into()?, votes: single.votes })
    }
}

impl From<SingleView> for Single {
    fn from(view: SingleView) -> Self {
        Self { title: view.title, artist_id: view.artist_id.into(), votes: view.votes }
    }
}

impl TryFrom<(Offer, bool)> for ReleaseView {
    type Error = WireError;

    fn try_from((album, have): (Offer, bool)) -> Result<Self, WireError> {
        Ok(Self { album: album.try_into()?, have })
    }
}

impl TryFrom<Listed> for ListedView {
    type Error = WireError;

    fn try_from(listed: Listed) -> Result<Self, WireError> {
        Ok(Self { album: listed.album.try_into()?, id: listed.id.try_into()?, wanted: listed.wanted, have: listed.have })
    }
}

impl From<ListedView> for Listed {
    fn from(view: ListedView) -> Self {
        Self { album: view.album.into(), id: view.id.into(), wanted: view.wanted, have: view.have }
    }
}

/// S13 fills `removable` from [`may_cancel`] for the authenticated account.
impl TryFrom<Pending> for PendingView {
    type Error = WireError;

    fn try_from(pending: Pending) -> Result<Self, WireError> {
        let view = Self {
            id: pending.id.try_into()?, album: pending.album.try_into()?,
            title: clean_display_text(&pending.title), artist: clean_display_text(&pending.artist),
            removable: false, progress: pending.progress,
        };
        require(view.valid())?;
        Ok(view)
    }
}

impl From<PendingView> for Pending {
    fn from(view: PendingView) -> Self {
        Self { id: view.id.into(), album: view.album.into(), title: view.title, artist: view.artist, progress: view.progress }
    }
}

// --- App stand-in --------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportError {
    Stopped,
    Unreachable,
    /// C61: written, and no answer could be read: whether it was done is not known.
    Unconfirmed,
    /// C61 (K6): a written delete whose answer was lost, and core's reads of the server up to
    /// its limit still showed the life it was made under.
    NotYet,
    /// C61 (K6): a written delete whose answer was lost, and core's life for the session has
    /// since moved past it: done. The life now.
    Done { life: u64 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestError {
    Wire(WireError),
    Transport(TransportError),
    Refused(Refusal),
    StillWorking(JobId),
    UnexpectedAnswer,
}

impl From<WireError> for RequestError {
    fn from(error: WireError) -> Self { Self::Wire(error) }
}

/// What a checked status says about the account's access to Requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppRoute {
    Server,
    Disabled,
    Unavailable,
}

impl AppRoute {
    /// A temporary outage leaves the last account decision in force.
    pub fn checked(self, previous: Option<Self>) -> Self {
        if self == Self::Unavailable { previous.unwrap_or(self) } else { self }
    }
}

impl RequestError {
    pub fn temporarily_unreachable(&self) -> bool {
        matches!(self, Self::Transport(TransportError::Unreachable)
            | Self::Refused(Refusal::LidarrUnavailable | Refusal::LidarrKeyRefused))
    }
}

pub const APP_DISABLED: &str = "Requests aren’t switched on for this account. The Nexus server admin decides who can make requests.";
pub const APP_CHECKING: &str = "Checking whether requests are available…";
pub const APP_OFFLINE: &str = "Turn off Offline mode to use Requests.";
pub const APP_SIGN_IN: &str = "Sign in to Nexus Music to use Requests.";
pub const APP_UNAVAILABLE: &str = "Requests can’t be reached right now. Nexus Music will retry.";
pub const APP_REVOKED: &str = "Requests are no longer available for this account. The Nexus server admin manages access.";
pub const APP_SINGLES_TITLE: &str = "Include singles and EPs";
pub const APP_SINGLES_DETAIL: &str = "Show singles and EPs in search and include them when asking for music missing from an imported playlist.";
pub const APP_EMPTY: &str = "You haven't asked for any music yet. Search for something that isn't in your library to make a request.";
pub const APP_IMPORT_ACTION: &str = "Request the missing albums";
pub const APP_REQUEST_ANY: &str = "Request any of these.";
pub const APP_BATCH_BUSY: &str = "Wait for the current Requests batch to finish before starting another.";
pub const APP_UPGRADE_TITLE: &str = "Earlier requests on this PC";
pub const APP_DROPPED_BATCH_TITLE: &str = "An earlier request batch was left unfinished";
pub const APP_DROPPED_BATCH_RETRY: &str = "You can ask for these again in Requests when it’s available.";
pub const APP_DROPPED_BATCH_NO_ITEMS: &str = "There were no remaining items to list.";
pub const APP_DROPPED_BATCH_UNREADABLE: &str = "The list of items still to request couldn’t be recovered.";
pub const APP_REMOVAL_RETRY: &str = "Some old request settings couldn’t be removed. Nexus Music will try again the next time it starts.";

pub fn app_route(status: &Result<Availability, RequestError>) -> AppRoute {
    match status {
        Ok(Availability::Ready) => AppRoute::Server,
        Ok(Availability::Unconfigured)
        | Err(RequestError::Refused(Refusal::SwitchedOff | Refusal::LidarrNotSetUp)) => AppRoute::Disabled,
        Ok(Availability::Unavailable) | Err(_) => AppRoute::Unavailable,
    }
}

pub fn app_batch_prompt(songs: usize, albums: usize, singles: bool) -> (String, String) {
    let songs = crate::requests::count(songs, "song");
    let albums = crate::requests::count(albums, "album");
    if singles {
        (
            format!("Ask for {albums} and singles?"),
            format!("The {songs} missing from the import will be requested by album, single or EP. The whole release is requested."),
        )
    } else {
        (
            format!("Ask for {albums}?"),
            format!("The {songs} missing from the import will be requested by album. Songs available only on singles or EPs are left out."),
        )
    }
}

pub fn app_batch_starting(albums: usize) -> String {
    format!("Asking for {}. You can follow the batch in Requests.", crate::requests::count(albums, "album"))
}

pub fn app_dropped_batch(written: &[u8]) -> Result<Option<Vec<String>>, serde_json::Error> {
    let batch: LegacyBatch = serde_json::from_slice(written)?;
    use crate::bulk::State;
    let waiting = batch.wants.iter().any(|want| matches!(want.state, State::Waiting | State::Found | State::Asked));
    if !waiting {
        return Ok(None);
    }
    Ok(Some(batch.wants.into_iter().filter(|want| {
        !want.placed && matches!(want.state, State::Waiting | State::Found | State::Unknown | State::Failed)
    }).flat_map(|want| {
        let titles = if want.album.is_empty() { want.songs } else { vec![want.album] };
        titles.into_iter().map(move |title| if want.artist.is_empty() { title } else { format!("{title} · {}", want.artist) })
    }).collect()))
}

pub fn app_retired_requests(written: &[u8]) -> String {
    let Ok(asked) = serde_json::from_slice::<Vec<crate::asked::Asked>>(written) else {
        return "The older request list couldn’t be read. Songs it was tracking won’t be added to playlists automatically.".into();
    };
    let albums = asked.iter().filter(|item| item.arrived == 0).map(|item| {
        if item.artist.is_empty() { item.title.clone() } else { format!("{} · {}", item.title, item.artist) }
    }).filter(|title| !title.is_empty()).collect::<Vec<_>>();
    let fills = asked.iter().filter(|item| item.arrived == 0 || item.unfilled)
        .flat_map(|item| &item.fills)
        .filter(|fill| !fill.title.is_empty())
        .map(|fill| {
            let list = if fill.playlist_name.is_empty() { "An unnamed playlist" } else { &fill.playlist_name };
            format!("{} · {}", list, fill.title)
        }).collect::<Vec<_>>();
    let mut sections = Vec::new();
    if !albums.is_empty() {
        sections.push(format!("These albums were already asked for. They can still arrive in your library. This PC will stop following them in Requests.\n\n{}", albums.join("\n")));
    }
    if !fills.is_empty() {
        sections.push(format!("Check these playlists and add any of these songs that are still missing. This PC will stop adding them automatically.\n\n{}", fills.join("\n")));
    }
    sections.join("\n\n")
}

#[derive(Deserialize)]
struct LegacyBatch {
    wants: Vec<crate::bulk::Want>,
}

/// What the app has durably recorded for one songs-only batch lookup.
#[derive(Serialize, Deserialize)]
pub enum AppBatchResolution {
    Started,
    Ready { release: Option<MusicBrainzId>, sends: u8 },
    Accepted,
    /// The server refused the answer: the line had closed before it arrived. 0.41.26 can't read
    /// it: an app keeping notes saves it as [`app_batch_kept`] says.
    Late,
}

pub enum AppBatchStep {
    Lookup,
    Send { release: Option<MusicBrainzId>, sends: u8 },
    Wait,
}

/// The step for a client that keeps no [`AppBatchNote`]: a look-up cut off before its result
/// was kept is answered empty. A client keeping notes takes [`app_batch_next`] instead.
pub fn app_batch_step(kept: Option<&AppBatchResolution>) -> AppBatchStep {
    match kept {
        None => AppBatchStep::Lookup,
        Some(AppBatchResolution::Started) => AppBatchStep::Send { release: None, sends: 1 },
        Some(AppBatchResolution::Ready { release, sends }) if *sends < 2 => {
            AppBatchStep::Send { release: release.clone(), sends: sends + 1 }
        }
        Some(AppBatchResolution::Ready { .. } | AppBatchResolution::Accepted | AppBatchResolution::Late) => AppBatchStep::Wait,
    }
}

/// C83: what an app keeps of a line beside its [`AppBatchResolution`], saved apart from it so a
/// build that knows only the resolution (0.41.26) still reads the file and passes over this.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppBatchNote {
    /// Look-ups of this line cut off before their result was kept (the app closed, or the page
    /// was left, while one ran) and met again while the server still wanted the line.
    #[serde(default)]
    pub cut_off: u8,
    /// The answer this app gave stands for no look-up (given up after a second cut-off, or
    /// refused as late), so a line the server ends as not found was missed, not not found.
    #[serde(default)]
    pub missed: bool,
    /// C83b: its last look-up failed (MusicBrainz unreachable or busy): no answer went; it is retried.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub failed: bool,
    /// C83b: refused as late while this app ran through the wait ([`app_batch_kept_late`]): slow, not away.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub late: bool,
}

impl AppBatchNote {
    pub fn is_empty(&self) -> bool { *self == Self::default() }
}

/// C83: a resolution and its note in the shape 0.41.26 reads: a reply refused as late is kept as
/// answered (`Accepted`: never sent again, as `Late` was) with the note that it was missed.
/// A bare `Late`, as 4740096f saved it, is read the same way.
pub fn app_batch_kept(kept: AppBatchResolution, note: AppBatchNote) -> (AppBatchResolution, AppBatchNote) {
    match kept {
        AppBatchResolution::Late => (AppBatchResolution::Accepted, AppBatchNote { missed: true, ..note }),
        other => (other, note),
    }
}

/// C83b: [`app_batch_kept`] for a reply refused as late, by how long this app had watched the
/// line without a break (`watched_secs`). Through most of the server's wait, it was running and
/// slow, and the line reads so; less, it was away (closed, asleep, Offline), as before.
pub fn app_batch_kept_late(note: AppBatchNote, watched_secs: u64) -> (AppBatchResolution, AppBatchNote) {
    if watched_secs < APP_BATCH_WATCHED_SECS { return app_batch_kept(AppBatchResolution::Late, note); }
    (AppBatchResolution::Accepted, AppBatchNote { late: true, ..note })
}
/// The server's wait for a look-up (five minutes), less a minute for this app to first see it.
pub const APP_BATCH_WATCHED_SECS: u64 = 240;
/// A longer break between this app's looks at the lines it is asked for ends its watch of them.
pub const APP_BATCH_WATCH_GAP_SECS: u64 = 120;
/// C85: whether a finished list whose last read keeps failing is given up: after half an hour and
/// thirty failed reads. Awake, an app backing off to a minute has made those by then; the clock may
/// count time asleep, which reads nothing, so a sleep alone never spends the allowance.
pub fn app_batch_give_up(failing_secs: u64, failed_reads: u32) -> bool { failing_secs >= 30 * 60 && failed_reads >= 30 }
/// C85: a finished list whose last read is failing while the server's other answers come.
pub const APP_BATCH_STILL_READING: &str = "Still reading an import's result. Nexus Music keeps trying.";
/// C85: what a list that ended without its songs read adds, by whether any of them had been
/// handed on to its playlist while it was worked through.
pub fn app_batch_unread(some_handed_on: bool) -> &'static str {
    if some_handed_on { "Couldn't read an import's result, so some of its songs may still be missing from the playlist. Import that playlist again." }
    else { "Couldn't read an import's result, so its missing songs weren't added to the playlist. Import that playlist again." }
}
/// C88: the same, naming the list's playlists (given for each song): the first, cut short past forty
/// characters, and how many more there are.
pub fn app_batch_unread_of<'a>(of_songs: impl IntoIterator<Item = &'a str>, some_handed_on: bool) -> String {
    unread_playlists(of_songs, some_handed_on, true)
}

/// A wrapping notice can keep the whole name, including joined characters and
/// distinguishing suffixes. Embedded newlines aren't separate notices.
pub fn app_batch_unread_full<'a>(of_songs: impl IntoIterator<Item = &'a str>, some_handed_on: bool) -> String {
    unread_playlists(of_songs, some_handed_on, false)
}

fn unread_playlists<'a>(of_songs: impl IntoIterator<Item = &'a str>, some_handed_on: bool, clip: bool) -> String {
    let mut playlists = Vec::new();
    for name in of_songs { if !name.trim().is_empty() && !playlists.contains(&name) { playlists.push(name); } }
    let Some(first) = playlists.first() else { return app_batch_unread(some_handed_on).into() };
    let name = if !clip { first.split_whitespace().collect::<Vec<_>>().join(" ") }
        else if first.chars().count() > 40 { first.chars().take(39).collect::<String>().trim_end().to_owned() + "…" } else { (*first).to_owned() };
    let (more, its, again) = match playlists.len() - 1 { 0 => (String::new(), "its", "that playlist"), n => (format!(" and {n} more"), "their", "those playlists") };
    let lacks = if some_handed_on { format!("some of {its} songs may still be missing") } else { format!("{its} missing songs weren't added") };
    format!("Couldn't read the result of importing “{name}”{more}, so {lacks}. Import {again} again.")
}
/// C83: the next step for a line the server still wants, and the note to keep before taking it.
/// A look-up cut off once is done again: it only reads, and the server still waits for it. Cut
/// off again, it is given up (an empty answer, the line kept as missed): a look-up that ends the
/// app is tried once more, not for ever. Every other state steps as [`app_batch_step`].
pub fn app_batch_next(kept: Option<&AppBatchResolution>, note: AppBatchNote) -> (AppBatchStep, AppBatchNote) {
    match kept {
        Some(AppBatchResolution::Started) if note.cut_off == 0 => (AppBatchStep::Lookup, AppBatchNote { cut_off: 1, ..note }),
        Some(AppBatchResolution::Started) => (AppBatchStep::Send { release: None, sends: 1 }, AppBatchNote { missed: true, ..note }),
        other => (app_batch_step(other), note),
    }
}

/// C83: how a line the server ended as not found reads, from what this app kept of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppBatchNotFound {
    /// This app looked, and its answer was taken: truly not found.
    Truly,
    /// Its look-up never reached the server from this app (closed or Offline past the server's
    /// wait, refused as late, or given up after a second cut-off).
    Missed,
    /// An answer was made ready and never confirmed (its send failed, or the app ended before
    /// the reply): whether the server had it before the line closed isn't known. Only the server
    /// could tell, by saying for a not-found line whether it recorded an answer from the app.
    Unconfirmed,
    /// C83b: its last look-up failed, and none succeeded before the server stopped waiting.
    Failed,
    /// C83b: its answer was refused as late though this app was running through the wait.
    TooLate,
}

pub const APP_BATCH_NOT_FOUND: &str = "Couldn't find a release";
pub const APP_BATCH_UNCONFIRMED: &str = "Look-up couldn't be confirmed";
pub const APP_BATCH_LOOKUP_FAILED: &str = "Look-up failed";
pub const APP_BATCH_TOO_LATE: &str = "Looked up too late";
/// C83b: a finished list's sentence beside a list still worked through, so the two aren't taken for one.
pub const APP_BATCH_ANOTHER_FINISHED: &str = "Another import has finished.";

impl AppBatchNotFound {
    /// The device saw the server waiting but could not finish this line. The reason
    /// might be a slow list, an outage or an interruption. Don't guess which.
    pub fn words_when_waiting(self, device: &str, saw_wait: bool) -> String {
        if self == Self::Missed && saw_wait { "Look-up didn't finish in time".into() }
        else { self.words(device) }
    }

    /// The line's words. `device` names this device as its own words do ("PC", "phone").
    pub fn words(self, device: &str) -> String {
        match self {
            Self::Truly => APP_BATCH_NOT_FOUND.into(),
            Self::Missed => format!("Missed while this {device} was away"),
            Self::Unconfirmed => APP_BATCH_UNCONFIRMED.into(),
            Self::Failed => APP_BATCH_LOOKUP_FAILED.into(),
            Self::TooLate => APP_BATCH_TOO_LATE.into(),
        }
    }
}

/// C83: `None` for a line the server has not ended as not found.
pub fn app_batch_not_found(progress: &BatchLineProgress, kept: Option<&AppBatchResolution>, note: AppBatchNote) -> Option<AppBatchNotFound> {
    (*progress == BatchLineProgress::NotFound).then(|| {
        if note.late {
            AppBatchNotFound::TooLate
        } else if note.failed && matches!(kept, None | Some(AppBatchResolution::Started)) {
            AppBatchNotFound::Failed
        } else if note.missed || app_batch_line_missed(progress, kept) {
            AppBatchNotFound::Missed
        } else if matches!(kept, Some(AppBatchResolution::Ready { .. })) {
            AppBatchNotFound::Unconfirmed
        } else {
            AppBatchNotFound::Truly
        }
    })
}

/// C83: the line a finished import adds when any of its albums was missed or not confirmed.
pub fn app_batch_import_again(lines: impl IntoIterator<Item = AppBatchNotFound>) -> Option<&'static str> {
    let mut found = [false; 5]; // by AppBatchNotFound, in its order
    for line in lines { found[line as usize] = true; }
    Some(match found {
        [_, false, false, false, false] => return None,
        [_, true, false, false, false] => "Import the playlist again to finish the albums that were missed.",
        [_, false, true, false, false] => "Import the playlist again to finish the albums whose look-up couldn't be confirmed.",
        [_, true, true, false, false] => "Import the playlist again to finish the albums that were missed or couldn't be confirmed.",
        [_, false, false, true, false] => "Import the playlist again to finish the albums whose look-up failed.",
        [_, false, false, false, true] => "Import the playlist again to finish the albums that were looked up too late.",
        _ => "Import the playlist again to finish the albums that are still missing.",
    })
}

/// A line the server ended as not found whose look-up never reached it from this app (closed
/// or Offline past the server's wait, or refused as late) was missed, not truly not found.
/// A sent answer never confirmed (Ready) cannot be told apart, so it keeps the not-found words
/// (C83: [`app_batch_not_found`] reads it as not confirmed, and takes the note into account).
pub fn app_batch_line_missed(progress: &BatchLineProgress, kept: Option<&AppBatchResolution>) -> bool {
    *progress == BatchLineProgress::NotFound
        && matches!(kept, None | Some(AppBatchResolution::Started | AppBatchResolution::Late))
}

impl From<TransportError> for RequestError {
    fn from(error: TransportError) -> Self { Self::Transport(error) }
}

impl fmt::Display for RequestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Wire(error) => error.fmt(f),
            Self::Transport(TransportError::Stopped) => f.write_str(crate::http::STOPPED),
            Self::Transport(TransportError::Unreachable) => f.write_str("Couldn't reach the Nexus server."),
            Self::Transport(TransportError::Unconfirmed) => f.write_str("The Nexus server's answer couldn't be read, so it isn't known whether it was done."),
            Self::Transport(TransportError::NotYet) => f.write_str("The Nexus server doesn't show it done yet."),
            Self::Transport(TransportError::Done { .. }) => f.write_str("The Nexus server shows it done."),
            Self::Refused(reason) => f.write_str(&reason.app_sentence()),
            Self::StillWorking(_) => f.write_str("The Nexus server is still working on the request."),
            Self::UnexpectedAnswer => f.write_str("The Nexus server answered a different request."),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Progress {
    Working,
    Done(Completed),
    Failed(Refusal),
}

pub struct TransportReply {
    pub status: u16,
    pub body: Vec<u8>,
}

/// A user stop may interrupt a read or a begin. Once a change is accepted,
/// the transport and wait bypass that operation's local stop while polling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallMode {
    Interruptible,
    FinishChange,
}

type SendCall<'a> = dyn Fn(&str, &[u8], CallMode) -> Result<TransportReply, TransportError> + Send + Sync + 'a;
type SeeReceipt<'a> = dyn Fn(&Receipt) -> Result<(), RequestError> + Send + Sync + 'a;
type Pause<'a> = dyn Fn(Duration, CallMode) -> Result<(), TransportError> + Send + Sync + 'a;
type NewId<'a> = dyn Fn() -> Result<RequestId, TransportError> + Send + Sync + 'a;

/// The app supplies a POST transport, a cancellable wait and a source of action IDs.
/// The transport pins the backend to the established origin and ID, supplies the
/// session independently of the message, and returns only complete bodies. Give
/// every authenticated reply's receipt to the app's session/stamp rules before using
/// its result (including for every page and every job poll). The callbacks must
/// honour [`CallMode::FinishChange`] per operation, even after a user stop.
pub struct BackendLidarr<'a> {
    head: RequestHead,
    send: Box<SendCall<'a>>,
    see_receipt: Box<SeeReceipt<'a>>,
    pause: Box<Pause<'a>>,
    new_id: Box<NewId<'a>>,
    /// The time since some fixed moment: what a read's wait for its turn is timed on.
    clock: Box<dyn Fn() -> Duration + Send + Sync + 'a>,
    /// The last refusal given, other than busy: a lasting one is said for what it is.
    last_refusal: std::sync::Mutex<Option<Refusal>>,
}

/// Whether a read refused busy waits for the server's turn or takes one try.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Turn {
    Wait,
    Once,
}

// the design does not say how often to poll. Leave the wait/cancellation to the
// app, with one second between asks while a job is working.
pub const POLL_INTERVAL: Duration = Duration::from_secs(1);
/// What a search says of words the server's rule turns down ("lidarr:" with no MusicBrainz ID).
pub const SEARCH_WORDS_REFUSED: &str = "Search by album or artist name, or use a valid MusicBrainz ID.";

/// Whether the server's rule turns these search words down: then the search says
/// [`SEARCH_WORDS_REFUSED`] and asks nothing.
pub fn search_words_refused(text: &str) -> bool {
    Search::from_input(text).is_err()
}
/// How long a read refused "busy" goes on asking for its turn, from its first try by the clock.
/// A server before S27 answers one requests call of an account at a time and refuses the
/// rest at once; from S27 it holds a read in an ordered line up to 12 s first, and answers
/// within 27 s. Either way words searched just after others may wait for both of their
/// lookups, and a little more.
pub const READ_TURN_WAIT: Duration = Duration::from_secs(90);
const MAX_POLLS: usize = 300;
const TRANSIENT_POLL_RETRIES: usize = 3;

fn busy_read(reply: &Reply) -> bool {
    let available_soon = |reason: &account::Refusal| matches!(reason, account::Refusal::Busy { retry_after_seconds }
        if retry_after_seconds.is_none_or(|wait| wait.seconds() <= POLL_INTERVAL.as_secs()));
    match reply {
        Reply::Done { result, .. } => matches!(result, Answer::Refused { reason: Refusal::Busy }),
        Reply::Refused(reason) => available_soon(reason),
        Reply::RefusedWithReceipt(refused) => available_soon(refused.reason()),
    }
}

impl<'a> BackendLidarr<'a> {
    fn artists_found(&self, term: &str, turn: Turn) -> Result<Vec<ArtistOffer>, String> {
        let Some(search) = Search::from_input(term)? else { return Ok(Vec::new()) };
        self.pages_taking(turn, |after| Call::FindArtists { search: search.clone(), after }, |answer| match answer {
            Answer::FoundArtists { artists, next } => Some((artists, next)),
            _ => None,
        }).map(|items| items.into_iter().map(ArtistOffer::from).collect()).map_err(|error| error.to_string())
    }

    /// The clock a read's wait for its turn is timed on (the real one unless given).
    pub fn with_clock(mut self, clock: impl Fn() -> Duration + Send + Sync + 'a) -> Self {
        self.clock = Box::new(clock);
        self
    }

    /// The last refusal this client was given, other than busy.
    pub fn last_refusal(&self) -> Option<Refusal> {
        self.last_refusal.lock().ok().and_then(|kept| *kept)
    }

    fn refused(&self, reason: Refusal) -> RequestError {
        if reason != Refusal::Busy
            && let Ok(mut kept) = self.last_refusal.lock()
        {
            *kept = Some(reason);
        }
        RequestError::Refused(reason)
    }

    pub fn new(
        head: RequestHead,
        send: impl Fn(&str, &[u8], CallMode) -> Result<TransportReply, TransportError> + Send + Sync + 'a,
        see_receipt: impl Fn(&Receipt) -> Result<(), RequestError> + Send + Sync + 'a,
        pause: impl Fn(Duration, CallMode) -> Result<(), TransportError> + Send + Sync + 'a,
        new_id: impl Fn() -> Result<RequestId, TransportError> + Send + Sync + 'a,
    ) -> Self {
        Self {
            head, send: Box::new(send), see_receipt: Box::new(see_receipt), pause: Box::new(pause), new_id: Box::new(new_id),
            last_refusal: std::sync::Mutex::new(None),
            clock: Box::new({
                let start = std::time::Instant::now();
                move || start.elapsed()
            }),
        }
    }

    fn ask<T>(&self, call: Call, take: impl FnOnce(Answer) -> Option<T>) -> Result<T, RequestError> {
        self.ask_in_mode(call, CallMode::Interruptible, Turn::Wait, take)
    }

    fn ask_in_mode<T>(&self, call: Call, mode: CallMode, turn: Turn, take: impl FnOnce(Answer) -> Option<T>) -> Result<T, RequestError> {
        let read_only = !matches!(call, Call::Begin { .. } | Call::ResolveBatchLine { .. } | Call::CancelQueued { .. });
        let head = RequestHead { speaks: self.head.speaks, restore: self.head.restore };
        let body = write_call(&Message { head, call })?;
        let first = (self.clock)();
        let mut tried = first;
        let mut reply = self.checked_reply(body.bytes(), mode)?;
        // A search asks Lidarr two things at once, and a term Lidarr has not looked up before
        // can hold one for many seconds. A read refused "busy" asks again until READ_TURN_WAIT
        // has passed since its first try, by the clock (the pauses count too, for a clock
        // that does not move). A refusal that came at once (a server before S27) is asked
        // again a second later; one that came after waiting in the server's line (S27 holds a
        // read up to 12 s) is asked again at once, since that line is served in order and any
        // pause only puts the read further back. A change is never sent twice.
        let mut paused = Duration::ZERO;
        while turn == Turn::Wait && read_only && busy_read(&reply) {
            let now = (self.clock)();
            let spent = now.saturating_sub(first).max(paused);
            if spent >= READ_TURN_WAIT {
                break;
            }
            let wait = if now.saturating_sub(tried) >= POLL_INTERVAL { Duration::ZERO } else { POLL_INTERVAL };
            (self.pause)(wait, mode)?;
            paused += wait;
            tried = (self.clock)();
            reply = self.checked_reply(body.bytes(), mode)?;
        }
        let refused = |error: RequestError| match error {
            RequestError::Refused(reason) => self.refused(reason),
            other => other,
        };
        match reply {
            Reply::Done { result: Answer::Refused { reason }, .. } => Err(self.refused(reason)),
            Reply::Done { result, .. } => take(result).ok_or(RequestError::UnexpectedAnswer),
            Reply::Refused(reason) => Err(refused(account_refusal(&reason))),
            Reply::RefusedWithReceipt(refused_with) => Err(refused(account_refusal(refused_with.reason()))),
        }
    }

    fn checked_reply(&self, body: &[u8], mode: CallMode) -> Result<Reply, RequestError> {
        let response = (self.send)(REQUESTS, body, mode)?;
        let reply = read_reply(response.status, &response.body)?;
        match &reply {
            Reply::Done { receipt, .. } => self.accept(receipt)?,
            Reply::RefusedWithReceipt(refused) => self.accept(refused.receipt())?,
            Reply::Refused(_) => {}
        }
        Ok(reply)
    }

    fn accept(&self, receipt: &Receipt) -> Result<(), RequestError> {
        (self.see_receipt)(receipt)?;
        if receipt.stamp.restore != self.head.restore {
            return Err(RequestError::Refused(Refusal::StartAgain));
        }
        Ok(())
    }

    fn pages<T>(
        &self,
        call: impl Fn(Option<PageCursor>) -> Call,
        take: impl Fn(Answer) -> Option<(Vec<T>, Option<PageCursor>)>,
    ) -> Result<Vec<T>, RequestError> {
        self.pages_taking(Turn::Wait, call, take)
    }

    fn pages_taking<T>(
        &self,
        turn: Turn,
        call: impl Fn(Option<PageCursor>) -> Call,
        take: impl Fn(Answer) -> Option<(Vec<T>, Option<PageCursor>)>,
    ) -> Result<Vec<T>, RequestError> {
        let mut all = Vec::new();
        let mut after: Option<PageCursor> = None;
        loop {
            let (page, next) = self.ask_in_mode(call(after), CallMode::Interruptible, turn, &take)?;
            let count = all.len().saturating_add(page.len());
            if count > LIST_MAX_ITEMS {
                return Err(WireError::Bounds.into());
            }
            if let Some(next) = next {
                if u32::try_from(count) != Ok(next.offset())
                    || after.is_some_and(|old| old.snapshot() != next.snapshot())
                {
                    return Err(RequestError::UnexpectedAnswer);
                }
            }
            all.extend(page);
            match next {
                None => return Ok(all),
                Some(next) => after = Some(next),
            }
        }
    }

    pub fn status(&self) -> Result<Availability, RequestError> {
        self.ask(Call::Status, |answer| match answer {
            Answer::Status { lidarr } => Some(lidarr),
            _ => None,
        })
    }

    fn album_rows(&self, artist: LidarrNumber) -> Result<Vec<ReleaseView>, RequestError> {
        self.pages(|after| Call::AlbumsOf { artist, after }, |answer| match answer {
            Answer::AlbumsOf { albums, next } => Some((albums, next)),
            _ => None,
        })
    }

    pub fn listed(&self, artist: LidarrNumber) -> Result<Vec<ListedView>, RequestError> {
        self.pages(|after| Call::Listed { artist, after }, |answer| match answer {
            Answer::Listed { releases, next } => Some((releases, next)),
            _ => None,
        })
    }

    pub fn artist_numbers(&self) -> Result<Vec<(MusicBrainzId, LidarrNumber)>, RequestError> {
        self.pages(|after| Call::ArtistNumbers { after }, |answer| match answer {
            Answer::ArtistNumbers { artists, next } => Some((artists, next)),
            _ => None,
        })
    }

    pub fn busy(&self, artists: Vec<LidarrNumber>) -> Result<(Vec<LidarrNumber>, u64), RequestError> {
        let (positions, stamp) = self.ask(Call::Busy { artists: artists.clone() }, |answer| match answer {
            Answer::Busy { positions, stamp } => Some((positions, stamp)),
            _ => None,
        })?;
        let busy = positions.into_iter().map(|at| artists.get(usize::from(at)).copied()).collect::<Option<Vec<_>>>();
        Ok((busy.ok_or(RequestError::UnexpectedAnswer)?, stamp))
    }

    /// Read this batch's rows by the job number returned by begin. S13 scopes the
    /// read to the authenticated account that submitted the batch.
    pub fn batch_lines(&self, job: JobId) -> Result<Vec<BatchLineView>, RequestError> {
        let lines = self.pages(|after| Call::BatchLines { job, after }, |answer| match answer {
            Answer::BatchLines { lines, next } => Some((lines, next)),
            _ => None,
        })?;
        if lines.iter().enumerate().any(|(index, line)| index != usize::from(line.index)) {
            return Err(RequestError::UnexpectedAnswer);
        }
        Ok(lines)
    }

    /// Submit a durably saved app lookup result for one original line. A stored
    /// null means no match. The server acknowledges identical retransmissions.
    pub fn resolve_batch_line(&self, job: JobId, index: u16, release: Option<MusicBrainzId>) -> Result<(), RequestError> {
        self.ask(Call::ResolveBatchLine { job, index, release }, |answer| {
            matches!(answer, Answer::BatchResolutionAccepted).then_some(())
        })
    }

    /// The same durable history on every device signed in to this account.
    pub fn asked_history(&self) -> Result<Vec<AskedRelease>, RequestError> {
        self.pages(|after| Call::AskedHistory { after }, |answer| match answer {
            Answer::AskedHistory { rows, next } => Some((rows, next)),
            _ => None,
        })
    }

    /// Server-queued, working, and recent failed single jobs for this account.
    /// An older server that does not know `queue` answers Malformed: treat as empty.
    pub fn queue(&self) -> Result<Vec<QueuedItem>, RequestError> {
        match self.pages(|after| Call::Queue { after }, |answer| match answer {
            Answer::Queue { items, next } => Some((items, next)),
            _ => None,
        }) {
            Err(RequestError::Refused(Refusal::Malformed)) => Ok(Vec::new()),
            result => result,
        }
    }

    /// Cancel a single job still waiting in the server queue (SQLite only, no Lidarr).
    pub fn cancel_queued(&self, job: JobId) -> Result<(), RequestError> {
        self.ask(Call::CancelQueued { job }, |answer| {
            matches!(answer, Answer::QueueCancelled).then_some(())
        })
    }

    /// The same, when it is optional (a search's "requested" marks): one try, never a wait
    /// for the server's turn, so a search's own lookups bound its time.
    pub fn asked_history_once(&self) -> Result<Vec<AskedRelease>, RequestError> {
        self.pages_taking(Turn::Once, |after| Call::AskedHistory { after }, |answer| match answer {
            Answer::AskedHistory { rows, next } => Some((rows, next)),
            _ => None,
        })
    }

    pub fn pending_rows(&self) -> Result<Vec<PendingView>, RequestError> {
        self.pages(|after| Call::Pending { after }, |answer| match answer {
            Answer::Pending { albums, next } => Some((albums, next)),
            _ => None,
        })
    }

    /// Use the pair the person saw, even if the pending list has refreshed.
    pub fn cancel_release(&self, album: LidarrNumber, release: MusicBrainzId) -> Result<(), RequestError> {
        self.change((self.new_id)()?, Change::Cancel { album, release }).map(drop)
    }

    /// The same ID and change may be sent again after an ambiguous transport failure.
    /// The server must enforce the retry receipt and match its contents (§12.2).
    pub fn begin(&self, request_id: RequestId, change: Change) -> Result<JobId, RequestError> {
        self.ask(Call::Begin { request_id, change }, |answer| match answer {
            Answer::Begun { job } => Some(job),
            _ => None,
        })
    }

    pub fn after(&self, job: JobId) -> Result<Progress, RequestError> {
        self.after_in_mode(job, CallMode::Interruptible, Turn::Wait)
    }

    fn after_in_mode(&self, job: JobId, mode: CallMode, turn: Turn) -> Result<Progress, RequestError> {
        self.ask_in_mode(Call::After { job }, mode, turn, |answer| match answer {
            Answer::Working => Some(Progress::Working),
            Answer::Done { result } => Some(Progress::Done(result)),
            Answer::Failed { reason } => Some(Progress::Failed(reason)),
            _ => None,
        })
    }

    /// Run an action through to its answer. A refused offer is refreshed once
    /// before any job begins. Transport loss while polling never resends a begin.
    /// A long-running batch can use begin/after and batch_lines directly.
    pub fn change(&self, request_id: RequestId, change: Change) -> Result<Completed, RequestError> {
        let job = match self.begin(request_id, change.clone()) {
            Err(RequestError::Refused(Refusal::SearchAgain)) => {
                self.refresh_offer(&change)?;
                let retry_id = (self.new_id)()?;
                if retry_id == request_id {
                    return Err(RequestError::UnexpectedAnswer);
                }
                self.begin(retry_id, change.clone())?
            }
            result => result?,
        };
        self.finish_change(job, &change, MAX_POLLS)
    }

    fn refresh_offer(&self, change: &Change) -> Result<(), RequestError> {
        let lookup = |id: &MusicBrainzId| Search(format!("lidarr:{}", id.as_str()));
        match change {
            Change::Request { offer } => self.ask(Call::FindAny { search: lookup(&offer.0), after: None }, |answer| {
                matches!(answer, Answer::FoundAny { .. }).then_some(())
            }),
            Change::AddArtist { artist } => self.ask(Call::FindArtists { search: lookup(artist), after: None }, |answer| {
                matches!(answer, Answer::FoundArtists { .. }).then_some(())
            }),
            _ => Err(RequestError::Refused(Refusal::SearchAgain)),
        }
    }

    fn finish_change(&self, job: JobId, change: &Change, polls: usize) -> Result<Completed, RequestError> {
        let mode = CallMode::FinishChange;
        let mut transient = 0;
        for _ in 0..polls {
            // One try each: a busy answer is polled again, within the polls' own total.
            match self.after_in_mode(job, mode, Turn::Once) {
                Ok(Progress::Working) => transient = 0,
                Ok(Progress::Failed(reason)) => return Err(RequestError::Refused(reason)),
                Ok(Progress::Done(result)) if result.answers(change) => return Ok(result),
                Ok(Progress::Done(_)) => return Err(RequestError::UnexpectedAnswer),
                // The account's one place at the server is taken: the accepted job goes on.
                Err(RequestError::Refused(Refusal::Busy)) => {}
                Err(RequestError::Transport(TransportError::Stopped)) => {}
                Err(RequestError::Transport(TransportError::Unreachable)) if transient < TRANSIENT_POLL_RETRIES => transient += 1,
                Err(RequestError::Transport(TransportError::Unreachable)) => return Err(RequestError::StillWorking(job)),
                Err(error) => return Err(error),
            }
            // Even a local stop during this wait leaves the accepted job in flight.
            let _ = (self.pause)(POLL_INTERVAL, mode);
        }
        Err(RequestError::StillWorking(job))
    }

}

impl Completed {
    fn answers(&self, change: &Change) -> bool {
        matches!((self, change),
            (Self::Requested { .. }, Change::Request { .. })
            | (Self::ArtistAdded { .. }, Change::AddArtist { .. })
            | (Self::AddedWanting { .. }, Change::AddWanting { .. })
            | (Self::Wanted, Change::Want { .. })
            | (Self::ListedSingles, Change::ListSingles { .. })
            | (Self::Cancelled, Change::Cancel { .. })
            | (Self::Batch, Change::Batch { .. }))
    }
}

fn account_refusal(reason: &account::Refusal) -> RequestError {
    let reason = match reason {
        account::Refusal::Busy { .. } | account::Refusal::TooManyTries(_) => Refusal::Busy,
        account::Refusal::NotSignedIn(account::NotSignedIn::DataPutBack) => Refusal::StartAgain,
        account::Refusal::NotSignedIn(account::NotSignedIn::SessionEnded) => Refusal::NotSignedIn,
        account::Refusal::Malformed => Refusal::Malformed,
        account::Refusal::NotAllowed(account::NotAllowed::Incompatible { .. }) => Refusal::Incompatible,
        account::Refusal::NotAllowed(_) => Refusal::NotAllowed,
        account::Refusal::NotDealtWith => Refusal::NotDealtWith,
    };
    RequestError::Refused(reason)
}

impl RequestLidarr for BackendLidarr<'_> {
    fn find_releases(&self, term: &str) -> Result<(Vec<Offer>, Vec<Single>), String> {
        enum Found {
            Album(Offer),
            Single(Single),
        }
        let Some(search) = Search::from_input(term)? else { return Ok((Vec::new(), Vec::new())) };
        let all = self.pages(|after| Call::FindReleases { search: search.clone(), after }, |answer| match answer {
            Answer::FoundReleases { albums, singles, next } => {
                let found = albums.into_iter().map(|album| Found::Album(album.into()))
                    .chain(singles.into_iter().map(|single| Found::Single(single.into()))).collect();
                Some((found, next))
            }
            _ => None,
        }).map_err(|error| error.to_string())?;
        let (mut albums, mut singles) = (Vec::new(), Vec::new());
        for found in all {
            match found {
                Found::Album(album) => albums.push(album),
                Found::Single(single) => singles.push(single),
            }
        }
        Ok((albums, singles))
    }

    fn find_any(&self, term: &str) -> Result<Vec<Offer>, String> {
        let Some(search) = Search::from_input(term)? else { return Ok(Vec::new()) };
        self.pages(|after| Call::FindAny { search: search.clone(), after }, |answer| match answer {
            Answer::FoundAny { albums, next } => Some((albums, next)),
            _ => None,
        }).map(|items| items.into_iter().map(Offer::from).collect()).map_err(|error| error.to_string())
    }

    fn find_artists(&self, term: &str) -> Result<Vec<ArtistOffer>, String> {
        self.artists_found(term, Turn::Wait)
    }

    fn find_artists_once(&self, term: &str) -> Result<Vec<ArtistOffer>, String> {
        self.artists_found(term, Turn::Once)
    }

    fn tracked(&self) -> Result<HashSet<String>, String> {
        self.pages(|after| Call::Tracked { after }, |answer| match answer {
            Answer::Tracked { artists, next } => Some((artists, next)),
            _ => None,
        }).map(|items| items.into_iter().map(String::from).collect()).map_err(|error| error.to_string())
    }

    fn known_artist(&self, artist: &str) -> Result<Option<(i64, String)>, String> {
        let artist = MusicBrainzId::new(artist).ok_or_else(|| WireError::Bounds.to_string())?;
        self.ask(Call::KnownArtist { artist }, |answer| match answer {
            Answer::KnownArtist { artist } => Some(artist.map(|(number, name)| (number.into(), name))),
            _ => None,
        }).map_err(|error| error.to_string())
    }

    fn albums_of(&self, artist: i64, name: &str) -> Result<Vec<(Offer, bool)>, String> {
        let artist = LidarrNumber::try_from(artist).map_err(|error| error.to_string())?;
        self.album_rows(artist).map(|rows| named_releases(rows, name)).map_err(|error| error.to_string())
    }

    fn releases_of(&self, artist: i64, name: &str) -> Result<Vec<(Offer, bool)>, String> {
        let artist = LidarrNumber::try_from(artist).map_err(|error| error.to_string())?;
        self.pages(|after| Call::ReleasesOf { artist, after }, |answer| match answer {
            Answer::ReleasesOf { releases, next } => Some((releases, next)),
            _ => None,
        }).map(|rows| named_releases(rows, name)).map_err(|error| error.to_string())
    }

    fn add_artist(&self, artist: &str, _: &str, _: &dyn WayBack) -> Result<usize, String> {
        let artist = MusicBrainzId::new(artist).ok_or_else(|| Refusal::SearchAgain.sentence(None).into_owned())?;
        let request_id = (self.new_id)().map_err(|error| RequestError::from(error).to_string())?;
        match self.change(request_id, Change::AddArtist { artist }).map_err(|error| error.to_string())? {
            Completed::ArtistAdded { count } => usize::try_from(count).map_err(|_| WireError::Bounds.to_string()),
            _ => Err(RequestError::UnexpectedAnswer.to_string()),
        }
    }

    fn request(&self, wanted: &Offer, way_back: &dyn WayBack) -> Result<(), String> {
        self.request_placement(wanted, way_back).map(drop)
    }

    fn request_placement(&self, wanted: &Offer, _: &dyn WayBack) -> Result<bool, String> {
        let offer = MusicBrainzId::new(&wanted.album).map(OfferName).ok_or_else(|| Refusal::SearchAgain.sentence(None).into_owned())?;
        let request_id = (self.new_id)().map_err(|error| RequestError::from(error).to_string())?;
        // The backend resolves the name and owns the write-ahead recovery. None of
        // the local offer description or WayBack leaves this device.
        let result = self.change(request_id, Change::Request { offer }).map_err(|error| error.to_string())?;
        match result {
            Completed::Requested { placed } => Ok(placed),
            _ => Err(RequestError::UnexpectedAnswer.to_string()),
        }
    }

    fn pending(&self) -> Result<Vec<Pending>, String> {
        self.pending_rows().map(|rows| rows.into_iter().map(Pending::from).collect()).map_err(|error| error.to_string())
    }

    fn cancel(&self, id: i64) -> Result<(), String> {
        let id = LidarrNumber::try_from(id).map_err(|error| error.to_string())?;
        let row = self.pending_rows().map_err(|error| error.to_string())?
            .into_iter().find(|row| row.id == id)
            .ok_or_else(|| Refusal::NoLongerListed.app_sentence().into_owned())?;
        self.cancel_release(row.id, row.album).map_err(|error| error.to_string())
    }
}

fn named_releases(rows: Vec<ReleaseView>, name: &str) -> Vec<(Offer, bool)> {
    rows.into_iter().map(|release| {
        let mut album = Offer::from(release.album);
        album.artist = name.to_owned();
        (album, release.have)
    }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nexus::account::{Stamp, StampTag};
    use crate::nexus::proto::{BackendId, SPEAKS};
    use std::sync::{Arc, Mutex};

    fn id(number: u32) -> MusicBrainzId {
        MusicBrainzId::new(&format!("c9110000-0000-4000-a000-{number:012x}")).unwrap()
    }

    fn cursor(offset: u32) -> Option<PageCursor> { PageCursor::new(NonZeroU64::new(5).unwrap(), offset) }

    fn one() -> LidarrNumber { LidarrNumber::new(1).unwrap() }
    fn request_id() -> RequestId { RequestId::new(6).unwrap() }
    fn job() -> JobId { JobId(NonZeroU64::new(8).unwrap()) }

    fn message(call: Call) -> Message {
        Message { head: RequestHead { speaks: SPEAKS, restore: 2 }, call }
    }

    fn receipt() -> Receipt {
        Receipt {
            stamp: Stamp { backend: BackendId::from_bytes([9; 16]), restore: 2, account: AccountId::new(4).unwrap(), life: 3, change: 1, tag: StampTag::from_bytes([7; 32]) },
            music_login_count: 5,
        }
    }

    fn reply(result: Answer) -> Reply { Reply::Done { result, receipt: receipt() } }

    fn transport(answer: Answer) -> Result<TransportReply, TransportError> {
        let reply = reply(answer);
        Ok(TransportReply { status: reply.status(), body: write_reply(&reply).unwrap().bytes().to_vec() })
    }

    fn album(number: u32) -> AlbumView {
        AlbumView {
            album: OfferName(id(number)), title: "Étoiles et Poussière".into(), artist_id: Some(id(1)), artist: "Marrow Lake".into(),
            year: "2024".into(), cover: "https://art.example.test/album".into(), requested: false, kind: Kind::Album, soundtrack: false,
        }
    }

    fn artist(number: u32) -> ArtistView {
        ArtistView { id: id(number), name: "Marrow Lake".into(), about: "A band".into(), cover: String::new() }
    }

    fn batch_album() -> BatchAlbum {
        let album = album(2);
        BatchAlbum { offer: album.album, title: album.title, artist: album.artist }
    }

    #[test]
    fn history_and_page_attribution_have_distinct_envelopes() {
        let asked = AskedRelease {
            release: id(2), artist_id: id(1), title: "At Dawn".into(),
            artist: "Marrow Lake".into(), cover: String::new(), asked_ms: 1_700_000_000_001,
        };
        let request = message(Call::AskedHistory { after: cursor(1) });
        assert_eq!(read_call(write_call(&request).unwrap().bytes()), Ok(request));
        let history = reply(Answer::AskedHistory { rows: vec![asked.clone()], next: None });
        assert_eq!(read_reply(200, write_reply(&history).unwrap().bytes()), Ok(history));

        let queued = QueuedItem {
            job: job(), kind: QueuedKind::Album, release: Some(id(2)), artist_id: Some(id(1)),
            title: "Glass Orchard".into(), artist: "Quillon Vane".into(), cover: String::new(),
            state: QueueState::Queued,
        };
        assert!(!format!("{queued:?}").contains("Glass Orchard") && !format!("{queued:?}").contains("Quillon Vane"));
        let mut bad = queued.clone();
        bad.title = "bad\ntitle".into();
        assert_eq!(write_reply(&reply(Answer::Queue { items: vec![bad], next: None })).map(drop), Err(WireError::Bounds));
        let mut huge = queued.clone();
        huge.cover = "a".repeat(ITEM_MAX_BYTES);
        assert_eq!(write_reply(&reply(Answer::Queue { items: vec![huge], next: None })).map(drop), Err(WireError::TooLarge));
        assert_eq!(write_reply(&reply(Answer::Queue { items: vec![queued.clone(); PAGE_MAX_ITEMS + 1], next: None })).map(drop), Err(WireError::Bounds));
        for (state, text) in [
            (QueueState::BatchWorking { added: 7, total: 20 }, Some("7 of 20 added")),
            (QueueState::BatchQueued { total: 20 }, Some("queued: 20 to add")),
            (QueueState::WaitingForYou { pending: 3, total: 20, can_resolve: true }, Some("waiting for you: 3 to choose")),
            (QueueState::WaitingForYou { pending: 3, total: 20, can_resolve: false }, Some("waiting for a choice on another device")),
        ] {
            assert_eq!(state.batch_summary().as_deref(), text);
            let row = QueuedItem {
                job: job(), kind: QueuedKind::Batch, release: None, artist_id: None,
                title: String::new(), artist: String::new(), cover: String::new(), state,
            };
            let msg = reply(Answer::Queue { items: vec![row], next: None });
            assert_eq!(read_reply(200, write_reply(&msg).unwrap().bytes()), Ok(msg));
        }
        for bad_state in [
            QueueState::BatchWorking { added: 21, total: 20 },
            QueueState::BatchWorking { added: 0, total: 0 },
            QueueState::BatchQueued { total: BATCH_MAX_LINES as u16 + 1 },
            QueueState::WaitingForYou { pending: 0, total: 5, can_resolve: true },
            QueueState::WaitingForYou { pending: 6, total: 5, can_resolve: false },
            QueueState::Working,
        ] {
            let bad = QueuedItem {
                job: job(), kind: QueuedKind::Batch, release: None, artist_id: None,
                title: String::new(), artist: String::new(), cover: String::new(), state: bad_state,
            };
            assert_eq!(write_reply(&reply(Answer::Queue { items: vec![bad], next: None })).map(drop), Err(WireError::Bounds));
        }

        let old_server = BackendLidarr::new(
            message(Call::Status).head,
            |_, _, _| transport(Answer::Refused { reason: Refusal::Malformed }),
            |_| Ok(()), |_, _| Ok(()), || Ok(request_id()),
        );
        assert_eq!(old_server.queue(), Ok(Vec::new()));

        let page_item = queued.clone();
        let new_server = BackendLidarr::new(
            message(Call::Status).head,
            move |_, body, _| match read_call(body).unwrap().call {
                Call::Queue { after: None } => transport(Answer::Queue { items: vec![page_item.clone()], next: cursor(1) }),
                Call::Queue { after: Some(_) } => transport(Answer::Queue {
                    items: vec![QueuedItem { state: QueueState::Failed { reason: Refusal::LidarrUnavailable }, ..page_item.clone() }],
                    next: None,
                }),
                Call::CancelQueued { job: j } if j == job() => transport(Answer::QueueCancelled),
                Call::CancelQueued { .. } => transport(Answer::Refused { reason: Refusal::NoLongerListed }),
                _ => panic!("unexpected call"),
            },
            |_| Ok(()), |_, _| Ok(()), || Ok(request_id()),
        );
        assert_eq!(new_server.queue().unwrap().len(), 2);
        assert_eq!(new_server.cancel_queued(job()), Ok(()));
        assert_eq!(new_server.cancel_queued(JobId(NonZeroU64::new(99).unwrap())), Err(RequestError::Refused(Refusal::NoLongerListed)));

        let read = AttributionRead { head: message(Call::Status).head, after: None };
        let body = write_attribution(&read).unwrap();
        assert_eq!(read_attribution(body.bytes()), Ok(read));
        assert!(read_call(body.bytes()).is_err());

        for arrived in [None, Some(false), Some(true)] {
            let page = admin::Reply::Done(AttributionPage {
                rows: vec![AttributionRow {
                    account: AccountId::new(7).unwrap(), name: account::Name::new("Avery").unwrap(),
                    asked: asked.clone(), arrived,
                }],
                next: None,
            });
            let body = write_attribution_reply(&page).unwrap();
            assert_eq!(read_attribution_reply(200, body.bytes()), Ok(page));
            assert!(read_reply(200, body.bytes()).is_err());
        }
    }

    fn artist_target() -> ArtistTarget { ArtistTarget { id: one(), artist: id(1) } }
    fn album_target() -> AlbumTarget { AlbumTarget { id: one(), release: id(2) } }

    #[test]
    fn changing_lidarr_checks_the_offered_release_and_the_live_artist() {
        let offer = album(2);
        let selected = [OfferName(id(2))];
        assert_eq!(check_add_wanting(&id(1), &selected, std::slice::from_ref(&offer)), Ok(()));
        assert_eq!(check_add_wanting(&id(3), &selected, std::slice::from_ref(&offer)), Err(Refusal::SearchAgain));
        assert_eq!(check_add_wanting(&id(1), &[OfferName(id(7))], std::slice::from_ref(&offer)), Err(Refusal::SearchAgain));
        assert_eq!(check_list_singles(&artist_target(), &selected[0], &offer, Some(1)), Ok(()));
        assert_eq!(check_list_singles(&artist_target(), &selected[0], &offer, Some(9)), Err(Refusal::SearchAgain));

        let current = Listed { id: 1, album: id(2).into(), ..Listed::default() };
        assert_eq!(album_target().check_current(std::slice::from_ref(&current)), Ok(()));
        let stale = Listed { album: id(7).into(), ..current.clone() };
        assert_eq!(album_target().check_current(std::slice::from_ref(&stale)), Err(Refusal::NoLongerListed));
        assert_eq!(album_target().check_current(&[current, stale]), Err(Refusal::NoLongerListed));
        let wanted = Listed { id: 1, album: id(2).into(), wanted: true, have: false };
        let held = Listed { id: 2, album: id(3).into(), wanted: false, have: true };
        let new = Listed { id: 3, album: id(4).into(), ..Listed::default() };
        let targets = [
            album_target(),
            AlbumTarget { id: LidarrNumber::new(2).unwrap(), release: id(3) },
            AlbumTarget { id: LidarrNumber::new(3).unwrap(), release: id(4) },
        ];
        assert_eq!(placements_for_want(&artist_target(), &targets, Some(1), &[wanted, held, new.clone()]),
            Ok(vec![AlbumPlacement::from_listed(id(1).as_str(), 1, &new)]));
    }

    #[test]
    fn every_call_round_trips_in_the_account_head() {
        let search = Search::new("Étoiles et Poussière").unwrap();
        let line = BatchLine { artist: "Marrow Lake".into(), album: String::new(), song: "At Dawn".into() };
        let offer = OfferName(id(2));
        let changes = [
            Change::Request { offer: offer.clone() },
            Change::AddArtist { artist: id(1) },
            Change::AddWanting { artist: id(1), offers: vec![offer.clone()] },
            Change::Want { artist: artist_target(), albums: vec![album_target()] },
            Change::ListSingles { artist: artist_target(), offer },
            Change::Cancel { album: one(), release: id(2) },
            Change::Batch { singles: true, lines: vec![line] },
        ];
        let calls = [
            Call::Status, Call::FindReleases { search: search.clone(), after: None }, Call::FindAny { search: search.clone(), after: cursor(1) },
            Call::FindArtists { search, after: cursor(2) }, Call::Tracked { after: cursor(3) }, Call::ArtistNumbers { after: cursor(5_000) },
            Call::KnownArtist { artist: id(1) }, Call::AlbumsOf { artist: one(), after: cursor(4) }, Call::ReleasesOf { artist: one(), after: cursor(5) },
            Call::Listed { artist: one(), after: cursor(6) }, Call::Busy { artists: vec![one()] }, Call::Pending { after: cursor(7) }, Call::After { job: job() },
            Call::BatchLines { job: job(), after: cursor(8) },
            Call::ResolveBatchLine { job: job(), index: 1, release: Some(id(8)) },
            Call::ResolveBatchLine { job: job(), index: 2, release: None },
            Call::Queue { after: None }, Call::Queue { after: cursor(9) }, Call::CancelQueued { job: job() },
        ];
        for call in calls.into_iter().chain(changes.into_iter().map(|change| Call::Begin { request_id: request_id(), change })) {
            let sent = message(call);
            assert_eq!(read_call(write_call(&sent).unwrap().bytes()), Ok(sent));
        }
        assert_eq!(crate::nexus::proto::plain(REQUESTS), Ok(()));
    }

    #[test]
    fn every_answer_round_trips_with_the_c7_stamp() {
        let album = album(2);
        let release = ReleaseView { album: album.clone(), have: true };
        let single = SingleView { title: "At Dawn".into(), artist_id: id(1), votes: i64::MAX };
        let pending = PendingView { id: one(), album: id(2), title: album.title.clone(), artist: album.artist.clone(), removable: true, progress: Some(100) };
        let done = [
            Completed::Requested { placed: true }, Completed::ArtistAdded { count: u32::MAX }, Completed::AddedWanting { artist: one() },
            Completed::Wanted, Completed::ListedSingles, Completed::Cancelled, Completed::Batch,
        ];
        let answers = [
            Answer::Status { lidarr: Availability::Ready },
            Answer::FoundReleases { albums: vec![album.clone()], singles: vec![single], next: None },
            Answer::FoundAny { albums: vec![album], next: cursor(1) },
            Answer::FoundArtists { artists: vec![artist(1)], next: None },
            Answer::Tracked { artists: vec![id(1)], next: None },
            Answer::ArtistNumbers { artists: vec![(id(1), LidarrNumber::new(i64::MAX).unwrap())], next: None },
            Answer::KnownArtist { artist: Some((one(), "Marrow Lake".into())) }, Answer::KnownArtist { artist: None },
            Answer::AlbumsOf { albums: vec![release.clone()], next: None }, Answer::ReleasesOf { releases: vec![release], next: None },
            Answer::Listed { releases: vec![ListedView { album: id(2), id: one(), wanted: true, have: false }], next: None },
            Answer::Busy { positions: vec![0, 499], stamp: u64::MAX },
            Answer::Pending { albums: vec![pending], next: None },
            Answer::BatchLines {
                lines: [
                    BatchLineProgress::Waiting,
                    BatchLineProgress::NeedsResolution,
                    BatchLineProgress::Found { album: batch_album() },
                    BatchLineProgress::Asked { album: batch_album() },
                    BatchLineProgress::Done { album: batch_album() },
                    BatchLineProgress::NotFound,
                    BatchLineProgress::Failed { reason: Refusal::WouldNotKeep, album: None },
                ].into_iter().enumerate().map(|(index, progress)| BatchLineView { placed: false, index: index as u16, progress }).collect(),
                next: None,
            },
            Answer::BatchResolutionAccepted, Answer::Begun { job: job() }, Answer::Working,
            Answer::Queue {
                items: vec![
                    QueuedItem { job: job(), kind: QueuedKind::Album, release: Some(id(2)), artist_id: Some(id(1)), title: "At Dawn".into(), artist: "Marrow Lake".into(), cover: String::new(), state: QueueState::Working },
                    QueuedItem { job: job(), kind: QueuedKind::Artist, release: None, artist_id: Some(id(1)), title: String::new(), artist: "Marrow Lake".into(), cover: String::new(), state: QueueState::Queued },
                    QueuedItem { job: job(), kind: QueuedKind::Album, release: Some(id(3)), artist_id: Some(id(1)), title: "Salt".into(), artist: "Marrow Lake".into(), cover: String::new(), state: QueueState::Failed { reason: Refusal::LidarrUnavailable } },
                ],
                next: cursor(3),
            },
            Answer::QueueCancelled,
            Answer::Failed { reason: Refusal::LidarrRefused }, Answer::Refused { reason: Refusal::SwitchedOff },
        ];
        let replies = answers.into_iter().chain(done.into_iter().map(|result| Answer::Done { result })).map(reply)
            .chain([
                Reply::Refused(account::Refusal::NotSignedIn(account::NotSignedIn::SessionEnded)),
                Reply::RefusedWithReceipt(account::RefusedWithReceipt::new(account::Refusal::Busy { retry_after_seconds: None }, receipt()).unwrap()),
            ]);
        for sent in replies {
            let bytes = write_reply(&sent).unwrap();
            assert_eq!(read_reply(sent.status(), bytes.bytes()), Ok(sent));
            assert_eq!(read_reply(302, bytes.bytes()), Err(WireError::Status));
        }
    }

    #[test]
    fn the_whole_tree_uses_the_shared_strict_reader() {
        fn read(call: &str) -> Result<Message, WireError> {
            read_call(format!(r#"{{"head":{{"speaks":[1,1],"restore":2}},"call":{call}}}"#).as_bytes())
        }
        assert_eq!(read(r#"{"ask":"status","future":{"band":["Étoiles"]}}"#), Ok(message(Call::Status)));
        for call in [
            r#"{"ask":"status","ask":"status"}"#,
            r#"{"ask":"status","future":{"word":0,"w\u006frd":1}}"#,
            r#"{"ask":"status","future":"\uD800"}"#,
            r#"{"ask":"find_any","after":null,"search":7}"#,
            r#"{"ask":"find_any","search":"Marrow Lake"}"#,
            r#"{"ask":"find_any","after":null,"search":"lidarr:one"}"#,
            r#"{"ask":"releases_of","after":null,"artist":-3}"#,
            r#"{"ask":"releases_of","after":null,"artist":0}"#,
            r#"{"ask":"releases_of","after":null,"artist":1.0}"#,
            r#"{"ask":"releases_of","after":null,"artist":"5"}"#,
            r#"{"ask":"tracked","after":[0,1]}"#,
            r#"{"ask":"tracked","after":[2,0]}"#,
            r#"{"ask":"tracked","after":[2,50000]}"#,
            r#"{"ask":"begin","request_id":0,"change":{"change":"cancel","album":5,"release":"c9110000-0000-4000-a000-000000000002"}}"#,
            r#"{"ask":"begin","request_id":1,"change":{"change":"cancel","album":5}}"#,
            r#"{"ask":"after","job":0}"#,
            r#"{"ask":"begin","request_id":1,"change":{"change":"batch","singles":true,"lines":[["B","A","S"]]}}"#,
            r#"{"ask":"begin","request_id":1,"change":{"change":"batch","lines":[{"artist":"B","album":"A","song":"S"}]}}"#,
            r#"{"ask":"begin","request_id":1,"change":{"change":"batch","singles":"yes","lines":[{"artist":"B","album":"A","song":"S"}]}}"#,
            r#"{"ask":"begin","request_id":1,"change":{"change":"request","offer":{"title":"At Dawn"}}}"#,
            r#"{"ask":"begin","request_id":1,"change":{"change":"set_new_releases","setting":"all"}}"#,
        ] {
            assert!(read(call).is_err(), "{call}");
        }
        let nested = |depth| format!(r#"{{"ask":"status","future":{}0{}}}"#, "[".repeat(depth), "]".repeat(depth));
        assert!(read(&nested(14)).is_ok());
        assert!(read(&nested(15)).is_err());
        let mut bad = br#"{"head":{"speaks":[1,1],"restore":2},"call":{"ask":"status"},"future":""#.to_vec();
        bad.extend_from_slice(&[0xff, b'"', b'}']);
        assert!(read_call(&bad).is_err());
        let good = write_call(&message(Call::Status)).unwrap();
        let mut tail = good.bytes().to_vec();
        tail.extend_from_slice(b"{}");
        assert!(read_call(&tail).is_err());
        assert!(read_call(good.bytes().get(..good.bytes().len() - 1).unwrap()).is_err());
        assert!(read_call(br#"{"head":[[1,1],2],"call":{"ask":"status"}}"#).is_err());

        let encoded = write_reply(&reply(Answer::Refused { reason: Refusal::Busy })).unwrap();
        let text = std::str::from_utf8(encoded.bytes()).unwrap();
        assert!(read_reply(200, text.replace(r#""busy""#, r#""surprise""#).as_bytes()).is_err());
        assert!(read_reply(200, text.replace(r#""busy""#, "7").as_bytes()).is_err());
        assert!(read_reply(200, text.replace(r#""busy""#, r#""busy","future":{"a":1,"a":2}"#).as_bytes()).is_err());
        assert!(read_reply(200, text.replace(r#""busy""#, r#""busy","future":{"a":1}"#).as_bytes()).is_ok());
    }

    #[test]
    fn messages_pages_and_each_list_item_have_their_own_limits() {
        fn padded(bytes: &WireBody, length: usize) -> Vec<u8> {
            let mut bytes = bytes.bytes().to_vec();
            bytes.resize(length, b' ');
            bytes
        }
        let call = write_call(&message(Call::Status)).unwrap();
        assert!(read_call(&padded(&call, CALL_MAX_BYTES)).is_ok());
        assert_eq!(read_call(&padded(&call, CALL_MAX_BYTES + 1)), Err(WireError::TooLarge));
        for answer in [Answer::Status { lidarr: Availability::Ready }, Answer::Working, Answer::Refused { reason: Refusal::Busy }] {
            let small = write_reply(&reply(answer)).unwrap();
            assert!(read_reply(200, &padded(&small, SMALL_REPLY_MAX_BYTES)).is_ok());
            assert_eq!(read_reply(200, &padded(&small, SMALL_REPLY_MAX_BYTES + 1)), Err(WireError::TooLarge));
        }
        let list = write_reply(&reply(Answer::Pending { albums: vec![], next: None })).unwrap();
        assert!(read_reply(200, &padded(&list, LIST_REPLY_MAX_BYTES)).is_ok());
        assert_eq!(read_reply(200, &padded(&list, LIST_REPLY_MAX_BYTES + 1)), Err(WireError::TooLarge));
        assert_eq!(write_reply(&reply(Answer::Tracked { artists: vec![], next: cursor(1) })).map(drop), Err(WireError::Bounds));

        let artists = (0..=PAGE_MAX_ITEMS).map(|at| id(at as u32)).collect::<Vec<_>>();
        assert!(write_reply(&reply(Answer::Tracked { artists: artists.iter().take(PAGE_MAX_ITEMS).cloned().collect(), next: cursor(PAGE_MAX_ITEMS as u32) })).is_ok());
        assert_eq!(write_reply(&reply(Answer::Tracked { artists, next: None })).map(drop), Err(WireError::Bounds));
        let artists = (0..=NUMBER_PAGE_MAX_ITEMS).map(|at| (id(at as u32), one())).collect::<Vec<_>>();
        assert!(write_reply(&reply(Answer::ArtistNumbers { artists: artists.iter().take(NUMBER_PAGE_MAX_ITEMS).cloned().collect(), next: cursor(NUMBER_PAGE_MAX_ITEMS as u32) })).is_ok());
        assert_eq!(write_reply(&reply(Answer::ArtistNumbers { artists, next: None })).map(drop), Err(WireError::Bounds));

        let mut album = album(1);
        album.title.clear();
        let base = serde_json::to_vec(&album).unwrap().len();
        album.title = "x".repeat(ITEM_MAX_BYTES - base);
        let exact = write_reply(&reply(Answer::FoundAny { albums: vec![album.clone()], next: None })).unwrap();
        assert!(read_reply(200, exact.bytes()).is_ok());
        let over = std::str::from_utf8(exact.bytes()).unwrap().replace(r#""soundtrack":false"#, r#""soundtrack":false,"future":0"#);
        assert_eq!(read_reply(200, over.as_bytes()), Err(WireError::TooLarge));
        album.title.push('x');
        assert_eq!(write_reply(&reply(Answer::FoundAny { albums: vec![album], next: None })).map(drop), Err(WireError::TooLarge));
    }

    #[test]
    fn selections_searches_and_batch_fields_are_bounded() {
        assert!(Search::new(&"🎵".repeat(SEARCH_MAX_CHARS)).is_some());
        for term in ["", "   ", "hi\u{0000}there", "lidarr:", "lidarr:44", " Lidarr:44", "lidarr:44?album=1"] {
            assert!(Search::new(term).is_none(), "{term}");
        }
        assert!(Search::new(&"🎵".repeat(SEARCH_MAX_CHARS + 1)).is_none());
        assert!(Search::new(&format!("lidarr:{}", id(1).as_str())).is_some());
        assert!(MusicBrainzId::new(&id(1).as_str().to_uppercase()).is_none());

        let musicians = (1..=BUSY_MAX_ARTISTS + 1).map(|n| LidarrNumber::new(n as i64).unwrap()).collect::<Vec<_>>();
        assert!(write_call(&message(Call::Busy { artists: musicians.iter().take(BUSY_MAX_ARTISTS).copied().collect() })).is_ok());
        assert_eq!(write_call(&message(Call::Busy { artists: musicians })).map(drop), Err(WireError::Bounds));
        let busy = reply(Answer::Busy { positions: (0..BUSY_MAX_ARTISTS as u16).collect(), stamp: u64::MAX });
        assert!(write_reply(&busy).unwrap().bytes().len() <= SMALL_REPLY_MAX_BYTES);

        let change = |change| write_call(&message(Call::Begin { request_id: request_id(), change })).map(drop);
        let line = BatchLine { artist: "Marrow Lake".into(), album: "".into(), song: "x".repeat(SEARCH_MAX_CHARS) };
        assert_eq!(change(Change::Batch { singles: true, lines: vec![line.clone(); BATCH_MAX_LINES] }), Ok(()));
        assert_eq!(change(Change::Batch { singles: true, lines: vec![line.clone(); BATCH_MAX_LINES + 1] }), Err(WireError::Bounds));
        assert_eq!(change(Change::Batch { singles: true, lines: vec![BatchLine { album: "a".repeat(SEARCH_MAX_CHARS + 1), ..line.clone() }] }), Err(WireError::Bounds));
        assert_eq!(change(Change::Batch { singles: true, lines: vec![BatchLine { album: "(mix) lidarr:7".into(), ..line.clone() }] }), Err(WireError::Bounds));
        assert_eq!(change(Change::Batch { singles: true, lines: vec![BatchLine { artist: "a".repeat(SEARCH_MAX_CHARS + 1), ..line }] }), Err(WireError::Bounds));
        assert_eq!(change(Change::Want { artist: artist_target(), albums: vec![album_target(); 2] }), Err(WireError::Bounds));
        assert_eq!(change(Change::AddWanting { artist: id(1), offers: vec![] }), Err(WireError::Bounds));
        assert_eq!(cursor(LIST_MAX_ITEMS as u32), None);
    }

    #[test]
    fn the_session_only_keeps_its_recent_offers_with_both_limits() {
        let mut book = SessionOffers::default();
        let other = SessionOffers::default();
        for at in 0..=KEPT_ALBUMS {
            book.remember_album(album(at as u32), 0).unwrap();
        }
        for at in 0..=KEPT_ARTISTS {
            book.remember_artist(artist(at as u32), 0).unwrap();
        }
        assert_eq!(book.album(&OfferName(id(0)), 0), Err(Refusal::SearchAgain));
        assert_eq!(book.artist(&id(0), 0), Err(Refusal::SearchAgain));
        assert_eq!(other.album(&OfferName(id(1)), 0), Err(Refusal::SearchAgain));
        assert_eq!(other.artist(&id(1), 0), Err(Refusal::SearchAgain));
        assert_eq!(book.album(&OfferName(id(1)), OFFER_LIFETIME_SECONDS - 1), Ok(&album(1)));
        assert_eq!(book.artist(&id(1), OFFER_LIFETIME_SECONDS), Err(Refusal::SearchAgain));
        assert_eq!(book.album(&OfferName(id(1)), i64::MAX), Err(Refusal::SearchAgain));

        book.remember_album(album(1), 10).unwrap();
        assert_eq!(book.album(&OfferName(id(1)), OFFER_LIFETIME_SECONDS), Ok(&album(1)));
        assert_eq!(book.album(&OfferName(id(1)), 9), Err(Refusal::SearchAgain));
        assert_eq!(book.album(&OfferName(id(1)), OFFER_LIFETIME_SECONDS + 10), Err(Refusal::SearchAgain));
        assert_eq!(book.remember_album(AlbumView { artist_id: None, ..album(1) }, 0), Err(WireError::Bounds));
    }

    #[test]
    fn only_the_requesting_account_or_an_admin_may_take_it_off() {
        let on = RequestsAccess::default();
        assert_eq!(on, RequestsAccess::On);
        let me = AccountId::new(1).unwrap();
        let other = AccountId::new(2).unwrap();
        assert_eq!(may_cancel(on, me, false, &[(me, true)]), Ok(()));
        assert_eq!(may_cancel(on, me, false, &[(other, true)]), Err(Refusal::AskedByOthers));
        assert_eq!(may_cancel(on, me, false, &[]), Err(Refusal::NotAllowed));
        assert_eq!(may_cancel(on, me, false, &[(me, true), (other, false)]), Err(Refusal::AskedByOthers));
        assert_eq!(may_cancel(on, me, true, &[(other, false)]), Ok(()));
        assert_eq!(may_cancel(on, me, true, &[]), Ok(()));
        assert_eq!(may_cancel(RequestsAccess::Off, me, true, &[(me, true)]), Err(Refusal::SwitchedOff));
    }

    #[test]
    fn asking_for_an_album_grants_removal_only_when_this_request_placed_it() {
        use crate::http::{Failure, Http, Method, Request, Response};
        use lidarr::{AlbumPlacement, Turn};

        #[derive(Default)]
        struct Journal(Mutex<Option<AlbumPlacement>>);
        impl WayBack for Journal {
            fn turn(&self) -> Box<dyn Turn + '_> { Box::new(()) }
            fn keep(&self, _: &str, _: i64, _: &str) -> Result<bool, String> { Ok(true) }
            fn put_back(&self, _: &str, _: i64, _: &str) {}
            fn before_request_album(&self, placement: &AlbumPlacement) -> Result<(), String> {
                *self.0.lock().unwrap() = Some(placement.clone());
                Ok(())
            }
        }

        struct Direct {
            already_wanted: bool,
            held: bool,
            journal: Arc<Journal>,
        }
        impl Http for Direct {
            fn send(&self, request: &Request) -> Result<Response, Failure> {
                let path = request.url.strip_prefix("http://lidarr.test/api/v1/").unwrap();
                let answer = match (path, request.method) {
                    ("artist", Method::Get) => serde_json::json!([{ "id": 1, "foreignArtistId": id(1) }]),
                    ("album?artistId=1", Method::Get) => serde_json::json!([{
                        "id": 7, "foreignAlbumId": id(2), "monitored": self.already_wanted,
                        "statistics": { "trackFileCount": u64::from(self.held) },
                    }]),
                    ("command", Method::Get) => serde_json::json!([]),
                    ("artist/1", Method::Get) | ("album/7", Method::Get) => serde_json::json!({ "monitored": true }),
                    ("album/monitor", Method::Put(_)) => {
                        let saved = self.journal.0.lock().unwrap();
                        let placement = saved.as_ref().expect("album placement must be durable before the monitor write");
                        assert_eq!(placement.release, id(2).as_str());
                        assert_eq!(placement.album_number, Some(7));
                        assert_eq!(placement.previously_wanted, self.already_wanted);
                        assert_eq!(placement.previously_held, self.held);
                        serde_json::json!({})
                    }
                    ("command", Method::Post(_)) => serde_json::json!({}),
                    _ => panic!("unexpected Lidarr call"),
                };
                Ok(Response::new(200, Vec::new(), move || Ok(answer.to_string())))
            }

            fn pause(&self, _: Duration) -> Result<(), Failure> { Ok(()) }
        }

        let account = AccountId::new(17).unwrap();
        let asked = album(2).into();
        for (already_wanted, held) in [(false, false), (true, false), (false, true)] {
            let journal = Arc::new(Journal::default());
            let lidarr = lidarr::Lidarr::new("http://lidarr.test", "key", None, Arc::new(Direct {
                already_wanted, held, journal: journal.clone(),
            }));
            let placed = lidarr.request_placement(&asked, journal.as_ref()).unwrap();
            assert_eq!(placed, !already_wanted && !held);
            let history = [(account, placed)];
            let member = if placed { Ok(()) } else { Err(Refusal::NotAllowed) };
            assert_eq!(may_cancel(RequestsAccess::On, account, false, &history), member);
            assert_eq!(may_cancel(RequestsAccess::On, account, true, &history), Ok(()));
        }
    }

    #[test]
    fn a_busy_read_is_tried_again_and_a_change_keeps_its_single_begin() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        for busy in [
            Reply::Refused(account::Refusal::Busy { retry_after_seconds: None }),
            reply(Answer::Refused { reason: Refusal::Busy }),
        ] {
            let reads = AtomicUsize::new(0);
            let changes = AtomicUsize::new(0);
            let pauses = AtomicUsize::new(0);
            let client = BackendLidarr::new(
                message(Call::Status).head,
                |_, body, _| {
                    match read_call(body).unwrap().call {
                        Call::Status if reads.fetch_add(1, Ordering::Relaxed) == 1 => {
                            return transport(Answer::Status { lidarr: Availability::Ready });
                        }
                        Call::Begin { .. } => { changes.fetch_add(1, Ordering::Relaxed); }
                        _ => {}
                    }
                    Ok(TransportReply { status: busy.status(), body: write_reply(&busy).unwrap().bytes().to_vec() })
                },
                |_| Ok(()),
                |wait, _| {
                    assert_eq!(wait, POLL_INTERVAL);
                    pauses.fetch_add(1, Ordering::Relaxed);
                    Ok(())
                },
                || panic!("unexpected change"),
            );
            assert_eq!(client.status(), Ok(Availability::Ready));
            assert_eq!(client.begin(request_id(), Change::AddArtist { artist: id(1) }), Err(RequestError::Refused(Refusal::Busy)));
            assert_eq!(reads.load(Ordering::Relaxed), 2);
            assert_eq!(changes.load(Ordering::Relaxed), 1);
            assert_eq!(pauses.load(Ordering::Relaxed), 1);
        }
    }

    #[test]
    fn a_read_refused_busy_waits_its_turn_within_a_bound() {
        // The server admits one request at a time per account: a search's second lookup is
        // refused while the first is at Lidarr, which can take many seconds for a term it
        // has not looked up before. The read waits its turn; it is not taken as nothing.
        use std::sync::atomic::{AtomicUsize, Ordering};
        let busy = Reply::Refused(account::Refusal::Busy { retry_after_seconds: None });
        for refusals in [5usize, 25] {
            let reads = AtomicUsize::new(0);
            let pauses = AtomicUsize::new(0);
            let client = BackendLidarr::new(
                message(Call::Status).head,
                |_, _, _| {
                    if reads.fetch_add(1, Ordering::Relaxed) == refusals {
                        return transport(Answer::Status { lidarr: Availability::Ready });
                    }
                    Ok(TransportReply { status: busy.status(), body: write_reply(&busy).unwrap().bytes().to_vec() })
                },
                |_| Ok(()),
                |wait, _| { assert_eq!(wait, POLL_INTERVAL); pauses.fetch_add(1, Ordering::Relaxed); Ok(()) },
                || panic!("unexpected change"),
            );
            assert_eq!(client.status(), Ok(Availability::Ready), "after {refusals} refusals");
            assert_eq!(pauses.load(Ordering::Relaxed), refusals);
        }
        // Refused for longer than any search may take: it gives up, saying busy.
        let pauses = AtomicUsize::new(0);
        let client = BackendLidarr::new(
            message(Call::Status).head,
            |_, _, _| Ok(TransportReply { status: busy.status(), body: write_reply(&busy).unwrap().bytes().to_vec() }),
            |_| Ok(()),
            |_, _| { pauses.fetch_add(1, Ordering::Relaxed); Ok(()) },
            || panic!("unexpected change"),
        );
        assert_eq!(client.status(), Err(RequestError::Refused(Refusal::Busy)));
        let waited = pauses.load(Ordering::Relaxed) as u64 * POLL_INTERVAL.as_secs();
        assert_eq!(waited, READ_TURN_WAIT.as_secs());
    }

    #[test]
    fn the_client_pages_and_waits_for_a_change_with_only_an_offer_name() {
        let steps = Mutex::new(Vec::new());
        let polls = Mutex::new(0usize);
        let client = BackendLidarr::new(
            message(Call::Status).head,
            |path, body, mode| {
                assert_eq!(path, REQUESTS);
                let message = read_call(body).unwrap();
                assert_eq!(message.head.restore, 2);
                let mut steps = steps.lock().unwrap();
                assert_eq!(mode, if matches!(message.call, Call::After { .. }) { CallMode::FinishChange } else { CallMode::Interruptible });
                let answer = match message.call {
                    Call::Tracked { after: None } => Answer::Tracked { artists: vec![id(1)], next: cursor(1) },
                    Call::Tracked { after } if after == cursor(1) => Answer::Tracked { artists: vec![id(2)], next: None },
                    Call::Begin { request_id: got, change: Change::Request { offer } } => {
                        assert_eq!(got, request_id());
                        assert_eq!(offer, OfferName(id(3)));
                        Answer::Begun { job: job() }
                    }
                    Call::After { job: got } => {
                        assert_eq!(got, job());
                        let mut polls = polls.lock().unwrap();
                        *polls += 1;
                        if *polls == 1 { Answer::Working } else { Answer::Done { result: Completed::Requested { placed: true } } }
                    }
                    call => panic!("unexpected {call:?}"),
                };
                steps.push(match &answer {
                    Answer::Tracked { .. } => "page", Answer::Begun { .. } => "begin",
                    Answer::Working => "working", Answer::Done { .. } => "done",
                    _ => panic!("unexpected answer"),
                });
                let body = write_reply(&reply(answer)).unwrap();
                Ok(TransportReply { status: 200, body: body.bytes().to_vec() })
            },
            |seen| { assert_eq!(*seen, receipt()); steps.lock().unwrap().push("stamp"); Ok(()) },
            |wait, mode| { assert_eq!(mode, CallMode::FinishChange); assert_eq!(wait, POLL_INTERVAL); steps.lock().unwrap().push("wait"); Ok(()) },
            || Ok(request_id()),
        );
        assert_eq!(client.tracked(), Ok(HashSet::from([id(1).into(), id(2).into()])));
        let offer = Offer { title: "tampered".into(), artist: "caller-supplied".into(), kind: "not a kind".into(), ..album(3).into() };
        assert_eq!(client.request(&offer, &crate::lidarr::tests::Noted::default()), Ok(()));
        assert_eq!(*steps.lock().unwrap(), ["page", "stamp", "page", "stamp", "begin", "stamp", "working", "stamp", "wait", "done", "stamp"]);
    }

    #[test]
    fn a_page_cannot_skip_a_place_or_move_to_another_snapshot() {
        let reply_with = |cursor_for_second_page| {
            BackendLidarr::new(
                message(Call::Status).head,
                move |_, body, _| {
                    let answer = match read_call(body).unwrap().call {
                        Call::Tracked { after: None } => Answer::Tracked { artists: vec![id(1)], next: cursor(1) },
                        Call::Tracked { after } if after == cursor(1) => Answer::Tracked { artists: vec![id(2)], next: cursor_for_second_page },
                        _ => panic!("an inconsistent cursor was followed"),
                    };
                    let bytes = write_reply(&reply(answer)).unwrap();
                    Ok(TransportReply { status: 200, body: bytes.bytes().to_vec() })
                },
                |_| Ok(()), |_, _| panic!("a read waited"), || panic!("a read wanted a change ID"),
            ).tracked()
        };
        let different = PageCursor::new(NonZeroU64::new(6).unwrap(), 2);
        let expected = Err(RequestError::UnexpectedAnswer.to_string());
        assert_eq!(reply_with(cursor(3)), expected);
        assert_eq!(reply_with(different), expected);
    }

    #[test]
    fn stamps_are_checked_and_a_local_stop_cannot_abandon_an_accepted_change() {
        let client = BackendLidarr::new(
            message(Call::Status).head,
            |_, body, _| {
                assert_eq!(read_call(body).unwrap().call, Call::Status);
                let mut receipt = receipt();
                receipt.stamp.restore = 3;
                let reply = Reply::Done { result: Answer::Status { lidarr: Availability::Ready }, receipt };
                Ok(TransportReply { status: 200, body: write_reply(&reply).unwrap().bytes().to_vec() })
            },
            |seen| { assert_eq!(seen.stamp.restore, 3); Ok(()) },
            |_, _| panic!("status waited"), || panic!("status wanted a change ID"),
        );
        assert_eq!(client.status(), Err(RequestError::Refused(Refusal::StartAgain)));

        let waits = Mutex::new(0);
        let client = BackendLidarr::new(
            message(Call::Status).head,
            |_, body, mode| {
                let answer = match read_call(body).unwrap().call {
                    Call::Begin { change: Change::Request { .. }, .. } => {
                        assert_eq!(mode, CallMode::Interruptible);
                        Answer::Begun { job: job() }
                    }
                    Call::After { job: got } if got == job() => {
                        assert_eq!(mode, CallMode::FinishChange);
                        if *waits.lock().unwrap() == 0 {
                            Answer::Working
                        } else {
                            Answer::Done { result: Completed::Requested { placed: true } }
                        }
                    }
                    _ => panic!("unexpected call"),
                };
                transport(answer)
            },
            |_| Ok(()),
            |_, mode| {
                assert_eq!(mode, CallMode::FinishChange);
                *waits.lock().unwrap() += 1;
                Err(TransportError::Stopped)
            },
            || Ok(request_id()),
        );
        assert_eq!(client.request(&album(3).into(), &crate::lidarr::tests::Noted::default()), Ok(()));
        assert_eq!(*waits.lock().unwrap(), 1);
    }

    #[test]
    fn an_unoffered_album_gets_one_lookup_and_one_fresh_begin() {
        for second_begin_fails in [false, true] {
            let trial = Mutex::new(0);
            let next_id = Mutex::new(6);
            let client = BackendLidarr::new(
                message(Call::Status).head,
                |_, body, _| {
                    let call = read_call(body).unwrap().call;
                    let mut trial = trial.lock().unwrap();
                    let answer = match (*trial, call) {
                        (0, Call::Begin { request_id, change: Change::Request { offer } }) => {
                            assert_eq!(request_id.get(), 6);
                            assert_eq!(offer, OfferName(id(3)));
                            Answer::Refused { reason: Refusal::SearchAgain }
                        }
                        (1, Call::FindAny { search, after: None }) => {
                            assert_eq!(search.as_str(), format!("lidarr:{}", id(3).as_str()));
                            Answer::FoundAny { albums: vec![album(3)], next: None }
                        }
                        (2, Call::Begin { request_id, change: Change::Request { offer } }) => {
                            assert_eq!(request_id.get(), 7);
                            assert_eq!(offer, OfferName(id(3)));
                            if second_begin_fails { Answer::Refused { reason: Refusal::SearchAgain } }
                            else { Answer::Begun { job: job() } }
                        }
                        (3, Call::After { job: got }) if got == job() && !second_begin_fails => {
                            Answer::Done { result: Completed::Requested { placed: true } }
                        }
                        _ => panic!("unexpected call"),
                    };
                    *trial += 1;
                    transport(answer)
                },
                |_| Ok(()), |_, _| panic!("a finished job waited"),
                || {
                    let mut id = next_id.lock().unwrap();
                    let request = RequestId::new(*id).unwrap();
                    *id += 1;
                    Ok(request)
                },
            );
            let result = client.request(&album(3).into(), &lidarr::tests::Noted::default());
            if second_begin_fails {
                assert_eq!(result, Err(Refusal::SearchAgain.sentence(None).into_owned()));
                assert_eq!(*trial.lock().unwrap(), 3);
            } else {
                assert_eq!(result, Ok(()));
                assert_eq!(*trial.lock().unwrap(), 4);
            }
        }
    }

    #[test]
    fn a_read_waits_its_turn_ninety_seconds_by_the_clock_against_either_server() {
        // Today's server says "busy" at once; the new one (S27) first holds a read up to 12 s
        // in its line. Either way a read gives up 90 s after its first try, by the clock, and
        // never asks more than about once a second.
        use std::sync::Mutex as Held;
        let busy = Reply::Refused(account::Refusal::Busy { retry_after_seconds: None });
        for held in [Duration::ZERO, Duration::from_secs(12)] {
            let clock = Arc::new(Held::new(Duration::ZERO));
            let waits = Held::new(Vec::new());
            let tries = Held::new(0usize);
            let at = clock.clone();
            let client = BackendLidarr::new(
                message(Call::Status).head,
                |_, _, _| {
                    *tries.lock().unwrap() += 1;
                    *clock.lock().unwrap() += held;
                    Ok(TransportReply { status: busy.status(), body: write_reply(&busy).unwrap().bytes().to_vec() })
                },
                |_| Ok(()),
                |wait, _| { waits.lock().unwrap().push(wait); *clock.lock().unwrap() += wait; Ok(()) },
                || panic!("unexpected change"),
            ).with_clock(move || *at.lock().unwrap());
            assert_eq!(client.status(), Err(RequestError::Refused(Refusal::Busy)));
            let spent = *clock.lock().unwrap();
            assert!(spent >= READ_TURN_WAIT && spent <= READ_TURN_WAIT + held + POLL_INTERVAL, "held {held:?}: gave up after {spent:?}");
            let waits = waits.lock().unwrap();
            if held.is_zero() {
                // Refused at once: one ask a second, as before.
                assert!(waits.iter().all(|wait| *wait == POLL_INTERVAL), "{waits:?}");
            } else {
                // Refused after waiting in the server's line: asked again at once, so as not to
                // go further back in a line that is served in order.
                assert!(waits.iter().all(|wait| wait.is_zero()), "{waits:?}");
                assert!(*tries.lock().unwrap() <= 9, "{} tries", tries.lock().unwrap());
            }
        }
    }

    #[test]
    fn a_job_refused_busy_is_polled_again_within_the_old_total() {
        // An accepted job's poll refused busy is not a failure of the request; and the polls
        // keep their total bound (each takes one try, no turn waited for).
        use std::sync::atomic::{AtomicUsize, Ordering};
        let busy = Reply::Refused(account::Refusal::Busy { retry_after_seconds: None });
        for done_after in [Some(4usize), None] {
            let asks = AtomicUsize::new(0);
            let pauses = AtomicUsize::new(0);
            let client = BackendLidarr::new(
                message(Call::Status).head,
                |_, _, _| {
                    if done_after == Some(asks.fetch_add(1, Ordering::Relaxed)) {
                        return transport(Answer::Done { result: Completed::Requested { placed: true } });
                    }
                    Ok(TransportReply { status: busy.status(), body: write_reply(&busy).unwrap().bytes().to_vec() })
                },
                |_| Ok(()),
                |_, _| { pauses.fetch_add(1, Ordering::Relaxed); Ok(()) },
                || panic!("polling must not issue a new request ID"),
            );
            let change = Change::Request { offer: OfferName(id(2)) };
            let result = client.finish_change(job(), &change, 10);
            match done_after {
                Some(n) => {
                    assert_eq!(result, Ok(Completed::Requested { placed: true }));
                    assert_eq!(pauses.load(Ordering::Relaxed), n);
                }
                None => {
                    assert_eq!(result, Err(RequestError::StillWorking(job())));
                    assert_eq!(pauses.load(Ordering::Relaxed), 10, "one pause per poll, no turn waited for");
                }
            }
        }
    }

    #[test]
    fn optional_reads_take_one_try_and_the_last_refusal_is_kept() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let busy = Reply::Refused(account::Refusal::Busy { retry_after_seconds: None });
        let pauses = AtomicUsize::new(0);
        let client = BackendLidarr::new(
            message(Call::Status).head,
            |_, _, _| Ok(TransportReply { status: busy.status(), body: write_reply(&busy).unwrap().bytes().to_vec() }),
            |_| Ok(()),
            |_, _| { pauses.fetch_add(1, Ordering::Relaxed); Ok(()) },
            || panic!("unexpected change"),
        );
        // A picture lookup after a search's results: one try, never a wait for the slot.
        assert!(client.find_artists_once("lidarr:5e1f0000-0000-4000-8000-000000000001").is_err());
        assert_eq!(pauses.load(Ordering::Relaxed), 0);
        // A search's "requested" marks: one try too, so the search ends with its lookups.
        assert!(client.asked_history_once().is_err());
        assert_eq!(pauses.load(Ordering::Relaxed), 0);
        // A lasting refusal is kept, so the app can say what it is instead of "just now".
        let off = reply(Answer::Refused { reason: Refusal::SwitchedOff });
        let client = BackendLidarr::new(
            message(Call::Status).head,
            |_, _, _| Ok(TransportReply { status: off.status(), body: write_reply(&off).unwrap().bytes().to_vec() }),
            |_| Ok(()), |_, _| Ok(()), || panic!("unexpected change"),
        );
        assert_eq!(client.last_refusal(), None);
        assert!(client.find_artists("a term").is_err());
        assert_eq!(client.last_refusal(), Some(Refusal::SwitchedOff));
    }

    #[test]
    fn a_lost_poll_is_retried_and_wrong_completions_are_refused() {
        let polls = Mutex::new(0);
        let client = BackendLidarr::new(
            message(Call::Status).head,
            |_, body, mode| {
                assert_eq!(mode, CallMode::FinishChange);
                assert_eq!(read_call(body).unwrap().call, Call::After { job: job() });
                let mut polls = polls.lock().unwrap();
                *polls += 1;
                match *polls {
                    1 => Err(TransportError::Unreachable),
                    2 => transport(Answer::Done { result: Completed::Requested { placed: true } }),
                    3 => transport(Answer::Done { result: Completed::Cancelled }),
                    _ => transport(Answer::Working),
                }
            },
            |_| Ok(()), |_, _| Ok(()), || panic!("polling must not issue a new request ID"),
        );
        let change = Change::Request { offer: OfferName(id(2)) };
        assert_eq!(client.finish_change(job(), &change, 3), Ok(Completed::Requested { placed: true }));
        assert_eq!(client.finish_change(job(), &change, 3), Err(RequestError::UnexpectedAnswer));
        assert_eq!(client.finish_change(job(), &change, 3), Err(RequestError::StillWorking(job())));
        assert_eq!(*polls.lock().unwrap(), 6);
    }

    #[test]
    fn the_refusal_codes_round_trip_and_render_the_released_sentences() {
        let offer: Offer = album(2).into();
        let cases = [
            (lidarr::not_among_releases(&offer), Refusal::NotAmongReleases),
            (lidarr::would_not_keep(&offer), Refusal::WouldNotKeep),
            (lidarr::could_not_restore(&offer), Refusal::LidarrCouldNotRestore),
            (crate::requests::NO_LONGER_LISTED.into(), Refusal::NoLongerListed),
            (lidarr::NO_MUSIC_FOLDER.into(), Refusal::LidarrNotSetUp),
            (lidarr::NO_PROFILES.into(), Refusal::LidarrNoProfiles),
            (lidarr::SINGLES_PROFILE_NO_NUMBER.into(), Refusal::LidarrSinglesProfileNoNumber),
            (lidarr::SOUNDTRACKS_PROFILE_NO_NUMBER.into(), Refusal::LidarrSoundtracksProfileNoNumber),
            (lidarr::NEEDED.into(), Refusal::LidarrBehindSignIn),
            (lidarr::SIGN_IN_REJECTED.into(), Refusal::LidarrSignInRejected),
            (lidarr::KEY_REFUSED.into(), Refusal::LidarrKeyRefused),
            (lidarr::UNRECOGNIZED_LIDARR.into(), Refusal::LidarrUnrecognized),
        ];
        for (sentence, reason) in cases {
            assert_eq!(refusal_for(&sentence, Some(&offer)), reason);
            assert_eq!(refusal_for(sentence.trim_end_matches('.'), Some(&offer)), reason);
            assert_eq!(reason.sentence(Some(&offer)), sentence);
            let answer = reply(Answer::Failed { reason });
            let bytes = write_reply(&answer).unwrap();
            assert_eq!(read_reply(answer.status(), bytes.bytes()), Ok(answer));
        }
        let reason = refusal_for("Couldn't reach Lidarr. Private URL or header value.", Some(&offer));
        assert_eq!(reason, Refusal::LidarrUnavailable);
        let body = write_reply(&reply(Answer::Failed { reason })).unwrap();
        assert!(!std::str::from_utf8(body.bytes()).unwrap().contains("Private URL"));
        assert_eq!(refusal_for("Some upstream text", None), Refusal::LidarrRefused);
    }

    #[test]
    fn the_new_direct_trait_methods_make_the_released_calls() {
        use crate::http::{Failure, Http, Method, Request, Response};

        #[derive(Default)]
        struct Direct(Mutex<Vec<String>>);
        impl Http for Direct {
            fn send(&self, request: &Request) -> Result<Response, Failure> {
                let path = request.url.strip_prefix("http://lidarr.test/api/v1/").unwrap();
                self.0.lock().unwrap().push(path.into());
                let response = match (path, request.method) {
                    ("album?artistId=1", Method::Get) => r#"[{"title":"At Dawn","albumType":"Album"},{"title":"First Light","albumType":"EP"}]"#,
                    ("artist", Method::Get) => "[]",
                    ("rootfolder", Method::Get) => r#"[{"path":"/music","defaultQualityProfileId":1,"defaultMetadataProfileId":2}]"#,
                    ("artist", Method::Post(body)) => {
                        let body: serde_json::Value = serde_json::from_str(body).unwrap();
                        assert_eq!(body.get("artistName").and_then(serde_json::Value::as_str), Some("Marrow Lake"));
                        "{}"
                    }
                    ("album/monitor", Method::Put(body)) => {
                        assert_eq!(serde_json::from_str::<serde_json::Value>(body).unwrap(),
                            serde_json::json!({ "albumIds": [1], "monitored": false }));
                        "{}"
                    }
                    _ => panic!("unexpected Lidarr call"),
                };
                Ok(Response::new(200, Vec::new(), move || Ok(response.into())))
            }
        }
        let http = Arc::new(Direct::default());
        let lidarr = lidarr::Lidarr::new("http://lidarr.test", "key", None, http.clone());
        let client: &dyn RequestLidarr = &lidarr;
        let albums = client.albums_of(1, "Marrow Lake").unwrap();
        assert_eq!(albums.iter().map(|(album, _)| album.title.as_str()).collect::<Vec<_>>(), ["At Dawn"]);
        assert_eq!(client.add_artist(id(1).as_str(), "Marrow Lake", &lidarr::tests::Noted::default()), Ok(0));
        assert_eq!(client.cancel(1), Ok(()));
        assert_eq!(*http.0.lock().unwrap(), ["album?artistId=1", "artist", "rootfolder", "artist", "album/monitor"]);
    }

    #[test]
    fn the_new_remote_trait_methods_use_scoped_ids_and_local_display_names() {
        let trial = Mutex::new(0);
        let next_id = Mutex::new(10);
        let client = BackendLidarr::new(
            message(Call::Status).head,
            |_, body, _| {
                let call = read_call(body).unwrap().call;
                let mut trial = trial.lock().unwrap();
                let answer = match (*trial, call) {
                    (0, Call::AlbumsOf { artist, after: None }) if artist == one() => {
                        Answer::AlbumsOf { albums: vec![ReleaseView { album: album(2), have: true }], next: None }
                    }
                    (1, Call::Begin { change: Change::AddArtist { artist }, .. }) if artist == id(1) => {
                        Answer::Refused { reason: Refusal::SearchAgain }
                    }
                    (2, Call::FindArtists { search, after: None }) if search.as_str() == format!("lidarr:{}", id(1).as_str()) => {
                        Answer::FoundArtists { artists: vec![artist(1)], next: None }
                    }
                    (3, Call::Begin { change: Change::AddArtist { artist }, request_id }) if artist == id(1) && request_id.get() == 11 => {
                        Answer::Begun { job: job() }
                    }
                    (4, Call::After { .. }) => Answer::Done { result: Completed::ArtistAdded { count: 2 } },
                    (5, Call::Pending { after: None }) => Answer::Pending {
                        albums: vec![PendingView {
                            id: one(), album: id(2), title: "At Dawn".into(), artist: "Marrow Lake".into(),
                            removable: true, progress: None,
                        }], next: None,
                    },
                    (6, Call::Begin { change: Change::Cancel { album, release }, .. }) if album == one() && release == id(2) => {
                        Answer::Begun { job: job() }
                    }
                    (7, Call::After { .. }) => Answer::Done { result: Completed::Cancelled },
                    _ => panic!("unexpected call"),
                };
                *trial += 1;
                transport(answer)
            },
            |_| Ok(()), |_, _| panic!("jobs are immediately ready"),
            || {
                let mut id = next_id.lock().unwrap();
                let request = RequestId::new(*id).unwrap();
                *id += 1;
                Ok(request)
            },
        );
        let client: &dyn RequestLidarr = &client;
        let albums = client.albums_of(1, "Local display name").unwrap();
        assert_eq!(albums.iter().map(|(offer, have)| (offer.artist.as_str(), *have)).collect::<Vec<_>>(), [("Local display name", true)]);
        assert_eq!(client.add_artist(id(1).as_str(), "The caller's name", &lidarr::tests::Noted::default()), Ok(2));
        assert_eq!(client.cancel(1), Ok(()));
        assert_eq!(*trial.lock().unwrap(), 8);
    }

    #[test]
    fn pending_rows_check_both_ids_and_drop_only_bad_upstream_items() {
        let row = |number| Pending { id: number, album: id(number as u32).into(), title: "At Dawn".into(), artist: "Marrow Lake".into(), progress: Some(25) };
        let rows: Vec<PendingView> = lidarr_items([
            row(1),
            Pending { album: String::new(), ..row(2) },
            Pending { title: "too long".repeat(150), ..row(3) },
            row(4),
        ]);
        assert_eq!(rows.iter().map(|row| row.id.get()).collect::<Vec<_>>(), [1, 4]);
        let row = rows.first().unwrap();
        assert!(!row.removable);
        assert_eq!(row.check_cancel_target(one(), &id(1)), Ok(()));
        assert_eq!(row.check_cancel_target(one(), &id(4)), Err(Refusal::NoLongerListed));
        assert_eq!(row.check_cancel_target(LidarrNumber::new(4).unwrap(), &id(1)), Err(Refusal::NoLongerListed));
    }

    #[test]
    fn a_batch_has_one_preference_and_progress_in_original_line_order() {
        let client = BackendLidarr::new(
            message(Call::Status).head,
            |_, body, _| {
                let answer = match read_call(body).unwrap().call {
                    Call::Begin { change: Change::Batch { singles: false, lines }, .. } => {
                        assert_eq!(lines.iter().map(|line| line.song.as_str()).collect::<Vec<_>>(), ["At Dawn", "First Light"]);
                        Answer::Begun { job: job() }
                    }
                    Call::BatchLines { job: got, after: None } if got == job() => Answer::BatchLines {
                        lines: vec![BatchLineView { placed: false, index: 0, progress: BatchLineProgress::Asked { album: batch_album() } }],
                        next: cursor(1),
                    },
                    Call::BatchLines { job: got, after } if got == job() && after == cursor(1) => Answer::BatchLines {
                        lines: vec![BatchLineView { placed: false, index: 1, progress: BatchLineProgress::Failed { reason: Refusal::NoLongerListed, album: None } }],
                        next: None,
                    },
                    call => panic!("unexpected call {call:?}"),
                };
                transport(answer)
            },
            |_| Ok(()), |_, _| panic!("the progress read did not need to poll"), || Ok(request_id()),
        );
        let lines = ["At Dawn", "First Light"].into_iter().map(|song| BatchLine {
            artist: "Marrow Lake".into(), album: "".into(), song: song.into(),
        }).collect();
        let got = client.begin(request_id(), Change::Batch { singles: false, lines }).unwrap();
        assert_eq!(client.batch_lines(got).unwrap(), [
            BatchLineView { placed: false, index: 0, progress: BatchLineProgress::Asked { album: batch_album() } },
            BatchLineView { placed: false, index: 1, progress: BatchLineProgress::Failed { reason: Refusal::NoLongerListed, album: None } },
        ]);
        assert_eq!(write_call(&message(Call::BatchLines { job: got, after: cursor(2_000) })).map(drop), Err(WireError::Bounds));
        let bad = reply(Answer::BatchLines {
            lines: vec![BatchLineView { placed: false, index: 2_000, progress: BatchLineProgress::Waiting }],
            next: None,
        });
        assert_eq!(write_reply(&bad).map(drop), Err(WireError::Bounds));
    }

    #[test]
    fn ordinary_search_input_is_tidied_on_the_device() {
        let calls = Mutex::new(0);
        let client = BackendLidarr::new(
            message(Call::Status).head,
            |_, body, _| {
                let Call::FindAny { search, after: None } = read_call(body).unwrap().call else { panic!("unexpected call") };
                *calls.lock().unwrap() += 1;
                assert_eq!(search.as_str(), format!("É 🎵{}", "x".repeat(197)));
                transport(Answer::FoundAny { albums: vec![], next: None })
            },
            |_| Ok(()), |_, _| panic!("lookup waited"), || panic!("lookup issued a change ID"),
        );
        assert_eq!(client.find_any(" \t\n\u{0000} "), Ok(Vec::new()));
        assert_eq!(client.find_releases(" \t\n "), Ok((Vec::new(), Vec::new())));
        assert_eq!(client.find_artists("\r"), Ok(Vec::new()));
        assert_eq!(client.find_any(&format!("É\t🎵{}", "x".repeat(300))), Ok(Vec::new()));
        assert_eq!(*calls.lock().unwrap(), 1);
    }

    #[test]
    fn batch_song_resolution_accepts_one_choice_and_requires_the_exact_retry_result() {
        let release = id(2);
        use BatchResolutionState::{Awaiting, Closed, Saved};
        use BatchResolutionWrite::{Replay, Save};
        assert_eq!(check_batch_resolution(Awaiting { since_ms: 0 }, Some(&release), 0, true), Ok(Save));
        assert_eq!(check_batch_resolution(Saved(Some(&release)), Some(&release), 0, true), Ok(Replay));
        assert_eq!(check_batch_resolution(Saved(Some(&release)), Some(&id(3)), 0, true), Err(Refusal::NotAllowed));
        assert_eq!(check_batch_resolution(Saved(None), None, 0, true), Ok(Replay));
        assert_eq!(check_batch_resolution(Saved(None), Some(&release), 0, true), Err(Refusal::NotAllowed));
        assert_eq!(check_batch_resolution(Closed, None, 0, true), Err(Refusal::NotAllowed));
        assert_eq!(write_call(&message(Call::ResolveBatchLine { job: job(), index: 2_000, release: None })).map(drop), Err(WireError::Bounds));

        let mismatched: Offer = album(3).into();
        let matching: Offer = AlbumView { kind: Kind::Ep, ..album(2) }.into();
        assert!(batch_fallback_offer(&release, false, &[mismatched.clone(), matching.clone()]).is_none());
        assert_eq!(batch_fallback_offer(&release, true, &[mismatched, matching.clone()]), Some(&matching));
    }

    /// S19k: a list the app answers one line after another, as both apps do. `answers` is when
    /// (ms after the server reached the lines, all at 0) each line's answer comes, `None` for
    /// one that never does. Gives each line's end: `true` taken, `false` refused or closed.
    fn s19k_list(answers: &[Option<u64>], end_ms: u64) -> Vec<bool> {
        let mut since = vec![0u64; answers.len()];
        let mut taken = vec![false; answers.len()];
        let mut order: Vec<(u64, usize)> = answers.iter().enumerate().filter_map(|(at, when)| when.map(|ms| (ms, at))).collect();
        order.sort();
        for (now_ms, line) in order {
            let state = BatchResolutionState::Awaiting { since_ms: since[line] };
            if check_batch_resolution(state, None, now_ms, true) == Ok(BatchResolutionWrite::Save) {
                taken[line] = true;
                for (other, at) in since.iter_mut().enumerate() {
                    if other != line && !taken[other] && let Some(restarted) = batch_resolution_restarted(*at, now_ms, true) {
                        *at = restarted;
                    }
                }
            }
        }
        // What has had no answer closes at its limit: still open at `end_ms` only within it.
        taken.iter().zip(&since).map(|(&taken, &at)| taken || batch_resolution_progress(at, end_ms, true) == BatchLineProgress::NeedsResolution).collect()
    }

    #[test]
    fn s19k_a_song_looked_up_in_its_turn_is_never_too_late() {
        // 18 lines at 22.5 s a look-up (15 Dec, L1): line 14 on came after five minutes.
        let slow: Vec<_> = (1..=18).map(|k| Some(k * 22_500)).collect();
        assert_eq!(s19k_list(&slow, 18 * 22_500), vec![true; 18]);
        // 300 lines at one a second.
        let long: Vec<_> = (1..=300).map(|k| Some(k * 1_000)).collect();
        assert_eq!(s19k_list(&long, 300_000), vec![true; 300]);
    }

    #[test]
    fn s19k_with_the_app_silent_the_rest_close_five_minutes_after_the_last_answer() {
        let wait = RESOLUTION_WAIT_SECONDS * 1000;
        // Twelve lines, the app answering the first five, ten seconds apart, then nothing.
        let answers: Vec<_> = (1..=12).map(|k| (k <= 5).then_some(k * 10_000)).collect();
        let last = 50_000;
        assert_eq!(s19k_list(&answers, last + wait - 1), vec![true; 12], "open until five minutes after the last answer");
        let closed = s19k_list(&answers, last + wait);
        assert_eq!(closed[..5], [true; 5]);
        assert_eq!(closed[5..], [false; 7], "then closed, as today (not found)");
        // An app that never answers: every line closes at five minutes, as today.
        assert_eq!(s19k_list(&[None; 4], wait), vec![false; 4]);
    }

    #[test]
    fn s19k_only_a_line_still_within_its_limit_is_restarted() {
        let wait = RESOLUTION_WAIT_SECONDS * 1000;
        assert_eq!(batch_resolution_restarted(1_000, 200_000, true), Some(200_000));
        assert_eq!(batch_resolution_restarted(1_000, 1_000 + wait - 1, true), Some(1_000 + wait - 1));
        assert_eq!(batch_resolution_restarted(1_000, 1_000 + wait, true), None, "past its limit: closed, not reopened");
        assert_eq!(batch_resolution_restarted(1_000, 2_000, false), None, "its session has ended");
        // An answer stamped before the line's own time (clocks): kept as it is.
        assert_eq!(batch_resolution_restarted(5_000, 4_000, true), None);
    }

    /// S19k across an update. Today's server keeps `awaiting_ms` when the line first waits; the
    /// new one moves it at each answer. Either reads the other's with the same rule
    /// ([`batch_resolution_progress`], unchanged): a line gets a little more or less time, no more.
    #[test]
    fn s19k_a_waiting_line_read_across_the_update_either_way() {
        let wait = RESOLUTION_WAIT_SECONDS * 1000;
        // Kept by today's server at 0, read by the new one at 200 s: 100 s left; an answer then
        // restarts it, so it has five minutes from that answer.
        assert_eq!(batch_resolution_progress(0, 200_000, true), BatchLineProgress::NeedsResolution);
        let restarted = batch_resolution_restarted(0, 200_000, true).unwrap();
        assert_eq!(batch_resolution_progress(restarted, 200_000 + wait - 1, true), BatchLineProgress::NeedsResolution);
        // Kept by the new server at its last restart (200 s), read by an older one: five minutes
        // from that restart, and no more restarts: closed at 500 s, as today's rule reads it.
        assert_eq!(batch_resolution_progress(restarted, 200_000 + wait - 1, true), BatchLineProgress::NeedsResolution);
        assert_eq!(batch_resolution_progress(restarted, 200_000 + wait, true), BatchLineProgress::NotFound);
    }

    #[test]
    fn parked_batches_release_the_place_and_close_on_expiry_or_session_end() {
        struct Disk;
        impl bulk::Desk for Disk {
            fn keep(&self, _: Option<Vec<u8>>, _: bool) {}
            fn keep_checked(&self, _: Vec<u8>) -> bool { true }
            fn now(&self) -> i64 { 0 }
            fn singles(&self) -> bool { false }
        }
        let since_ms = 12;
        let expires_ms = since_ms + RESOLUTION_WAIT_SECONDS * 1000;
        assert_eq!(batch_resolution_progress(since_ms, expires_ms - 1, true), BatchLineProgress::NeedsResolution);
        for (now_ms, live) in [(expires_ms, true), (since_ms, false)] {
            let mut rows = [
                BatchLineView { placed: false, index: 0, progress: BatchLineProgress::NeedsResolution },
                BatchLineView { placed: false, index: 1, progress: BatchLineProgress::Found { album: batch_album() } },
            ];
            assert!(batch_parked_on_app(&rows));
            rows[0].progress = batch_resolution_progress(since_ms, now_ms, live);
            assert_eq!(rows[0].progress, BatchLineProgress::NotFound);
            assert!(!batch_parked_on_app(&rows));
            let job = bulk::Job::new(Disk);
            job.start_indexed(vec![
                bulk::Want { state: bulk::State::Unknown, ..bulk::Want::default() },
                bulk::Want { state: bulk::State::Found, offer: Some(album(2).into()), ..bulk::Want::default() },
            ]).unwrap();
            let first = job.indexed_lines().unwrap().into_iter().next().unwrap();
            assert_eq!(BatchLineView::from_indexed(&first).unwrap(), rows[0]);
            assert_eq!(check_batch_resolution(
                BatchResolutionState::Awaiting { since_ms }, Some(&id(2)), now_ms, live,
            ), Err(Refusal::NotAllowed));
        }
    }

    #[test]
    fn an_indexed_batch_notes_existing_albums_without_claiming_their_placement() {
        use crate::http::{Failure, Http, Method, Request, Response};

        struct Disk;
        impl bulk::Desk for Disk {
            fn keep(&self, _: Option<Vec<u8>>, _: bool) {}
            fn keep_checked(&self, _: Vec<u8>) -> bool { true }
            fn now(&self) -> i64 { 0 }
            fn singles(&self) -> bool { false }
        }
        struct Direct;
        impl Http for Direct {
            fn send(&self, request: &Request) -> Result<Response, Failure> {
                let path = request.url.strip_prefix("http://lidarr.test/api/v1/").unwrap();
                let answer = match (path, request.method) {
                    ("artist", Method::Get) => serde_json::json!([{ "id": 1, "foreignArtistId": id(1) }]),
                    ("album?artistId=1", Method::Get) => serde_json::json!([
                        { "id": 7, "foreignAlbumId": id(2), "monitored": true },
                        { "id": 8, "foreignAlbumId": id(3) },
                    ]),
                    ("artist/1", Method::Get) => serde_json::json!({ "monitored": true }),
                    ("album/monitor", Method::Put(body)) => {
                        let actual: serde_json::Value = serde_json::from_str(body).unwrap();
                        assert_eq!(actual, serde_json::json!({ "albumIds": [8], "monitored": true }));
                        serde_json::json!({})
                    }
                    ("command", Method::Post(_)) => serde_json::json!({}),
                    _ => panic!("unexpected Lidarr call"),
                };
                Ok(Response::new(200, Vec::new(), move || Ok(answer.to_string())))
            }
        }

        let job = bulk::Job::new(Disk);
        job.start_indexed([2, 3].into_iter().map(|number| bulk::Want {
            state: bulk::State::Found, offer: Some(album(number).into()), ..bulk::Want::default()
        }).collect()).unwrap();
        let lidarr = lidarr::Lidarr::new("http://lidarr.test", "key", None, Arc::new(Direct));
        job.work_prepared(&lidarr, &|_| {}).unwrap();
        let rows = job.indexed_lines().unwrap();
        let projected = rows.iter().map(BatchLineView::from_indexed).collect::<Result<Vec<_>, _>>().unwrap();
        let [first, second] = projected.as_slice() else { panic!("one row per original line") };
        assert!(matches!(first.progress, BatchLineProgress::Done { .. }));
        assert!(matches!(second.progress, BatchLineProgress::Done { .. }));
        assert!(!first.placed);
        assert!(second.placed);
    }

    #[test]
    fn prepared_batch_persists_aliases_before_writes_and_reconciles_after_a_cut() {
        use crate::http::{Failure, Http, Method, Request, Response};

        #[derive(Clone, Default)]
        struct Disk(Arc<Mutex<Vec<u8>>>);
        impl bulk::Desk for Disk {
            fn keep(&self, batch: Option<Vec<u8>>, _: bool) {
                *self.0.lock().unwrap() = batch.unwrap_or_default();
            }
            fn keep_checked(&self, batch: Vec<u8>) -> bool {
                *self.0.lock().unwrap() = batch;
                true
            }
            fn now(&self) -> i64 { 1 }
            fn singles(&self) -> bool { false }
        }
        struct Cut(Disk);
        impl Http for Cut {
            fn send(&self, request: &Request) -> Result<Response, Failure> {
                let path = request.url.strip_prefix("http://lidarr.test/api/v1/").unwrap();
                let answer = match (path, request.method) {
                    ("artist", Method::Get) => serde_json::json!([{ "id": 1, "foreignArtistId": id(1) }]),
                    ("album?artistId=1", Method::Get) => serde_json::json!([{ "id": 7, "foreignAlbumId": id(2) }]),
                    ("artist/1", Method::Get) => serde_json::json!({ "monitored": true }),
                    ("album/monitor", Method::Put(_)) => {
                        let copy = bulk::Job::new(self.0.clone());
                        assert!(copy.load(&self.0.0.lock().unwrap()));
                        let rows = copy.indexed_lines().unwrap();
                        assert_eq!(rows.iter().map(|row| (row.index, row.slot, row.before_effect)).collect::<Vec<_>>(),
                            [(0, 0, true), (1, 0, true)]);
                        panic!("cut during the effect");
                    }
                    _ => panic!("unexpected Lidarr call"),
                };
                Ok(Response::new(200, Vec::new(), move || Ok(answer.to_string())))
            }
        }
        let disk = Disk::default();
        let original = bulk::Job::new(disk.clone());
        let offer: Offer = album(2).into();
        let prepared = bulk::Want { state: bulk::State::Found, offer: Some(offer.clone()), ..bulk::Want::default() };
        original.start_indexed(vec![prepared.clone(), prepared]).unwrap();
        let lidarr = lidarr::Lidarr::new("http://lidarr.test", "key", None, Arc::new(Cut(disk.clone())));
        assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| original.work_prepared(&lidarr, &|_| {}))).is_err());

        let bytes = disk.0.lock().unwrap().clone();
        let recovered = bulk::Job::new(disk.clone());
        assert!(recovered.load(&bytes));
        assert!(recovered.work_prepared(&lidarr, &|_| {}).is_err());
        let current = Listed { id: 7, album: id(2).into(), wanted: true, have: false };
        let rows = recovered.indexed_lines().unwrap();
        let placement = rows[0].placement.as_ref();
        assert_eq!(batch_effect_confirmed(&offer, &artist_target(), Some(1), std::slice::from_ref(&current), placement),
            PlacementRecovery::Listed { placed: true });
        assert_eq!(batch_effect_confirmed(&offer, &artist_target(), Some(1), std::slice::from_ref(&current), None),
            PlacementRecovery::Listed { placed: false });
        assert_eq!(batch_effect_confirmed(&offer, &artist_target(), Some(3), std::slice::from_ref(&current), placement),
            PlacementRecovery::Unconfirmed);
        assert_eq!(batch_effect_confirmed(&offer, &artist_target(), Some(1), &[current.clone(), current], placement),
            PlacementRecovery::Unconfirmed);
        recovered.reconcile_indexed(0, PlacementRecovery::Unconfirmed).unwrap();
        let readback = bulk::Job::new(disk.clone());
        assert!(readback.load(&disk.0.lock().unwrap()));
        let projected = readback.indexed_lines().unwrap().iter().map(BatchLineView::from_indexed).collect::<Result<Vec<_>, _>>().unwrap();
        assert_eq!(projected, [0, 1].map(|index| BatchLineView {
            index,
            placed: false,
            progress: BatchLineProgress::Failed { reason: Refusal::NotDealtWith, album: Some(batch_album()) },
        }));
        assert_eq!(readback.work_prepared(&lidarr, &|_| {}), Ok(()));

        let confirmed = bulk::Job::new(Disk::default());
        assert!(confirmed.load(&bytes));
        confirmed.reconcile_indexed(0, PlacementRecovery::Listed { placed: true }).unwrap();
        let projected = confirmed.indexed_lines().unwrap().iter().map(BatchLineView::from_indexed).collect::<Result<Vec<_>, _>>().unwrap();
        assert_eq!(projected, [0, 1].map(|index| BatchLineView {
            index,
            placed: true,
            progress: BatchLineProgress::Done { album: batch_album() },
        }));
        assert_eq!(confirmed.work_prepared(&lidarr, &|_| {}), Ok(()));
    }

    #[test]
    fn the_standin_only_feeds_decoded_searches_to_the_existing_lidarr_address_builders() {
        use crate::http::{Failure, Http, Request, Response};
        use crate::lidarr::Lidarr;
        struct Record(Mutex<Vec<String>>);
        impl Http for Record {
            fn send(&self, request: &Request) -> Result<Response, Failure> {
                self.0.lock().unwrap().push(request.url.to_owned());
                Ok(Response::new(200, Vec::new(), || Ok("[]".into())))
            }
        }
        let http = Arc::new(Record(Mutex::new(Vec::new())));
        let lidarr = Lidarr::new("https://lidarr.example.test/local", "made-up-key", None, http.clone());
        let text = "Étoiles https://example.test/x?extra=1&next=/api#part %2F";
        let client = BackendLidarr::new(
            message(Call::Status).head,
            |path, body, mode| {
                assert_eq!(mode, CallMode::Interruptible);
                assert_eq!(path, REQUESTS);
                // An unknown caller-supplied URL/headers cannot survive the typed read.
                let mut body = std::str::from_utf8(body).unwrap().to_owned();
                body.pop();
                body.push_str(r#","url":"https://example.test/","headers":{"Authorization":"fake-token"}}"#);
                let answer = match read_call(body.as_bytes()).unwrap().call {
                    Call::FindReleases { search, after: None } => {
                        assert_eq!(lidarr.find_releases(search.as_str()), Ok((vec![], vec![])));
                        Answer::FoundReleases { albums: vec![], singles: vec![], next: None }
                    }
                    Call::FindAny { search, after: None } => {
                        assert_eq!(lidarr.find_any(search.as_str()), Ok(vec![]));
                        Answer::FoundAny { albums: vec![], next: None }
                    }
                    Call::FindArtists { search, after: None } => {
                        assert_eq!(lidarr.find_artists(search.as_str()), Ok(vec![]));
                        Answer::FoundArtists { artists: vec![], next: None }
                    }
                    call => panic!("unexpected {call:?}"),
                };
                Ok(TransportReply { status: 200, body: write_reply(&reply(answer)).unwrap().bytes().to_vec() })
            },
            |_| Ok(()), |_, _| panic!("lookup waited"), || panic!("lookup issued a change ID"),
        );
        assert!(client.find_releases(text).is_ok());
        assert!(client.find_any(text).is_ok());
        assert!(client.find_artists(text).is_ok());
        let urls = http.0.lock().unwrap();
        assert_eq!(urls.len(), 3);
        for (url, path) in urls.iter().zip(["album/lookup", "album/lookup", "artist/lookup"]) {
            let url = url::Url::parse(url).unwrap();
            assert_eq!(url.scheme(), "https");
            assert_eq!(url.host_str(), Some("lidarr.example.test"));
            assert_eq!(url.path(), format!("/local/api/v1/{path}"));
            assert_eq!(url.fragment(), None);
            assert_eq!(url.query_pairs().collect::<Vec<_>>(), vec![("term".into(), text.into())]);
        }
        assert!(client.find_any("lidarr:bad").is_err());
    }
}

#[cfg(test)]
mod app_policy_tests {
    use super::*;

    #[test]
    fn only_ready_status_enables_requests() {
        use AppRoute::*;
        assert_eq!(app_route(&Ok(Availability::Ready)), Server);
        assert_eq!(app_route(&Ok(Availability::Unconfigured)), Disabled);
        let outage = app_route(&Ok(Availability::Unavailable));
        assert_eq!(outage, Unavailable);
        assert_eq!(outage.checked(Some(Server)), Server);
        assert_eq!(outage.checked(Some(Disabled)), Disabled);
        assert_eq!(outage.checked(None), Unavailable);
        for reason in [Refusal::SwitchedOff, Refusal::LidarrNotSetUp] {
            assert_eq!(app_route(&Err(RequestError::Refused(reason))), Disabled);
            assert!(!reason.app_sentence().to_lowercase().contains("lidarr"));
        }
        for reason in [Refusal::LidarrUnavailable, Refusal::LidarrKeyRefused] {
            assert_eq!(app_route(&Err(RequestError::Refused(reason))), Unavailable);
        }
        assert_eq!(app_route(&Err(RequestError::Refused(Refusal::Busy))), Unavailable);
        assert_eq!(app_route(&Err(TransportError::Unreachable.into())), Unavailable);
    }

    #[test]
    fn the_discarded_batch_lists_only_unplaced_releases_and_songs() {
        let written = br#"{"wants":[
            {"state":"Done","album":"Already Placed"},
            {"state":"Asked","album":"Being Read"},
            {"state":"Found","placed":true,"album":"Confirmed"},
            {"state":"Waiting","album":"Glass Orchard","artist":"Kite Harbour"},
            {"state":"Found","songs":["Half Light","Turn"],"artist":"River Road"}
        ]}"#;
        assert_eq!(app_dropped_batch(written).unwrap().unwrap(), [
            "Glass Orchard · Kite Harbour", "Half Light · River Road", "Turn · River Road"
        ]);
        assert!(app_dropped_batch(br#"{"wants":[{"state":"Done"},{"state":"Failed"}]}"#).unwrap().is_none());
        assert!(app_dropped_batch(b"broken").is_err());
    }

    #[test]
    fn a_durable_batch_result_replays_at_most_once_without_another_lookup() {
        assert!(matches!(app_batch_step(None), AppBatchStep::Lookup));
        assert!(matches!(app_batch_step(Some(&AppBatchResolution::Started)), AppBatchStep::Send { release: None, sends: 1 }));
        let mbid = MusicBrainzId::new("5e1f0000-0000-4000-8000-000000000101").unwrap();
        let sent = AppBatchResolution::Ready { release: Some(mbid.clone()), sends: 1 };
        assert!(matches!(app_batch_step(Some(&sent)), AppBatchStep::Send { release: Some(release), sends: 2 } if release == mbid));
        let twice = AppBatchResolution::Ready { release: Some(mbid), sends: 2 };
        assert!(matches!(app_batch_step(Some(&twice)), AppBatchStep::Wait));
        assert!(matches!(app_batch_step(Some(&AppBatchResolution::Accepted)), AppBatchStep::Wait));
    }

    /// C77: a line the server closed as not found because this PC never got its look-up
    /// there (closed or Offline past the server's five minutes, or a reply the server
    /// refused as late) is told apart from an album that truly was not found. A sent reply
    /// this PC never heard back about (Ready) cannot be told apart, so it keeps today's words.
    #[test]
    fn a_look_up_missed_while_away_is_told_apart_from_truly_not_found() {
        use AppBatchResolution::*;
        let not_found = BatchLineProgress::NotFound;
        let mbid = MusicBrainzId::new("5e1f0000-0000-4000-8000-000000000102").unwrap();
        assert!(app_batch_line_missed(&not_found, None), "never looked up: missed");
        assert!(app_batch_line_missed(&not_found, Some(&Started)), "look-up cut off: missed");
        assert!(app_batch_line_missed(&not_found, Some(&Late)), "reply refused as late: missed");
        assert!(!app_batch_line_missed(&not_found, Some(&Accepted)), "answered: truly not found");
        assert!(!app_batch_line_missed(&not_found, Some(&Ready { release: None, sends: 1 })), "Ready: today's words");
        assert!(!app_batch_line_missed(&not_found, Some(&Ready { release: Some(mbid), sends: 2 })), "Ready: today's words");
        for other in [BatchLineProgress::Waiting, BatchLineProgress::NeedsResolution,
            BatchLineProgress::Failed { reason: Refusal::NotDealtWith, album: None }] {
            assert!(!app_batch_line_missed(&other, None), "only a not-found line can be missed: {other:?}");
        }
        assert!(matches!(app_batch_step(Some(&Late)), AppBatchStep::Wait), "a refused reply is never sent again");
    }

    /// C83: a look-up cut off once (the app closed, or the page left, while it ran) is done
    /// again; cut off a second time it is given up: an empty answer, the line kept as missed.
    /// Nothing else steps differently from the rule for a client keeping no note.
    #[test]
    fn a_look_up_cut_off_once_is_done_again_and_a_second_time_given_up() {
        use AppBatchResolution::*;
        let fresh = AppBatchNote::default();
        let (step, note) = app_batch_next(None, fresh);
        assert!(matches!(step, AppBatchStep::Lookup) && note == fresh, "a first look-up: nothing to note");
        let (step, once) = app_batch_next(Some(&Started), fresh);
        assert!(matches!(step, AppBatchStep::Lookup), "cut off once: looked up again");
        assert_eq!(once, AppBatchNote { cut_off: 1, missed: false, ..AppBatchNote::default() });
        let (step, twice) = app_batch_next(Some(&Started), once);
        assert!(matches!(step, AppBatchStep::Send { release: None, sends: 1 }), "cut off twice: given up, an empty answer");
        assert_eq!(twice, AppBatchNote { cut_off: 1, missed: true, ..AppBatchNote::default() });
        let mbid = MusicBrainzId::new("5e1f0000-0000-4000-8000-000000000103").unwrap();
        for kept in [Ready { release: Some(mbid.clone()), sends: 1 }, Ready { release: None, sends: 2 }, Accepted, Late] {
            for note in [fresh, once, twice] {
                let (next, kept_note) = app_batch_next(Some(&kept), note);
                assert_eq!(kept_note, note, "only a cut-off look-up changes the note");
                let same = match (next, app_batch_step(Some(&kept))) {
                    (AppBatchStep::Send { release: a, sends: x }, AppBatchStep::Send { release: b, sends: y }) => a == b && x == y,
                    (AppBatchStep::Wait, AppBatchStep::Wait) | (AppBatchStep::Lookup, AppBatchStep::Lookup) => true,
                    _ => false,
                };
                assert!(same, "only a cut-off look-up steps differently");
            }
        }
        assert!(matches!(app_batch_step(Some(&Started)), AppBatchStep::Send { release: None, sends: 1 }), "a client keeping no note: unchanged");
        assert_eq!(serde_json::to_string(&fresh).unwrap(), r#"{"cut_off":0,"missed":false}"#);
        assert_eq!(serde_json::from_str::<AppBatchNote>("{}").unwrap(), fresh, "every field may be left out");
    }

    /// C83: a not-found line reads from what this app kept of it: an answer never confirmed
    /// (Ready) says so, a missed one says so (the note's "missed" too), and only an answer that
    /// was taken reads "Couldn't find a release". The finished list's hint names what it covers.
    #[test]
    fn a_not_found_line_reads_from_what_this_app_kept_of_it() {
        use AppBatchNotFound::*;
        use AppBatchResolution::*;
        let mbid = MusicBrainzId::new("5e1f0000-0000-4000-8000-000000000104").unwrap();
        let (fresh, given_up) = (AppBatchNote::default(), AppBatchNote { cut_off: 1, missed: true, ..AppBatchNote::default() });
        let not_found = BatchLineProgress::NotFound;
        let cases = [
            (None, fresh, Missed), (Some(Started), fresh, Missed), (Some(Late), fresh, Missed),
            (Some(Ready { release: None, sends: 1 }), fresh, Unconfirmed),
            (Some(Ready { release: Some(mbid), sends: 2 }), fresh, Unconfirmed),
            (Some(Ready { release: None, sends: 1 }), given_up, Missed),
            (Some(Accepted), given_up, Missed),
            (Some(Accepted), fresh, Truly),
        ];
        for (kept, note, reads) in cases {
            assert_eq!(app_batch_not_found(&not_found, kept.as_ref(), note), Some(reads));
        }
        assert_eq!(app_batch_not_found(&BatchLineProgress::NeedsResolution, None, fresh), None);
        assert_eq!(Truly.words("PC"), "Couldn't find a release");
        assert_eq!(Missed.words("PC"), "Missed while this PC was away");
        assert_eq!(Unconfirmed.words("PC"), "Look-up couldn't be confirmed");
        assert_eq!(app_batch_import_again([Truly, Truly]), None);
        assert_eq!(app_batch_import_again([Truly, Missed]), Some("Import the playlist again to finish the albums that were missed."));
        assert_eq!(app_batch_import_again([Unconfirmed]), Some("Import the playlist again to finish the albums whose look-up couldn't be confirmed."));
        assert_eq!(app_batch_import_again([Missed, Truly, Unconfirmed]), Some("Import the playlist again to finish the albums that were missed or couldn't be confirmed."));
    }

    /// C83b: a line whose look-up failed, none succeeding before the server stopped waiting,
    /// reads so with its own hint; a note that never failed is written as before.
    #[test]
    fn a_line_whose_look_up_failed_reads_so() {
        for device in ["PC", "phone"] {
            assert_eq!(AppBatchNotFound::Missed.words_when_waiting(device, true), "Look-up didn't finish in time");
            assert_eq!(AppBatchNotFound::Missed.words_when_waiting(device, false), AppBatchNotFound::Missed.words(device));
            assert_eq!(AppBatchNotFound::Failed.words_when_waiting(device, true), APP_BATCH_LOOKUP_FAILED);
        }
        use AppBatchNotFound::*;
        let failed = AppBatchNote { failed: true, ..AppBatchNote::default() };
        let not_found = BatchLineProgress::NotFound;
        assert_eq!(app_batch_not_found(&not_found, None, failed), Some(Failed));
        assert_eq!(app_batch_not_found(&not_found, Some(&AppBatchResolution::Started), failed), Some(Failed), "a cut-off line not tried again while look-ups failed");
        assert_eq!(app_batch_not_found(&not_found, None, AppBatchNote::default()), Some(Missed), "never looked up: as before");
        assert_eq!(Failed.words("PC"), "Look-up failed");
        assert_eq!(app_batch_import_again([Truly, Failed]), Some("Import the playlist again to finish the albums whose look-up failed."));
        assert_eq!(app_batch_import_again([Failed, Missed]), Some("Import the playlist again to finish the albums that are still missing."));
        assert_eq!(app_batch_import_again([Missed, Unconfirmed]), Some("Import the playlist again to finish the albums that were missed or couldn't be confirmed."));
        assert_eq!(serde_json::to_string(&AppBatchNote::default()).unwrap(), r#"{"cut_off":0,"missed":false}"#);
        assert_eq!(serde_json::to_string(&failed).unwrap(), r#"{"cut_off":0,"missed":false,"failed":true}"#);
        assert_eq!(serde_json::from_str::<AppBatchNote>(r#"{"cut_off":1,"missed":false}"#).unwrap().failed, false, "a C83 note reads");
    }

    /// C83b: a reply refused as late reads "Looked up too late" when this app watched the line
    /// through most of the server's wait, and as missed while away when it didn't; both are kept
    /// as 0.41.26 reads them and never sent again.
    #[test]
    fn a_late_reply_reads_too_late_when_watched_through_the_wait() {
        let fresh = AppBatchNote::default();
        let not_found = BatchLineProgress::NotFound;
        for (watched, late, reads) in [(0, false, AppBatchNotFound::Missed), (APP_BATCH_WATCHED_SECS - 1, false, AppBatchNotFound::Missed), (APP_BATCH_WATCHED_SECS, true, AppBatchNotFound::TooLate), (330, true, AppBatchNotFound::TooLate)] {
            let (kept, note) = app_batch_kept_late(fresh, watched);
            assert!(matches!(kept, AppBatchResolution::Accepted), "{watched}");
            assert_eq!((note.late, note.missed), (late, !late), "{watched}");
            assert_eq!(app_batch_not_found(&not_found, Some(&kept), note), Some(reads), "{watched}");
            assert!(matches!(app_batch_next(Some(&kept), note).0, AppBatchStep::Wait), "never sent again");
        }
        assert_eq!(AppBatchNotFound::TooLate.words("PC"), "Looked up too late");
        assert_eq!(app_batch_import_again([AppBatchNotFound::TooLate, AppBatchNotFound::Truly]), Some("Import the playlist again to finish the albums that were looked up too late."));
        assert_eq!(app_batch_import_again([AppBatchNotFound::TooLate, AppBatchNotFound::Missed]), Some("Import the playlist again to finish the albums that are still missing."));
        assert_eq!(serde_json::to_string(&app_batch_kept_late(fresh, 300).1).unwrap(), r#"{"cut_off":0,"missed":false,"late":true}"#);
    }

    /// C85: a finished list whose last read keeps failing is given up after both half an hour and
    /// thirty failed reads. Awake, at the app's back-off (10, 20, 40 s, then every minute), that is
    /// still about half an hour; however long a sleep, wherever it falls, most of it must be awake.
    #[test]
    fn a_failing_last_read_is_given_up_by_time_and_reads_so_a_sleep_is_not_counted() {
        assert!(!app_batch_give_up(8 * 3600, 1) && !app_batch_give_up(8 * 3600, 29) && !app_batch_give_up(1799, 500));
        assert!(app_batch_give_up(1800, 30));
        // (asleep after this many reads, for this long) -> awake seconds spent failing when given up
        let given_up = |after: u32, asleep: u64| {
            let (mut awake, mut slept, mut wait, mut reads) = (0u64, 0u64, 10u64, 0u32);
            loop {
                reads += 1;
                if app_batch_give_up(awake + slept, reads) { return awake; }
                if reads == after { slept = asleep; }
                awake += wait;
                wait = (wait * 2).min(60);
            }
        };
        assert_eq!(given_up(0, 0), 1810, "never asleep");
        for after in 1..33 { assert!(given_up(after, 3600) >= 27 * 60, "asleep after read {after}: {}", given_up(after, 3600)); }
    }

    /// C85: a list that ended unread says what its playlist is without, and how to get it.
    #[test]
    fn a_list_that_ended_unread_says_what_its_playlist_lacks() {
        assert_eq!(app_batch_unread(false), "Couldn't read an import's result, so its missing songs weren't added to the playlist. Import that playlist again.");
        assert_eq!(app_batch_unread(true), "Couldn't read an import's result, so some of its songs may still be missing from the playlist. Import that playlist again.");
        // C88: named, where the list has playlists.
        assert_eq!(app_batch_unread_of([], false), app_batch_unread(false));
        assert_eq!(app_batch_unread_of(["", " \t"], true), app_batch_unread(true), "a blank name is none");
        assert!(app_batch_unread_of([" ", "Porch"], false).contains("importing “Porch”, so its"));
        assert_eq!(app_batch_unread_of(["Night Drive", "Night Drive"], false), "Couldn't read the result of importing “Night Drive”, so its missing songs weren't added. Import that playlist again.");
        assert_eq!(app_batch_unread_of(["Night Drive", "Porch", "Night Drive"], true), "Couldn't read the result of importing “Night Drive” and 1 more, so some of their songs may still be missing. Import those playlists again.");
        for (name, shown) in [("é".repeat(40), "é".repeat(40)), ("é".repeat(41), "é".repeat(39) + "…"), ("é".repeat(38) + " more", "é".repeat(38) + "…")] {
            assert!(app_batch_unread_of([name.as_str()], true).contains(&format!("“{shown}”, so some of its songs")), "{name}");
        }
    }

    /// C83: a late reply is kept in a value 0.41.26 reads (Accepted), the note saying it was
    /// missed; it still reads as missed and is never sent again. Every other value is kept as is.
    #[test]
    fn a_late_reply_is_kept_as_0_41_26_reads_and_still_reads_missed() {
        use AppBatchResolution::*;
        let (kept, note) = app_batch_kept(Late, AppBatchNote::default());
        assert!(matches!(kept, Accepted));
        assert_eq!(note, AppBatchNote { cut_off: 0, missed: true, ..AppBatchNote::default() });
        assert_eq!(serde_json::to_string(&kept).unwrap(), r#""Accepted""#);
        assert_eq!(app_batch_not_found(&BatchLineProgress::NotFound, Some(&kept), note), Some(AppBatchNotFound::Missed));
        assert!(matches!(app_batch_next(Some(&kept), note).0, AppBatchStep::Wait), "never sent again");
        let mbid = MusicBrainzId::new("5e1f0000-0000-4000-8000-000000000105").unwrap();
        let once = AppBatchNote { cut_off: 1, missed: false, ..AppBatchNote::default() };
        assert_eq!(app_batch_kept(Started, once).1, once);
        assert!(matches!(app_batch_kept(Ready { release: Some(mbid.clone()), sends: 1 }, once).0, Ready { release: Some(r), sends: 1 } if r == mbid));
        assert!(matches!(app_batch_kept(Accepted, once), (Accepted, n) if n == once));
    }

    #[test]
    fn queue_projection_covers_every_state_duplicates_prior_failures_and_empty() {
        let job = |n| JobId(NonZeroU64::new(n).unwrap());
        let alb1 = MusicBrainzId::new("5e1f0000-0000-4000-8000-000000000001").unwrap();
        let alb2 = MusicBrainzId::new("5e1f0000-0000-4000-8000-000000000002").unwrap();
        let art1 = MusicBrainzId::new("5e1f0000-0000-4000-8000-000000000010").unwrap();
        let empty = project_queue(&[]);
        assert!(empty.in_progress.is_empty() && empty.failed.is_empty());
        assert_eq!(empty.sidebar, "Requests");

        let item = |n, kind, release, artist_id, title: &str, artist: &str, state| QueuedItem {
            job: job(n), kind, release, artist_id, title: title.into(), artist: artist.into(), cover: String::new(), state,
        };
        let items = vec![
            item(1, QueuedKind::Batch, None, None, "", "", QueueState::WaitingForYou { pending: 2, total: 20, can_resolve: true }),
            item(2, QueuedKind::Batch, None, None, "", "", QueueState::WaitingForYou { pending: 1, total: 5, can_resolve: false }),
            item(3, QueuedKind::Batch, None, None, "", "", QueueState::BatchWorking { added: 7, total: 20 }),
            item(4, QueuedKind::Album, Some(alb1.clone()), None, "Glass Orchard", "Quillon Vane", QueueState::Working),
            item(5, QueuedKind::Album, Some(alb1.clone()), None, "Glass Orchard", "Quillon Vane", QueueState::Queued),
            item(6, QueuedKind::Batch, None, None, "", "", QueueState::BatchQueued { total: 14 }),
            item(7, QueuedKind::Artist, None, Some(art1.clone()), "", "Paper Tides", QueueState::Queued),
            item(8, QueuedKind::Album, Some(alb2.clone()), None, "Cinder Pier", "Quillon Vane", QueueState::Failed { reason: Refusal::NotAmongReleases }),
            item(9, QueuedKind::Batch, None, None, "", "", QueueState::Failed { reason: Refusal::NotDealtWith }),
        ];
        let proj = project_queue(&items);
        assert_eq!(proj.sidebar, "Requests (7)");
        assert_eq!(proj.in_progress.len(), 7, "duplicate rows for alb1 stay unfolded (C2)");
        assert_eq!(proj.in_progress[0], QueueRow { job: job(1), title: "List of albums".into(), detail: "Looking up releases · 2 left".into() });
        assert_eq!(proj.in_progress[1], QueueRow { job: job(2), title: "List of albums".into(), detail: "The device that sent this list looks up albums while Nexus Music is open there.".into() });
        assert_eq!(proj.in_progress[2], QueueRow { job: job(3), title: "List of albums".into(), detail: "7 of 20 added".into() });
        assert_eq!(proj.in_progress[3], QueueRow { job: job(4), title: "Glass Orchard".into(), detail: "Quillon Vane · Adding now".into() });
        assert_eq!(proj.in_progress[4], QueueRow { job: job(5), title: "Glass Orchard".into(), detail: "Quillon Vane · Queued".into() });
        assert_eq!(proj.in_progress[5], QueueRow { job: job(6), title: "List of albums".into(), detail: "Queued · 14 to add".into() });
        assert_eq!(proj.in_progress[6], QueueRow { job: job(7), title: "Paper Tides".into(), detail: "Queued".into() });
        assert_eq!(proj.failed.len(), 2);
        assert_eq!(proj.failed[0].detail, format!("Quillon Vane · {}", Refusal::NotAmongReleases.app_sentence()));
        assert_eq!(proj.failed[1].title, "List of albums");
        assert_eq!(proj.failed[1].detail, Refusal::NotDealtWith.app_sentence());
        // Sidebar stays "Requests" when only failed rows exist.
        assert_eq!(project_queue(&items[7..]).sidebar, "Requests");

        // Extended table (F2/F3): untitled Cancel rows, LidarrUnavailable & LidarrCouldNotRestore
        // terminal refusals, Queued vs Failed in both orders, prior failure interleaved among live
        // rows, empty artist, and multi-release kinds.
        let alb3 = MusicBrainzId::new("5e1f0000-0000-4000-8000-000000000003").unwrap();
        let alb4 = MusicBrainzId::new("5e1f0000-0000-4000-8000-000000000004").unwrap();
        let alb5 = MusicBrainzId::new("5e1f0000-0000-4000-8000-000000000005").unwrap();
        let ext = project_queue(&[
            item(10, QueuedKind::Cancel, Some(alb3.clone()), None, "", "", QueueState::Working),
            item(11, QueuedKind::Cancel, Some(alb3.clone()), None, "", "", QueueState::Queued),
            // Prior failure interleaved among live rows, plus Queued vs Failed in both orders.
            item(12, QueuedKind::Album, Some(alb4.clone()), None, "Salt Harbor", "", QueueState::Failed { reason: Refusal::LidarrRefused }),
            item(13, QueuedKind::Album, Some(alb4.clone()), None, "Salt Harbor", "", QueueState::Queued),
            item(14, QueuedKind::Album, Some(alb5.clone()), None, "Drift Lantern", "", QueueState::Queued),
            item(15, QueuedKind::Album, Some(alb5.clone()), None, "Drift Lantern", "", QueueState::Failed { reason: Refusal::LidarrUnavailable }),
            item(16, QueuedKind::Cancel, Some(alb3.clone()), None, "", "", QueueState::Failed { reason: Refusal::AskedByOthers }),
            item(17, QueuedKind::Releases, Some(alb1.clone()), None, "", "", QueueState::Queued),
            item(18, QueuedKind::Releases, Some(alb1.clone()), None, "Harbor Mist", "Harbor Bells", QueueState::Working),
            item(19, QueuedKind::Album, Some(alb2.clone()), None, "Linen Coast", "Quillon Vane", QueueState::Failed { reason: Refusal::LidarrCouldNotRestore }),
            item(20, QueuedKind::Album, Some(alb3.clone()), None, "Iron Kite", "Alder Shore", QueueState::Failed { reason: Refusal::LidarrUnavailable }),
            item(21, QueuedKind::Cancel, Some(alb3.clone()), None, "", "", QueueState::Failed { reason: Refusal::LidarrUnavailable }),
        ]);
        assert_eq!(ext.sidebar, "Requests (6)");
        assert_eq!(ext.in_progress[0], QueueRow { job: job(10), title: "Taking an album off the list".into(), detail: "Working on it now".into() });
        assert_eq!(ext.in_progress[1], QueueRow { job: job(11), title: "Taking an album off the list".into(), detail: "Queued".into() });
        assert_eq!(ext.in_progress[2], QueueRow { job: job(13), title: "Salt Harbor".into(), detail: "Queued".into() });
        assert_eq!(ext.in_progress[3], QueueRow { job: job(14), title: "Drift Lantern".into(), detail: "Queued".into() });
        assert_eq!(ext.in_progress[4], QueueRow { job: job(17), title: "Request".into(), detail: "Queued".into() });
        assert_eq!(ext.in_progress[5], QueueRow { job: job(18), title: "Harbor Mist".into(), detail: "Harbor Bells · Adding now".into() });
        assert_eq!(ext.failed.len(), 6);
        assert_eq!(ext.failed[0], QueueRow { job: job(12), title: "Salt Harbor".into(), detail: Refusal::LidarrRefused.app_sentence().into_owned() });
        assert_eq!(ext.failed[1], QueueRow { job: job(15), title: "Drift Lantern".into(), detail: "Requests couldn't be reached in time. Request it again.".into() });
        assert_eq!(ext.failed[2], QueueRow { job: job(16), title: "Taking an album off the list".into(), detail: format!("Couldn't be taken off the list · {}", Refusal::AskedByOthers.app_sentence()) });
        assert_eq!(ext.failed[3], QueueRow { job: job(19), title: "Linen Coast".into(), detail: format!("Quillon Vane · {}", Refusal::LidarrCouldNotRestore.app_sentence()) });
        assert_eq!(ext.failed[4], QueueRow { job: job(20), title: "Iron Kite".into(), detail: "Alder Shore · Requests couldn't be reached in time. Request it again.".into() });
        assert_eq!(ext.failed[5], QueueRow { job: job(21), title: "Taking an album off the list".into(), detail: "Couldn't be taken off the list · Requests couldn't be reached in time. Request it again.".into() });
        // app_sentence itself stays unchanged for live outages elsewhere (F2).
        assert_eq!(Refusal::LidarrUnavailable.app_sentence(), APP_UNAVAILABLE);
    }

    #[test]
    fn c79_the_list_in_this_devices_own_block_is_not_also_a_row_but_still_counts() {
        let job = |n| JobId(NonZeroU64::new(n).unwrap());
        let alb = MusicBrainzId::new("5e1f0000-0000-4000-8000-000000000001").unwrap();
        let item = |n, kind, release, title: &str, state| QueuedItem {
            job: job(n), kind, release, artist_id: None, title: title.into(), artist: if title.is_empty() { String::new() } else { "Quillon Vane".into() }, cover: String::new(), state,
        };
        let items = vec![
            item(1, QueuedKind::Batch, None, "", QueueState::BatchWorking { added: 3, total: 6 }),
            item(2, QueuedKind::Batch, None, "", QueueState::BatchQueued { total: 4 }),
            item(3, QueuedKind::Album, Some(alb), "Glass Orchard", QueueState::Queued),
            item(4, QueuedKind::Batch, None, "", QueueState::WaitingForYou { pending: 2, total: 5, can_resolve: false }),
            item(5, QueuedKind::Batch, None, "", QueueState::Failed { reason: Refusal::NotDealtWith }),
        ];
        let jobs = |p: &QueueProjection| p.in_progress.iter().map(|r| r.job.0.get()).collect::<Vec<_>>();
        // Nothing shown in this device's own block: every row, as project_queue gives.
        let none = project_queue_shown(&items, None);
        assert_eq!(none, project_queue(&items));
        assert_eq!(jobs(&none), [1, 2, 3, 4]);
        // The working list in the block: left out of the rows, still counted.
        let shown = project_queue_shown(&items, Some(job(1)));
        assert_eq!(jobs(&shown), [2, 3, 4], "this device's other list, the single and the other device's list stay");
        assert_eq!(shown.in_progress[0].detail, "Queued · 4 to add");
        assert_eq!(shown.sidebar, "Requests (4)", "the sidebar still counts the list in the block");
        assert_eq!(shown.failed, none.failed, "Didn't go through is never trimmed");
        // The block moved on to the second list: the first is a row again.
        assert_eq!(jobs(&project_queue_shown(&items, Some(job(2)))), [1, 3, 4]);
        // A shown job that failed, or that the queue no longer lists, hides nothing.
        assert_eq!(project_queue_shown(&items, Some(job(5))), none);
        assert_eq!(project_queue_shown(&items, Some(job(99))), none);
        // Only the one list in the block is left out, even when it is the only row.
        let only = project_queue_shown(&items[..1], Some(job(1)));
        assert!(only.in_progress.is_empty());
        assert_eq!(only.sidebar, "Requests (1)");
    }
}
