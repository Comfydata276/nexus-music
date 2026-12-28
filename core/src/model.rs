//! What a Subsonic server's answers are read into: a song, an album, a playlist and the rest.
//!
//! How an answer is read is part of how the app behaves: what a missing field is taken for,
//! a number sent where text was expected. Every rule in this library that is about a song or
//! a playlist is written against these, so that each app gets the same answer from it.
//! Asking the server is each app's own.

use serde::{Deserialize, Serialize};

mod numbers;
#[cfg(test)]
mod numbers_tests;

#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ReplayGain {
    #[serde(deserialize_with = "numbers::known_decimal")]
    pub track_gain: Option<f32>,
    #[serde(deserialize_with = "numbers::known_decimal")]
    pub album_gain: Option<f32>,
    #[serde(deserialize_with = "numbers::known_decimal")]
    pub track_peak: Option<f32>,
    #[serde(deserialize_with = "numbers::known_decimal")]
    pub album_peak: Option<f32>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Song {
    pub id: String,
    pub title: String,
    pub album: String,
    pub artist: String,
    pub album_id: String,
    pub artist_id: String,
    pub display_artist: String,
    /// Everyone credited on the song, when the server says (it may name only the first
    /// otherwise, in `artist`).
    pub artists: Vec<Credit>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub album_artists: Vec<Credit>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub music_brainz_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub album_music_brainz_id: String,
    #[serde(deserialize_with = "numbers::whole")]
    pub track: u32,
    #[serde(deserialize_with = "numbers::whole")]
    pub disc_number: u32,
    #[serde(deserialize_with = "numbers::whole")]
    pub year: u32,
    pub cover_art: String,
    #[serde(deserialize_with = "numbers::whole")]
    pub duration: u32,
    pub suffix: String,
    /// Size of the file on the server, in bytes.
    #[serde(deserialize_with = "numbers::whole")]
    pub size: u64,
    #[serde(deserialize_with = "numbers::whole")]
    pub bit_rate: u32,
    #[serde(deserialize_with = "numbers::whole")]
    pub sampling_rate: u32,
    #[serde(deserialize_with = "numbers::whole")]
    pub bit_depth: u32,
    pub genre: String,
    /// OpenSubsonic's per-song genre tags. Older servers send only `genre`.
    #[serde(deserialize_with = "song_genres", skip_serializing_if = "Vec::is_empty")]
    pub genres: Vec<SongGenre>,
    pub starred: Option<String>,
    /// When the song was added to the library.
    pub created: String,
    /// How many times it's been played, and when last.
    #[serde(deserialize_with = "numbers::whole")]
    pub play_count: u32,
    pub played: String,
    /// The user's star rating, 1 to 5; 0 when unrated.
    #[serde(deserialize_with = "numbers::whole")]
    pub user_rating: u8,
    pub replay_gain: Option<ReplayGain>,
    /// Set (by this app, not the server) on entries that stand for an internet radio station.
    pub radio_url: String,
    /// Set (by this app) on a queue entry that was put there by hand and hasn't played yet:
    /// it's in "Next in queue", ahead of the rest of whatever list is playing.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub queued: bool,
    /// Set (by this app) on a queue entry that a guest of a Jam asked for: which request it is
    /// (`nexus::jam::host`). 0 for every other. Never saved or sent.
    #[serde(skip)]
    pub request: u64,
    /// Set (by this app) on every queue entry while a Jam is on: a number of its own for that
    /// entry, which moves with it, by which the guests steer (`nexus::jam::host`). 0 for none.
    /// Never saved or sent.
    #[serde(skip)]
    pub entry: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(default)]
pub struct SongGenre {
    pub name: String,
}

fn song_genres<'de, D: serde::Deserializer<'de>>(from: D) -> Result<Vec<SongGenre>, D::Error> {
    let value = serde_json::Value::deserialize(from)?;
    Ok(value.as_array().into_iter().flatten()
        .filter_map(|tag| tag.get("name").and_then(serde_json::Value::as_str))
        .map(|name| SongGenre { name: name.to_string() })
        .collect())
}

/// An artist named on a song.
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Credit {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub music_brainz_id: String,
}

impl Song {
    /// Releases spare space in a song being kept as part of a library snapshot.
    pub fn compact_lists(&mut self) {
        self.artists.shrink_to_fit();
        self.album_artists.shrink_to_fit();
        self.genres.shrink_to_fit();
    }

    pub fn artist_label(&self) -> &str {
        if self.display_artist.is_empty() { &self.artist } else { &self.display_artist }
    }

    /// The artist that the name shown under this song leads to: the id, and the name it belongs
    /// to; the id is empty when there is none, and the name when no credit says it.
    /// `artist_id` can be the album's owner, whom the name doesn't say ("Various Artists" on a
    /// compilation): it is followed only when the song credits it, or credits nobody by id.
    /// Otherwise it's the performer: the first credited who has an id, as the name lists them.
    /// Chosen by id alone, so two artists with the same name are never mixed.
    pub fn linked_artist(&self) -> (&str, &str) {
        let credited = || self.artists.iter().filter(|credit| !credit.id.is_empty());
        match credited().find(|credit| credit.id == self.artist_id).or_else(|| credited().next()) {
            Some(credit) => (credit.id.as_str(), credit.name.as_str()),
            None => (self.artist_id.as_str(), ""),
        }
    }

    /// The id of `linked_artist`.
    pub fn artist_link(&self) -> &str {
        self.linked_artist().0
    }

    /// The track number to show on an album page, if it is a plausible track number (`1..=9999`).
    /// Larger numbers (such as a date prefix like `20241224` taken from a file name with no track
    /// tag) are omitted rather than shown as a track number.
    pub fn shown_track(&self) -> Option<u32> {
        (1..=9999).contains(&self.track).then_some(self.track)
    }

    /// The song's position within its album for sorting: `(disc, track)` as a pair so large disc
    /// or track numbers never overflow or wrap.
    pub fn album_place(&self) -> (u32, u32) {
        (self.disc_number, self.track)
    }

    /// Whether `artist_id` is credited on this song: as its primary artist, among its
    /// track artists (e.g. a feature or compilation), or among its album artists.
    /// Matched strictly by id so two artists with the same name are never mixed.
    pub fn credited_to(&self, artist_id: &str) -> bool {
        if artist_id.is_empty() {
            return false;
        }
        self.artist_id == artist_id
            || self.artists.iter().any(|credit| credit.id == artist_id)
            || self.album_artists.iter().any(|credit| credit.id == artist_id)
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Album {
    pub id: String,
    pub name: String,
    pub artist: String,
    pub artist_id: String,
    pub artists: Vec<Credit>,
    pub music_brainz_id: String,
    pub display_artist: String,
    pub cover_art: String,
    #[serde(deserialize_with = "numbers::whole")]
    pub song_count: u32,
    #[serde(deserialize_with = "numbers::whole")]
    pub duration: u32,
    #[serde(deserialize_with = "numbers::whole")]
    pub year: u32,
    pub genre: String,
    pub starred: Option<String>,
    /// When it was last played.
    pub played: String,
    pub release_types: Vec<String>,
    #[serde(rename = "song")]
    pub songs: Vec<Song>,
}

impl Album {
    pub fn artist_label(&self) -> &str {
        if self.display_artist.is_empty() { &self.artist } else { &self.display_artist }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Artist {
    pub id: String,
    pub name: String,
    pub cover_art: String,
    #[serde(deserialize_with = "numbers::whole")]
    pub album_count: u32,
    pub starred: Option<String>,
    #[serde(rename = "album")]
    pub albums: Vec<Album>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ArtistInfo {
    pub biography: String,
    /// MusicBrainz's name for the artist, where the server knows it.
    pub music_brainz_id: String,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Playlist {
    pub id: String,
    pub name: String,
    pub comment: String,
    pub owner: String,
    #[serde(deserialize_with = "numbers::whole")]
    pub song_count: u32,
    #[serde(deserialize_with = "numbers::whole")]
    pub duration: u32,
    pub cover_art: String,
    /// When it last changed, as the server writes it; the same in the list of playlists as in the
    /// playlist itself. **Only ever compared, and only for being the same**: it can go back.
    ///
    /// A playlist whose `song_count`, `duration` and this are as they were when its songs were
    /// read need not be read again. All three are asked: this moves with an edit, a new order among
    /// them, but not when a song's file goes. It also moves when only the name or a picture did,
    /// which costs one reading for nothing.
    ///
    /// **Two cases none of them shows:** a song exchanged for another copy with the same title and
    /// artist, and a song that got another id. (For the second: read again what holds an id that a
    /// new copy of the library hasn't.) Empty is not known, and never the same as anything.
    pub changed: String,
    #[serde(rename = "entry")]
    pub songs: Vec<Song>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ScanStatus {
    pub scanning: bool,
    /// The recordings in the library. Its listing can be longer: a recording is in it once
    /// for each album it is on.
    #[serde(deserialize_with = "numbers::whole")]
    pub count: u64,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Genre {
    #[serde(rename = "value")]
    pub name: String,
    #[serde(rename = "albumCount")]
    #[serde(deserialize_with = "numbers::whole")]
    pub album_count: u32,
    #[serde(rename = "songCount")]
    #[serde(deserialize_with = "numbers::whole")]
    pub song_count: u32,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Found {
    #[serde(rename = "artist")]
    pub artists: Vec<Artist>,
    #[serde(rename = "album")]
    pub albums: Vec<Album>,
    #[serde(rename = "song")]
    pub songs: Vec<Song>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(default)]
pub struct LyricLine {
    /// Milliseconds from the start of the track; absent for unsynced lyrics.
    #[serde(deserialize_with = "numbers::known_whole")]
    pub start: Option<i64>,
    pub value: String,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(default)]
pub struct Lyrics {
    pub synced: bool,
    pub line: Vec<LyricLine>,
}

#[derive(Debug, Clone, Default)]
pub struct ServerInfo {
    pub version: String,
}

/// Which list `getAlbumList2` should return.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub enum AlbumList {
    Newest,
    Recent,
    Frequent,
    Random,
    Starred,
    AlphabeticalByName,
    AlphabeticalByArtist,
    ByYearDescending,
    ByGenre(String),
}

/// Lyric lines with the file's own offset taken off their times, so everything after this
/// can take the times as they are.
pub fn shifted(mut lines: Vec<LyricLine>, offset: i64) -> Vec<LyricLine> {
    if offset != 0 {
        for line in &mut lines {
            line.start = line.start.map(|at| (at - offset).max(0));
        }
    }
    lines
}

/// Every song in `songs` credited to `artist_id`, with no song twice, ordered by title A to Z.
pub fn artist_songs(songs: &[Song], artist_id: &str) -> Vec<Song> {
    if artist_id.is_empty() {
        return Vec::new();
    }
    let mut seen = std::collections::HashSet::new();
    let mut matched: Vec<Song> = songs
        .iter()
        .filter(|song| song.credited_to(artist_id))
        .filter(|song| song.id.is_empty() || seen.insert(song.id.as_str()))
        .cloned()
        .collect();
    matched.sort_by_cached_key(|song| {
        (
            song.title.to_lowercase(),
            song.album.to_lowercase(),
            song.disc_number,
            song.track,
            song.id.clone(),
        )
    });
    matched
}

/// Every distinct album owned by `artist_id` found in `songs`, deduplicated by song id and
/// album id, ordered newest year first then name A to Z (matching online artist pages).
pub fn artist_albums(songs: &[Song], artist_id: &str) -> Vec<Album> {
    if artist_id.is_empty() {
        return Vec::new();
    }
    let mut seen_songs = std::collections::HashSet::new();
    let mut by_id: std::collections::HashMap<String, Album> = std::collections::HashMap::new();
    for song in songs {
        if song.album_id.is_empty() || (!song.id.is_empty() && !seen_songs.insert(song.id.as_str())) {
            continue;
        }
        let owns = if !song.album_artists.is_empty() {
            song.album_artists.iter().any(|credit| credit.id == artist_id)
        } else {
            song.credited_to(artist_id)
        };
        if !owns {
            continue;
        }
        let entry = by_id.entry(song.album_id.clone()).or_insert_with(|| Album {
            id: song.album_id.clone(),
            name: song.album.clone(),
            artist: song.artist_label().to_string(),
            artist_id: artist_id.to_string(),
            cover_art: song.cover_art.clone(),
            year: song.year,
            ..Default::default()
        });
        entry.song_count += 1;
        entry.duration = entry.duration.saturating_add(song.duration);
        if entry.year == 0 && song.year > 0 {
            entry.year = song.year;
        }
        if entry.cover_art.is_empty() && !song.cover_art.is_empty() {
            entry.cover_art = song.cover_art.clone();
        }
        if entry.name.is_empty() && !song.album.is_empty() {
            entry.name = song.album.clone();
        }
    }
    let mut albums: Vec<Album> = by_id.into_values().collect();
    albums.sort_by(|a, b| b.year.cmp(&a.year).then_with(|| a.name.cmp(&b.name)).then_with(|| a.id.cmp(&b.id)));
    albums
}

/// Orders songs newest-first while keeping each album's same-day arrivals together in album
/// order (`album_place()`, then title).
///
/// Songs with the same non-empty `album_id` that arrived on the same local calendar day (under
/// `offset_seconds`, seconds east of UTC) form one block; a song with an empty `album_id` is
/// its own single-song block. Blocks go by their newest song (newest first, undated last),
/// then album title, then album id, then local day. Within a block songs follow
/// `album_place()`, then title, then song id.
pub fn sort_newest_first<S: std::borrow::Borrow<Song>>(songs: &mut [S], offset_seconds: i32) {
    use std::cmp::Reverse;
    use std::collections::HashMap;

    const DAY_MS: i64 = 86_400_000;
    let offset_ms = i64::from(offset_seconds) * 1000;
    let local_day = |at_ms: Option<i64>| at_ms.map(|ms| ms.saturating_add(offset_ms).div_euclid(DAY_MS));

    // Per (album_id, local_day) block: (newest arrival ms, smallest non-empty album title).
    let mut blocks: HashMap<(String, Option<i64>), (Option<i64>, String)> = HashMap::new();
    for item in songs.iter() {
        let song: &Song = <S as std::borrow::Borrow<Song>>::borrow(item);
        if song.album_id.is_empty() {
            continue;
        }
        let at_ms = crate::time::parse_time_millis(&song.created);
        let day = local_day(at_ms);
        let entry = blocks
            .entry((song.album_id.clone(), day))
            .or_insert_with(|| (at_ms, song.album.clone()));
        if at_ms > entry.0 {
            entry.0 = at_ms;
        }
        if !song.album.is_empty() && (entry.1.is_empty() || song.album < entry.1) {
            entry.1 = song.album.clone();
        }
    }

    songs.sort_by_cached_key(|item| {
        let song: &Song = <S as std::borrow::Borrow<Song>>::borrow(item);
        let at_ms = crate::time::parse_time_millis(&song.created);
        let day = local_day(at_ms);
        let (block_newest, block_album) = if song.album_id.is_empty() {
            (at_ms, song.album.clone())
        } else {
            blocks
                .get(&(song.album_id.clone(), day))
                .cloned()
                .unwrap_or_else(|| (at_ms, song.album.clone()))
        };
        (
            Reverse(block_newest),
            block_album,
            song.album_id.clone(),
            Reverse(day),
            song.album_place(),
            song.title.clone(),
            song.id.clone(),
        )
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_song_prefers_its_display_credit_and_falls_back_to_the_artist() {
        let mut song = Song { artist: "Cedar".into(), display_artist: "Cedar and Reed".into(), ..Song::default() };
        assert_eq!(song.artist_label(), "Cedar and Reed");
        song.display_artist.clear();
        assert_eq!(song.artist_label(), "Cedar");
    }

    /// As Aurral 3.5.2 answered (`updatePlaylist`, songs moved within a list; then one whose file
    /// went).
    #[test]
    fn a_playlist_says_when_it_was_changed() {
        let read = |answer: &str| serde_json::from_str::<Playlist>(answer).unwrap();
        let known = |list: &Playlist| (list.song_count, list.duration, list.changed.clone());
        let moving = |changed: &str, songs: &str| read(&format!(
            r#"{{"id":"shared:e203bcab-c5e7-4d10-bc2f-7ec2afc382dd","name":"Moving","songCount":5,"duration":275,"public":false,
                "created":"2026-12-24T02:24:24.963Z","changed":"{changed}","entry":[{songs}]}}"#));
        let before = moving("2026-12-24T02:24:24.964Z", r#"{"title":"Marsh Bell"},{"title":"Kindling"}"#);
        let after = moving("2026-12-24T02:24:24.980Z", r#"{"title":"Marsh Bell"},{"title":"Low Rent Satellite"}"#);
        assert_eq!(before.changed, "2026-12-24T02:24:24.964Z");
        assert_eq!((before.song_count, before.duration), (after.song_count, after.duration));
        assert_ne!(known(&before), known(&after), "the order alone");

        let gap = |count: u32, duration: u32| read(&format!(
            r#"{{"id":"shared:123bf710-6aaa-4081-8a4f-e8fad950e5cd","songCount":{count},"duration":{duration},"changed":"2026-12-24T02:24:25.077Z"}}"#));
        assert_eq!(gap(5, 245).changed, gap(4, 203).changed);
        assert_ne!(known(&gap(5, 245)), known(&gap(4, 203)), "a file that went");

        // One kept before the app read this: never taken for the one listed now.
        assert_ne!(read(r#"{"songCount":5,"duration":275}"#).changed, before.changed);
    }

    fn credit(id: &str, name: &str) -> Credit {
        Credit { id: id.into(), name: name.into(), music_brainz_id: String::new() }
    }

    #[test]
    fn a_song_s_artist_leads_to_who_performs_it_not_to_the_owner_of_the_album() {
        let leads = |artist_id: &str, artists: &[(&str, &str)], to: (&str, &str)| {
            let song = Song {
                artist: artists.iter().map(|(_, name)| *name).collect::<Vec<_>>().join(", "),
                artist_id: artist_id.into(),
                artists: artists.iter().map(|(id, name)| credit(id, name)).collect(),
                album_artists: vec![credit(artist_id, "Owner")],
                ..Default::default()
            };
            assert_eq!((song.linked_artist(), song.artist_link()), (to, to.0), "{artist_id} {artists:?}");
        };
        // Their own album, and a compilation, which somebody else owns.
        leads("alder", &[("alder", "Alder")], ("alder", "Alder"));
        leads("various", &[("alder", "Alder")], ("alder", "Alder"));
        // A guest on the owner's album: the owner, wherever the credits name them.
        leads("alder", &[("alder", "Alder"), ("bramble", "Bramble")], ("alder", "Alder"));
        leads("alder", &[("bramble", "Bramble"), ("alder", "Alder")], ("alder", "Alder"));
        // Several on somebody else's album: the one named first, never the owner, who isn't named.
        leads("various", &[("bramble", "Bramble"), ("alder", "Alder")], ("bramble", "Bramble"));
        // The same name under two ids is two artists.
        leads("alder-1", &[("alder-2", "Owner")], ("alder-2", "Owner"));
    }

    #[test]
    fn a_song_s_artist_never_leads_to_an_empty_id() {
        let leads = |artist_id: &str, artists: Vec<Credit>, to: (&str, &str)| {
            let song = Song { artist: "As the row says it".into(), artist_id: artist_id.into(), artists, ..Default::default() };
            assert_eq!((song.linked_artist(), song.artist_link()), (to, to.0));
        };
        // Nobody credited, or nobody by id: the song's own, whose name nothing says.
        leads("alder", vec![], ("alder", ""));
        leads("alder", vec![credit("", "Bramble")], ("alder", ""));
        leads("various", vec![credit("", "Bramble"), credit("cedar", "Cedar")], ("cedar", "Cedar"));
        leads("", vec![credit("", "Bramble"), credit("cedar", "Cedar")], ("cedar", "Cedar"));
        leads("", vec![credit("", "Bramble")], ("", ""));
        leads("", vec![], ("", ""));
    }

    #[test]
    fn takes_a_lyrics_file_s_offset_off_its_times() {
        let line = |start: Option<i64>| LyricLine { start, value: "la".into() };
        // 500 ms sooner; a line can't start before the song does.
        let sooner = shifted(vec![line(Some(200)), line(Some(1500)), line(None)], 500);
        assert_eq!(sooner.iter().map(|line| line.start).collect::<Vec<_>>(), [Some(0), Some(1000), None]);
        let later = shifted(vec![line(Some(200))], -300);
        assert_eq!(later[0].start, Some(500));
    }

    #[test]
    fn artist_songs_gathers_own_featured_and_compilation_credits_once_a_to_z() {
        let library = vec![
            // Own album (credited via primary artist_id, artists, and album_artists all at once).
            Song {
                id: "s-own".into(),
                title: "Zebra".into(),
                album: "Own Album".into(),
                artist: "Alder".into(),
                artist_id: "art-1".into(),
                artists: vec![credit("art-1", "Alder")],
                album_artists: vec![credit("art-1", "Alder")],
                ..Default::default()
            },
            // Own album interlude where another artist performs on Alder's album (album_artists only).
            Song {
                id: "s-album-guest".into(),
                title: "Interlude".into(),
                album: "Own Album".into(),
                artist: "Bramble".into(),
                artist_id: "art-2".into(),
                artists: vec![credit("art-2", "Bramble")],
                album_artists: vec![credit("art-1", "Alder")],
                ..Default::default()
            },
            // Featured credit on another artist's album (artists only).
            Song {
                id: "s-feature".into(),
                title: "amber Sky".into(),
                album: "Other Record".into(),
                artist: "Bramble feat. Alder".into(),
                artist_id: "art-2".into(),
                artists: vec![credit("art-2", "Bramble"), credit("art-1", "Alder")],
                album_artists: vec![credit("art-2", "Bramble")],
                ..Default::default()
            },
            // Compilation album (album_artists is Various Artists; artist credited on track).
            Song {
                id: "s-comp".into(),
                title: "Midday".into(),
                album: "Summer Sampler".into(),
                artist: "Alder".into(),
                artist_id: "art-1".into(),
                artists: vec![credit("art-1", "Alder")],
                album_artists: vec![credit("art-va", "Various Artists")],
                ..Default::default()
            },
            // Duplicate of s-own appearing a second time in the snapshot (e.g. page shift).
            Song {
                id: "s-own".into(),
                title: "Zebra".into(),
                album: "Own Album".into(),
                artist: "Alder".into(),
                artist_id: "art-1".into(),
                artists: vec![credit("art-1", "Alder")],
                album_artists: vec![credit("art-1", "Alder")],
                ..Default::default()
            },
            // Different artist who happens to have the exact same name ("Alder") but a different id.
            Song {
                id: "s-namesake".into(),
                title: "Confusable".into(),
                album: "Namesake EP".into(),
                artist: "Alder".into(),
                artist_id: "art-other".into(),
                artists: vec![credit("art-other", "Alder")],
                album_artists: vec![credit("art-other", "Alder")],
                ..Default::default()
            },
            // Unrelated song with empty ids.
            Song {
                id: "s-empty".into(),
                title: "Blank".into(),
                ..Default::default()
            },
        ];

        let got = artist_songs(&library, "art-1");
        let ids: Vec<&str> = got.iter().map(|song| song.id.as_str()).collect();
        assert_eq!(ids, ["s-feature", "s-album-guest", "s-comp", "s-own"]);

        // The namesake with a different id gets only its own song.
        let other = artist_songs(&library, "art-other");
        let other_ids: Vec<&str> = other.iter().map(|song| song.id.as_str()).collect();
        assert_eq!(other_ids, ["s-namesake"]);

        // An artist with no songs, and an empty artist id, both return nothing.
        assert!(artist_songs(&library, "art-none").is_empty());
        assert!(artist_songs(&library, "").is_empty());
    }

    #[test]
    fn artist_albums_gathers_owned_albums_deduped_newest_first_excluding_other_artists_compilations() {
        let songs = vec![
            Song { id: "s1".into(), album_id: "al-old".into(), album: "Early Days".into(), year: 2019, duration: 200, cover_art: "c-old".into(), artist_id: "art-1".into(), artist: "Slow Signal".into(), album_artists: vec![credit("art-1", "Slow Signal")], ..Default::default() },
            // Duplicate of s1 (e.g. merged library + downloads): counted once.
            Song { id: "s1".into(), album_id: "al-old".into(), album: "Early Days".into(), year: 2019, duration: 200, cover_art: "c-old".into(), artist_id: "art-1".into(), artist: "Slow Signal".into(), album_artists: vec![credit("art-1", "Slow Signal")], ..Default::default() },
            Song { id: "s2".into(), album_id: "al-new".into(), album: "Long Hours".into(), year: 2024, duration: 300, artist_id: "art-1".into(), artist: "Slow Signal".into(), ..Default::default() },
            // Featured on another artist's album: belongs in All songs, not in art-1's Albums shelf.
            Song { id: "s3".into(), album_id: "al-comp".into(), album: "Night Comp".into(), year: 2025, duration: 180, artist_id: "art-1".into(), artist: "Slow Signal".into(), album_artists: vec![credit("art-va", "Various Artists")], ..Default::default() },
            // Same artist name, different id: never mixed.
            Song { id: "s4".into(), album_id: "al-other".into(), album: "Wrong".into(), year: 2026, artist_id: "art-other".into(), artist: "Slow Signal".into(), ..Default::default() },
        ];
        let albums = artist_albums(&songs, "art-1");
        assert_eq!(albums.iter().map(|a| a.id.as_str()).collect::<Vec<_>>(), ["al-new", "al-old"]);
        assert_eq!(albums[1].song_count, 1);
        assert_eq!(albums[1].duration, 200);
        assert!(artist_albums(&songs, "art-none").is_empty());
    }

    #[test]
    fn shown_track_omits_zero_and_numbers_above_9999() {
        let shown = |track| Song { track, ..Default::default() }.shown_track();
        assert_eq!(shown(0), None);
        assert_eq!(shown(1), Some(1));
        assert_eq!(shown(9999), Some(9999));
        assert_eq!(shown(10_000), None);
        assert_eq!(shown(20_241_224), None);
        assert_eq!(shown(u32::MAX), None);
    }

    #[test]
    fn album_place_orders_discs_and_tracks_as_a_pair() {
        let mut songs = [
            Song { id: "d5m".into(), disc_number: 5_000_000, track: 1, ..Default::default() },
            Song { id: "d2t1".into(), disc_number: 2, track: 1, ..Default::default() },
            Song { id: "d1t1005".into(), disc_number: 1, track: 1005, ..Default::default() },
            Song { id: "dmax".into(), disc_number: u32::MAX, track: 1, ..Default::default() },
        ];
        songs.sort_by_key(Song::album_place);
        let ids: Vec<&str> = songs.iter().map(|song| song.id.as_str()).collect();
        assert_eq!(ids, ["d1t1005", "d2t1", "d5m", "dmax"]);
    }

    #[test]
    fn sort_newest_first_groups_same_day_albums_and_respects_controls() {
        let make = |id: &str, album_id: &str, album: &str, disc: u32, track: u32, title: &str, created: &str| Song {
            id: id.into(),
            album_id: album_id.into(),
            album: album.into(),
            disc_number: disc,
            track,
            title: title.into(),
            created: created.into(),
            ..Default::default()
        };
        fn ids_of(songs: &[Song]) -> Vec<&str> {
            songs.iter().map(|song| song.id.as_str()).collect()
        }

        // Case 1 & 2: two albums 1 ms apart (one two-disc) + song added to first album a week later.
        let mut songs = vec![
            make("c11", "al-c", "Copper Rooms", 1, 1, "One", "2026-12-21T12:05:00.001Z"),
            make("c12", "al-c", "Copper Rooms", 1, 2, "Two", "2026-12-21T12:05:00.002Z"),
            make("c21", "al-c", "Copper Rooms", 2, 1, "Three", "2026-12-21T12:05:00.003Z"),
            make("c22", "al-c", "Copper Rooms", 2, 2, "Four", "2026-12-21T12:05:00.004Z"),
            make("g1", "al-g", "Glass Harbour", 1, 1, "G1", "2026-12-21T12:05:00.005Z"),
            make("g2", "al-g", "Glass Harbour", 1, 2, "G2", "2026-12-21T12:05:00.006Z"),
            make("g3", "al-g", "Glass Harbour", 1, 3, "G3", "2026-12-21T12:05:00.007Z"),
            make("c23", "al-c", "Copper Rooms", 2, 3, "Bonus", "2026-12-28T12:05:00.000Z"),
        ];
        // Also verify `&Song` slices work identically.
        let mut refs: Vec<&Song> = songs.iter().collect();
        sort_newest_first(&mut refs, 0);
        let ref_ids: Vec<String> = refs.iter().map(|song| song.id.clone()).collect();
        sort_newest_first(&mut songs, 0);
        assert_eq!(ids_of(&songs), ["c23", "g1", "g2", "g3", "c11", "c12", "c21", "c22"]);
        assert_eq!(ref_ids, ["c23", "g1", "g2", "g3", "c11", "c12", "c21", "c22"]);

        // Case 3: two albums of one name with interleaved arrival timestamps never mix.
        let mut interleaved = vec![
            make("a1", "al-a", "Echoes", 1, 1, "A1", "2026-12-20T12:05:00.001Z"),
            make("b1", "al-b", "Echoes", 1, 1, "B1", "2026-12-20T12:05:00.002Z"),
            make("a2", "al-a", "Echoes", 1, 2, "A2", "2026-12-20T12:05:00.003Z"),
            make("b2", "al-b", "Echoes", 1, 2, "B2", "2026-12-20T12:05:00.004Z"),
        ];
        sort_newest_first(&mut interleaved, 0);
        assert_eq!(ids_of(&interleaved), ["b1", "b2", "a1", "a2"]);

        // Case 4: two albums of one name with the exact same newest millisecond tie-break by album_id.
        let mut same_ms_name = vec![
            make("b2", "al-b", "Echoes", 1, 2, "B2", "2026-12-20T12:05:00.005Z"),
            make("b1", "al-b", "Echoes", 1, 1, "B1", "2026-12-20T12:05:00.001Z"),
            make("a2", "al-a", "Echoes", 1, 2, "A2", "2026-12-20T12:05:00.005Z"),
            make("a1", "al-a", "Echoes", 1, 1, "A1", "2026-12-20T12:05:00.002Z"),
        ];
        sort_newest_first(&mut same_ms_name, 0);
        assert_eq!(ids_of(&same_ms_name), ["a1", "a2", "b1", "b2"]);

        // Case 5: different-name albums with exact same newest millisecond tie-break by album title.
        let mut same_ms_title = vec![
            make("z1", "al-1", "Zebra", 1, 1, "Z", "2026-12-20T12:05:00.005Z"),
            make("a1", "al-2", "Alder", 1, 1, "A", "2026-12-20T12:05:00.005Z"),
        ];
        sort_newest_first(&mut same_ms_title, 0);
        assert_eq!(ids_of(&same_ms_title), ["a1", "z1"]);

        // Case 6: albumless singles (empty album_id) stand as their own blocks.
        let mut singles = vec![
            make("s-old", "", "", 0, 0, "Old", "2026-12-21T12:05:00.002Z"),
            make("al2", "al-1", "Room", 1, 2, "R2", "2026-12-21T12:05:00.004Z"),
            make("al1", "al-1", "Room", 1, 1, "R1", "2026-12-21T12:05:00.003Z"),
            make("s-new", "", "", 0, 0, "Gamma", "2026-12-21T12:05:00.006Z"),
            make("s-tie-b", "", "", 0, 0, "Beta", "2026-12-21T12:05:00.006Z"),
            make("s-tie-a", "", "", 0, 0, "Alpha", "2026-12-21T12:05:00.006Z"),
        ];
        sort_newest_first(&mut singles, 0);
        assert_eq!(ids_of(&singles), ["s-tie-a", "s-tie-b", "s-new", "al1", "al2", "s-old"]);

        // Case 9: within-block order follows album_place(), then title, then song id.
        let mut within = vec![
            make("d2t1", "al-w", "Box", 2, 1, "A", "2026-12-21T12:05:00.001Z"),
            make("d1t1005", "al-w", "Box", 1, 1005, "A", "2026-12-21T12:05:00.002Z"),
            make("beta", "al-w", "Box", 1, 1, "Beta", "2026-12-21T12:05:00.003Z"),
            make("s2", "al-w", "Box", 1, 1, "Alpha", "2026-12-21T12:05:00.004Z"),
            make("s1", "al-w", "Box", 1, 1, "Alpha", "2026-12-21T12:05:00.005Z"),
        ];
        sort_newest_first(&mut within, 0);
        assert_eq!(ids_of(&within), ["s1", "s2", "beta", "d1t1005", "d2t1"]);

        // Case 10: undated songs sort last, with album songs still grouped in album order.
        let mut undated = vec![
            make("u2", "al-u", "Undated", 1, 2, "U2", ""),
            make("u-solo", "", "", 0, 0, "Solo", ""),
            make("dated", "al-d", "Dated", 1, 1, "D1", "2026-12-28T12:00:00Z"),
            make("u1", "al-u", "Undated", 1, 1, "U1", ""),
        ];
        sort_newest_first(&mut undated, 0);
        assert_eq!(ids_of(&undated), ["dated", "u-solo", "u1", "u2"]);
    }

    #[test]
    fn sort_newest_first_uses_supplied_local_day_offset_across_midnights() {
        let make = |id: &str, album_id: &str, track: u32, created: &str| Song {
            id: id.into(),
            album_id: album_id.into(),
            album: "Night".into(),
            disc_number: 1,
            track,
            title: id.into(),
            created: created.into(),
            ..Default::default()
        };
        let order = |songs: &[Song], offset_seconds: i32| {
            let mut copy = songs.to_vec();
            sort_newest_first(&mut copy, offset_seconds);
            copy.into_iter().map(|song| song.id).collect::<Vec<_>>()
        };

        // Case 7: straddles UTC midnight, but same local day at UTC+10 and UTC-5.
        let utc_midnight = vec![
            make("t1", "al-tz", 1, "2026-12-28T23:30:00Z"),
            make("t2", "al-tz", 2, "2026-12-29T00:30:00Z"),
        ];
        assert_eq!(order(&utc_midnight, 0), ["t2", "t1"]);
        assert_eq!(order(&utc_midnight, 10 * 3600), ["t1", "t2"]);
        assert_eq!(order(&utc_midnight, -5 * 3600), ["t1", "t2"]);

        // Case 8: straddles local midnight at UTC+10, but same UTC day.
        let local_midnight = vec![
            make("t1", "al-mid", 1, "2026-12-28T13:59:59Z"),
            make("t2", "al-mid", 2, "2026-12-28T14:00:01Z"),
        ];
        assert_eq!(order(&local_midnight, 10 * 3600), ["t2", "t1"]);
        assert_eq!(order(&local_midnight, 0), ["t1", "t2"]);
    }
}
