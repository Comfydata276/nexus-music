//! "Recommended", the ten songs under a playlist of a person's own
//! (`POST /nexus/api/recommended`). The server asks the music server for them once and keeps
//! them, so that they stay from one opening to the next and are the same on every device.
//!
//! The apps have the call here, and [`shown`]: which rows a page has, given an answer or none.
//! The server has the rules ([`set`]) and the reading of the music server's answers ([`heard`]);
//! its own are the file, the calls and the clock.
//!
//! **Only an opening may bring a new set** ([`Request::opening`]). Everything else an app asks
//! while the page stays open fills the places of rows that went, and moves nothing.

use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

use super::account::RequestHead;
use super::wire::{self, BadMessage, Fields};
use crate::{ids, playlists};

pub mod heard;
pub mod set;

pub const PATH: &str = "/nexus/api/recommended";
/// In `hello`, where the server keeps them.
pub const CAPABILITY: &str = "recommended";
pub const REQUEST_BYTES: usize = 4096;
pub const ANSWER_BYTES: usize = 16 * 1024;
/// How many songs are shown.
pub const SHOWN: usize = 10;
const _: () = assert!(SHOWN * ids::LONGEST_LISTED + 64 <= ANSWER_BYTES && ids::LONGEST + 512 <= REQUEST_BYTES);

#[derive(Serialize)]
pub struct Request {
    pub head: RequestHead,
    pub playlist: String,
    /// The person has just opened the page: said **once** for each time they do. `false` for
    /// whatever is asked while it stays open (a song was added, the list was read again).
    pub opening: bool,
}

impl Request {
    /// None: there is nothing to ask for this one. It is a playlist the music server fills by
    /// itself, to which nothing can be added, or its id cannot be sent.
    pub fn new(head: RequestHead, playlist: &str, opening: bool) -> Option<Self> {
        may_have(playlist).then(|| Self { head, playlist: playlist.to_owned(), opening })
    }
}

/// Whether a playlist with this id can have Recommended at all. (Whose it is, the server finds.)
pub fn may_have(playlist: &str) -> bool {
    ids::ok(playlist) && !playlists::read_only(playlist)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", try_from = "Said")]
pub enum Answer {
    /// One to [`SHOWN`] of them, in the order they are shown.
    Songs(Vec<String>),
    None(Why),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Why {
    /// There is no set yet: the music server is away or slow, and there is no earlier one. The
    /// app leaves what it has, and asks at the next opening.
    Later,
    /// The playlist is empty, or nothing in the library suits it.
    Nothing,
    /// It is not a playlist of this person's own, or there is none by that id. Which of the two is not
    /// told.
    NotYours,
}

/// As it stands in the message. What a later server adds is passed over.
#[derive(Deserialize)]
struct Said {
    songs: Option<Vec<String>>,
    none: Option<Why>,
}

impl TryFrom<Said> for Answer {
    type Error = &'static str;

    fn try_from(said: Said) -> Result<Self, Self::Error> {
        match (said.songs, said.none) {
            (Some(songs), None) => Ok(Self::Songs(songs)),
            (None, Some(why)) => Ok(Self::None(why)),
            _ => Err("neither songs nor why there are none"),
        }
    }
}

impl wire::Value for Request {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let fields = Fields::read(raw)?;
        let plain = |name| fields.0.get(name).ok_or(BadMessage::Form);
        Ok(Self {
            head: fields.get("head")?,
            playlist: wire::plain_json(plain("playlist")?.get())?,
            opening: wire::plain_json(plain("opening")?.get())?,
        })
    }

    fn check(&self) -> Result<(), BadMessage> {
        if ids::ok(&self.playlist) { Ok(()) } else { Err(BadMessage::Form) }
    }
}

impl wire::Message for Request {
    const MAX_BYTES: usize = REQUEST_BYTES;
}

impl wire::Value for Answer {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        wire::plain_json(raw.get())
    }

    fn check(&self) -> Result<(), BadMessage> {
        let Self::Songs(songs) = self else { return Ok(()) };
        let sound = (1..=SHOWN).contains(&songs.len()) && songs.iter().all(|id| ids::ok(id))
            && songs.iter().enumerate().all(|(at, id)| !songs[..at].iter().any(|other| ids::same(other, id)));
        if sound { Ok(()) } else { Err(BadMessage::Form) }
    }
}

impl wire::Message for Answer {
    const MAX_BYTES: usize = ANSWER_BYTES;
}

/// The songs a page shows, in order: both apps ask this when an answer comes or fails to, and
/// again when the songs of the playlist or the copy of the library change.
///
/// - `before`: those it shows now, or has kept with the page.
/// - `answer`: None if there was none, whatever the reason: away, refused, or not offered.
/// - `listed`: the songs in the playlist now; their rows go. (An app that leaves an added row
///   standing with a tick until the page is left passes none meanwhile.)
/// - `has`: whether this app's copy of the library has the song. The last set is given while the
///   music server is away too, when nobody can say which of its songs are still there.
pub fn shown(before: &[String], answer: Option<&Answer>, listed: &[&str], has: impl Fn(&str) -> bool) -> Vec<String> {
    let songs = match answer {
        Some(Answer::Songs(songs)) => songs,
        Some(Answer::None(Why::Nothing | Why::NotYours)) => return Vec::new(),
        Some(Answer::None(Why::Later)) | None => before,
    };
    songs.iter().filter(|id| !listed.iter().any(|other| ids::same(other, id)) && has(id)).cloned().collect()
}

/// [`shown`] while some of the songs are being added to the playlist (`adding`: each from its press
/// until the add is answered or given up).
///
/// A row whose song is being added keeps its place, whatever the answer says: the music server may
/// have done the add already, and the server then names the next song there. No other row moves or
/// changes either, but for those of songs that are in the playlist: each gives its own place to the
/// one the answer has there (the server fills its set in place). Where the answer has none for it,
/// the row stays until no row waits.
pub fn shown_while_adding(before: &[String], answer: Option<&Answer>, listed: &[&str], adding: &[String], has: impl Fn(&str) -> bool) -> Vec<String> {
    let waits = |id: &str| adding.iter().any(|one| ids::same(one, id));
    if !before.iter().any(|id| waits(id)) {
        return shown(before, answer, listed, has);
    }
    // (The app lists a song from its press on.)
    let listed: Vec<&str> = listed.iter().copied().filter(|id| !waits(id)).collect();
    let next = shown(before, answer, &listed, has);
    before.iter().enumerate().map(|(place, id)| {
        let added = listed.iter().any(|one| ids::same(one, id));
        let new = next.get(place).filter(|new| added && !before.iter().any(|one| ids::same(one, new)));
        new.unwrap_or(id).clone()
    }).collect()
}

#[cfg(test)]
mod tests;
