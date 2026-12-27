//! Render the account's recorded listening using the sidebar page layout.
//! Every figure, section order, row wording, and library match is decided in `nexus-core`;
//! this file only passes library candidates to core and places the returned [`StatsView`].

use nexus_core::nexus::events::lookback::{
    self, AlbumCandidate, ArtistCandidate, LibraryCandidates, PlaylistCandidate, StatsData,
    StatsSectionKind,
};
use nexus_core::nexus::events::stats;

use super::{CardData, Kind, PageData, ShelfData};
use crate::search::Library;
use crate::subsonic::Playlist;

pub(in crate::pages) fn blank(period: usize, first: Option<u64>) -> PageData {
    let mut filters = if period >= stats::ALL { stats::filters(first, &crate::local_time::now()) } else { Vec::new() };
    // The year can be selected before this range has supplied first_ms.
    if (1000..=9999).contains(&period) && !filters.iter().any(|(_, code)| *code == period) {
        filters.push((period.to_string(), period));
    }
    let filter = filters.iter().position(|(_, code)| *code == period).unwrap_or(0);
    PageData { title: stats::TITLE.into(), filters, filter, local: true, ..Default::default() }
}

/// Both listening pages pass the same candidates to core and resolve the returned IDs here.
/// An empty cover is distinct from a missing target.
pub(super) struct Sources<'a> {
    pub library: Option<&'a Library>,
    pub playlists: &'a [Playlist],
}

impl Sources<'_> {
    pub fn with_candidates<T>(&self, project: impl FnOnce(&LibraryCandidates<'_>) -> T) -> T {
        let artist_candidates: Vec<ArtistCandidate<'_>> = self.library
            .map(|lib| lib.artists.iter().map(|c| ArtistCandidate { id: &c.id, name: &c.title }).collect())
            .unwrap_or_default();
        let album_candidates: Vec<AlbumCandidate<'_>> = self.library
            .map(|lib| lib.albums.iter().map(|c| AlbumCandidate { id: &c.id, title: &c.title, artist: &c.subtitle }).collect())
            .unwrap_or_default();
        let playlist_candidates: Vec<PlaylistCandidate<'_>> = self.playlists
            .iter()
            .map(|p| PlaylistCandidate { id: &p.id, name: &p.name })
            .collect();
        let candidates = LibraryCandidates {
            artists: &artist_candidates,
            albums: &album_candidates,
            playlists: &playlist_candidates,
        };
        project(&candidates)
    }

    pub fn song(&self, id: &str) -> Option<&crate::subsonic::Song> {
        self.library?.song(id)
    }

    pub fn artist_cover(&self, id: Option<&str>) -> Option<&str> {
        id.and_then(|id| self.library?.artists.iter().find(|c| c.id == id)).map(|c| c.cover.as_str())
    }

    pub fn album_cover(&self, id: Option<&str>) -> Option<&str> {
        id.and_then(|id| self.library?.albums.iter().find(|c| c.id == id)).map(|c| c.cover.as_str())
    }

    pub fn playlist_cover(&self, id: Option<&str>) -> Option<&str> {
        id.and_then(|id| self.playlists.iter().find(|p| p.id == id)).map(|p| p.cover_art.as_str())
    }
}

pub(in crate::pages) fn project(
    period: usize, data: &StatsData, library: Option<&Library>, playlists: &[Playlist],
    calendar: Option<nexus_core::nexus::events::habits::Calendar<'_>>,
) -> PageData {
    let sources = Sources { library, playlists };
    let view = sources.with_candidates(|candidates| lookback::project_stats(period, data, candidates, calendar));
    let blank = blank(period, view.first_ms);
    if !view.empty.is_empty() {
        return PageData { empty: view.empty, stats_habits_note: view.habits_note, ..blank };
    }

    let mut lead = Vec::new();
    let mut shelves = Vec::new();
    let mut songs = Vec::new();
    let mut song_notes = Vec::new();
    let mut tracks_title = String::new();

    for section in view.sections {
        match section.kind {
            StatsSectionKind::Artists => {
                let cards = section.rows.into_iter().map(|row| {
                    let cover = sources.artist_cover(row.open_id.as_deref()).unwrap_or_default().to_owned();
                    // The library's list of artists has only the owners of albums. A guest, or a
                    // performer on a compilation, has a page too, made of the songs that credit them.
                    let credited = || library.is_some_and(|library| library.songs.iter().any(|song| song.credited_to(&row.key)));
                    let id = row.open_id.or_else(|| credited().then(|| row.key.clone())).unwrap_or_default();
                    CardData { kind: Kind::Artist, title: row.title, subtitle: row.subtitle, id, cover }
                }).collect();
                lead.push(ShelfData { title: section.title, cards, ..Default::default() });
            }
            StatsSectionKind::Songs => {
                tracks_title = section.title;
                for row in section.rows {
                    let known = sources.song(&row.key);
                    let mut song = known.cloned().unwrap_or_default();
                    song.title = row.title;
                    song.album = row.album;
                    song.artist = row.artist.clone();
                    song.display_artist = row.artist;
                    songs.push(song);
                    song_notes.push(row.count_label);
                }
            }
            StatsSectionKind::Albums => {
                let cards = section.rows.into_iter().map(|row| {
                    let cover = sources.album_cover(row.open_id.as_deref()).unwrap_or_default().to_owned();
                    CardData {
                        kind: Kind::Album,
                        title: row.title,
                        subtitle: row.subtitle,
                        id: row.open_id.unwrap_or_default(),
                        cover,
                    }
                }).collect();
                shelves.push(ShelfData { title: section.title, cards, ..Default::default() });
            }
            StatsSectionKind::Playlists => {
                let cards = section.rows.into_iter().map(|row| {
                    let cover = sources.playlist_cover(row.open_id.as_deref()).unwrap_or_default().to_owned();
                    CardData {
                        kind: Kind::Playlist,
                        title: row.title,
                        subtitle: row.subtitle,
                        id: row.open_id.unwrap_or_default(),
                        cover,
                    }
                }).collect();
                shelves.push(ShelfData { title: section.title, cards, ..Default::default() });
            }
            StatsSectionKind::Genres => {
                let cards = section.rows.into_iter().map(|row| CardData {
                    kind: Kind::Genre,
                    title: row.title,
                    subtitle: row.subtitle,
                    id: row.open_id.unwrap_or_default(),
                    cover: String::new(),
                }).collect();
                shelves.push(ShelfData { title: section.title, cards, ..Default::default() });
            }
        }
    }

    let (stats_note, stats_first_lead, stats_first_title, stats_first_artist, stats_first_time) =
        match view.first_song {
            Some(first) => (first.text, first.lead, first.title, first.artist, first.time),
            None => (String::new(), String::new(), String::new(), String::new(), String::new()),
        };

    PageData {
        stats: view.figures,
        stats_habits: view.habits,
        stats_habits_note: view.habits_note,
        stats_note,
        stats_first_lead,
        stats_first_title,
        stats_first_artist,
        stats_first_time,
        about: view.about,
        notice: view.notice,
        lead,
        songs,
        song_notes,
        looked_up: library.is_some(),
        tracks_title: if tracks_title.is_empty() { stats::TOP_SONGS_TITLE.into() } else { tracks_title },
        show_album: true,
        show_cover: true,
        show_number: true,
        shelves,
        context: stats::TOP_SONGS_TITLE.into(),
        ..blank
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lookback::Lookback;
    use stats::{Overview, Rank};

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
        let page = project(0, &StatsData::Overview(overview.clone()), None, &[], None);
        assert_eq!(page.songs[0].title, "Recorded title");
        assert!(page.songs[0].id.is_empty() && !page.looked_up, "with no copy yet, nobody can say it isn't there");
        assert!(project(0, &StatsData::Overview(overview.clone()), Some(&Library::default()), &[], None).looked_up);
        assert_eq!(page.song_notes[0], "1 start");
        assert_eq!(page.lead[0].cards[0].title, "Sample Artist");
        assert_eq!(page.shelves[0].cards[0].title, stats::UNNAMED_PLAYLIST);
        assert!(page.shelves.iter().all(|shelf| shelf.title != stats::TOP_GENRES_TITLE));
        assert_eq!(page.stats.len(), 4);
        assert!(page.stats_note.is_empty());

        let tagged = Overview { genres: vec![Rank { detail: String::new(), album: String::new(), ..rank("", "Chamber Pop") }], ..overview };
        let page = project(0, &StatsData::Overview(tagged), None, &[], None);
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
            stamp: nexus_core::library::Stamp { count: 1, changed_ms: 0 },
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
            None,
        );
        assert_eq!(page.stats.len(), 6);
        assert_eq!(page.stats[4], ("2".into(), "albums".into()));
        assert_eq!(page.stats[5], ("2".into(), "playlists".into()));
        assert_eq!(page.stats_note, "First song this month: Lantern by Pine, Tue 1 Dec, 7:42 am");
        assert_eq!(page.stats_first_lead, "First song this month: ");
        assert_eq!(page.stats_first_title, "Lantern");
        assert_eq!(page.stats_first_artist, " by Pine");
        assert_eq!(page.stats_first_time, ", Tue 1 Dec, 7:42 am");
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
            None,
        );
        assert_eq!(page.stats.len(), 6);
        assert!(page.stats_note.is_empty());
    }

    /// WS2b: a guest on somebody's album is in no list of the library's artists, but a song of it
    /// credits them: the card opens their page. An artist only a flow has gets none, and neither
    /// does one of whom no ID was recorded.
    #[test]
    fn a_top_artist_who_is_only_credited_on_a_song_of_the_library_has_a_page() {
        use crate::subsonic::{Credit, Song};
        let credit = |id: &str, name: &str| Credit { id: id.into(), name: name.into(), ..Default::default() };
        let library = Library {
            songs: vec![Song {
                id: "s-1".into(), artist_id: "art-pine".into(),
                artists: vec![credit("art-pine", "Pine"), credit("art-guest", "Cedar")],
                album_artists: vec![credit("art-pine", "Pine")], ..Default::default()
            }],
            artists: vec![CardData { kind: Kind::Artist, id: "art-pine".into(), title: "Pine".into(), ..Default::default() }],
            ..Default::default()
        };
        let artist = |key: &str, name: &str| Rank { key: key.into(), name: name.into(), detail: String::new(), album: String::new(), starts: 2 };
        let overview = Overview {
            starts: 2, artists: vec![artist("art-pine", "Pine"), artist("art-guest", "Cedar"), artist("art-flow", "Juniper"), artist("", "Rowan")],
            ..Default::default()
        };
        let cards = |library: Option<&Library>| {
            let page = project(0, &StatsData::Overview(overview.clone()), library, &[], None);
            page.lead[0].cards.iter().map(|card| (card.title.clone(), card.id.clone())).collect::<Vec<_>>()
        };
        let named = |ids: [&str; 4]| ["Pine", "Cedar", "Juniper", "Rowan"].into_iter().zip(ids).map(|(name, id)| (name.to_string(), id.to_string())).collect::<Vec<_>>();
        assert_eq!(cards(Some(&library)), named(["art-pine", "art-guest", "", ""]));
        assert_eq!(cards(None), named(["", "", "", ""]), "no copy of the library to go by yet");
    }

    /// STATS-G: a top genre opens that genre's page, as the Genres page's card for it does (a
    /// genre opens by its name). A recorded name the library no longer has opens its page too,
    /// which says no albums are tagged with it.
    #[test]
    fn a_top_genre_opens_as_the_genres_pages_card_does() {
        let genre = |name: &str| Rank { key: String::new(), name: name.into(), detail: String::new(), album: String::new(), starts: 2 };
        let overview = Overview { starts: 2, genres: vec![genre("Chamber Pop"), genre("Gone Genre")], ..Default::default() };
        let page = project(0, &StatsData::Overview(overview), None, &[], None);
        let shelf = page.shelves.iter().find(|shelf| shelf.title == stats::TOP_GENRES_TITLE).unwrap();
        let listed = super::super::genre_card(&crate::subsonic::Genre { name: "Chamber Pop".into(), ..Default::default() });
        assert_eq!((shelf.cards[0].kind, shelf.cards[0].id.as_str()), (listed.kind, listed.id.as_str()));
        assert_eq!(shelf.cards[1].id, "Gone Genre");
    }
}
