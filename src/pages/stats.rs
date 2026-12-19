//! Render the account's recorded listening using the sidebar page layout.

use nexus_core::nexus::events::lookback::{self, Lookback, StatsData};
use nexus_core::nexus::events::stats::{self, Overview};

use super::{CardData, Kind, PageData, ShelfData};
use crate::search::Library;
use crate::subsonic::{Playlist, Song};

pub(in crate::pages) fn blank(period: usize, first: Option<u64>) -> PageData {
    let filters = if period >= stats::ALL { stats::filters(first, &crate::local_time::now()) } else { Vec::new() };
    let filter = filters.iter().position(|(_, code)| *code == period).unwrap_or(0);
    PageData { title: stats::TITLE.into(), filters, filter, local: true, ..Default::default() }
}

pub(in crate::pages) fn project(period: usize, data: &StatsData, library: Option<&Library>, playlists: &[Playlist]) -> PageData {
    match data {
        StatsData::Overview(overview) => project_overview(period, overview, library, playlists),
        StatsData::Lookback { answer, first_heard } => project_lookback(period, answer, first_heard.as_ref(), library, playlists),
    }
}

fn project_lookback(
    period: usize, answer: &Lookback, first_heard: Option<&lookback::FirstPlay>, library: Option<&Library>, playlists: &[Playlist],
) -> PageData {
    let blank = blank(period, answer.first_ms);
    if answer.starts == 0 {
        return PageData { empty: stats::empty(period).into(), ..blank };
    }

    let artists = answer.artists.iter().map(|row| {
        let known = library.and_then(|library| {
            (!row.key.is_empty())
                .then(|| library.artists.iter().find(|card| card.id == row.key))
                .flatten()
                .or_else(|| unique(library.artists.iter().filter(|card| card.title == row.name)))
        });
        CardData {
            kind: Kind::Artist, title: row.name.clone(), subtitle: stats::starts(row.plays),
            id: known.map_or_else(String::new, |card| card.id.clone()),
            cover: known.map_or_else(String::new, |card| card.cover.clone()),
        }
    }).collect();
    let albums = answer.albums.iter().map(|row| {
        let known = library.and_then(|library| {
            (!row.key.is_empty())
                .then(|| library.albums.iter().find(|card| card.id == row.key))
                .flatten()
                .or_else(|| unique(library.albums.iter().filter(|card| card.title == row.name && card.subtitle == row.detail)))
        });
        CardData {
            kind: Kind::Album, title: row.name.clone(),
            subtitle: if row.detail.is_empty() { stats::starts(row.plays) } else { format!("{} • {}", stats::starts(row.plays), row.detail) },
            id: known.map_or_else(String::new, |card| card.id.clone()),
            cover: known.map_or_else(String::new, |card| card.cover.clone()),
        }
    }).collect();
    let lists = answer.playlists.iter().map(|row| {
        let known = playlists.iter().find(|list| list.id == row.key);
        let title = known.map_or_else(
            || if row.name.is_empty() { stats::UNNAMED_PLAYLIST.into() } else { row.name.clone() },
            |list| list.name.clone(),
        );
        CardData {
            kind: Kind::Playlist, subtitle: stats::starts(row.plays), title,
            id: known.map_or_else(String::new, |list| list.id.clone()),
            cover: known.map_or_else(String::new, |list| list.cover_art.clone()),
        }
    }).collect();
    let genres = answer.genres.iter().map(|row| CardData {
        kind: Kind::Genre, title: row.name.clone(), subtitle: stats::starts(row.plays),
        id: row.name.clone(), cover: String::new(),
    }).collect();
    let songs = answer.songs.iter().map(|row| {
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
        stats: answer.figures(),
        stats_note: first_heard.map_or_else(String::new, |first| lookback::first_song_line(period, first)),
        about: stats::ABOUT.into(),
        notice: String::new(),
        lead: shelf(stats::TOP_ARTISTS_TITLE, artists).into_iter().collect(),
        songs,
        song_notes: answer.songs.iter().map(|row| stats::starts(row.plays)).collect(),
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

fn project_overview(period: usize, overview: &Overview, library: Option<&Library>, playlists: &[Playlist]) -> PageData {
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
        let page = project(0, &StatsData::Overview(overview.clone()), None, &[]);
        assert_eq!(page.songs[0].title, "Recorded title");
        assert!(page.songs[0].id.is_empty());
        assert_eq!(page.song_notes[0], "1 start");
        assert_eq!(page.lead[0].cards[0].title, "Sample Artist");
        assert_eq!(page.shelves[0].cards[0].title, stats::UNNAMED_PLAYLIST);
        assert!(page.shelves.iter().all(|shelf| shelf.title != stats::TOP_GENRES_TITLE));
        assert_eq!(page.stats.len(), 4);
        assert!(page.stats_note.is_empty());

        let tagged = Overview { genres: vec![Rank { detail: String::new(), album: String::new(), ..rank("", "Chamber Pop") }], ..overview };
        let page = project(0, &StatsData::Overview(tagged), None, &[]);
        let shelf = page.shelves.iter().find(|shelf| shelf.title == stats::TOP_GENRES_TITLE).unwrap();
        assert_eq!((shelf.cards[0].title.as_str(), shelf.cards[0].subtitle.as_str()), ("Chamber Pop", "1 start"));
    }

    #[test]
    fn lookback_projects_six_figures_first_song_line_credited_artists_albums_and_copied_playlists() {
        let lb_rank = |key: &str, name: &str, detail: &str, album: &str, plays: u64| lookback::Rank {
            key: key.into(), name: name.into(), detail: detail.into(), album: album.into(), plays, heard_ms: plays * 60_000,
        };
        let answer = Lookback {
            first_ms: Some(1_796_074_920_000),
            rule: lookback::CountRule::AllStarts,
            starts: 5,
            plays: 5,
            heard_ms: 480_000,
            short_heard: 1,
            unknown_heard: 0,
            unreadable_rows_scanned: 0,
            fallback_local_plays: 0,
            estimated_offset_min: Some(600),
            unique_songs: 3,
            unique_artists: 4,
            unique_albums: 2,
            unique_playlists: 2,
            unique_genres: 1,
            songs: vec![lb_rank("song-1", "Lantern", "Pine & Cedar", "Coast", 3)],
            artists: vec![
                lb_rank("art-pine", "Pine", "", "", 3),
                lb_rank("art-cedar", "Cedar", "", "", 2),
            ],
            albums: vec![lb_rank("alb-coast", "Coast", "Pine", "", 3)],
            playlists: vec![
                lb_rank("pl-live", "Old Label", "", "", 2),
                lb_rank("pl-deleted", "Late Night Mix", "", "", 1),
                lb_rank("pl-unnamed", "", "", "", 1),
            ],
            genres: vec![lb_rank("", "Indie Folk", "", "", 3)],
            first_play: None,
            days: Vec::new(),
            by_hour_plays: [0; 24],
            by_hour_heard_ms: [0; 24],
            by_weekday_plays: [0; 7],
            by_weekday_heard_ms: [0; 7],
        };
        let first_heard = lookback::FirstPlay {
            song_id: "song-1".into(),
            title: "Lantern".into(),
            artist: "Pine".into(),
            album: "Coast".into(),
            started_at_ms: 1_796_074_920_000,
            local_date: lookback::LocalDate::from_ymd(2026, 12, 1).unwrap(),
            local_hour: 7,
            local_minute: 42,
            local_estimated: false,
        };
        let library = Library {
            count: 1,
            last_scan: String::new(),
            fetched: 0,
            songs: Vec::new(),
            artists: vec![
                // Two library artists share the name "Pine"; credit id disambiguates!
                CardData { kind: Kind::Artist, id: "art-pine".into(), title: "Pine".into(), subtitle: "Artist".into(), cover: "cov-pine".into() },
                CardData { kind: Kind::Artist, id: "art-pine-2".into(), title: "Pine".into(), subtitle: "Artist".into(), cover: "cov-other".into() },
            ],
            albums: vec![
                CardData { kind: Kind::Album, id: "alb-coast".into(), title: "Coast".into(), subtitle: "Pine".into(), cover: "cov-coast".into() },
            ],
        };
        let live_playlists = vec![Playlist {
            id: "pl-live".into(),
            name: "Renamed Live Playlist".into(),
            cover_art: "cov-pl".into(),
            ..Default::default()
        }];

        let page = project(
            2,
            &StatsData::Lookback { answer: Box::new(answer), first_heard: Some(first_heard) },
            Some(&library),
            &live_playlists,
        );
        assert_eq!(page.stats.len(), 6);
        assert_eq!(page.stats[4], ("2".into(), "albums".into()));
        assert_eq!(page.stats[5], ("2".into(), "playlists".into()));
        assert_eq!(page.stats_note, "First song this month: Lantern by Pine, Tue 1 Dec, 7:42 am");
        assert_eq!(page.lead[0].cards[0].id, "art-pine");
        assert_eq!(page.lead[0].cards[0].cover, "cov-pine");
        let albums_shelf = page.shelves.iter().find(|s| s.title == stats::TOP_ALBUMS_TITLE).unwrap();
        assert_eq!(albums_shelf.cards[0].id, "alb-coast");
        assert_eq!(albums_shelf.cards[0].cover, "cov-coast");
        let pl_shelf = page.shelves.iter().find(|s| s.title == stats::TOP_PLAYLISTS_TITLE).unwrap();
        assert_eq!((pl_shelf.cards[0].title.as_str(), pl_shelf.cards[0].id.as_str()), ("Renamed Live Playlist", "pl-live"));
        assert_eq!((pl_shelf.cards[1].title.as_str(), pl_shelf.cards[1].id.as_str()), ("Late Night Mix", ""));
        assert_eq!((pl_shelf.cards[2].title.as_str(), pl_shelf.cards[2].id.as_str()), (stats::UNNAMED_PLAYLIST, ""));
    }

    #[test]
    fn lookback_without_first_heard_omits_first_song_line_cleanly() {
        let answer = Lookback {
            first_ms: Some(1_796_074_920_000),
            rule: lookback::CountRule::AllStarts,
            starts: 2,
            plays: 2,
            heard_ms: 15_000,
            short_heard: 2,
            unknown_heard: 0,
            unreadable_rows_scanned: 0,
            fallback_local_plays: 0,
            estimated_offset_min: Some(600),
            unique_songs: 1,
            unique_artists: 1,
            unique_albums: 1,
            unique_playlists: 0,
            unique_genres: 0,
            songs: Vec::new(),
            artists: Vec::new(),
            albums: Vec::new(),
            playlists: Vec::new(),
            genres: Vec::new(),
            first_play: None,
            days: Vec::new(),
            by_hour_plays: [0; 24],
            by_hour_heard_ms: [0; 24],
            by_weekday_plays: [0; 7],
            by_weekday_heard_ms: [0; 7],
        };
        let page = project(
            0,
            &StatsData::Lookback { answer: Box::new(answer), first_heard: None },
            None,
            &[],
        );
        assert_eq!(page.stats.len(), 6);
        assert!(page.stats_note.is_empty());
    }

    /// STATS-G: a top genre opens that genre's page, as the Genres page's card for it does (a
    /// genre opens by its name). A recorded name the library no longer has opens its page too,
    /// which says no albums are tagged with it.
    #[test]
    fn a_top_genre_opens_as_the_genres_pages_card_does() {
        let genre = |name: &str| Rank { key: String::new(), name: name.into(), detail: String::new(), album: String::new(), starts: 2 };
        let overview = Overview { starts: 2, genres: vec![genre("Chamber Pop"), genre("Gone Genre")], ..Default::default() };
        let page = project(0, &StatsData::Overview(overview), None, &[]);
        let shelf = page.shelves.iter().find(|shelf| shelf.title == stats::TOP_GENRES_TITLE).unwrap();
        let listed = super::super::genre_card(&crate::subsonic::Genre { name: "Chamber Pop".into(), ..Default::default() });
        assert_eq!((shelf.cards[0].kind, shelf.cards[0].id.as_str()), (listed.kind, listed.id.as_str()));
        assert_eq!(shelf.cards[1].id, "Gone Genre");
    }
}
