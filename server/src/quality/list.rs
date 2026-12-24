//! Aurral's own list of its songs, `GET /api/library?kind=tracks`: the one answer of its with
//! what it read of the files. A song is listed once, with each of its files.

use nexus_core::ids;
use serde::Deserialize;

use super::facts::{self, Fact, Said};

/// A page, and smaller ones where one is too large; each divides the one before, so that a
/// place in the list is the start of a page of either.
pub const PAGES: [u64; 4] = [100, 20, 4, 1];
pub const PAGE_BYTES: usize = 4 * 1024 * 1024;

pub fn path(place: u64, size: u64) -> String {
    format!("/api/library?kind=tracks&availableOnly=true&compact=true&sort=newest&pageSize={size}&page={}", place / size + 1)
}

/// One file, as it is to be kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct File {
    /// The recording's id, as the apps know it ([`ids::recording`]).
    pub recording: String,
    pub size: u64,
    /// The album whose file it is: by it the file itself can be asked for.
    pub album: u64,
    /// All that Aurral says of it: if that is the same, so is the file.
    pub mark: String,
    pub fact: Fact,
}

impl File {
    /// By what the file itself is asked for: the recording as it is on that album.
    pub fn id(recording: &str, album: u64) -> String {
        match recording.strip_prefix("song:") {
            Some(key) if album > 0 => format!("album-song:{album}:{key}"),
            _ => recording.to_owned(),
        }
    }
}

pub struct Page { pub songs: usize, pub more: bool, pub files: Vec<File> }

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Answer { tracks: Vec<Track>, has_more: bool }

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Track { identity_key: String, files: Vec<Copy> }

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Copy {
    #[serde(default)]
    album_id: Option<u64>,
    size: Option<u64>,
    #[serde(default)]
    mtime_ms: Option<f64>,
    format: Option<String>,
    // Anything may stand here; what is not what we know of is as good as nothing.
    #[serde(default)]
    quality: serde_json::Value,
    #[serde(default)]
    available: bool,
}

/// A song's id for the apps, from its key in Aurral, as Aurral makes it
/// (`encodeURIComponent`, but a colon stays).
fn song_id(key: &str) -> String {
    let mut id = String::from("song:");
    for byte in key.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'():".contains(&byte) { id.push(byte as char) } else { id.push_str(&format!("%{byte:02X}")) }
    }
    id
}

pub fn read(body: &[u8]) -> Option<Page> {
    let answer: Answer = serde_json::from_slice(body).ok()?;
    let songs = answer.tracks.len();
    let mut files = Vec::with_capacity(songs);
    for track in answer.tracks {
        let recording = song_id(&track.identity_key);
        if !ids::ok(&recording) { continue; }
        let mut of_song: Vec<File> = Vec::new();
        for copy in track.files {
            let (Some(size @ 1..), true) = (copy.size, copy.available) else { continue; };
            let ending = copy.format.unwrap_or_default().to_ascii_lowercase();
            let said: Option<Said> = serde_json::from_value(copy.quality).ok();
            let fact = facts::of(&ending, said.as_ref());
            let mark = format!("{} {ending} {said:?}", copy.mtime_ms.unwrap_or(0.0));
            // An album number too large for the table is none.
            let album = copy.album_id.filter(|album| i64::try_from(*album).is_ok()).unwrap_or(0);
            let file = File { recording: recording.clone(), size, album, mark, fact };
            match of_song.iter_mut().find(|other| other.size == size) {
                None => of_song.push(file),
                // Two files that an app cannot tell apart: said of both or of neither.
                Some(other) if other.fact == file.fact => {}
                Some(other) => other.fact = Fact::Nothing,
            }
        }
        files.append(&mut of_song);
    }
    Some(Page { songs, more: answer.has_more, files })
}

#[cfg(test)]
mod tests;
