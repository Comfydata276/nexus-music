//! What the music server answers the server's questions with: the playlist, whose each one is, the
//! songs like one, the songs of a genre, whether a song is there. Aurral 3.5.2's `/rest`, as JSON.

use serde::Deserialize;

use crate::model::Song;
use crate::nexus::music::sign_in_refused;

/// One answer. The body is None where there was too much of it.
pub type Reply<'a> = Option<(u16, Option<&'a [u8]>)>;

#[derive(Debug, Clone, PartialEq)]
pub enum Heard<T> {
    There(T),
    /// It says it has no such thing, or not for this person. It does not tell the two apart.
    Gone,
    /// The person's sign-in was refused.
    Refused,
    /// Nothing that can be gone by: away, busy, too much, or not to be read.
    Later,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Playlist {
    /// The name its owner signs in with.
    pub owner: String,
    #[serde(rename = "entry")]
    pub songs: Vec<Song>,
}

#[derive(Deserialize)]
struct Envelope {
    #[serde(rename = "subsonic-response")]
    response: Response,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Response {
    status: String,
    error: Option<Problem>,
    playlist: Option<Playlist>,
    playlists: Option<Playlists>,
    song: Option<Song>,
    similar_songs: Option<Songs>,
    random_songs: Option<Songs>,
}

#[derive(Deserialize)]
struct Problem {
    code: u64,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Songs {
    song: Vec<Song>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Playlists {
    playlist: Vec<Named>,
}

#[derive(Deserialize)]
struct Named {
    id: String,
    owner: Option<String>,
}

/// "No such thing", and "you may not".
const NOT_FOUND: u64 = 70;
const NOT_ALLOWED: u64 = 50;

fn read<T>(reply: Reply<'_>, what: impl FnOnce(Response) -> Option<T>) -> Heard<T> {
    let body = match reply {
        Some((200, Some(body))) => body,
        Some((401 | 403, _)) => return Heard::Refused,
        _ => return Heard::Later,
    };
    let Ok(Envelope { response }) = serde_json::from_slice(body) else { return Heard::Later };
    if response.status == "ok" {
        return what(response).map_or(Heard::Later, Heard::There);
    }
    match response.error.map(|error| error.code) {
        Some(NOT_FOUND | NOT_ALLOWED) => Heard::Gone,
        Some(code) if sign_in_refused(code) => Heard::Refused,
        _ => Heard::Later,
    }
}

/// `getPlaylist`.
pub fn playlist(reply: Reply<'_>) -> Heard<Playlist> {
    read(reply, |response| response.playlist)
}

/// `getPlaylists`: the ids of all this person can see.
pub fn playlists(reply: Reply<'_>) -> Heard<Vec<String>> {
    read(reply, |response| Some(response.playlists?.playlist.into_iter().map(|one| one.id).collect()))
}

/// `getPlaylists`: the name that the owner of each signs in with, where there is one.
pub fn owners(reply: Reply<'_>) -> Heard<Vec<String>> {
    read(reply, |response| Some(response.playlists?.playlist.into_iter().filter_map(|one| one.owner).collect()))
}

/// `getSong`.
pub fn song(reply: Reply<'_>) -> Heard<Song> {
    read(reply, |response| response.song)
}

/// `getSimilarSongs`, or `getRandomSongs`.
pub fn songs(reply: Reply<'_>) -> Heard<Vec<Song>> {
    read(reply, |response| response.similar_songs.or(response.random_songs).map(|songs| songs.song))
}
