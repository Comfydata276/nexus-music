//! What an id of the music server looks like: the one rule for every song, album, artist,
//! playlist and cover this library is given, keeps, sends or names a thing by.
//!
//! Aurral's ids say what the thing is: `song:recording:<MusicBrainz id>`, or, for a file
//! without MusicBrainz tags, its artist, album and title. Such a name is written
//! percent-encoded, so an id holds only visible ASCII and never a space, a quote or a letter
//! of another alphabet; but each of those letters is up to nine characters, and a song can be
//! named by several hundred of them.
//!
//! An id is opaque: nothing decodes one or makes one up, and nothing outside this file looks inside. Put
//! in an address it is encoded like any other value, `%` and all.
//!
//! A song whose id is longer than [`LONGEST`] plays like any other on its own device. It
//! cannot be named to another device, in a Jam or in the lyric index, and whatever lists
//! songs leaves it out and carries on with the rest.

use crate::nexus::asks::Mbid;
use crate::nexus::wire::{self, BadMessage};
use serde_json::value::RawValue;
use std::borrow::Cow;
use std::collections::HashMap;
use std::collections::hash_map::Entry;

/// The longest id that is carried, in bytes. Every message that holds ids is sized by this.
pub const LONGEST: usize = 1024;

/// What an id costs in a JSON list, at most: itself, its quotes and a comma. No character of
/// one needs an escape.
pub const LONGEST_LISTED: usize = LONGEST + 3;

/// Whether this can be an id: visible ASCII, with nothing that would need an escape.
pub fn ok(id: &str) -> bool {
    (1..=LONGEST).contains(&id.len()) && id.bytes().all(|byte| byte.is_ascii_graphic() && !matches!(byte, b'"' | b'\\'))
}

/// Which recording a song's id names. Aurral lists a recording once for each album it is on:
/// as `song:<key>` on one of them and as `album-song:<album>:<key>` on every other. They share
/// one heart, one rating and one count of plays, so whatever asks "is it that song?" (hearts,
/// plays, a list with one of each, what already waits in a Jam) asks it of this. Any other id
/// is its own.
///
/// A queue, a page, a playlist and a copy of the library keep the id they were given: it says
/// which album was meant.
pub fn recording(id: &str) -> Cow<'_, str> {
    match id.strip_prefix("album-song:").and_then(|rest| rest.split_once(':')) {
        Some((album, key)) if !album.is_empty() && !key.is_empty() && album.bytes().all(|byte| byte.is_ascii_digit()) => {
            Cow::Owned(format!("song:{key}"))
        }
        _ => Cow::Borrowed(id),
    }
}

/// Whether two ids name the same recording.
pub fn same(a: &str, b: &str) -> bool {
    a == b || recording(a) == recording(b)
}

/// **Offline only:** which download plays for this song: its own, or, if it has none, that of the
/// same recording from another album. Of several, the same on every device. None: it can't play.
///
/// The song keeps its id in the queue, for what is recorded of the play and for its heart. Only
/// the sound is the other copy's, and with it the length, the quality and the levelling.
/// (An app that asks this of every row keeps a table by [`recording`] of what it answers.)
pub fn plays_for<'a>(id: &str, downloaded: impl IntoIterator<Item = &'a str>) -> Option<&'a str> {
    downloaded.into_iter().filter(|copy| same(copy, id)).min_by_key(|copy| (*copy != id, recording(copy) != **copy, *copy))
}

/// Whether this entry of a playlist stands for a song that is not here. The music server keeps such
/// an entry of a person's own playlist, under an id of the playlist's and with no size, and has no
/// file to send for it.
///
/// A song of a playlist that the server fills by itself (a flow) has no size either, wherever it is
/// asked for, **and it is here**: it plays and can be downloaded. (If it went meanwhile its stream
/// answers 404, as any song's.)
pub fn absent(id: &str, size: u64) -> bool {
    size == 0 && id.starts_with("shared-song:")
}

/// Whether the apps offer the heart, the stars and "Add to playlist" for this song. Not for a song
/// of a flow, which plays, queues and downloads as any: liked or put in a playlist, the music server
/// takes it into the library, or fetches it, past the Requests page and who may ask there. Nor for
/// one that is not here.
pub fn may_like_or_add(id: &str, size: u64) -> bool {
    !id.is_empty() && !absent(id, size) && !id.starts_with("flow-song:")
}

/// The MusicBrainz recording a song's id names. None for a song without MusicBrainz tags.
pub fn recording_mbid(song: &str) -> Option<Mbid> {
    Mbid::new(recording(song).strip_prefix("song:recording:")?)
}

/// The release group an album's id names: what the rest of the album is asked for by. (The
/// `musicBrainzId` in an album's answer is a release of it, not the group.) None for an album
/// without MusicBrainz tags.
pub fn release_group(album: &str) -> Option<Mbid> {
    Mbid::new(album.strip_prefix("album:release-group:")?)
}

/// The MusicBrainz id of the artist an artist's id names, as [`recording_mbid`].
pub fn artist_mbid(artist: &str) -> Option<Mbid> {
    Mbid::new(artist.strip_prefix("artist:mbid:")?)
}

/// Whether an artist's id is only their name: what Aurral gives for a song it has without the
/// artist's MusicBrainz id, such as a flow's song or one without tags.
pub fn artist_is_only_a_name(artist: &str) -> bool {
    artist.starts_with("artist:name:")
}

/// The name of the album a song is on, for counting: none for the words Aurral gives, without an
/// album's id, where a song of a flow or a playlist has no album it knows. (The library's own album
/// of that title has an id.)
pub fn album_name<'a>(name: &'a str, id: Option<&str>) -> &'a str {
    if id.is_none() && name == "Unknown Album" { "" } else { name }
}

/// The id an artist has in a library that knows their MusicBrainz id: the other way round.
pub fn of_artist(artist: &Mbid) -> String {
    format!("artist:mbid:{}", artist.as_str())
}

/// `songs` with each recording once, in the place where it comes first: the one listed as
/// `song:` if there is one, else the one whose id is first in plain text order, so that every
/// device picks the same. Liked songs, and a search of a copy of the
/// library, have a recording once for each album it is on.
pub fn one_of_each<T>(songs: Vec<T>, id: impl Fn(&T) -> &str) -> Vec<T> {
    let mut places = HashMap::with_capacity(songs.len());
    let mut kept: Vec<T> = Vec::with_capacity(songs.len());
    for song in songs {
        match places.entry(recording(id(&song)).into_owned()) {
            Entry::Vacant(place) => {
                place.insert(kept.len());
                kept.push(song);
            }
            Entry::Occupied(place) => {
                let kept = &mut kept[*place.get()];
                let rank = |song: &T| (id(song) != place.key(), id(song).to_owned());
                if rank(&song) < rank(kept) {
                    *kept = song;
                }
            }
        }
    }
    kept
}

pub(crate) fn read(raw: &RawValue) -> Result<String, BadMessage> {
    wire::read_text(raw, |id| ok(id).then(|| id.to_owned()))
}

/// An id, or empty text where there is none.
pub(crate) fn read_or_none(raw: &RawValue) -> Result<String, BadMessage> {
    wire::read_text(raw, |id| (id.is_empty() || ok(id)).then(|| id.to_owned()))
}

/// Ids as Aurral 3.5.2 writes them, for the tests of everything that carries one.
#[cfg(test)]
pub(crate) mod samples {
    use super::LONGEST;

    pub const SONG: &str = "song:recording:0f3b1c2d-4e5f-4a6b-8c7d-9e0f1a2b3c4d";
    pub const SONG_COPY: &str = "album-song:18234:recording:0f3b1c2d-4e5f-4a6b-8c7d-9e0f1a2b3c4d";
    pub const SONG_BY_NAME: &str = "song:name:track:name%20album%20name%20artist%20the%20salt%20road%20lanterns:1:4:low%20tide";
    /// 春の海 by 潮の音楽隊: nine characters a letter.
    pub const SONG_IN_JAPANESE: &str = "song:name:track:name%20album%20name%20artist%20%E6%BD%AE%E3%81%AE%E9%9F%B3%E6%A5%BD%E9%9A%8A%20%E6%98%A5%E3%81%AE%E6%B5%B7:1:1:%E6%98%A5%E3%81%AE%E6%B5%B7";
    pub const SONG_OF_A_PLAYLIST: &str = "shared-song:6f0d2f2e-51f6-4f4e-9f5e-3d9b8a7c6d5e:81c0a9f8-1111-4222-8333-444455556666";
    pub const SONG_OF_A_FLOW: &str = "flow-song:6f0d2f2e-51f6-4f4e-9f5e-3d9b8a7c6d5e:title:the%20salt%20road%7Clow%20tide%20(it's%20late)!";
    pub const ALBUM: &str = "album:release-group:7a1b2c3d-4e5f-4a6b-8c7d-9e0f1a2b3c4d";
    pub const ALBUM_BY_NAME: &str = "album:name:album:name%20artist%20the%20salt%20road:lanterns";
    pub const ARTIST: &str = "artist:mbid:5c1b2c3d-4e5f-4a6b-8c7d-9e0f1a2b3c4d";
    pub const ARTIST_BY_NAME: &str = "artist:name:artist:the%20salt%20road";
    pub const PLAYLIST: &str = "shared:6f0d2f2e-51f6-4f4e-9f5e-3d9b8a7c6d5e";
    pub const FLOW: &str = "flow:6f0d2f2e-51f6-4f4e-9f5e-3d9b8a7c6d5e";
    pub const COVER: &str = "art-album:%7B%22id%22:%2218234%22%2C%22updatedAt%22:1766540000000%7D";

    pub const ALL: &[&str] = &[
        SONG, SONG_COPY, SONG_BY_NAME, SONG_IN_JAPANESE, SONG_OF_A_PLAYLIST, SONG_OF_A_FLOW, ALBUM, ALBUM_BY_NAME, ARTIST,
        ARTIST_BY_NAME, PLAYLIST, FLOW, COVER,
    ];

    /// The longest song id there can be, one for each `n`.
    pub fn longest(n: usize) -> String {
        let start = format!("song:name:track:{n}:");
        format!("{start}{}", "%E6%BD%AE".repeat(LONGEST).split_at(LONGEST - start.len()).0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_form_of_id_is_one_and_costs_no_escape() {
        let longest = samples::longest(7);
        assert_eq!(longest.len(), LONGEST);
        for id in samples::ALL.iter().copied().chain([longest.as_str(), "a"]) {
            assert!(ok(id), "{id}");
            let written = serde_json::to_string(id).unwrap();
            assert_eq!(written.len() + 1, id.len() + 3, "{id}");
            assert_eq!(read(&serde_json::value::RawValue::from_string(written).unwrap()), Ok(id.to_owned()));
        }
    }

    #[test]
    fn a_musicbrainz_id_is_taken_out_of_the_ids_that_hold_one() {
        let of = |ids: fn(&str) -> Option<Mbid>| samples::ALL.iter().filter_map(|id| ids(id).map(|found| (*id, String::from(found)))).collect::<Vec<_>>();
        let song = "0f3b1c2d-4e5f-4a6b-8c7d-9e0f1a2b3c4d".to_owned();
        assert_eq!(of(recording_mbid), [(samples::SONG, song.clone()), (samples::SONG_COPY, song)]);
        assert_eq!(of(release_group), [(samples::ALBUM, "7a1b2c3d-4e5f-4a6b-8c7d-9e0f1a2b3c4d".to_owned())]);
        assert_eq!(of(artist_mbid), [(samples::ARTIST, "5c1b2c3d-4e5f-4a6b-8c7d-9e0f1a2b3c4d".to_owned())]);
        assert_eq!(release_group("album:release-group:7a1b2c3d"), None);
    }

    #[test]
    fn a_song_on_two_albums_is_one_song() {
        assert_eq!(recording(samples::SONG_COPY), samples::SONG);
        for id in samples::ALL.iter().copied().filter(|id| *id != samples::SONG_COPY) {
            assert_eq!(recording(id), id);
        }
        // Only that exact form is taken apart.
        for id in ["album-song:", "album-song:12", "album-song:12:", "album-song::name:a", "album-song:1a:name:a", "x-album-song:1:a"] {
            assert_eq!(recording(id), id);
        }
        let listed = vec![(samples::SONG_COPY, 1), (samples::SONG_BY_NAME, 2), (samples::SONG, 3), (samples::SONG_BY_NAME, 4)];
        assert_eq!(one_of_each(listed, |one| one.0), [(samples::SONG, 3), (samples::SONG_BY_NAME, 2)]);
        let copies = vec!["album-song:2:name:a", "album-song:1:name:a", "b"];
        assert_eq!(one_of_each(copies, |id| id), ["album-song:1:name:a", "b"], "in the place of the first, whichever comes first");
        assert!(same(samples::SONG, samples::SONG_COPY) && !same(samples::SONG, samples::SONG_BY_NAME));
    }

    #[test]
    fn only_an_entry_of_a_persons_own_playlist_stands_for_a_song_that_is_not_here() {
        let absent = |size| samples::ALL.iter().copied().filter(|id| absent(id, size)).collect::<Vec<_>>();
        assert_eq!(absent(0), [samples::SONG_OF_A_PLAYLIST]);
        assert!(absent(648_003).is_empty(), "with a size there is a file");
        assert!(!super::absent("", 0), "a row that only names a song");
    }

    #[test]
    fn a_song_of_a_flow_is_not_liked_or_added_anywhere() {
        let not = |size| samples::ALL.iter().copied().filter(|id| !may_like_or_add(id, size)).collect::<Vec<_>>();
        assert_eq!(not(0), [samples::SONG_OF_A_PLAYLIST, samples::SONG_OF_A_FLOW]);
        assert_eq!(not(648_003), [samples::SONG_OF_A_FLOW], "whatever size it has");
        assert!(!may_like_or_add("", 5));
    }

    #[test]
    fn offline_a_download_from_another_album_plays() {
        use samples::{SONG, SONG_BY_NAME, SONG_COPY};
        let third = "album-song:4:recording:0f3b1c2d-4e5f-4a6b-8c7d-9e0f1a2b3c4d";
        assert_eq!(plays_for(SONG, [SONG_BY_NAME, SONG_COPY]), Some(SONG_COPY));
        assert_eq!(plays_for(SONG_COPY, [SONG, SONG_COPY]), Some(SONG_COPY), "its own first");
        assert_eq!(plays_for(third, [SONG_COPY, SONG]), Some(SONG));
        assert_eq!(plays_for(SONG, [third, SONG_COPY]), Some(SONG_COPY), "in plain text order");
        assert_eq!(plays_for(SONG, [SONG_COPY, third]), Some(SONG_COPY));
        assert_eq!(plays_for(SONG, [SONG_BY_NAME]), None);
    }

    #[test]
    fn what_is_not_an_id() {
        for not in ["", " ", "low tide", "a\"b", "a\\b", "a\nb", "a\u{7f}", "春の海", "a\u{202e}b", &"x".repeat(LONGEST + 1)] {
            assert!(!ok(not), "{not:?}");
        }
        let raw = |text: &str| serde_json::value::RawValue::from_string(text.to_owned()).unwrap();
        assert_eq!(read(&raw("\"\"")), Err(BadMessage::Form));
        assert_eq!(read_or_none(&raw("\"\"")), Ok(String::new()));
        assert_eq!(read_or_none(&raw("\"a b\"")), Err(BadMessage::Form));
        assert_eq!(read(&raw("7")), Err(BadMessage::Form));
    }
}
