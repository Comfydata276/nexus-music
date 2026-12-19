//! Render the account's recorded listening using the sidebar page layout.

use nexus_core::nexus::events::stats::{self, Overview};

use super::{CardData, Kind, PageData, ShelfData};
use crate::search::Library;
use crate::subsonic::{Playlist, Song};

pub(in crate::pages) fn blank(period: usize, first: Option<u64>) -> PageData {
    let filters = if period >= stats::ALL { stats::filters(first, &crate::local_time::now()) } else { Vec::new() };
    let filter = filters.iter().position(|(_, code)| *code == period).unwrap_or(0);
    PageData { title: stats::TITLE.into(), filters, filter, local: true, ..Default::default() }
}

pub(in crate::pages) fn project(period: usize, overview: &Overview, library: Option<&Library>, playlists: &[Playlist]) -> PageData {
    let blank = blank(period, overview.first_ms);
    if overview.starts == 0 {
        return PageData { empty: stats::empty(period).into(), ..blank };
    }

    let artists = overview.artists.iter().map(|row| {
        let known = library.and_then(|library| unique(library.artists.iter().filter(|card| card.title == row.name)));
        CardData {
            kind: Kind::Artist, title: row.name.clone(), subtitle: stats::starts(row.starts),
            id: known.map_or_else(String::new, |card| card.id.clone()),
            cover: known.map_or_else(String::new, |card| card.cover.clone()),
        }
    }).collect();
    let albums = overview.albums.iter().map(|row| {
        let known = library.and_then(|library| unique(library.albums.iter().filter(|card| card.title == row.name && card.subtitle == row.detail)));
        CardData {
            kind: Kind::Album, title: row.name.clone(),
            subtitle: if row.detail.is_empty() { stats::starts(row.starts) } else { format!("{} • {}", stats::starts(row.starts), row.detail) },
            id: known.map_or_else(String::new, |card| card.id.clone()),
            cover: known.map_or_else(String::new, |card| card.cover.clone()),
        }
    }).collect();
    let lists = overview.playlists.iter().map(|row| {
        let known = playlists.iter().find(|list| list.id == row.key);
        CardData {
            kind: Kind::Playlist, subtitle: stats::starts(row.starts),
            title: known.map_or_else(|| stats::UNNAMED_PLAYLIST.into(), |list| list.name.clone()),
            id: known.map_or_else(String::new, |list| list.id.clone()),
            cover: known.map_or_else(String::new, |list| list.cover_art.clone()),
        }
    }).collect();
    // A genre opens by its name, as on the Genres page (one the library no longer has opens a
    // page that says no albums are tagged with it).
    let genres = overview.genres.iter().map(|row| CardData {
        kind: Kind::Genre, title: row.name.clone(), subtitle: stats::starts(row.starts),
        id: row.name.clone(), cover: String::new(),
    }).collect();
    let songs = overview.songs.iter().map(|row| {
        let known = library.and_then(|library| library.songs.iter().find(|song| song.id == row.key));
        let mut song = known.cloned().unwrap_or_default();
        song.title.clone_from(&row.name);
        song.album.clone_from(&row.album);
        song.artist.clone_from(&row.detail);
        song.display_artist.clone_from(&row.detail);
        song
    }).collect::<Vec<Song>>();

    let shelf = |title: &str, cards: Vec<CardData>| (!cards.is_empty()).then(|| ShelfData {
        title: title.into(), cards, ..Default::default()
    });
    PageData {
        stats: overview.figures(),
        about: stats::ABOUT.into(),
        notice: if overview.partial { stats::partial() } else { String::new() },
        lead: shelf(stats::TOP_ARTISTS_TITLE, artists).into_iter().collect(),
        songs,
        song_notes: overview.songs.iter().map(|row| stats::starts(row.starts)).collect(),
        tracks_title: stats::TOP_SONGS_TITLE.into(),
        show_album: true,
        show_cover: true,
        show_number: true,
        shelves: [
            shelf(stats::TOP_ALBUMS_TITLE, albums),
            shelf(stats::TOP_PLAYLISTS_TITLE, lists),
            shelf(stats::TOP_GENRES_TITLE, genres),
        ].into_iter().flatten().collect(),
        context: stats::TOP_SONGS_TITLE.into(),
        ..blank
    }
}

fn unique<'a, T>(mut rows: impl Iterator<Item = &'a T>) -> Option<&'a T> {
    let first = rows.next()?;
    rows.next().is_none().then_some(first)
}

#[cfg(test)]
mod tests {
    use super::*;
    use stats::Rank;

    #[test]
    fn recorded_rows_stay_visible_without_the_music_library_or_a_playlist_name() {
        let rank = |key: &str, name: &str| Rank {
            key: key.into(), name: name.into(), detail: "Sample Artist".into(), album: "Sample Album".into(), starts: 1,
        };
        let overview = Overview {
            starts: 1, unique_songs: 1, unique_artists: 1, songs: vec![rank("absent", "Recorded title")],
            artists: vec![rank("", "Sample Artist")], playlists: vec![rank("removed-playlist", "")],
            ..Default::default()
        };
        let page = project(0, &overview, None, &[]);
        assert_eq!(page.songs[0].title, "Recorded title");
        assert!(page.songs[0].id.is_empty());
        assert_eq!(page.song_notes[0], "1 start");
        assert_eq!(page.lead[0].cards[0].title, "Sample Artist");
        assert_eq!(page.shelves[0].cards[0].title, stats::UNNAMED_PLAYLIST);
        assert!(page.shelves.iter().all(|shelf| shelf.title != stats::TOP_GENRES_TITLE));

        let tagged = Overview { genres: vec![Rank { detail: String::new(), album: String::new(), ..rank("", "Chamber Pop") }], ..overview };
        let page = project(0, &tagged, None, &[]);
        let shelf = page.shelves.iter().find(|shelf| shelf.title == stats::TOP_GENRES_TITLE).unwrap();
        assert_eq!((shelf.cards[0].title.as_str(), shelf.cards[0].subtitle.as_str()), ("Chamber Pop", "1 start"));
    }

    /// STATS-G: a top genre opens that genre's page, as the Genres page's card for it does (a
    /// genre opens by its name). A recorded name the library no longer has opens its page too,
    /// which says no albums are tagged with it.
    #[test]
    fn a_top_genre_opens_as_the_genres_pages_card_does() {
        let genre = |name: &str| Rank { key: String::new(), name: name.into(), detail: String::new(), album: String::new(), starts: 2 };
        let overview = Overview { starts: 2, genres: vec![genre("Chamber Pop"), genre("Gone Genre")], ..Default::default() };
        let page = project(0, &overview, None, &[]);
        let shelf = page.shelves.iter().find(|shelf| shelf.title == stats::TOP_GENRES_TITLE).unwrap();
        let listed = super::super::genre_card(&crate::subsonic::Genre { name: "Chamber Pop".into(), ..Default::default() });
        assert_eq!((shelf.cards[0].kind, shelf.cards[0].id.as_str()), (listed.kind, listed.id.as_str()));
        assert_eq!(shelf.cards[1].id, "Gone Genre");
    }
}
