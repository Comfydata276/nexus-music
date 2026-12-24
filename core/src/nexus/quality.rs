//! What sound a song's file holds: its format, kHz and bit depth, and whether it is lossless
//! (`POST /nexus/api/song-quality`). Aurral's own answers to an app leave these out; the server
//! collects them from what Aurral read of the files and, where that is not to be relied on,
//! from a file's own header.
//!
//! An app keeps a copy of the whole list and asks only for what is new since. A fact is about
//! one recording **and one size of file**: it is shown for a song only if the song's file has
//! that size, so that a file that was replaced never has the old one's facts.
//!
//! What is not known is not there, and nothing is shown for it. Nothing here is a guess.
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use std::borrow::Cow;
use std::collections::HashSet;

use super::account::RequestHead;
use super::wire::{self, BadMessage, Fields};
use crate::ids;

mod book;
mod heard;
pub mod words;
pub use book::{Book, Looks, NEW_SONG_MS};
pub use heard::{Codec, Heard, arriving, ending_of_copy, facts};

pub const PATH: &str = "/nexus/api/song-quality";
/// In `hello`, where the server has the list.
pub const CAPABILITY: &str = "song_quality";
pub const REQUEST_BYTES: usize = 4096;
pub const ANSWER_BYTES: usize = 256 * 1024;
/// Songs in one answer. The server also keeps to the bytes.
pub const MAX_SONGS: usize = 2_000;
/// Different qualities in one answer.
pub const MAX_KINDS: usize = 512;
pub const FORMAT_CHARS: usize = 16;
/// How the name of a list looks.
pub const LIST_CHARS: usize = 16;

#[derive(Serialize)]
pub struct Request {
    pub head: RequestHead,
    /// The list the app has a copy of. None: it has none.
    pub list: Option<String>,
    /// The last [`Answer::upto`] it has of it, or 0.
    pub after: u64,
}

/// What is known of one file. All of it empty: what was said of it before is no longer true.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(default)]
pub struct Quality {
    /// The codec: `FLAC`, `ALAC`, `AAC`, `MP3`, `Opus`, `Vorbis`, `WAV`, `AIFF`, … It tells Apple
    /// Lossless from AAC, which the ending of an `m4a` does not.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub format: Option<Cow<'static, str>>,
    /// Samples a second.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hz: Option<u32>,
    /// Never there for a lossy file: it has none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bits: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lossless: Option<bool>,
}

/// A file: the recording's id ([`ids::recording`]), its size in bytes, and which of
/// [`Answer::kinds`] it is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Song(pub String, pub u64, pub u32);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Answer {
    /// Which list this is. If it is not the one asked about, the app throws its copy away: this
    /// answer is then the first of the new one.
    pub list: String,
    /// What to ask after next time.
    pub upto: u64,
    /// There is more to be had now.
    pub more: bool,
    pub kinds: Vec<Quality>,
    /// A later one for the same recording and size takes the place of an earlier one.
    pub songs: Vec<Song>,
}

pub fn valid_list(name: &str) -> bool {
    name.len() == LIST_CHARS && name.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

impl Quality {
    fn sound(&self) -> bool {
        self.format.as_ref().is_none_or(|format| {
            (1..=FORMAT_CHARS).contains(&format.len()) && format.bytes().all(|byte| byte.is_ascii_graphic() || byte == b' ')
        }) && self.hz != Some(0) && self.bits != Some(0)
            && (self.bits.is_none() || self.lossless == Some(true))
            && (self.format.is_some() || *self == Self::default())
    }
}

impl wire::Value for Request {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let fields = Fields::read(raw)?;
        let plain = |name| fields.0.get(name).ok_or(BadMessage::Form);
        Ok(Self {
            head: fields.get("head")?,
            list: wire::plain_json(plain("list")?.get())?,
            after: wire::plain_json(plain("after")?.get())?,
        })
    }

    fn check(&self) -> Result<(), BadMessage> {
        if self.list.as_deref().is_none_or(valid_list) { Ok(()) } else { Err(BadMessage::Form) }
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
        if self.songs.len() > MAX_SONGS || self.kinds.len() > MAX_KINDS { return Err(BadMessage::TooLarge); }
        let mut seen = HashSet::new();
        let songs = self.songs.iter().all(|Song(id, size, kind)| {
            ids::ok(id) && ids::recording(id) == *id && *size > 0 && (*kind as usize) < self.kinds.len() && seen.insert((id, size))
        });
        // An answer that says there is more and brings nothing would be asked for for ever.
        let goes_on = !self.more || !self.songs.is_empty();
        if songs && goes_on && valid_list(&self.list) && self.kinds.iter().all(Quality::sound) { Ok(()) } else { Err(BadMessage::Form) }
    }
}

impl wire::Message for Answer {
    const MAX_BYTES: usize = ANSWER_BYTES;
}

#[cfg(test)]
mod tests;
