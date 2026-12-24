//! What the library holds, as an app's own copy of it is asked: the albums, the songs and the
//! artists by their names, compared in one way for every app.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::text::{base, fold, same_credit, same_words, words};

/// Text as it's compared: folded, with runs of spaces closed up.
pub fn plain(text: &str) -> String {
    fold(text).split_whitespace().collect::<Vec<_>>().join(" ")
}

/// One of the library's albums, as the library has it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AlbumRef<'a> {
    /// The music server's id for it.
    pub id: &'a str,
    pub title: &'a str,
    /// Its artist, as the line beneath its title.
    pub artist: &'a str,
    pub cover: &'a str,
}

/// The same, kept.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LibraryAlbum {
    pub id: String,
    pub title: String,
    pub artist: String,
    pub cover: String,
}

impl From<AlbumRef<'_>> for LibraryAlbum {
    fn from(album: AlbumRef<'_>) -> LibraryAlbum {
        LibraryAlbum { id: album.id.into(), title: album.title.into(), artist: album.artist.into(), cover: album.cover.into() }
    }
}

/// One of the library's songs: its title and who it's credited to, as the app shows that.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SongRef<'a> {
    pub title: &'a str,
    pub artist: &'a str,
}

/// The app's copy of the library, as these ask it. An app answers the three lists; the
/// questions below are answered from them here, so that every app compares names the same
/// way.
///
/// An app's copy changes: the server's library is read again, and the copy replaced.
pub trait Library: Send + Sync {
    fn albums(&self) -> Box<dyn Iterator<Item = AlbumRef<'_>> + '_>;
    fn songs(&self) -> Box<dyn Iterator<Item = SongRef<'_>> + '_>;
    /// The names of the artists it has.
    fn artists(&self) -> Box<dyn Iterator<Item = &str> + '_>;

    /// Every album it has, by title and artist, each `plain`: what a search leaves out.
    fn album_names(&self) -> HashSet<(String, String)> {
        self.albums().map(|album| (plain(album.title), plain(album.artist))).collect()
    }

    /// Every song it has, by title and artist, each `plain`: what a search leaves out.
    fn song_names(&self) -> HashSet<(String, String)> {
        self.songs().map(|song| (plain(song.title), plain(song.artist))).collect()
    }

    /// The titles of the songs it has by this artist (credited with their words in it),
    /// each `plain` and without what's tacked on: an artist's most played that it has.
    fn songs_by(&self, artist: &str) -> HashSet<String> {
        let name = words(artist).join(" ");
        self.songs().filter(|song| words(song.artist).join(" ").contains(&name)).map(|song| plain(base(song.title))).collect()
    }

    /// The titles of its albums by this artist, each `plain`.
    fn album_titles_by(&self, artist: &str) -> HashSet<String> {
        let artist = plain(artist);
        self.albums().filter(|album| plain(album.artist) == artist).map(|album| plain(album.title)).collect()
    }

    /// Its albums by this artist, by their titles `plain`: shown on the artist's page as the
    /// library's own. Of two of the same name, the later.
    fn albums_by(&self, artist: &str) -> HashMap<String, LibraryAlbum> {
        let artist = plain(artist);
        self.albums().filter(|album| plain(album.artist) == artist).map(|album| (plain(album.title), album.into())).collect()
    }

    /// The album an arrival is, if it has turned up: the same words in its title, by the
    /// artist asked for (`same_credit`: not another whose name holds theirs, S19j). Its id and
    /// cover.
    fn same_album(&self, title: &str, artist: &str) -> Option<(String, String)> {
        let album = self.albums().find(|album| same_words(album.title, title) && same_credit(album.artist, artist))?;
        Some((album.id.to_string(), album.cover.to_string()))
    }

    /// Which of these songs it has, by their ids on the music server: one answer for each,
    /// in order. (What another of the person's devices names a song by: see `link`.)
    fn has_songs(&self, ids: &[String]) -> Vec<bool> {
        vec![false; ids.len()]
    }

    /// The names of the artists it has, each folded: who isn't news.
    fn artist_names(&self) -> HashSet<String> {
        self.artists().map(fold).collect()
    }
}

/// Whether the library has an album by `artist` that an open page of theirs still offers as
/// not in it (C98): one of the titles `offered`, by an album that is not among the ones the
/// page lists (`listed`, the library's ids).
pub fn came_in(library: &dyn Library, artist: &str, offered: &[&str], listed: &[&str]) -> bool {
    !offered.is_empty()
        && library.albums().any(|album| {
            !listed.contains(&album.id) && offered.iter().any(|title| same_words(album.title, title)) && same_credit(album.artist, artist)
        })
}

/// A copy of the library as plain lists: what an app hands across once whenever its own copy
/// changes, kept, and given as often as it's asked.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Snapshot {
    pub albums: Vec<LibraryAlbum>,
    /// Each song's title and who it's credited to.
    pub songs: Vec<(String, String)>,
    pub artists: Vec<String>,
    /// The id of every song, on the music server: what another of the person's devices
    /// names a song by (see `link`). An app that does not link its devices leaves it empty.
    pub ids: Vec<String>,
}

impl Library for Snapshot {
    fn albums(&self) -> Box<dyn Iterator<Item = AlbumRef<'_>> + '_> {
        Box::new(self.albums.iter().map(|album| AlbumRef { id: &album.id, title: &album.title, artist: &album.artist, cover: &album.cover }))
    }

    fn songs(&self) -> Box<dyn Iterator<Item = SongRef<'_>> + '_> {
        Box::new(self.songs.iter().map(|(title, artist)| SongRef { title, artist }))
    }

    fn artists(&self) -> Box<dyn Iterator<Item = &str> + '_> {
        Box::new(self.artists.iter().map(String::as_str))
    }

    fn has_songs(&self, ids: &[String]) -> Vec<bool> {
        let has: HashSet<&str> = self.ids.iter().map(String::as_str).collect();
        ids.iter().map(|id| has.contains(id.as_str())).collect()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn snapshot() -> Snapshot {
        let album = |id: &str, title: &str, artist: &str| LibraryAlbum { id: id.into(), title: title.into(), artist: artist.into(), cover: format!("al-{id}") };
        Snapshot {
            albums: vec![album("a1", "…Something to Be", "Rob Thomas"), album("a2", "Parachutes", "Coldplay"), album("a3", "Parachutes ", "coldplay"), album("a4", "X&Y", "Coldplay")],
            songs: vec![("Yellow (Live)".into(), "Coldplay".into()), ("Lonely No More".into(), "Rob Thomas".into()), ("Fix You".into(), "Coldplay & Friends".into())],
            artists: vec!["Coldplay".into(), "Rob Thomas".into(), "Beyoncé".into()],
            ..Default::default()
        }
    }

    #[test]
    fn an_album_came_in_once_the_library_has_one_the_page_offers_and_does_not_list() {
        let album = |id: &str, title: &str, artist: &str| LibraryAlbum { id: id.into(), title: title.into(), artist: artist.into(), ..Default::default() };
        let library = Snapshot { albums: vec![album("a1", "Long Hours", "Slow Signal"), album("a2", "Tides", "Slow Signal"), album("b1", "Echo", "Finch")], ..Default::default() };
        let came = |offered: &[&str], listed: &[&str]| came_in(&library, "slow signal", offered, listed);
        assert!(came(&["Sky", "TIDES"], &["a1"]));
        assert!(!came(&["Sky"], &["a1"]), "still to come");
        assert!(!came(&["Sky", "Tides"], &["a1", "a2"]), "listed already");
        assert!(!came(&["Echo"], &["a1"]), "another artist's of that name");
        assert!(!came(&[], &[]));
    }

    #[test]
    fn answers_the_questions_from_its_lists() {
        let library = snapshot();
        assert!(library.album_names().contains(&(plain("Parachutes"), plain("COLDPLAY"))));
        assert!(library.song_names().contains(&("yellow live".into(), "coldplay".into())));
        assert_eq!(library.songs_by("Coldplay"), HashSet::from(["yellow".to_string(), "fix you".to_string()]));
        assert_eq!(library.album_titles_by("coldplay"), HashSet::from(["parachutes".to_string(), "x y".to_string()]));
        let by = library.albums_by("Coldplay");
        assert_eq!((by.len(), by["parachutes"].id.as_str()), (2, "a3"));
        assert_eq!(library.same_album("...Something To Be", "rob thomas"), Some(("a1".into(), "al-a1".into())));
        assert_eq!(library.same_album("Parachutes", "Someone Else"), None);
        assert_eq!(library.artist_names(), HashSet::from(["coldplay".to_string(), "rob thomas".to_string(), "beyonce".to_string()]));
    }

    /// S19j: "in the library" is by the artist asked for, never by one whose name holds that
    /// name ("Queen" in "Queen Latifah"); what the loose rule was for still matches: the asked
    /// artist with others on the library's credit ("&", "feat."), the others on the asked
    /// credit, "The", case and accents, Various Artists.
    #[test]
    fn an_album_in_the_library_is_by_the_artist_asked_for_not_one_whose_name_holds_theirs() {
        let album = |id: &str, title: &str, artist: &str| LibraryAlbum { id: id.into(), title: title.into(), artist: artist.into(), cover: format!("al-{id}") };
        let library = Snapshot {
            albums: vec![
                album("q1", "Greatest Hits", "Queen Latifah"),
                album("s1", "Lost in Love", "Air Supply"),
                album("p1", "Formula", "Prince Royce"),
                album("k1", "Northern Lights", "Amber & The Kites"),
                album("k2", "Paper Boats", "Amber"),
                album("k3", "Low Tide", "Kites, The"),
                album("b1", "Lemonade", "Beyoncé"),
                album("v1", "Harbour Lights", "Various Artists"),
                album("c1", "Crisps", "Salt & Vinegar Club"),
                album("m1", "Fair Play", "Malcolm X"),
            ],
            ..Default::default()
        };
        let found = |title: &str, artist: &str| library.same_album(title, artist).map(|(id, _)| id);
        // Another artist whose name holds the one asked for, either way round.
        assert_eq!(found("Greatest Hits", "Queen"), None);
        assert_eq!(found("Lost in Love", "Air"), None);
        assert_eq!(found("Formula", "Prince"), None);
        let other = Snapshot { albums: vec![album("q2", "Greatest Hits", "Queen")], ..Default::default() };
        assert_eq!(other.same_album("Greatest Hits", "Queen Latifah"), None);
        assert_eq!(found("Fair Play", "Malcolm"), None, "a name ending in a joiner word is one name");
        // What the loose rule was for.
        assert_eq!(found("Northern Lights", "Amber").as_deref(), Some("k1"), "the asked artist with others on the library's credit");
        assert_eq!(found("Northern Lights", "The Kites").as_deref(), Some("k1"));
        assert_eq!(found("Paper Boats", "Amber feat. Rook").as_deref(), Some("k2"), "others on the asked credit");
        assert_eq!(found("Paper Boats", "Amber, Rook").as_deref(), Some("k2"));
        assert_eq!(found("Paper Boats", "Rook with Amber").as_deref(), Some("k2"));
        assert_eq!(found("Low Tide", "The Kites").as_deref(), Some("k3"), "\"The\", wherever it is put");
        assert_eq!(found("Low Tide", "Kites").as_deref(), Some("k3"));
        assert_eq!(found("LEMONADE", "BEYONCE").as_deref(), Some("b1"), "case and accents");
        assert_eq!(found("Harbour Lights", "Various Artists").as_deref(), Some("v1"));
        assert_eq!(found("Crisps", "Salt & Vinegar Club").as_deref(), Some("c1"), "a name that holds a joiner, written whole");
        assert_eq!(found("Fair Play", "Malcolm X").as_deref(), Some("m1"));
        // The cost, kept on purpose: a name that holds a joiner reads as two names, so an
        // artist called by one of them alone, with an album of the same title, still matches.
        assert_eq!(found("Crisps", "Salt").as_deref(), Some("c1"));
        // The artist page's "came in" (C98) asks the same question.
        assert!(!came_in(&library, "Queen", &["Greatest Hits"], &[]));
        assert!(came_in(&library, "Amber", &["Northern Lights"], &[]));
    }
}
