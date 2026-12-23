//! Comparing the people on one server over one named period: who may be compared, which of
//! their plays count, the seven cards, the answer each of them gets, and every word of it.
//!
//! Pure: no clock, no files, no threads. Nothing here depends on the order in which people
//! or plays are handed in. Shown names, titles and artists were typed by people, so they are
//! never in a `Debug` text, a panic or an error.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::Serialize;
use serde_json::value::RawValue;

use super::lookback::{
    self, HEARD_THRESHOLD_MS, LocalDate, OFFSET_MIN_BOUND, Query, most_common_offset, norm_name,
    read_text_field,
};
use super::plays::Play;
use super::recap::Recording;
use super::{TEXT_CHARS, december, text_ok};
use crate::nexus::account::{
    self, AccountId, Name, Reply, ReplyResult, RequestHead, SMALL_REQUEST_MAX_BYTES,
};
use crate::nexus::wire::{self, BadMessage, Fields, Value, WireBody};

/// The most an answer may take, with everything around it.
pub const REPLY_BYTES: usize = 32 * 1024;
/// Somebody with fewer counted plays than this is not compared.
pub const PLAYS_NEEDED: u64 = 50;
/// The top listener of an artist has at least this many plays of them.
const TOP_LISTENER_PLAYS: u64 = 5;
/// How many of a person's own page's artists card 4 looks at.
const TOP_ARTISTS: usize = 5;
/// How many of the songs only the viewer played are named.
pub const ONLY_YOU_NAMED: usize = 5;
/// One whole play on card 7. A play is split equally among the artists it credits, 32 at
/// most, and this is the least number that all of 1 to 32 divide. So every share is whole.
const WHOLE_PLAY: u128 = 144_403_552_893_600;

macro_rules! says_only_its_name {
    ($($kind:ident $(<$life:lifetime>)?),* $(,)?) => {$(
        impl fmt::Debug for $kind $(<$life>)? {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(concat!(stringify!($kind), "(..)"))
            }
        }
    )*};
}

says_only_its_name!(
    Person<'_>, Counted, Answer, Cards, TopListener, SharedArtist, ServerSong, OnlyYou, OwnSong,
    Closest,
);

// ---- What is asked ----------------------------------------------------------------------------

/// The periods people can be compared over. They have names, not dates: with dates a caller
/// could compare day by day, and learn when somebody listens.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Period {
    /// 1 to 31 December 2026, each play by its own local date.
    #[serde(rename = "december_2026")]
    December2026,
}

impl Value for Period {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        wire::read_text(raw, |name| (name == "december_2026").then_some(Self::December2026))
    }
}

impl Period {
    /// What the person's own page asks for, with this offset for plays that have none.
    fn query(self, offset_min: i16) -> Query {
        match self {
            Self::December2026 => december::query(offset_min),
        }
    }

    /// Whether a play started inside the period: by its own local time or, where it has
    /// none, at `offset_min`.
    fn holds(self, play: &Play, offset_min: i16) -> bool {
        let query = self.query(offset_min);
        play.local_with_fallback(offset_min).and_then(|local| LocalDate::new(local.date)).is_some_and(|date| {
            query.from_date.is_none_or(|from| from <= date)
                && query.through_date.is_none_or(|through| date <= through)
        })
    }
}

/// Whether the period is over everywhere, whatever a device's offset. Until it is, the server
/// reads nobody's plays and answers [`Answer::None`].
pub fn may_be_answered(period: Period, now_ms: u64) -> bool {
    let _ = (period, now_ms);
    false
}

wire::object! {
    Request { head: RequestHead, period: Period }
}

impl wire::Message for Request {
    const MAX_BYTES: usize = SMALL_REQUEST_MAX_BYTES;
}

/// Encode a request for the authenticated app session.
pub fn write_request(head: RequestHead, period: Period) -> Result<WireBody, BadMessage> {
    account::encode(&Request { head, period })
}

/// Decode a stamped answer from the server.
pub fn read_reply(status: u16, body: &[u8]) -> Result<Reply<Answer>, BadMessage> {
    account::read_reply(status, body)
}

// ---- Who is compared --------------------------------------------------------------------------

/// What an account says about being compared, before anybody's plays are read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Standing {
    /// The account is switched on.
    pub switched_on: bool,
    pub held: bool,
    pub recording: Recording,
    /// "Include me in comparisons" is on.
    pub in_comparisons: bool,
}

/// The one rule for who may be compared. Ask it before reading the person's plays: nothing of
/// somebody who left is ever read. Whether they have enough plays comes after, in [`compared`].
pub fn may_be_compared(standing: Standing) -> bool {
    let _ = standing;
    false
}

/// Somebody who may be compared, with their plays.
#[derive(Clone, Copy)]
pub struct Person<'a> {
    account: AccountId,
    shown: &'a Name,
    usual_offset_min: Option<i16>,
    plays: &'a [Play],
}

impl<'a> Person<'a> {
    /// `None` for somebody who may not be compared, so that nobody can be handed in by mistake.
    ///
    /// `usual_offset_min` is the offset their own page uses for plays without one, found over
    /// their whole history; `None` when no play of theirs has ever recorded one. Never put the
    /// asking device's offset there: the answer must not depend on who asks.
    pub fn new(
        standing: Standing,
        account: AccountId,
        shown: &'a Name,
        usual_offset_min: Option<i16>,
        plays: &'a [Play],
    ) -> Option<Self> {
        let usual_offset_min =
            usual_offset_min.filter(|offset| (-OFFSET_MIN_BOUND..=OFFSET_MIN_BOUND).contains(offset));
        may_be_compared(standing).then_some(Self { account, shown, usual_offset_min, plays })
    }
}

// ---- One person's plays, brought down to counts -------------------------------------------------

/// One artist, whoever played them: by id or, for older plays whose name belongs to no one id,
/// by the name without capitals and outer spaces.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
enum ArtistKey {
    Id(String),
    Name(String),
}

// ---- Everybody together -----------------------------------------------------------------------

/// Everybody who is compared, brought down to counts. One of these answers all of them.
pub struct Counted {
    /// Older accounts first.
    people: Vec<Compared>,
    artists: Vec<Artist>,
    server_song: Option<ServerSong>,
}

struct Compared {
    account: AccountId,
    shown: Name,
    plays: u64,
    heard_ms: u64,
    top: Vec<TopArtist>,
    only_you: Option<OnlyYou>,
}

/// One of the first artists of a person's own page.
struct TopArtist {
    place: usize,
    key: ArtistKey,
    name: String,
}

struct Artist {
    id: Option<String>,
    /// The spelling on the most compared plays.
    shown: String,
    /// By place in [`Counted::people`]: whole plays, and shares of plays.
    by: BTreeMap<usize, (u64, u128)>,
}

/// Works out who is compared and everything the answers need. The plays are not needed after.
/// Hand in each person once.
pub fn compared(people: &[Person<'_>], period: Period) -> Counted {
    let _ = (people, period);
    Counted { people: Vec::new(), artists: Vec::new(), server_song: None }
}

impl Counted {
    pub fn answer(&self, viewer: AccountId) -> Answer {
        let _ = viewer;
        Answer::None
    }
}

// ---- The answer -------------------------------------------------------------------------------

/// What one person is told. Facts, not sentences: the words are made on the device.
#[derive(Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Answer {
    Ready(Box<Cards>),
    /// Nothing to show, and no reason given.
    None,
}

/// The seven cards. One that is `None` is left out.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct Cards {
    pub people: u64,
    pub share_percent: u8,
    pub top_listener: Option<TopListener>,
    pub shared_artist: Option<SharedArtist>,
    pub server_song: Option<ServerSong>,
    pub only_you: Option<OnlyYou>,
    pub closest: Option<Closest>,
}

#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct TopListener {
    pub artist: String,
    pub artist_id: Option<String>,
}

#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct SharedArtist {
    pub person: Name,
    pub artist: String,
    pub artist_id: Option<String>,
}

#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct ServerSong {
    pub song_id: String,
    pub title: String,
    pub artist: String,
}

#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct OnlyYou {
    /// How many there are.
    pub songs: u64,
    /// The ones played most, five at most.
    pub top: Vec<OwnSong>,
}

/// `plays` only puts the songs in order. It is not shown.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct OwnSong {
    pub song_id: String,
    pub title: String,
    pub artist: String,
    pub plays: u64,
}

#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct Closest {
    pub person: Name,
    pub percent: u8,
}

impl ReplyResult for Answer {
    const MAX_DONE_BYTES: usize = REPLY_BYTES;
}

impl wire::Message for Answer {
    const MAX_BYTES: usize = REPLY_BYTES;
}

/// An id as the library gave it. It is not shown, so only its form is checked.
fn read_id(raw: &RawValue) -> Result<String, BadMessage> {
    wire::read_text(raw, |id| (!id.is_empty() && text_ok(id)).then(|| id.to_owned()))
}

fn read_song_id(fields: &Fields<'_>) -> Result<String, BadMessage> {
    read_id(fields.0.get("song_id").ok_or(BadMessage::Form)?)
}

/// The field is always there, and null for an artist who has none.
fn read_artist_id(fields: &Fields<'_>) -> Result<Option<String>, BadMessage> {
    let raw = fields.0.get("artist_id").ok_or(BadMessage::Form)?;
    if raw.get() == "null" { Ok(None) } else { read_id(raw).map(Some) }
}

/// The artist a card is about: without a name there is no sentence.
fn read_artist(fields: &Fields<'_>) -> Result<String, BadMessage> {
    let artist = read_text_field(fields, "artist", TEXT_CHARS)?;
    if artist.trim().is_empty() { Err(BadMessage::Form) } else { Ok(artist) }
}

fn read_percent(fields: &Fields<'_>, key: &str) -> Result<u8, BadMessage> {
    u8::try_from(fields.get::<u64>(key)?).ok().filter(|percent| (1..=99).contains(percent)).ok_or(BadMessage::Form)
}

impl Value for Answer {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let fields = Fields::read(raw)?;
        let ready = wire::read_text(fields.0.get("state").ok_or(BadMessage::Form)?, |state| match state {
            "ready" => Some(true),
            "none" => Some(false),
            _ => None,
        })?;
        if !ready {
            return Ok(Self::None);
        }
        let cards = Cards {
            people: fields.get("people")?,
            share_percent: read_percent(&fields, "share_percent")?,
            top_listener: fields.get("top_listener")?,
            shared_artist: fields.get("shared_artist")?,
            server_song: fields.get("server_song")?,
            only_you: fields.get("only_you")?,
            closest: fields.get("closest")?,
        };
        if cards.people < 2 {
            return Err(BadMessage::Form);
        }
        Ok(Self::Ready(Box::new(cards)))
    }
}

impl Value for TopListener {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let fields = Fields::read(raw)?;
        Ok(Self { artist: read_artist(&fields)?, artist_id: read_artist_id(&fields)? })
    }
}

impl Value for SharedArtist {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let fields = Fields::read(raw)?;
        Ok(Self {
            person: fields.get("person")?,
            artist: read_artist(&fields)?,
            artist_id: read_artist_id(&fields)?,
        })
    }
}

impl Value for ServerSong {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let fields = Fields::read(raw)?;
        Ok(Self {
            song_id: read_song_id(&fields)?,
            title: read_text_field(&fields, "title", TEXT_CHARS)?,
            artist: read_text_field(&fields, "artist", TEXT_CHARS)?,
        })
    }
}

impl Value for OwnSong {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let fields = Fields::read(raw)?;
        let song = Self {
            song_id: read_song_id(&fields)?,
            title: read_text_field(&fields, "title", TEXT_CHARS)?,
            artist: read_text_field(&fields, "artist", TEXT_CHARS)?,
            plays: fields.get("plays")?,
        };
        if song.plays == 0 { Err(BadMessage::Form) } else { Ok(song) }
    }
}

impl Value for OnlyYou {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let fields = Fields::read(raw)?;
        let songs: u64 = fields.get("songs")?;
        let rows: Vec<&RawValue> = wire::plain_json(fields.0.get("top").ok_or(BadMessage::Form)?.get())?;
        // All of them, or the five played most.
        if songs == 0 || rows.len() as u64 != songs.min(ONLY_YOU_NAMED as u64) {
            return Err(BadMessage::Form);
        }
        let top = rows.into_iter().map(OwnSong::read).collect::<Result<Vec<_>, _>>()?;
        if top.windows(2).any(|songs| songs[0].plays < songs[1].plays) {
            return Err(BadMessage::Form);
        }
        Ok(Self { songs, top })
    }
}

impl Value for Closest {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let fields = Fields::read(raw)?;
        Ok(Self { person: fields.get("person")?, percent: read_percent(&fields, "percent")? })
    }
}

/// Every word of the comparisons. Both apps show these and none of their own.
pub mod words {
    use super::Cards;
    use crate::nexus::events::december::UNKNOWN_SONG;
    use crate::nexus::events::stats::grouped;
    use std::fmt;

    pub const HEADING: &str = "On this server";

    /// Directly under the cards, in this order.
    pub const UNDER_THE_CARDS: [&str; 4] = [
        "Everyone compared here can see the others' names on lines like these. To leave, switch off \"Include me in comparisons\" in Settings, About.",
        "Among the people compared here: recap recording on, and at least 50 songs heard in December.",
        "Match: how much of your listening went to the same artists. A song by two artists counts half for each.",
        "For the song of December, separate copies in the library count as different songs.",
    ];

    /// Under "Include me in comparisons", only while the server offers comparisons.
    pub const SWITCH_IS_ON: &str = "Other people here can see your name with an artist you share and how closely you match, and you count in the totals. Switch this off to leave; you then won't see comparisons either.";
    pub const SWITCH_IS_OFF: &str = "You aren't compared with anyone here, and you don't see comparisons. Switch this on to join.";

    /// Only for a call that failed: not for a refusal of the request, a 404 or a 405.
    pub const FAILED: &str = "Couldn't get the comparisons. Choose Refresh to try again.";

    /// One card: its sentence and, for the songs only the viewer played, those named below it.
    #[derive(Clone, PartialEq, Eq)]
    pub struct Line {
        pub text: String,
        pub songs: Vec<SongRow>,
    }

    /// As the December page writes a song: title, then artist, which may be empty.
    #[derive(Clone, PartialEq, Eq)]
    pub struct SongRow {
        pub title: String,
        pub artist: String,
    }

    impl fmt::Debug for Line {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("Line(..)")
        }
    }

    impl fmt::Debug for SongRow {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("SongRow(..)")
        }
    }

    fn title(title: &str) -> &str {
        if title.trim().is_empty() { UNKNOWN_SONG } else { title }
    }

    /// The cards that are there, in order.
    pub fn lines(cards: &Cards) -> Vec<Line> {
        let _ = cards;
        Vec::new()
}
}

#[cfg(test)]
mod tests;
