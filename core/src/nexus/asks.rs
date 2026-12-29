//! Asking for music that is not in the library: what an app asks of the Nexus server and what
//! it answers (`POST /nexus/api/asks`). The server asks Aurral, signed in as the person, and
//! writes every request down first; an app never talks to Aurral about it.
//!
//! MusicBrainz ids name everything, so nothing here expires and nothing has to be looked up
//! again: a song is asked for by its title and artist and whatever else is known of it, an
//! album by its release group.
//!
//! What a request's state is, whether it may be taken back or tried again, and what has
//! arrived since the last look are decided here, for the server and both apps.

use super::account::{self, Receipt, RequestHead, RequestId};
use super::events::{clean_display_text, clean_text};
use super::wire::{self, BadMessage, Fields};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use std::num::NonZeroU64;

pub mod access;
mod found;
mod held;
mod kept;
mod known;
mod many;
mod page;
mod pasted;
mod said;
mod sample;
mod state;
mod suggested;
mod trouble;
mod words;
pub use crate::link::words::Here;
pub use found::{COULD_NOT_LOOK, Found, Own, Under, UnderAlbum, UnderSong, all_albums, not_shown, under, look_again_ms};
pub use held::{Deciders, Doubt, HELD_MAX, Held, HeldId, This, WHO_DECIDES};
pub use kept::{Due, Fill, Kept, wants};
pub use known::{ALBUM_WAIT_LOOKS, ALBUM_WAIT_MS, ARRIVED_SHOWN_MS, Go, Known, LOOK_ELSEWHERE_MS, LOOK_MS, Left, Look, Mark, Parts, Pressed, STALE_MARKS_MS};
pub use many::Went;
pub use page::{ARRIVED_LISTED, Page, Part, Section, Shown, UPDATING_LIBRARY, entry};
pub use said::{Button, NOTE_MS, NOTHING_LEFT, Note, OFFLINE, Question, nothing_left};
pub use sample::{ClipAddress, SOUND_HEADER, SOUND_PATH, SampleDo, SampleMark, Sampled, Sampler, Setting, Sound, TICKET_MS, Ticket};
pub use suggested::{
    BECAUSE_MAX, Beside, POPULAR_SHOWN, STORY_CHARS, SUGGESTED_SHOWN, SUGGESTED_TITLE, Story, Suggested, Suggestion, artist_answer,
};
pub use trouble::{Trouble, outcome};
pub use pasted::{Listed, lines, link};
pub use state::{AlbumJobs, Arrivals, State, Why, album_state, song_state};

pub const PATH: &str = "/nexus/api/asks";
/// In `hello`, where the server can be asked.
pub const CAPABILITY: &str = "asks";
/// In `hello` too, where it answers [`Call::Suggest`] and [`Call::Clip`]: neither is sent to a
/// server that does not say so. (What a row, an artist and a held file have more is seen from
/// the answers.)
pub const MORE_CAPABILITY: &str = "asks_more";
pub const CALL_MAX_BYTES: usize = wire::BODY_MAX_BYTES;

pub const WORDS_CHARS: usize = 200;
/// Songs, albums and artists in one answer to `find`, of each.
pub const FOUND_MAX: usize = 30;
/// Releases of one artist, and songs of one album: the first of more ([`fitted`]).
pub const LISTED_MAX: usize = 500;
/// Songs or albums in one `ask_many`. [`in_calls`] also keeps to the bytes.
pub const MANY_MAX: usize = 500;
/// Rows in one answer to `mine`. [`fitted`] also keeps to the bytes.
pub const ROWS_MAX: usize = 100;
/// Requests on their way ([`State::open`]), of one person and of everybody.
pub const OPEN_PER_PERSON: usize = 500;
pub const OPEN_MAX: usize = 2_000;
/// Those of one person that did not come and are still looked for ([`State::missing`]): the
/// oldest goes first.
pub const MISSING_PER_PERSON: usize = 500;
/// How long one that is here, or was taken back, is kept.
pub const FINISHED_KEPT_MS: u64 = 30 * 24 * 60 * 60 * 1000;
pub const PICTURE_BYTES: usize = 1024;

// Room for the head, the receipt and the commas about a list.
const LIST_BYTES: usize = wire::BODY_MAX_BYTES - 8 * 1024;

/// A MusicBrainz id, in small letters.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Mbid(String);

impl Mbid {
    pub fn new(text: &str) -> Option<Self> {
        let fits = text.len() == 36
            && text.bytes().enumerate().all(|(at, byte)| if matches!(at, 8 | 13 | 18 | 23) { byte == b'-' } else { byte.is_ascii_hexdigit() });
        fits.then(|| Self(text.to_ascii_lowercase()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A title or a name, as it is shown: clean, not empty, and at most 200 characters.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Text(String);

impl Text {
    /// Cleans and cuts what somebody else wrote. None if nothing is left.
    pub fn new(text: &str) -> Option<Self> {
        Some(clean_text(text)).filter(|text| !text.is_empty()).map(Self)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// What to look for: as typed, at most [`WORDS_CHARS`].
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Words(String);

impl Words {
    pub fn new(text: &str) -> Option<Self> {
        let text = clean_display_text(text);
        (!text.is_empty() && text.chars().count() <= WORDS_CHARS).then_some(Self(text))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

// What somebody looks for is nobody else's to read in a log.
impl std::fmt::Debug for Words {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Words(..)")
    }
}

/// Where a picture is on the web. An app fetches it as any picture on the web, with nothing of
/// a sign-in; it is never an address on the music server.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Picture(String);

impl Picture {
    pub fn new(address: &str) -> Option<Self> {
        let fits = address.len() <= PICTURE_BYTES && address.starts_with("https://") && address.bytes().all(|byte| byte.is_ascii_graphic());
        let url = url::Url::parse(address).ok().filter(|url| fits && url.username().is_empty() && url.password().is_none())?;
        url.host().is_some().then(|| Self(address.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

macro_rules! text {
    ($($name:ident),*) => {$(
        impl TryFrom<String> for $name {
            type Error = &'static str;

            /// Only what [`Self::new`] would have written: nothing is put right in reading.
            fn try_from(text: String) -> Result<Self, Self::Error> {
                Self::new(&text).filter(|made| made.0 == text).ok_or("not in its form")
            }
        }

        impl From<$name> for String {
            fn from(text: $name) -> Self {
                text.0
            }
        }
    )*};
}
text!(Mbid, Text, Words, Picture);

/// A song, by what is known of it. Its title and artist are enough to ask for it: a list that
/// was typed or pasted needs no looking up first.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Song {
    pub title: Text,
    pub artist: Text,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recording_id: Option<Mbid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artist_id: Option<Mbid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub album: Option<Text>,
    /// The album's release group.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub album_id: Option<Mbid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub length_ms: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disc: Option<u16>,
}

impl Song {
    pub fn named(title: Text, artist: Text) -> Self {
        Self { title, artist, recording_id: None, artist_id: None, album: None, album_id: None, length_ms: None, track: None, disc: None }
    }

    /// The album it is on, to be asked for whole. None: too little is known of it.
    /// (Whether it can be asked for just now: [`Known::album_to_ask`].)
    pub fn whole_album(&self) -> Option<Album> {
        Some(Album { album_id: self.album_id.clone()?, artist_id: self.artist_id.clone()?, title: self.album.clone()?, artist: self.artist.clone() })
    }
}

/// An album, or a single or EP, by its release group. Aurral needs all four.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Album {
    pub album_id: Mbid,
    pub artist_id: Mbid,
    pub title: Text,
    pub artist: Text,
}

/// What is asked for.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum What {
    Song(Song),
    Album(Album),
}

impl What {
    pub fn title(&self) -> &str {
        match self {
            Self::Song(song) => song.title.as_str(),
            Self::Album(album) => album.title.as_str(),
        }
    }

    pub fn artist(&self) -> &str {
        match self {
            Self::Song(song) => song.artist.as_str(),
            Self::Album(album) => album.artist.as_str(),
        }
    }

    /// Whether `other` asks for the same thing: by MusicBrainz id where both have one, else by
    /// the names, as they are written but for case. (A song asked for on another album is the
    /// same song: Aurral would fetch it a second time.)
    pub fn same(&self, other: &What) -> bool {
        let names = |what: &What| (what.title().to_lowercase(), what.artist().to_lowercase());
        match (self, other) {
            (Self::Album(a), Self::Album(b)) => a.album_id == b.album_id,
            (Self::Song(a), Self::Song(b)) => match (&a.recording_id, &b.recording_id) {
                (Some(a), Some(b)) => a == b,
                _ => names(self) == names(other),
            },
            _ => false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kinds {
    Songs,
    Albums,
    Artists,
    All,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Which {
    /// Those not finished ([`State::open`]).
    Open,
    All,
}

/// A request's number, given by the server: a later one is higher.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RowId(pub NonZeroU64);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "ask", rename_all = "snake_case")]
pub enum Call {
    Status,
    Find { words: Words, kinds: Kinds },
    /// An artist, and what they have released.
    Artist { artist_id: Mbid },
    /// An album and its songs.
    Album { album_id: Mbid },
    /// `request_id` belongs to the press: the same one again is the same request.
    Ask { #[serde(with = "request_id")] request_id: RequestId, what: What },
    AskMany { #[serde(with = "request_id")] request_id: RequestId, what: Vec<What> },
    /// The person's requests, newest first: those before the row `before`, or the newest.
    Mine { before: Option<RowId>, which: Which },
    TakeBack { row: RowId },
    Again { row: RowId },
    /// Artists the person might like.
    Suggest,
    /// 30 seconds of a song that is not in the library.
    Clip { song: Song },
    /// A held file, to hear it.
    Listen { this: This },
    /// It is the right one: into the library with it.
    Keep { this: This },
    /// It is not: it is thrown away and looked for again.
    Another { this: This },
}

impl Call {
    /// Whether it changes nothing, and so may be sent again when no answer came.
    pub fn read_only(&self) -> bool {
        matches!(self, Self::Status | Self::Find { .. } | Self::Artist { .. } | Self::Album { .. } | Self::Mine { .. }
            | Self::Suggest | Self::Clip { .. } | Self::Listen { .. })
    }
}

mod request_id {
    use super::RequestId;
    use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error};

    pub fn serialize<S: Serializer>(id: &RequestId, serializer: S) -> Result<S::Ok, S::Error> {
        id.get().serialize(serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(input: D) -> Result<RequestId, D::Error> {
        RequestId::new(u64::deserialize(input)?).ok_or_else(|| D::Error::custom("no request id"))
    }
}

/// The sign-in stays in the transport's header.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Message {
    pub head: RequestHead,
    pub call: Call,
}

impl wire::Value for Message {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let fields = Fields::read(raw)?;
        Ok(Self { head: fields.get("head")?, call: wire::plain_json(fields.0.get("call").ok_or(BadMessage::Form)?.get())? })
    }

    fn check(&self) -> Result<(), BadMessage> {
        match &self.call {
            Call::AskMany { what, .. } if what.is_empty() => Err(BadMessage::Form),
            Call::AskMany { what, .. } if what.len() > MANY_MAX => Err(BadMessage::TooLarge),
            _ => Ok(()),
        }
    }
}

impl wire::Message for Message {
    const MAX_BYTES: usize = CALL_MAX_BYTES;
}

/// A long list of things to ask for, in as few `ask_many` calls as hold it. Each call gets a
/// request id of its own.
pub fn in_calls(what: Vec<What>) -> Vec<Vec<What>> {
    in_lists(what, MANY_MAX, LIST_BYTES)
}

/// As many of `items`, from the first and at most `most`, as one answer holds: the rows of a
/// `mine` ([`ROWS_MAX`]), the songs of an album or the releases of an artist ([`LISTED_MAX`]).
pub fn fitted<T: Serialize>(items: Vec<T>, most: usize) -> Vec<T> {
    in_lists(items, most, LIST_BYTES).into_iter().next().unwrap_or_default()
}

fn in_lists<T: Serialize>(items: Vec<T>, most: usize, room: usize) -> Vec<Vec<T>> {
    let (mut lists, mut bytes) = (Vec::<Vec<T>>::new(), 0);
    for item in items {
        let size = serde_json::to_string(&item).map_or(0, |text| text.len()) + 1;
        match lists.last_mut() {
            Some(list) if list.len() < most && bytes + size <= room => {
                bytes += size;
                list.push(item);
            }
            _ => {
                bytes = size;
                lists.push(vec![item]);
            }
        }
    }
    lists
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FoundSong {
    pub song: Song,
    /// It is in the library already.
    pub have: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub year: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub picture: Option<Picture>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FoundAlbum {
    pub album: Album,
    /// A single or an EP.
    pub single: bool,
    /// All of it is in the library already.
    pub have: bool,
    /// Where the library holds a part of it: the songs that are here, and all of them. The
    /// rest can be asked for. `here` alone: nobody knows how many songs it has, and it may be
    /// all here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub here: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub of: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub year: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub picture: Option<Picture>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FoundArtist {
    pub artist_id: Mbid,
    pub name: Text,
    /// A few words to tell two of one name apart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub about: Option<Text>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub picture: Option<Picture>,
}

/// A request somebody made.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Row {
    pub row: RowId,
    pub what: What,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub picture: Option<Picture>,
    pub asked_ms: u64,
    /// When it came: there if it is [`State::Here`], and only then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arrived_ms: Option<u64>,
    pub state: State,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "state::why")]
    pub why: Option<Why>,
    /// The songs of an album that are in the library, and all of them. A song: 0 or 1 of 1.
    pub here: u32,
    pub of: u32,
    /// How far the download is, where Aurral says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub percent: Option<u8>,
    /// The files of it that wait for somebody to say whether they are the right ones.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub held: Vec<Held>,
    /// Whether this person may say so. All three from [`Row::with_buttons`].
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub may_decide: bool,
    pub may_take_back: bool,
    pub may_try_again: bool,
}

/// Closed codes: no words of Aurral's, no address and no error text goes on the wire.
/// What is wrong with the sign-in or the message itself is an [`account::Refusal`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Refusal {
    /// This person may not ask for music.
    SwitchedOff,
    /// Too much at once, or [`OPEN_MAX`] are open.
    Busy,
    /// No music admin sign-in is set, so the server cannot ask Aurral.
    NotSetUp,
    /// Aurral did not answer.
    Unreachable,
    /// No such request of this person's.
    NoSuchRow,
    /// It has finished, or cannot be tried again as it is: read it again.
    NotNow,
    TooLarge,
    /// [`OPEN_PER_PERSON`] of this person's are on their way.
    TooManyOpen,
    /// Not a link to a song, an album or an artist on a service Aurral knows.
    LinkNotKnown,
    /// The service has nothing there.
    LinkNotFound,
    /// The service did not answer, or not in time.
    LinkNotReached,
    /// Neither Deezer nor Apple has 30 seconds of it.
    NoClip,
    #[serde(other)]
    NotDealtWith,
}

impl Refusal {
    pub fn sentence(self) -> &'static str {
        match self {
            Self::SwitchedOff => "Requests are switched off for you.",
            Self::Busy => "Requests are busy. Try again in a moment.",
            Self::NotSetUp => "Requests aren't set up on the server yet.",
            Self::Unreachable => "The server couldn't reach the service that gets music. Try again in a moment.",
            Self::NoSuchRow => "The server no longer has that request.",
            Self::NotNow => "That can't be done now: the request has moved on.",
            Self::TooLarge => "There's too much to show. Try a narrower search.",
            Self::TooManyOpen => "You have 500 requests on their way. Wait for some to arrive.",
            Self::LinkNotKnown => "That link can't be opened here. Paste a link to a song, an album or an artist.",
            Self::LinkNotFound => "Nothing was found for that link.",
            Self::LinkNotReached => "Couldn't look up that link just now. Try again in a moment.",
            Self::NoClip => "There's no preview of this song.",
            Self::NotDealtWith => "The server couldn't deal with the request.",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "answer", rename_all = "snake_case")]
pub enum Answer {
    Status {
        /// Whether this person may ask for music.
        on: bool,
        /// Whether Aurral answers the server.
        reachable: bool,
    },
    Found {
        /// False: Aurral could not look. What is here is then what it had to hand, and an
        /// empty list does not say that there is nothing.
        looked: bool,
        songs: Vec<FoundSong>,
        albums: Vec<FoundAlbum>,
        artists: Vec<FoundArtist>,
    },
    Artist {
        artist: FoundArtist,
        albums: Vec<FoundAlbum>,
        #[serde(flatten)]
        beside: Beside,
    },
    Album { album: FoundAlbum, songs: Vec<FoundSong> },
    Row { row: Row },
    /// Of `ask_many`: those written down. The rest were over the most that may be open.
    Taken { count: u32 },
    /// `more`: ask again with the last row's number.
    Mine { rows: Vec<Row>, more: bool },
    /// Of `suggest`. None: it has not worked any out.
    Suggested { artists: Vec<Suggestion> },
    /// Of `clip` and `listen`.
    Sound { sound: Sound },
    Refused { reason: Refusal },
}

impl wire::Value for Answer {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        wire::plain_json(raw.get())
    }

    fn check(&self) -> Result<(), BadMessage> {
        let fits = match self {
            Self::Found { songs, albums, artists, .. } => [songs.len(), albums.len(), artists.len()].iter().all(|len| *len <= FOUND_MAX),
            Self::Artist { albums, beside, .. } => albums.len() <= LISTED_MAX && beside.fits(),
            Self::Album { songs, .. } => songs.len() <= LISTED_MAX,
            Self::Mine { rows, .. } => rows.len() <= ROWS_MAX && rows.iter().all(|row| row.held.len() <= HELD_MAX),
            Self::Row { row } => row.held.len() <= HELD_MAX,
            Self::Suggested { artists } => artists.len() <= FOUND_MAX && artists.iter().all(|one| one.because.len() <= BECAUSE_MAX),
            _ => true,
        };
        if !fits {
            return Err(BadMessage::TooLarge);
        }
        match self {
            Self::Mine { rows, more } if (*more && rows.is_empty()) || !rows.windows(2).all(|two| two[0].row > two[1].row) => Err(BadMessage::Form),
            _ => Ok(()),
        }
    }
}

pub type Reply = account::Reply<Answer>;

impl account::ReplyResult for Answer {
    const MAX_DONE_BYTES: usize = wire::BODY_MAX_BYTES;

    fn agrees(&self, _: &Receipt) -> bool {
        wire::Value::check(self).is_ok()
    }
}

pub fn read_call(body: &[u8]) -> Result<Message, BadMessage> {
    wire::read(body)
}

pub fn write_call(message: &Message) -> Result<wire::WireBody, BadMessage> {
    wire::encode(message)
}

pub fn read_reply(status: u16, body: &[u8]) -> Result<Reply, BadMessage> {
    account::read_reply(status, body)
}

pub fn write_reply(reply: &Reply) -> Result<wire::WireBody, BadMessage> {
    wire::encode(reply)
}

#[cfg(test)]
mod tests;
